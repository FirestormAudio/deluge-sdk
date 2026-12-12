//! Deluge OLED display driver (SSD1309, 128 × 48 pixels).
//!
//! ## Hardware
//! | Panel         | SSD1309 OLED controller                      |
//! |---------------|---------------------------------------------|
//! | Resolution    | 128 × 48 pixels                             |
//! | SPI channel   | RSPI0 (shared with CV DAC)                  |
//! | SPI clock     | 4 MHz, mode 0 (CPHA=0, CPOL=0)             |
//! | CS / DC / RST | Controlled via PIC32 UART (bytes 248–251)   |
//! | Frame size    | 6 pages × 128 columns = 768 bytes           |
//!
//! ## CS/DC pin control
//! The chip-select and data/command pins are **not** GPIO on the RZ/A1L side —
//! they are driven by the PIC32 co-processor in response to short UART commands
//! sent over SCIF1.  The handshake is:
//! 1. CPU sends `250` (DC_LOW) or `251` (DC_HIGH) to set the data/command mode.
//! 2. CPU sends `248` (SELECT_OLED); PIC asserts CS and echoes `248` back.
//! 3. CPU waits for the echo via [`pic::oled_select_and_wait()`], which resends on a timeout.
//! 4. CPU streams pixel or command bytes over RSPI0 (8-bit mode).
//! 5. CPU sends `249` (DESELECT_OLED); PIC de-asserts CS and echoes `249` back.
//!
//! ## Frame buffer layout
//! ```text
//! oledMainImage[page][column]
//!
//! page   0 → rows  0– 7   (top, but skipped on 48px display)
//! page   1 → rows  8–15   (skipped)
//! page   2 → rows 16–23   (first visible row on 48px panel)
//! ...
//! page   7 → rows 56–63
//!
//! Within each byte, bit 0 = top pixel of the 8-row group,
//!                  bit 7 = bottom pixel.
//! ```
//! The SSD1309 is configured with page address 2–7 in horizontal addressing
//! mode, so the 768-byte flat dump of `pages[2..=7][0..128]` fills the panel.
//!
//! ## Usage
//! ```rust,ignore
//! // Once at startup (inside Embassy task, after pic_task has set up the bus):
//! oled::init().await;
//!
//! // Every frame:
//! let mut fb = oled::FrameBuffer::new();
//! oled::set_pixel(&mut fb, 64, 24, true);
//! oled::send_frame(&fb).await;
//! ```

#[cfg(target_os = "none")]
#[cfg(target_os = "none")]
use crate::pic;
#[cfg(target_os = "none")]
use rza1_hal::UNCACHED_MIRROR_OFFSET;

// ── OLED SPI DMA constants ────────────────────────────────────────────────────

/// DMAC channel 4 = OLED SPI TX (matches original C firmware `OLED_SPI_DMA_CHANNEL`).
#[cfg(test)]
pub(crate) const OLED_DMA_CH: u8 = 4;

/// RSPI0 SPDR byte LL address (little-endian lowest byte of the 32-bit SPDR
/// at offset 0x04 from RSPI0 base 0xE800_C800).  The DMAC writes each pixel
/// byte here to clock it over SPI.
pub(crate) const RSPI0_SPDR_LL: u32 = 0xE800_C804;

/// DMARS for RSPI0 TX: DMARS_FOR_RSPI_TX = 0b100100001 = 0x121, channel 0, no shift.
pub(crate) const OLED_DMA_DMARS: u32 = 0x121;

/// CHCFG for the OLED SPI DMA TX channel.
///
/// From `oledDMAInit()`:
///   `0b00000000_00100000_00000010_01101000 | (OLED_SPI_DMA_CHANNEL & 7)`
///   = 0x00200268 | 4 = 0x0020026C
pub(crate) const OLED_CHCFG: u32 = 0x0020_026C;

/// Cache-line-aligned DMA staging buffer for OLED frame data.
///
/// The CPU copies the `FrameBuffer` into this buffer via the **uncached alias**
/// so that the DMAC reads coherent data without needing a cache flush.
#[repr(C, align(32))]
struct OledDmaBuf([u8; FRAME_BYTES]);

static mut OLED_DMA_BUF: OledDmaBuf = OledDmaBuf([0; FRAME_BYTES]);

// ── Dimensions ────────────────────────────────────────────────────────────────

/// Physical pixel columns.
pub const WIDTH: usize = 128;
/// Physical pixel rows.
pub const HEIGHT: usize = 48;
/// Number of SSD1309 pages used (HEIGHT / 8).
pub const PAGES: usize = HEIGHT / 8; // = 6
/// Total frame buffer size in bytes.
pub const FRAME_BYTES: usize = PAGES * WIDTH; // = 768

/// Pixel rows at the top of the panel hidden behind the faceplate.
///
/// This is the bezel, **distinct** from `FIRST_PAGE` below: that offset accounts
/// for the 48-row panel sitting in the SSD1309's 64-row RAM, whereas this is the
/// physical cover over the panel. Of the [`HEIGHT`] rows driven, the top
/// `VISIBLE_TOP` are covered, leaving [`VISIBLE_HEIGHT`] visible. Drawing code
/// should offset content down by this much (e.g. the menu's `top_inset`).
pub const VISIBLE_TOP: usize = 5;
/// Visible pixel rows: the [`HEIGHT`] panel minus the [`VISIBLE_TOP`] bezel rows.
pub const VISIBLE_HEIGHT: usize = HEIGHT - VISIBLE_TOP; // = 43

/// First SSD1309 page that maps to display row 0.
///
/// On a 128×64 controller driving a 48-line panel the top 16 lines (pages 0–1)
/// are off-screen.  Page addressing starts at `(64 - HEIGHT) / 8 = 2`.
const FIRST_PAGE: u8 = ((64 - HEIGHT) / 8) as u8; // = 2

// RSPI0 is owned by [`crate::bus`]; the OLED drives it only through a bus guard.

/// Set once [`init`] has run. The panic-path [`draw_blocking`] checks this so it
/// never pokes an uninitialised (and possibly unclocked) RSPI0/PIC — which could
/// hang the panic handler.
#[cfg(target_os = "none")]
static INITIALISED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Host/QEMU capture surface: holds the frame most recently pushed via
/// [`send_frame`]/[`draw_blocking`]. There is no panel off-target, so a
/// consuming host (e.g. the desktop simulator, or a test) reads it back via
/// [`captured_frame`] instead of a real SSD1309.
#[cfg(not(target_os = "none"))]
static CAPTURED_FRAME: std::sync::Mutex<FrameBuffer> = std::sync::Mutex::new(FrameBuffer::new());

/// Host observability flag: flips true the first time [`capture_frame`] runs. A
/// fresh [`CAPTURED_FRAME`] is already all-zero (blank), so `captured_frame()`
/// alone cannot distinguish "no frame sent yet" from "a blank frame was sent" —
/// this flag makes that distinction available to the host boot smoke test.
#[cfg(not(target_os = "none"))]
static BOOT_FRAME_CAPTURED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

// ── Frame buffer ──────────────────────────────────────────────────────────────

/// 128 × 48 monochrome frame buffer, organized as 6 pages of 128 bytes.
///
/// Index as `buf.pages[page][col]`.  Each byte packs 8 vertical pixels
/// (bit 0 = topmost row of the page, bit 7 = bottommost).
#[derive(Clone)]
pub struct FrameBuffer {
    pub pages: [[u8; WIDTH]; PAGES],
}

impl FrameBuffer {
    /// Create a blank (all pixels off) frame buffer.
    pub const fn new() -> Self {
        Self {
            pages: [[0u8; WIDTH]; PAGES],
        }
    }
}

impl core::fmt::Debug for FrameBuffer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("FrameBuffer")
    }
}

impl Default for FrameBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameBuffer {
    /// Set or clear the pixel at column `x` (0–127), row `y` (0–47).
    ///
    /// Silently ignores out-of-bounds coordinates.
    #[inline]
    pub fn set_pixel(&mut self, x: usize, y: usize, on: bool) {
        if x >= WIDTH || y >= HEIGHT {
            return;
        }
        let page = y / 8;
        let bit = y % 8;
        if on {
            self.pages[page][x] |= 1 << bit;
        } else {
            self.pages[page][x] &= !(1 << bit);
        }
    }

    /// Return `true` if the pixel at (x, y) is set.
    #[inline]
    pub fn get_pixel(&self, x: usize, y: usize) -> bool {
        if x >= WIDTH || y >= HEIGHT {
            return false;
        }
        (self.pages[y / 8][x] >> (y % 8)) & 1 != 0
    }

    /// Fill all pixels with `byte` (0x00 = all off, 0xFF = all on).
    #[inline]
    pub fn fill(&mut self, byte: u8) {
        for page in self.pages.iter_mut() {
            page.fill(byte);
        }
    }

    /// XOR-invert all pixels.
    #[inline]
    pub fn invert(&mut self) {
        for page in self.pages.iter_mut() {
            for b in page.iter_mut() {
                *b ^= 0xFF;
            }
        }
    }

    /// Return a flat byte slice over all 768 frame bytes (page-major order).
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        self.pages.as_flattened()
    }

    /// Set (`on`) or clear the `w × h` rectangle at (`x`, `y`), clipped to the frame.
    ///
    /// A byte (eight rows) at a time: only the rectangle's top and bottom pages are
    /// masked, so a full-screen fill is 768 byte writes rather than 6,144 pixel ones.
    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, on: bool) {
        let x1 = x.saturating_add(w).min(WIDTH);
        let y1 = y.saturating_add(h).min(HEIGHT);
        if x >= x1 || y >= y1 {
            return;
        }
        let (first, last) = (y / 8, (y1 - 1) / 8);
        for (p, page) in self.pages.iter_mut().enumerate().take(last + 1).skip(first) {
            let top = if p == first { y % 8 } else { 0 };
            let bottom = if p == last { (y1 - 1) % 8 } else { 7 };
            let mask = (0xFFu8 << top) & (0xFFu8 >> (7 - bottom));
            let row = &mut page[x..x1];
            if mask == 0xFF {
                row.fill(if on { 0xFF } else { 0x00 });
            } else if on {
                row.iter_mut().for_each(|b| *b |= mask);
            } else {
                row.iter_mut().for_each(|b| *b &= !mask);
            }
        }
    }

    /// OR column bitmaps into the frame: column `i` of `cols` lands at `x + i`, its
    /// bit `n` at row `y + n`.
    ///
    /// Clear bits leave the frame alone (a transparent background), as do columns
    /// and rows off the frame. A column is one or two byte writes, so a column-byte
    /// bitmap such as the [`text`] font's glyphs draws without going pixel by pixel.
    pub fn blit_columns(&mut self, x: usize, y: usize, cols: &[u8]) {
        if y >= HEIGHT || x >= WIDTH {
            return;
        }
        let (page, shift) = (y / 8, y % 8);
        let n = cols.len().min(WIDTH - x);
        for (i, &c) in cols[..n].iter().enumerate() {
            let v = (c as u16) << shift;
            self.pages[page][x + i] |= v as u8;
            if shift != 0 && page + 1 < PAGES {
                self.pages[page + 1][x + i] |= (v >> 8) as u8;
            }
        }
    }
}

// ── embedded-graphics integration (optional) ──────────────────────────────────

/// `DrawTarget`/`OriginDimensions` over the page-major [`FrameBuffer`], so the whole
/// `embedded-graphics` ecosystem (text, fonts, shapes) draws straight onto it and the
/// result is read back as the 768-byte hardware frame via [`FrameBuffer::as_bytes`].
///
/// This is the runtime-agnostic counterpart to `deluge-sdk`'s async `Oled` wrapper:
/// it carries no panel I/O, so hosts that own their render loop (e.g. the spark
/// simulator/engine) can render here on the host target and stream `as_bytes()` to the
/// panel themselves. The surface is the full `128 × 48` panel; offset content down by
/// [`VISIBLE_TOP`] to clear the faceplate bezel.
///
/// `fill_solid` and `clear` write whole bytes ([`FrameBuffer::fill_rect`]), and
/// `fill_contiguous` clips once rather than per pixel; `embedded-graphics`'
/// defaults would send every one of them through `draw_iter` a pixel at a time.
#[cfg(feature = "embedded-graphics")]
mod eg {
    use super::{FrameBuffer, HEIGHT, WIDTH};
    use embedded_graphics_core::Pixel;
    use embedded_graphics_core::draw_target::DrawTarget;
    use embedded_graphics_core::geometry::{Dimensions, OriginDimensions, Point, Size};
    use embedded_graphics_core::pixelcolor::BinaryColor;
    use embedded_graphics_core::primitives::Rectangle;

    impl OriginDimensions for FrameBuffer {
        #[inline]
        fn size(&self) -> Size {
            Size::new(WIDTH as u32, HEIGHT as u32)
        }
    }

    impl DrawTarget for FrameBuffer {
        type Color = BinaryColor;
        type Error = core::convert::Infallible;

        #[inline]
        fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
        where
            I: IntoIterator<Item = Pixel<Self::Color>>,
        {
            for Pixel(Point { x, y }, color) in pixels {
                if x >= 0 && y >= 0 {
                    // `set_pixel` bounds-checks the upper edge.
                    self.set_pixel(x as usize, y as usize, color.is_on());
                }
            }
            Ok(())
        }

        fn fill_contiguous<I>(&mut self, area: &Rectangle, colors: I) -> Result<(), Self::Error>
        where
            I: IntoIterator<Item = Self::Color>,
        {
            let clip = area.intersection(&self.bounding_box());
            if clip.is_zero_sized() {
                return Ok(());
            }
            let mut colors = colors.into_iter();
            let (rows, cols) = (clip.rows(), clip.columns());
            // `colors` runs row by row over all of `area`, the clipped-off parts included.
            for y in area.rows() {
                if y >= rows.end {
                    // Below the frame: nothing left to draw, whatever `area` still covers.
                    break;
                }
                let row_in = rows.contains(&y);
                for x in area.columns() {
                    let Some(c) = colors.next() else {
                        return Ok(());
                    };
                    if row_in && cols.contains(&x) {
                        let (x, y) = (x as usize, y as usize);
                        let byte = &mut self.pages[y / 8][x];
                        if c.is_on() {
                            *byte |= 1 << (y % 8);
                        } else {
                            *byte &= !(1 << (y % 8));
                        }
                    }
                }
            }
            Ok(())
        }

        fn fill_solid(&mut self, area: &Rectangle, color: Self::Color) -> Result<(), Self::Error> {
            let clip = area.intersection(&self.bounding_box());
            if !clip.is_zero_sized() {
                self.fill_rect(
                    clip.top_left.x as usize,
                    clip.top_left.y as usize,
                    clip.size.width as usize,
                    clip.size.height as usize,
                    color.is_on(),
                );
            }
            Ok(())
        }

        fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
            self.fill(if color.is_on() { 0xFF } else { 0x00 });
            Ok(())
        }
    }
}

// ── Text rendering (minimal 5×7 bitmap font) ──────────────────────────────────

/// Minimal 5×7 bitmap text rendering for the OLED frame buffer.
///
/// Supports space, A–Z (digits/letters are upper-cased), 0–9, and a handful of
/// punctuation (`. - _ ! / :`).  Any other byte renders as a solid box so
/// corrupt input is visible.  Each glyph is 5 px wide with a 1 px gap.
pub mod text {
    use super::{FrameBuffer, WIDTH};

    /// Return a 5-column glyph for `ch` (any printable ASCII, upper-cased).
    /// Each byte is one pixel column; bit 0 = top, bit 6 = bottom (bit 7 unused).
    pub fn glyph(ch: u8) -> [u8; 5] {
        match ch.to_ascii_uppercase() {
            b' ' => [0x00, 0x00, 0x00, 0x00, 0x00],
            b'!' => [0x00, 0x5F, 0x00, 0x00, 0x00],
            b'.' => [0x00, 0x60, 0x60, 0x00, 0x00],
            b'-' => [0x08, 0x08, 0x08, 0x08, 0x08],
            b'(' => [0x00, 0x1C, 0x22, 0x41, 0x00],
            b')' => [0x00, 0x41, 0x22, 0x1C, 0x00],
            b'_' => [0x40, 0x40, 0x40, 0x40, 0x40],
            b'/' => [0x20, 0x10, 0x08, 0x04, 0x02],
            b':' => [0x00, 0x36, 0x36, 0x00, 0x00],
            b'0' => [0x3E, 0x51, 0x49, 0x45, 0x3E],
            b'1' => [0x00, 0x42, 0x7F, 0x40, 0x00],
            b'2' => [0x42, 0x61, 0x51, 0x49, 0x46],
            b'3' => [0x21, 0x41, 0x45, 0x4B, 0x31],
            b'4' => [0x18, 0x14, 0x12, 0x7F, 0x10],
            b'5' => [0x27, 0x45, 0x45, 0x45, 0x39],
            b'6' => [0x3C, 0x4A, 0x49, 0x49, 0x30],
            b'7' => [0x01, 0x71, 0x09, 0x05, 0x03],
            b'8' => [0x36, 0x49, 0x49, 0x49, 0x36],
            b'9' => [0x06, 0x49, 0x49, 0x29, 0x1E],
            b'A' => [0x7E, 0x11, 0x11, 0x11, 0x7E],
            b'B' => [0x7F, 0x49, 0x49, 0x49, 0x36],
            b'C' => [0x3E, 0x41, 0x41, 0x41, 0x22],
            b'D' => [0x7F, 0x41, 0x41, 0x22, 0x1C],
            b'E' => [0x7F, 0x49, 0x49, 0x49, 0x41],
            b'F' => [0x7F, 0x09, 0x09, 0x09, 0x01],
            b'G' => [0x3E, 0x41, 0x49, 0x49, 0x7A],
            b'H' => [0x7F, 0x08, 0x08, 0x08, 0x7F],
            b'I' => [0x00, 0x41, 0x7F, 0x41, 0x00],
            b'J' => [0x20, 0x40, 0x41, 0x3F, 0x01],
            b'K' => [0x7F, 0x08, 0x14, 0x22, 0x41],
            b'L' => [0x7F, 0x40, 0x40, 0x40, 0x40],
            b'M' => [0x7F, 0x02, 0x0C, 0x02, 0x7F],
            b'N' => [0x7F, 0x04, 0x08, 0x10, 0x7F],
            b'O' => [0x3E, 0x41, 0x41, 0x41, 0x3E],
            b'P' => [0x7F, 0x09, 0x09, 0x09, 0x06],
            b'Q' => [0x3E, 0x41, 0x51, 0x21, 0x5E],
            b'R' => [0x7F, 0x09, 0x19, 0x29, 0x46],
            b'S' => [0x46, 0x49, 0x49, 0x49, 0x31],
            b'T' => [0x01, 0x01, 0x7F, 0x01, 0x01],
            b'U' => [0x3F, 0x40, 0x40, 0x40, 0x3F],
            b'V' => [0x1F, 0x20, 0x40, 0x20, 0x1F],
            b'W' => [0x3F, 0x40, 0x38, 0x40, 0x3F],
            b'X' => [0x63, 0x14, 0x08, 0x14, 0x63],
            b'Y' => [0x07, 0x08, 0x70, 0x08, 0x07],
            b'Z' => [0x61, 0x51, 0x49, 0x45, 0x43],
            _ => [0x7F, 0x41, 0x41, 0x41, 0x7F], // solid box for unknown
        }
    }

    /// Draw an ASCII string at pixel (`x`, `y`) in the frame buffer, lighting the
    /// glyphs' pixels. Characters are 5 px wide + 1 px gap; a glyph that wouldn't fit
    /// whole across the width isn't drawn (nor any after it), and rows past the
    /// bottom are dropped. Each glyph's columns are page bytes already, so they go in
    /// a column at a time ([`FrameBuffer::blit_columns`]).
    pub fn draw_str(fb: &mut FrameBuffer, mut x: usize, y: usize, s: &[u8]) {
        for &ch in s {
            if x.checked_add(6).is_none_or(|end| end > WIDTH) {
                break;
            }
            // Bit 7 is unused: only the glyph's seven rows are drawn.
            fb.blit_columns(x, y, &glyph(ch).map(|c| c & 0x7F));
            x += 6;
        }
    }
}

// ── SSD1309 init sequence helpers ─────────────────────────────────────────────

/// Complete SSD1309 initialisation command sequence, in order.
///
/// These are the commands used in `oledMainInit()` in the C firmware.
/// They configure the controller for 128×48 pixels with horizontal
/// page-addressing starting at page [`FIRST_PAGE`].
const INIT_CMDS: &[u8] = &[
    0xFD, 0x12, // SET COMMAND LOCK — unlock (0x12 = allow all commands)
    0xAE, // DISPLAY OFF
    0x81, 0xFF, // CONTRAST = maximum
    0xA4, // ENTIRE DISPLAY ON = off (normal RAM content)
    0xA6, // SET NORMAL DISPLAY (0xA7 = inverse)
    0x00, 0x10, // SET COLUMN START ADDRESS (low nibble = 0, high nibble = 0)
    0x20, 0x00, // SET MEMORY ADDRESSING MODE = horizontal
    0x22, FIRST_PAGE, 7,    // SET PAGE ADDRESS: start=FIRST_PAGE (2), end=7
    0x40, // SET DISPLAY START LINE = 0
    0xA0, // SET SEGMENT RE-MAP (A0 = normal, A1 = mirrored)
    0xA8, 0x3F, // SET MULTIPLEX RATIO = 63 (64 COM lines on controller)
    0xC0, // COM OUTPUT SCAN DIRECTION: COM0→COM63 (top→bottom)
    0xD3, 0x00, // SET DISPLAY OFFSET = 0
    0xDA, 0x12, // COM PIN HARDWARE CONFIGURATION = sequential
    0xD5, 0xF0, // SET DISPLAY CLOCK DIVIDE RATIO / OSCILLATOR FREQUENCY
    0xD9, 0xA2, // SET PRE-CHARGE PERIOD
    0xDB, 0x34, // SET VCOM DESELECT LEVEL
    0xAF, // DISPLAY ON
];

/// Send all INIT_CMDS bytes via RSPI0. The bus guard must already be in 8-bit
/// mode (see [`crate::bus::Rspi0::enter_8bit`]).
#[cfg(target_os = "none")]
fn send_init_commands(bus: &mut crate::bus::Rspi0) {
    for &b in INIT_CMDS {
        bus.send8(b);
    }
    bus.wait_end();
}

// ── Public async API (embedded only) ─────────────────────────────────────────

/// Perform full OLED initialisation.
///
/// Mirrors the `setup_oled()` sequence from `oled_init.c`:
/// 1. Configure RSPI0 for 8-bit mode.
/// 2. Send PIC commands: DC_LOW, ENABLE_OLED, SELECT_OLED.
/// 3. Wait 5 ms for the PIC to power up the display.
/// 4. Send the 21-command SSD1309 init sequence.
/// 5. Switch DC to high (data mode for subsequent frame writes).
/// 6. Deselect via PIC.
///
/// **Must be called inside an Embassy task**, after `pic::init().await`
/// has completed.
#[cfg(target_os = "none")]
pub async fn init() {
    use embassy_time::Timer;
    log::debug!("oled: init");

    // ---- 1. Take RSPI0 and configure it for 8-bit SPI mode ----------------
    // The guard is held across the whole init sequence (including the PIC and
    // timer awaits below) so a concurrent CV write cannot reconfigure or drive
    // RSPI0 mid-init.
    let mut bus = crate::bus::lock_rspi0().await;
    bus.enter_8bit();

    // ---- 2. PIC: DC_LOW, ENABLE_OLED -------------------------------------
    // The original C firmware's setupOLED() order: setDCLow, enableOLED, selectOLED. The PIC
    // echoes these; pic_task discards 250 and 247.
    pic::oled_dc_low().await;
    pic::oled_enable().await;

    // ---- 3. Assert CS and wait for the PIC to echo SELECT_OLED (byte 248) ----
    pic::oled_select_and_wait().await;
    Timer::after(PIC_SETTLE).await;

    // ---- 3b. Pre-clear full 128 × 64 controller RAM ----------------------
    //
    // The SSD1309 powers up with display OFF and undefined GDDRAM.  The panel
    // is only 48 rows tall, but the controller has 64 rows of RAM; the upper
    // 16 rows (pages 0–1) are physically off-screen but could show artefacts
    // if the page range is later changed.  Writing zeros now clears all 8
    // pages before INIT_CMDS locks the visible window to pages 2–7.
    //
    // DC is LOW (command mode) and CS is already asserted by the PIC.
    // Configure horizontal addressing, full column range 0–127, all pages 0–7.
    for &b in &[
        0x20u8, 0x00, // SET MEMORY ADDRESSING MODE = horizontal
        0x21, 0x00, 0x7F, // SET COLUMN ADDRESS: 0–127
        0x22, 0x00, 0x07, // SET PAGE ADDRESS:   0–7  (full 64 rows)
    ] {
        bus.send8(b);
    }
    bus.wait_end();
    // Switch to data mode, give PIC 1 ms to process the DC toggle.
    pic::oled_dc_high().await;
    Timer::after_millis(1).await;
    // 8 pages × 128 columns = 1 024 zero bytes → clears all GDDRAM.
    for _ in 0..(8 * WIDTH) {
        bus.send8(0x00);
    }
    bus.wait_end();
    // Back to command mode before INIT_CMDS.
    pic::oled_dc_low().await;
    Timer::after_millis(1).await;

    // ---- 4. Send SSD1309 init commands -----------------------------------
    send_init_commands(&mut bus);

    // ---- 5. Switch DC to high (data mode for subsequent frame writes) ----
    pic::oled_dc_high().await;
    log::debug!("oled: dc_high sent");

    // ---- 6. Deselect, and wait for the PIC to confirm (byte 249) ----------
    // Must wait for the echo before the bus guard drops at end of scope: the
    // anchor we just set (pages 2–7, col 0) is never re-sent — send_frame relies
    // on the 768-byte auto-wrap returning to it. If we released the bus while the
    // OLED CS were still asserted, the first CV write would clock a word into the
    // OLED and shift the column pointer *once* — and since it's never re-anchored,
    // that shift is baked in for every subsequent frame (a fixed horizontal
    // offset). Holding the bus until deselect is confirmed prevents it.
    pic::oled_deselect_and_wait().await;
    Timer::after(PIC_SETTLE).await;
    INITIALISED.store(true, core::sync::atomic::Ordering::Release);
    log::debug!("oled: ready");
}

/// Host/QEMU stand-in for [`init`]: no RSPI0/PIC/DMAC hardware to bring up, so
/// this just returns. Resolves without ever suspending.
#[cfg(not(target_os = "none"))]
pub async fn init() {
    log::debug!("oled(host): init (no-op)");
}

/// Copy `fb` into the host capture surface, standing in for actually driving the panel, and onto
/// the host panel when one is installed ([`crate::host_panel`]). Shared by the host
/// [`send_frame`] and [`draw_blocking`].
#[cfg(not(target_os = "none"))]
fn capture_frame(fb: &FrameBuffer) {
    capture_frame_via(crate::host_panel::installed(), fb);
}

#[cfg(not(target_os = "none"))]
fn capture_frame_via(panel: Option<&dyn crate::host_panel::HostPanel>, fb: &FrameBuffer) {
    let mut captured = CAPTURED_FRAME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *captured = fb.clone();
    BOOT_FRAME_CAPTURED.store(true, core::sync::atomic::Ordering::Release);
    if let Some(panel) = panel {
        panel.display(fb.as_bytes());
    }
}

/// Read back the frame most recently pushed via [`send_frame`]/[`draw_blocking`]
/// on host/QEMU. There is no real panel off-target, so this is how a
/// consumer (or a test) observes what would have been drawn.
#[cfg(not(target_os = "none"))]
pub fn captured_frame() -> FrameBuffer {
    CAPTURED_FRAME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Host observability: true once the render task has pushed at least one frame
/// through the sim (i.e. `oled_render` completed `init()` + its first
/// `send_frame`). The host boot smoke waits on this to confirm the display path
/// booted, distinguishing a sent blank frame from the sim's blank initial state.
#[cfg(not(target_os = "none"))]
pub fn boot_frame_captured() -> bool {
    BOOT_FRAME_CAPTURED.load(core::sync::atomic::Ordering::Acquire)
}

/// Render a frame using a fully blocking, interrupt-free path — for a panic
/// handler, where the executor and IRQs are dead so the async [`send_frame`]
/// (DMA + PIC echo wait) cannot run.
///
/// Best-effort: no-ops if [`init`] never ran (so it can't poke an unclocked
/// RSPI0/PIC and hang), re-sends the addressing window in case a frame was
/// interrupted mid-stream, and streams bytes via polling `send8`. Uses
/// poll-based `ostm::delay_ms` for the PIC handshake timing.
///
/// # Safety
/// Call only from a single-threaded context with interrupts masked (a panic
/// handler): it steals the RSPI0 bus token without locking.
#[cfg(target_os = "none")]
pub unsafe fn draw_blocking(fb: &FrameBuffer) {
    use rza1_hal::ostm;

    if !INITIALISED.load(core::sync::atomic::Ordering::Acquire) {
        return;
    }

    // SAFETY: panic context — we are the only RSPI0 user; no locking possible.
    // `ostm::delay_ms` is poll-based (no IRQ), safe here.
    unsafe {
        let mut bus = crate::bus::steal_rspi0();

        // The panic may have landed mid-frame, with the panel still selected and its GDDRAM
        // pointer anywhere: deselect, and give the PIC time to work through whatever its UART
        // still holds. Nothing here is in a hurry, so every PIC step gets PANIC_PIC_SETTLE_MS,
        // well past the 3 ms the C firmware allows after each echo (send_frame's PIC_SETTLE):
        // these blocking sends have no echo to wait for, and a DC change that lands late turns
        // frame bytes into commands (flips, scrolls) or commands into pixels.
        pic::oled_deselect_blocking();
        ostm::delay_ms(PANIC_PIC_SETTLE_MS);
        bus.reconfigure_8bit();

        // Command mode, in its own selection: re-send the whole init sequence, which restores
        // the start line, offset, remap and scan direction stray bytes may have changed, then
        // the GDDRAM window (columns 0–127, pages FIRST_PAGE–7).
        pic::oled_dc_low_blocking();
        ostm::delay_ms(PANIC_PIC_SETTLE_MS);
        pic::oled_select_blocking();
        ostm::delay_ms(PANIC_PIC_SETTLE_MS);
        send_init_commands(&mut bus);
        for &b in &[0x21u8, 0x00, 0x7F, 0x22, FIRST_PAGE, 7] {
            bus.send8(b);
        }
        bus.wait_end();
        pic::oled_deselect_blocking();
        ostm::delay_ms(PANIC_PIC_SETTLE_MS);

        // Data mode, in a second selection: stream the frame.
        pic::oled_dc_high_blocking();
        ostm::delay_ms(PANIC_PIC_SETTLE_MS);
        pic::oled_select_blocking();
        ostm::delay_ms(PANIC_PIC_SETTLE_MS);
        for &b in fb.as_bytes() {
            bus.send8(b);
        }
        bus.wait_end();

        pic::oled_deselect_blocking();
    }
}

/// How long [`draw_blocking`] lets the PIC settle after each blocking OLED command. Generous on
/// purpose: it runs once, from a panic or a freeze, where a readable screen is all that matters.
#[cfg(target_os = "none")]
const PANIC_PIC_SETTLE_MS: u32 = 20;

/// Host/QEMU stand-in for [`draw_blocking`]: no panel or panic-path timing
/// concerns off-target, so this just captures `fb` (see [`captured_frame`]).
///
/// # Safety
/// No unsafe operations; `unsafe` only to keep this a drop-in match for the
/// device signature so callers need no `#[cfg]` of their own.
#[cfg(not(target_os = "none"))]
pub unsafe fn draw_blocking(fb: &FrameBuffer) {
    capture_frame(fb);
}

/// Send a full 768-byte frame to the display using DMAC channel 4.
///
/// The SPI CS handshake goes through the PIC:
/// 1. Send SELECT_OLED to PIC; await the echo confirming CS is asserted, then
///    settle 3 ms (`PIC_SETTLE`).
/// 2. Copy the frame into the uncached DMA staging buffer.
/// 3. Configure RSPI0 for 8-bit mode.
/// 4. Arm and start DMAC ch4 to stream all 768 bytes → RSPI0 SPDR.
/// 5. Await DMAC completion interrupt (DMAINT4, GIC 45).
/// 6. Send DESELECT_OLED to PIC; await its echo, then settle 3 ms.
///
/// DC is assumed to already be high (data mode) from init or a previous frame.
///
/// **Must be called inside an Embassy task.**
#[cfg(target_os = "none")]
pub async fn send_frame(fb: &FrameBuffer) {
    // Wait for a gap before the bus's next reservation (a CV word due at a set time) long enough
    // for the whole frame, or until the frame has waited as long as the display can.
    wait_for_bus_window().await;
    let locked_at = embassy_time::Instant::now().as_ticks();

    // Take exclusive ownership of RSPI0 for the ENTIRE select→DMA→deselect
    // sequence — acquired BEFORE selecting the OLED. The OLED's chip-select is
    // driven by the PIC asynchronously, so if the bus were free at any moment
    // while the OLED CS is asserted, a concurrent CV write would clock its word
    // on the shared SCK/MOSI into the still-selected OLED and drift its GDDRAM
    // column pointer (horizontal shift). Selecting only after taking the bus
    // closes the select-side window; deselecting + settling before releasing it
    // (below) closes the deselect-side window. Matches oled::init's ordering.
    let mut bus = crate::bus::lock_rspi0().await;

    // Reconfigure 8-bit mode every frame (NOT the cached enter_8bit), and do it
    // BEFORE selecting the OLED — while its CS is still de-asserted. Two reasons:
    //  1. The OLED full-duplex DMA fills the RX FIFO, which must be reset per
    //     frame via SPBFCR.RXRST or the next frame mis-paces (horizontal stretch).
    //  2. When a CV write has left the bus in 32-bit mode, this is a real 32→8
    //     reconfigure that rewrites SPCMD0 (clock polarity/phase, bit-rate, data
    //     length). Doing that while the OLED CS is asserted clocks the switching
    //     transient on SCK into the OLED as a phantom bit → the image shifts.
    //     oled::init likewise reconfigures before it selects.
    bus.reconfigure_8bit();

    pic::oled_select_and_wait().await;
    // Let the PIC settle before clocking the panel, as the C firmware does (see PIC_SETTLE).
    embassy_time::Timer::after(PIC_SETTLE).await;

    unsafe {
        // Copy frame into the uncached staging buffer so DMAC sees fresh data.
        let dst_uncached =
            (core::ptr::addr_of!(OLED_DMA_BUF.0[0]) as usize + UNCACHED_MIRROR_OFFSET) as *mut u8;
        core::ptr::copy_nonoverlapping(fb.as_bytes().as_ptr(), dst_uncached, FRAME_BYTES);

        // Arm DMA: source must be the uncached alias address because N0SA is the
        // bus address the DMAC will read from — same physical RAM as the cached
        // alias but coherent since we wrote through the uncached window above.
        let src_uncached = dst_uncached as u32;
        bus.oled_dma()
            .start_transfer(src_uncached, FRAME_BYTES as u32);
    }

    // Await DMA completion interrupt (still holding the RSPI0 guard).
    bus.oled_dma().wait_transfer_complete().await;

    // Wait for RSPI0 to finish clocking out its FIFO/shift register (TEND=1).
    // DMA completion only means all bytes have been *enqueued*; deselecting
    // before TEND causes the SSD1309 to receive a truncated frame and its
    // GDDRAM address pointer drifts, corrupting every subsequent frame.
    bus.wait_end();

    // Deselect the OLED *before* releasing the bus. The OLED's chip-select is
    // driven by the PIC asynchronously (a UART round-trip), unlike the CV DAC's
    // CS which is a direct GPIO toggle. If we dropped the bus first, a waiting CV
    // write could acquire RSPI0 and clock its 32-bit word on the shared SCK/MOSI
    // while the OLED CS is still physically asserted — the OLED would ingest the
    // CV word and its GDDRAM column pointer would drift (horizontal offset /
    // first-page corruption). Holding the bus until the deselect has settled
    // guarantees nothing else clocks the bus while the OLED is still listening.
    // Symmetric with the select path above, which waits via oled_select_and_wait
    // before touching the bus. (A fast OLED+CV interleave, e.g. CV updated every
    // audio block, hits this window constantly.)
    //
    // Wait for the PIC to *echo* the deselect (byte 249) rather than a blind
    // delay: the DESELECT command is queued behind any other PIC TX traffic
    // (e.g. pad-LED updates), so a fixed timeout can elapse while the CS is still
    // asserted. The echo means the PIC has processed it and the CS is physically
    // de-asserted — only then is it safe to release the bus.
    pic::oled_deselect_and_wait().await;
    // And settle again before another device may clock the bus (see PIC_SETTLE).
    embassy_time::Timer::after(PIC_SETTLE).await;

    // Release RSPI0 — only now, with the OLED deselected, may a CV write proceed.
    drop(bus);
    record_frame_hold(embassy_time::Instant::now().as_ticks() - locked_at);
}

/// How long the C firmware lets the PIC settle after it echoes an OLED select or deselect, before
/// clocking the panel or releasing the bus (`oledAcknowledgementReceived`'s 3 ms in
/// `oled_low_level.c`). The echo alone is not enough on every unit: clocking the panel the moment
/// a select is echoed can lose a frame's first bytes, which leaves the GDDRAM pointer short and
/// shifts every later frame.
#[cfg(target_os = "none")]
const PIC_SETTLE: embassy_time::Duration = embassy_time::Duration::from_millis(3);

/// The longest a frame waits for a gap: about one frame at 25 fps.
#[cfg(target_os = "none")]
const MAX_DEFER: embassy_time::Duration = embassy_time::Duration::from_millis(40);
/// The room a frame leaves before the next reservation.
#[cfg(target_os = "none")]
const FRAME_MARGIN: embassy_time::Duration = embassy_time::Duration::from_micros(100);
/// How often a frame looks again while a reservation already due is still waiting to be written.
#[cfg(target_os = "none")]
const OVERDUE_POLL: embassy_time::Duration = embassy_time::Duration::from_micros(100);
/// The frame-hold estimate before any frame is measured: 768 bytes at 4 MHz is 1.5 ms, plus the
/// PIC's select and deselect round trips and a [`PIC_SETTLE`] after each.
#[cfg(target_os = "none")]
const FRAME_HOLD_SEED: embassy_time::Duration = embassy_time::Duration::from_millis(9);

#[cfg(target_os = "none")]
static FRAME_HOLD: critical_section::Mutex<core::cell::Cell<crate::bus_window::FrameHold>> =
    critical_section::Mutex::new(core::cell::Cell::new(crate::bus_window::FrameHold::new(
        FRAME_HOLD_SEED.as_ticks(),
    )));

#[cfg(target_os = "none")]
fn record_frame_hold(held: u64) {
    critical_section::with(|cs| {
        let cell = FRAME_HOLD.borrow(cs);
        let mut hold = cell.get();
        hold.record(held);
        cell.set(hold);
    });
}

/// Returns once a frame may take RSPI0 (see [`crate::bus_window::decide`]).
#[cfg(target_os = "none")]
async fn wait_for_bus_window() {
    use crate::bus_window::{Decision, decide};
    use embassy_time::{Instant, Timer};
    let started = Instant::now().as_ticks();
    let mut deferred = false;
    loop {
        let now = Instant::now().as_ticks();
        let hold = critical_section::with(|cs| FRAME_HOLD.borrow(cs).get().get());
        let waited = now - started;
        match decide(
            now,
            crate::bus::next_reservation(),
            hold,
            FRAME_MARGIN.as_ticks(),
            waited,
            MAX_DEFER.as_ticks(),
        ) {
            Decision::Go => {
                if deferred {
                    crate::bus::count_deferred(waited >= MAX_DEFER.as_ticks());
                }
                return;
            }
            Decision::WaitUntil(at) => {
                deferred = true;
                // A reservation already due waits to be written; look again shortly.
                let until = at
                    .max(now + OVERDUE_POLL.as_ticks())
                    .min(started + MAX_DEFER.as_ticks());
                embassy_futures::select::select(
                    Timer::at(Instant::from_ticks(until)),
                    crate::bus::reservation_changed(),
                )
                .await;
            }
        }
    }
}

/// Host/QEMU stand-in for [`send_frame`]: no RSPI0/PIC/DMAC hardware to drive,
/// so this just captures `fb` (see [`captured_frame`]). Resolves without ever
/// suspending.
#[cfg(not(target_os = "none"))]
pub async fn send_frame(fb: &FrameBuffer) {
    capture_frame(fb);
}

// ── Redraw signal ─────────────────────────────────────────────────────────────
//
// Allow the firmware's UI task to notify the OLED render task that the display
// contents have changed without any shared-memory lock. Pure `embassy-sync`
// logic (no MMIO), so this is unconditional — host and device share it.

mod redraw_signal {
    use core::future::poll_fn;
    use core::sync::atomic::{AtomicBool, Ordering};
    use core::task::Poll;
    use embassy_sync::waitqueue::AtomicWaker;

    static FLAG: AtomicBool = AtomicBool::new(true); // start dirty so first frame is sent
    static WAKER: AtomicWaker = AtomicWaker::new();

    pub fn notify() {
        FLAG.store(true, Ordering::Release);
        WAKER.wake();
    }

    pub async fn wait() {
        poll_fn(|cx| {
            WAKER.register(cx.waker());
            if FLAG.swap(false, Ordering::AcqRel) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await
    }
}

/// Mark the OLED display as needing a redraw.
///
/// Call this from any task whenever the contents to be displayed have changed.
/// [`wait_redraw()`] in the render task will unblock and push a new frame.
#[inline]
pub fn notify_redraw() {
    redraw_signal::notify();
}

/// Suspend until [`notify_redraw()`] has been called since the last resume.
///
/// Suitable as the loop condition of a render task:
/// ```rust,ignore
/// loop {
///     oled::wait_redraw().await;
///     render_frame(&mut fb);
///     oled::send_frame(&fb).await;
/// }
/// ```
#[inline]
pub async fn wait_redraw() {
    redraw_signal::wait().await;
}

/// Deluge droplet boot logo — the 24-point `logoPixels` from
/// DelugeBootloader `src/oled_init.c`, each entry an `(x, y)` cell on an 11×10
/// grid. Drawn scaled ×3 and centered in the visible (non-bezel) area. Used by
/// the app-loader as the frame the panel holds while a launched image boots.
const BOOT_LOGO: [(usize, usize); 25] = [
    (1, 0),
    (2, 1),
    (3, 2),
    (4, 3),
    (4, 0),
    (5, 1),
    (6, 2),
    (7, 3),
    (0, 2),
    (1, 3),
    (2, 4),
    (3, 5),
    (5, 5),
    (6, 6),
    (7, 7),
    (1, 6),
    (2, 7),
    (3, 8),
    (4, 9),
    (8, 5),
    (9, 6),
    (10, 7),
    (5, 7),
    (6, 8),
    (7, 9),
];
const BOOT_LOGO_W: usize = 11;
const BOOT_LOGO_H: usize = 10;
const BOOT_LOGO_SCALE: usize = 3;

/// How many blocks the droplet is drawn in.
pub const BOOT_LOGO_BLOCKS: usize = BOOT_LOGO.len();

/// Build a frame showing the Deluge droplet centered in the visible area.
pub fn boot_logo() -> FrameBuffer {
    boot_logo_partial(BOOT_LOGO_BLOCKS)
}

/// The droplet's first `n` blocks (all of them for `n >= BOOT_LOGO_BLOCKS`), in the order the
/// stock bootloader drew them, where [`boot_logo`] puts them.
pub fn boot_logo_partial(n: usize) -> FrameBuffer {
    let mut fb = FrameBuffer::new();
    let x0 = (WIDTH - BOOT_LOGO_W * BOOT_LOGO_SCALE) / 2;
    let y0 = VISIBLE_TOP + (VISIBLE_HEIGHT - BOOT_LOGO_H * BOOT_LOGO_SCALE) / 2;
    for &(gx, gy) in BOOT_LOGO.iter().take(n) {
        fb.fill_rect(
            x0 + gx * BOOT_LOGO_SCALE,
            y0 + gy * BOOT_LOGO_SCALE,
            BOOT_LOGO_SCALE,
            BOOT_LOGO_SCALE,
            true,
        );
    }
    fb
}

/// The whole droplet with `(marker)` in the bottom-right corner, e.g. `(D)` for a boot headed for
/// the menu in dev mode.
pub fn boot_logo_marked(marker: u8) -> FrameBuffer {
    let mut fb = boot_logo();
    stamp_marker(&mut fb, marker);
    fb
}

/// Draw `(marker)` in the bottom-right corner of `fb`, clear of the droplet: on every frame of a
/// droplet that's building up, as on the whole one.
pub fn stamp_marker(fb: &mut FrameBuffer, marker: u8) {
    // Three 6-px cells flush with the right edge, the glyphs' 7 rows on the bottom rows.
    text::draw_str(fb, WIDTH - 3 * 6, HEIGHT - 8, &[b'(', marker, b')']);
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;

    #[test]
    fn dimensions() {
        assert_eq!(WIDTH, 128);
        assert_eq!(HEIGHT, 48);
        assert_eq!(PAGES, 6);
        assert_eq!(FRAME_BYTES, 768);
        assert_eq!(FIRST_PAGE, 2);
    }

    #[test]
    fn framebuffer_zeroed_by_default() {
        let fb = FrameBuffer::new();
        assert!(fb.as_bytes().iter().all(|&b| b == 0));
    }

    #[test]
    fn framebuffer_fill() {
        let mut fb = FrameBuffer::new();
        fb.fill(0xFF);
        assert!(fb.as_bytes().iter().all(|&b| b == 0xFF));
    }

    #[test]
    fn set_and_get_pixel_top_left() {
        let mut fb = FrameBuffer::new();
        fb.set_pixel(0, 0, true);
        assert!(fb.get_pixel(0, 0));
        assert_eq!(fb.pages[0][0], 0b0000_0001); // bit 0 = row 0
    }

    #[test]
    fn set_and_get_pixel_bottom_right() {
        let mut fb = FrameBuffer::new();
        fb.set_pixel(127, 47, true);
        assert!(fb.get_pixel(127, 47));
        // row 47 → page 5 (47/8=5), bit 7 (47%8=7)
        assert_eq!(fb.pages[5][127], 0b1000_0000);
    }

    #[test]
    fn set_pixel_clears_correctly() {
        let mut fb = FrameBuffer::new();
        fb.fill(0xFF);
        fb.set_pixel(10, 10, false);
        // row 10 → page 1, bit 2
        assert_eq!(fb.pages[1][10], 0b1111_1011);
    }

    #[test]
    fn out_of_bounds_ignored() {
        let mut fb = FrameBuffer::new();
        fb.set_pixel(128, 0, true); // column OOB
        fb.set_pixel(0, 48, true); // row OOB
        assert!(!fb.get_pixel(128, 0));
        assert!(!fb.get_pixel(0, 48));
        assert!(fb.as_bytes().iter().all(|&b| b == 0));
    }

    #[test]
    fn invert_roundtrip() {
        let mut fb = FrameBuffer::new();
        fb.set_pixel(5, 5, true);
        fb.invert();
        assert!(!fb.get_pixel(5, 5));
        fb.invert();
        assert!(fb.get_pixel(5, 5));
    }

    #[test]
    fn as_bytes_length() {
        let fb = FrameBuffer::new();
        assert_eq!(fb.as_bytes().len(), FRAME_BYTES);
    }

    #[test]
    fn boot_logo_pixels_centered_and_scaled() {
        let fb = boot_logo();
        // 25 grid points × 3×3 block, none overlapping = 225 lit pixels.
        let lit = (0..WIDTH)
            .flat_map(|x| (0..HEIGHT).map(move |y| (x, y)))
            .filter(|&(x, y)| fb.get_pixel(x, y))
            .count();
        assert_eq!(lit, 25 * 9);

        // Centering: x0=47, y0=11 (VISIBLE_TOP + (VISIBLE_HEIGHT-30)/2).
        // First grid point is (1,0) -> block top-left at (47+3, 11) = (50, 11).
        assert!(fb.get_pixel(50, 11));
        assert!(fb.get_pixel(52, 13)); // bottom-right of that 3×3 block
        // Nothing bleeds into the hidden bezel rows (y < VISIBLE_TOP).
        for x in 0..WIDTH {
            for y in 0..VISIBLE_TOP {
                assert!(!fb.get_pixel(x, y), "bezel row {y} col {x} lit");
            }
        }
        // Corners stay dark.
        assert!(!fb.get_pixel(0, VISIBLE_TOP));
        assert!(!fb.get_pixel(WIDTH - 1, HEIGHT - 1));
    }

    fn lit(fb: &FrameBuffer) -> usize {
        (0..WIDTH)
            .flat_map(|x| (0..HEIGHT).map(move |y| (x, y)))
            .filter(|&(x, y)| fb.get_pixel(x, y))
            .count()
    }

    #[test]
    fn partial_zero_is_blank() {
        assert_eq!(lit(&boot_logo_partial(0)), 0);
    }

    #[test]
    fn partial_lights_nine_pixels_per_block() {
        for n in 0..=BOOT_LOGO_BLOCKS {
            assert_eq!(lit(&boot_logo_partial(n)), 9 * n, "n = {n}");
        }
        assert_eq!(lit(&boot_logo_partial(30)), 225);
    }

    #[test]
    fn partial_full_equals_boot_logo() {
        assert_eq!(
            boot_logo_partial(BOOT_LOGO_BLOCKS).as_bytes(),
            boot_logo().as_bytes()
        );
    }

    #[test]
    fn partial_grows_monotonically() {
        for n in 0..BOOT_LOGO_BLOCKS {
            let (a, b) = (boot_logo_partial(n), boot_logo_partial(n + 1));
            for x in 0..WIDTH {
                for y in 0..HEIGHT {
                    assert!(
                        !a.get_pixel(x, y) || b.get_pixel(x, y),
                        "n = {n} ({x}, {y})"
                    );
                }
            }
        }
    }

    #[test]
    fn parentheses_have_glyphs() {
        let unknown = text::glyph(0x7F);
        assert_ne!(text::glyph(b'('), unknown);
        assert_ne!(text::glyph(b')'), unknown);
    }

    #[test]
    fn marked_adds_pixels_outside_the_droplet_only_in_view() {
        let logo = boot_logo();
        let d = boot_logo_marked(b'D');
        let r = boot_logo_marked(b'R');
        // The droplet's box: x0 = 47, y0 = 11, 33 × 30.
        let in_droplet = |x: usize, y: usize| (47..80).contains(&x) && (11..41).contains(&y);
        let mut outside = 0;
        for x in 0..WIDTH {
            for y in 0..HEIGHT {
                if logo.get_pixel(x, y) {
                    assert!(d.get_pixel(x, y), "droplet pixel ({x}, {y}) lost");
                }
                if d.get_pixel(x, y) {
                    assert!(y >= VISIBLE_TOP, "bezel row {y} col {x} lit");
                    if !in_droplet(x, y) {
                        outside += 1;
                    }
                }
            }
        }
        assert!(outside > 0, "no marker drawn");
        assert_ne!(d.as_bytes(), r.as_bytes());
    }

    #[test]
    fn stamp_marker_marks_a_partial_droplet_like_the_whole_one() {
        let whole = boot_logo_marked(b'R');
        let mut part = boot_logo_partial(5);
        stamp_marker(&mut part, b'R');
        let five = boot_logo_partial(5);
        let logo = boot_logo();
        for x in 0..WIDTH {
            for y in 0..HEIGHT {
                // The droplet's first five blocks stay; the marker's pixels match the whole frame's.
                if five.get_pixel(x, y) {
                    assert!(part.get_pixel(x, y), "block pixel ({x}, {y}) lost");
                }
                if !logo.get_pixel(x, y) {
                    assert_eq!(part.get_pixel(x, y), whole.get_pixel(x, y), "({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn init_cmds_reasonable_length() {
        // SSD1309 init needs at least 10 command bytes; ours has 21.
        assert!(INIT_CMDS.len() >= 10);
    }

    #[test]
    fn page_addressing_for_48px() {
        // 128×48 display starts at page (64-48)/8 = 2
        assert_eq!(FIRST_PAGE, 2);
        // Verify INIT_CMDS contains the SET PAGE ADDRESS sequence
        let page_cmd_pos = INIT_CMDS
            .windows(3)
            .position(|w| w[0] == 0x22 && w[1] == FIRST_PAGE && w[2] == 7);
        assert!(
            page_cmd_pos.is_some(),
            "SET PAGE ADDRESS (0x22) not found in init commands"
        );
    }

    #[cfg(feature = "embedded-graphics")]
    #[test]
    fn draw_target_writes_page_major() {
        use embedded_graphics_core::Pixel;
        use embedded_graphics_core::draw_target::DrawTarget;
        use embedded_graphics_core::geometry::{OriginDimensions, Point, Size};
        use embedded_graphics_core::pixelcolor::BinaryColor;

        let mut fb = FrameBuffer::new();
        assert_eq!(fb.size(), Size::new(WIDTH as u32, HEIGHT as u32));

        // Drawing through the DrawTarget must land in the same page-major bytes
        // `as_bytes()` reinterprets, so a host render is the hardware frame for free.
        fb.draw_iter([
            Pixel(Point::new(0, 0), BinaryColor::On),
            Pixel(Point::new(127, 47), BinaryColor::On),
            // Off-canvas pixels are silently dropped (no panic, no wrap).
            Pixel(Point::new(-1, 5), BinaryColor::On),
            Pixel(Point::new(200, 5), BinaryColor::On),
        ])
        .unwrap();

        assert!(fb.get_pixel(0, 0));
        assert!(fb.get_pixel(127, 47));
        assert_eq!(fb.pages[0][0], 0b0000_0001);
        assert_eq!(fb.pages[5][127], 0b1000_0000);
    }

    /// Serialises the tests that write the process-global captured frame: a parallel
    /// capture of a different frame would otherwise land between another test's
    /// capture and its read-back.
    static CAPTURE_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn lock_capture() -> std::sync::MutexGuard<'static, ()> {
        CAPTURE_TESTS.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `send_frame` on host captures rather than drives real hardware; reading
    /// it back must equal what was sent.
    #[test]
    fn send_frame_captures_readable_frame() {
        let _capture = lock_capture();
        embassy_futures::block_on(init());

        let mut fb = FrameBuffer::new();
        fb.set_pixel(3, 3, true);
        fb.set_pixel(100, 40, true);

        embassy_futures::block_on(send_frame(&fb));

        let captured = captured_frame();
        assert_eq!(captured.as_bytes(), fb.as_bytes());
    }

    /// `draw_blocking` (the panic-path host stand-in) also captures.
    #[test]
    fn draw_blocking_captures_readable_frame() {
        let _capture = lock_capture();
        let mut fb = FrameBuffer::new();
        fb.fill(0xAA);

        unsafe { draw_blocking(&fb) };

        let captured = captured_frame();
        assert_eq!(captured.as_bytes(), fb.as_bytes());
    }

    /// `capture_frame` (shared by `send_frame`/`draw_blocking`) must flip the
    /// boot-capture flag once it has stored a frame.
    #[test]
    fn host_boot_frame_captured_flips_on_capture() {
        let _capture = lock_capture();
        // Process-global flag: it may already be true if another oled test captured
        // a frame first — that's fine, this asserts capture SETS it, never clears it.
        let mut fb = FrameBuffer::new();
        fb.fill(0x00);
        capture_frame(&fb); // the same host path send_frame/draw_blocking funnel through
        assert!(boot_frame_captured());
    }

    /// `wait_redraw` resolves immediately once `notify_redraw` has fired (the
    /// redraw signal starts dirty, so even a fresh call resolves).
    #[test]
    fn wait_redraw_resolves() {
        notify_redraw();
        embassy_futures::block_on(wait_redraw());
    }

    #[test]
    fn capture_without_a_panel_needs_none() {
        let _capture = lock_capture();
        // No assertion on `captured_frame()`: the read-back tests above cover the capture itself.
        capture_frame_via(None, &FrameBuffer::new());
    }

    #[test]
    fn capture_forwards_the_frame_to_the_panel() {
        let _capture = lock_capture();
        let panel = crate::host_panel::tests::leak_panel();
        let fb = FrameBuffer::new();
        capture_frame_via(Some(panel), &fb);
        assert_eq!(*panel.frames.lock().unwrap(), [fb.as_bytes().to_vec()]);
    }
}

/// The fast paths ([`FrameBuffer::fill_rect`], [`FrameBuffer::blit_columns`], the
/// text, the `embedded-graphics` overrides) against drawing a pixel at a time.
#[cfg(all(test, not(target_os = "none")))]
mod fast_path_tests {
    use super::*;
    use proptest::prelude::*;

    /// A frame of arbitrary bytes.
    fn any_frame() -> impl Strategy<Value = FrameBuffer> {
        proptest::collection::vec(any::<u8>(), FRAME_BYTES).prop_map(|v| {
            let mut fb = FrameBuffer::new();
            for (page, chunk) in fb.pages.iter_mut().zip(v.chunks(WIDTH)) {
                page.copy_from_slice(chunk);
            }
            fb
        })
    }

    #[test]
    fn fill_rect_masks_partial_pages() {
        let mut fb = FrameBuffer::new();
        fb.fill_rect(2, 5, 3, 6, true); // rows 5..=10: page 0 bits 5-7, page 1 bits 0-2
        assert_eq!(fb.pages[0][2..5], [0xE0; 3]);
        assert_eq!(fb.pages[1][2..5], [0x07; 3]);
        assert_eq!((fb.pages[0][1], fb.pages[0][5]), (0, 0));
        // Zero-sized and off the frame: nothing.
        let mut fb = FrameBuffer::new();
        fb.fill_rect(10, 10, 0, 5, true);
        fb.fill_rect(10, 10, 5, 0, true);
        fb.fill_rect(WIDTH, 0, 5, 5, true);
        fb.fill_rect(0, HEIGHT, 5, 5, true);
        fb.fill_rect(usize::MAX, usize::MAX, usize::MAX, usize::MAX, true);
        assert!(fb.as_bytes().iter().all(|&b| b == 0));
    }

    #[test]
    fn blit_columns_straddles_and_clips() {
        let mut fb = FrameBuffer::new();
        fb.blit_columns(3, 13, &[0x7F]); // rows 13..=19: page 1 bits 5-7, page 2 bits 0-3
        assert_eq!((fb.pages[1][3], fb.pages[2][3]), (0xE0, 0x0F));
        // The last page: the lower half falls off the frame, and the right edge clips.
        let mut fb = FrameBuffer::new();
        fb.blit_columns(WIDTH - 2, HEIGHT - 3, &[0xFF, 0xFF, 0xFF]);
        assert_eq!(fb.pages[PAGES - 1][WIDTH - 2..], [0xE0, 0xE0]);
        assert_eq!(fb.as_bytes().iter().filter(|&&b| b != 0).count(), 2);
    }

    #[test]
    fn text_at_huge_positions_draws_nothing() {
        let mut fb = FrameBuffer::new();
        text::draw_str(&mut fb, usize::MAX - 2, 0, b"A");
        text::draw_str(&mut fb, 0, usize::MAX, b"A");
        text::draw_str(&mut fb, WIDTH - 5, 0, b"A"); // doesn't fit whole
        assert!(fb.as_bytes().iter().all(|&b| b == 0));
    }

    proptest! {
        #[test]
        fn fill_rect_matches_pixels(
            frame in any_frame(),
            x in 0usize..140, y in 0usize..56, w in 0usize..140, h in 0usize..56, on: bool,
        ) {
            let (mut fast, mut slow) = (frame.clone(), frame);
            fast.fill_rect(x, y, w, h, on);
            for yy in y..(y + h).min(HEIGHT) {
                for xx in x..(x + w).min(WIDTH) {
                    slow.set_pixel(xx, yy, on);
                }
            }
            prop_assert_eq!(fast.as_bytes(), slow.as_bytes());
        }

        #[test]
        fn blit_columns_matches_pixels(
            frame in any_frame(),
            x in 0usize..140, y in 0usize..56,
            cols in proptest::collection::vec(any::<u8>(), 0..20),
        ) {
            let (mut fast, mut slow) = (frame.clone(), frame);
            fast.blit_columns(x, y, &cols);
            for (i, &c) in cols.iter().enumerate() {
                for bit in 0..8 {
                    if c & (1 << bit) != 0 {
                        slow.set_pixel(x + i, y + bit, true);
                    }
                }
            }
            prop_assert_eq!(fast.as_bytes(), slow.as_bytes());
        }

        /// The text as it was drawn before: each glyph's set pixels, one at a time.
        #[test]
        fn text_matches_pixels(
            frame in any_frame(), x in 0usize..130, y in 0usize..50,
            s in proptest::collection::vec(32u8..127, 0..25),
        ) {
            let (mut fast, mut slow) = (frame.clone(), frame);
            text::draw_str(&mut fast, x, y, &s);
            let mut gx = x;
            for &ch in &s {
                if gx + 6 > WIDTH {
                    break;
                }
                for (c, &bits) in text::glyph(ch).iter().enumerate() {
                    for bit in 0..7 {
                        if bits & (1 << bit) != 0 {
                            slow.set_pixel(gx + c, y + bit, true);
                        }
                    }
                }
                gx += 6;
            }
            prop_assert_eq!(fast.as_bytes(), slow.as_bytes());
        }
    }

    #[cfg(feature = "embedded-graphics")]
    mod eg {
        use super::*;
        use embedded_graphics_core::Pixel;
        use embedded_graphics_core::draw_target::DrawTarget;
        use embedded_graphics_core::geometry::{OriginDimensions, Point, Size};
        use embedded_graphics_core::pixelcolor::BinaryColor;
        use embedded_graphics_core::primitives::Rectangle;

        /// `embedded-graphics`' own defaults: everything through `draw_iter`.
        struct Reference(FrameBuffer);

        impl OriginDimensions for Reference {
            fn size(&self) -> Size {
                Size::new(WIDTH as u32, HEIGHT as u32)
            }
        }

        impl DrawTarget for Reference {
            type Color = BinaryColor;
            type Error = core::convert::Infallible;
            fn draw_iter<I: IntoIterator<Item = Pixel<BinaryColor>>>(
                &mut self,
                pixels: I,
            ) -> Result<(), Self::Error> {
                self.0.draw_iter(pixels)
            }
        }

        fn rect(x: i32, y: i32, w: u32, h: u32) -> Rectangle {
            Rectangle::new(Point::new(x, y), Size::new(w, h))
        }

        proptest! {
            #[test]
            fn fill_solid_matches_default(
                frame in any_frame(),
                x in -20i32..140, y in -20i32..60, w in 0u32..160, h in 0u32..70, on: bool,
            ) {
                let (mut fast, mut slow) = (frame.clone(), Reference(frame));
                let color = BinaryColor::from(on);
                fast.fill_solid(&rect(x, y, w, h), color).unwrap();
                slow.fill_solid(&rect(x, y, w, h), color).unwrap();
                prop_assert_eq!(fast.as_bytes(), slow.0.as_bytes());
            }

            #[test]
            fn fill_contiguous_matches_default(
                frame in any_frame(),
                x in -20i32..140, y in -20i32..60, w in 0u32..40, h in 0u32..70,
                bits in proptest::collection::vec(any::<bool>(), 0..2900),
            ) {
                let (mut fast, mut slow) = (frame.clone(), Reference(frame));
                let colors = || bits.iter().map(|&b| BinaryColor::from(b));
                fast.fill_contiguous(&rect(x, y, w, h), colors()).unwrap();
                slow.fill_contiguous(&rect(x, y, w, h), colors()).unwrap();
                prop_assert_eq!(fast.as_bytes(), slow.0.as_bytes());
            }
        }

        #[test]
        fn clear_fills_every_byte() {
            let mut fb = FrameBuffer::new();
            fb.clear(BinaryColor::On).unwrap();
            assert!(fb.as_bytes().iter().all(|&b| b == 0xFF));
            fb.clear(BinaryColor::Off).unwrap();
            assert!(fb.as_bytes().iter().all(|&b| b == 0));
        }
    }
}
