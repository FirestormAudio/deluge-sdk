//! The flash writes of the loader's stores, and the floor under them.
//!
//! Every erase and program a store makes goes through [`Guarded`], which refuses, before the flash
//! sees it, a range that starts below the first boot slot (stage-0's erase block: only a
//! programmer may rewrite it) or that is not wholly inside one boot slot or the app slot. An erase
//! is checked as the whole erase blocks it touches.
//!
//! [`program_app`] writes an image into the app slot, its header last. [`keep_slot`] names the boot
//! slot a writer that runs from neither slot must keep.

use core::future::Future;
use core::ops::Range;

use deluge_image::app::APP_HEADER_LEN;
use deluge_image::slot::{SlotError, SlotHeader, SlotLayout};

/// The raw flash operations, by flash offset, with no checks of their own: [`Guarded`] makes them.
pub trait RawFlash {
    /// Erase every erase block `[offset, offset + len)` touches.
    fn erase(&mut self, offset: u32, len: u32);
    /// Program `data` at `offset`, which is erased.
    fn program(&mut self, offset: u32, data: &[u8]);
    /// `len` bytes at `offset` as the flash holds them, never through a cache.
    fn read(&self, offset: u32, len: usize) -> &[u8];
}

/// Why a write was refused before it reached the flash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeError {
    /// It starts below the first boot slot: stage-0's block.
    BelowBootSlots,
    /// It is not wholly inside one boot slot or the app slot.
    OutsideSlots,
}

/// Where a store may write: the two boot slots and the app slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Windows {
    boot: [Range<u32>; 2],
    app: Range<u32>,
    sector: u32,
}

impl Windows {
    /// `layout`'s boot slots and the app slot at `app_offset`, `app_len` bytes long, on a flash
    /// erased in blocks of `sector` bytes (a power of two).
    /// Panics (at compile time, for a `const`) unless `sector` is a nonzero power of two: an
    /// erase's whole-sector reach is worked out by masking with it.
    pub const fn new(layout: SlotLayout, app_offset: u32, app_len: u32, sector: u32) -> Self {
        assert!(
            sector.is_power_of_two(),
            "the sector size must be a nonzero power of two"
        );
        let [a, b] = layout.slot_offsets;
        Self {
            boot: [a..a + layout.slot_len, b..b + layout.slot_len],
            app: app_offset..app_offset + app_len,
            sector,
        }
    }

    /// The lowest offset a store may write: the first boot slot's start.
    pub fn floor(&self) -> u32 {
        self.boot[0].start.min(self.boot[1].start)
    }

    /// The app slot.
    pub fn app(&self) -> Range<u32> {
        self.app.clone()
    }

    /// Whether a program of `len` bytes at `offset` may go ahead.
    pub fn check_program(&self, offset: u32, len: u32) -> Result<(), RangeError> {
        self.check(u64::from(offset), u64::from(offset) + u64::from(len))
    }

    /// Whether an erase of `[offset, offset + len)` may go ahead, judged by the whole erase blocks
    /// it touches.
    pub fn check_erase(&self, offset: u32, len: u32) -> Result<(), RangeError> {
        let sector = u64::from(self.sector);
        let start = u64::from(offset) & !(sector - 1);
        let end = (u64::from(offset) + u64::from(len)).next_multiple_of(sector);
        self.check(start, end)
    }

    /// `[start, end)`, in `u64` so no sum wraps: at or above the floor, and inside one window.
    fn check(&self, start: u64, end: u64) -> Result<(), RangeError> {
        if start < u64::from(self.floor()) {
            return Err(RangeError::BelowBootSlots);
        }
        let inside = |w: &Range<u32>| u64::from(w.start) <= start && end <= u64::from(w.end);
        if self.boot.iter().chain([&self.app]).any(inside) {
            Ok(())
        } else {
            Err(RangeError::OutsideSlots)
        }
    }
}

/// A [`RawFlash`] that refuses any write outside its [`Windows`].
pub struct Guarded<R> {
    raw: R,
    windows: Windows,
}

impl<R: RawFlash> Guarded<R> {
    pub const fn new(raw: R, windows: Windows) -> Self {
        Self { raw, windows }
    }

    pub fn windows(&self) -> &Windows {
        &self.windows
    }

    /// Erase the blocks `[offset, offset + len)` touches, if they are all inside one window.
    pub fn erase(&mut self, offset: u32, len: u32) -> Result<(), RangeError> {
        self.windows.check_erase(offset, len)?;
        self.raw.erase(offset, len);
        Ok(())
    }

    /// Program `data` at `offset`, if it is all inside one window. Nothing to program is no write.
    pub fn program(&mut self, offset: u32, data: &[u8]) -> Result<(), RangeError> {
        let len = u32::try_from(data.len()).map_err(|_| RangeError::OutsideSlots)?;
        self.windows.check_program(offset, len)?;
        if !data.is_empty() {
            self.raw.program(offset, data);
        }
        Ok(())
    }

    /// Whether the flash at `offset` holds `want`; else the index of the first byte that differs.
    pub fn verify(&self, offset: u32, want: &[u8]) -> Result<(), u32> {
        let got = self.raw.read(offset, want.len());
        match got.iter().zip(want).position(|(g, w)| g != w) {
            Some(i) => Err(i as u32),
            None => Ok(()),
        }
    }
}

/// Why writing the app slot failed. The slot may be partly written: its header goes in last, so it
/// then reads as empty, and the loader's menu still works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppWriteError {
    /// Bigger than the slot.
    TooLarge,
    /// A write fell outside the windows.
    Refused(RangeError),
    /// Didn't read back as written, at this byte of the image.
    Verify(u32),
}

impl From<RangeError> for AppWriteError {
    fn from(e: RangeError) -> Self {
        AppWriteError::Refused(e)
    }
}

/// Bytes programmed between progress reports.
const PROGRAM_CHUNK: usize = 0x1000;

/// Erase the app slot and program `body` (the image after its header), then `header` last,
/// reading each back. Until the header is in, the slot reads as empty: a write that fails or is
/// cut off part-way never leaves a header over a body that doesn't match it.
/// `on_progress(done, total)` is awaited first and after each 4 KB of body.
pub async fn program_app<R, F, Fut>(
    flash: &mut Guarded<R>,
    header: &[u8; APP_HEADER_LEN],
    body: &[u8],
    mut on_progress: F,
) -> Result<(), AppWriteError>
where
    R: RawFlash,
    F: FnMut(u32, u32) -> Fut,
    Fut: Future<Output = ()>,
{
    let slot = flash.windows.app();
    let total = header.len() + body.len();
    if total as u64 > u64::from(slot.end - slot.start) {
        return Err(AppWriteError::TooLarge);
    }
    let total = total as u32;
    on_progress(0, total).await;
    flash.erase(slot.start, total)?;
    let base = slot.start + header.len() as u32;
    for (i, chunk) in body.chunks(PROGRAM_CHUNK).enumerate() {
        let off = (i * PROGRAM_CHUNK) as u32;
        flash.program(base + off, chunk)?;
        on_progress(header.len() as u32 + off + chunk.len() as u32, total).await;
    }
    let at = header.len() as u32;
    flash
        .verify(base, body)
        .map_err(|i| AppWriteError::Verify(at + i))?;
    flash.program(slot.start, header)?;
    flash
        .verify(slot.start, header)
        .map_err(AppWriteError::Verify)
}

/// The boot slot a writer that runs from neither slot keeps, and so never writes: the newest valid
/// confirmed slot, else the newest valid one (A on a tie); `None` with neither valid. Stage-0 falls
/// back to a confirmed slot from a pending one the watchdog killed, so the newest confirmed is the
/// loader the unit can always return to.
pub fn keep_slot(a: Result<SlotHeader, SlotError>, b: Result<SlotHeader, SlotError>) -> Option<u8> {
    let newest = |want_confirmed: bool| {
        let pick = |r: &Result<SlotHeader, SlotError>| {
            r.as_ref()
                .ok()
                .filter(|h| h.confirmed || !want_confirmed)
                .map(|h| h.sequence)
        };
        match (pick(&a), pick(&b)) {
            (None, None) => None,
            (Some(_), None) => Some(0),
            (None, Some(_)) => Some(1),
            (Some(sa), Some(sb)) => Some(if sb > sa { 1 } else { 0 }),
        }
    };
    newest(true).or_else(|| newest(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use deluge_image::slot::{DELUGE, HEADER_LEN, encode_header_with, validate_with};
    use std::cell::RefCell;
    use std::vec;
    use std::vec::Vec;

    const SECTOR: u32 = 0x1_0000;
    const APP_OFFSET: u32 = 0x10_0000;
    const APP_LEN: u32 = 0x2C_0000;
    const FLASH_LEN: usize = 0x40_0000;

    fn windows() -> Windows {
        Windows::new(DELUGE, APP_OFFSET, APP_LEN, SECTOR)
    }

    #[test]
    #[should_panic(expected = "power of two")]
    fn a_sector_size_that_is_not_a_power_of_two_is_refused() {
        Windows::new(DELUGE, APP_OFFSET, APP_LEN, 0x1_8000);
    }

    #[test]
    #[should_panic(expected = "power of two")]
    fn a_zero_sector_size_is_refused() {
        Windows::new(DELUGE, APP_OFFSET, APP_LEN, 0);
    }

    /// A 4 MB flash in memory that records every raw call.
    struct Fake {
        bytes: Vec<u8>,
        calls: RefCell<Vec<(&'static str, u32, u32)>>,
        /// Program only this many more bytes, then drop the rest (a cut-off write).
        budget: Option<usize>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                bytes: vec![0xAB; FLASH_LEN],
                calls: RefCell::new(Vec::new()),
                budget: None,
            }
        }
    }

    impl RawFlash for Fake {
        fn erase(&mut self, offset: u32, len: u32) {
            self.calls.borrow_mut().push(("erase", offset, len));
            let start = (offset & !(SECTOR - 1)) as usize;
            let end = (offset + len).next_multiple_of(SECTOR) as usize;
            self.bytes[start..end].fill(0xFF);
        }

        fn program(&mut self, offset: u32, data: &[u8]) {
            self.calls
                .borrow_mut()
                .push(("program", offset, data.len() as u32));
            let n = match self.budget.as_mut() {
                Some(b) => {
                    let n = data.len().min(*b);
                    *b -= n;
                    n
                }
                None => data.len(),
            };
            let at = offset as usize;
            for (dst, src) in self.bytes[at..at + n].iter_mut().zip(data) {
                *dst &= *src;
            }
        }

        fn read(&self, offset: u32, len: usize) -> &[u8] {
            &self.bytes[offset as usize..offset as usize + len]
        }
    }

    #[test]
    fn the_deluge_floor_is_slot_a() {
        assert_eq!(windows().floor(), 0x1_0000);
        assert_eq!(windows().app(), APP_OFFSET..APP_OFFSET + APP_LEN);
    }

    #[test]
    fn nothing_starting_below_the_first_boot_slot_is_written() {
        let mut f = Guarded::new(Fake::new(), windows());
        for (offset, len) in [
            (0, 1),
            (0, 0x1_0000),
            (0xFF00, 0x200),
            (0xFFFF, 1),
            (0, 0x40_0000),
        ] {
            assert_eq!(f.erase(offset, len), Err(RangeError::BelowBootSlots));
            assert_eq!(
                f.program(offset, &vec![0; len as usize]),
                Err(RangeError::BelowBootSlots)
            );
        }
        assert!(f.raw.calls.borrow().is_empty(), "no raw call was made");
        assert!(f.raw.bytes[..0x1_0000].iter().all(|&b| b == 0xAB));
    }

    #[test]
    fn an_erase_is_judged_by_the_blocks_it_touches() {
        let w = windows();
        // Inside slot A's first block, but the block it rounds down to is still slot A's.
        assert_eq!(w.check_erase(0x1_0010, 4), Ok(()));
        // Starts in slot A and ends in slot B: both are windows, but one erase must stay in one.
        assert_eq!(w.check_erase(0x7_FFF0, 0x20), Err(RangeError::OutsideSlots));
        // A range whose blocks reach the free block between slot B and the app slot.
        assert_eq!(w.check_erase(0xE_FFFF, 2), Err(RangeError::OutsideSlots));
    }

    #[test]
    fn an_erase_inside_an_unaligned_window_is_refused_when_its_blocks_leave_it() {
        // An app window that starts and ends half a block in: a range wholly inside it still erases
        // whole blocks, and those reach outside it.
        let w = Windows::new(DELUGE, 0x10_8000, APP_LEN - SECTOR, SECTOR);
        assert_eq!(w.check_program(0x10_8000, 4), Ok(()));
        assert_eq!(w.check_erase(0x10_8000, 4), Err(RangeError::OutsideSlots));
        assert_eq!(w.check_erase(0x3B_7FF0, 4), Err(RangeError::OutsideSlots));
    }

    #[test]
    fn writes_outside_every_window_are_refused() {
        let w = windows();
        // The free block between slot B (ends 0xF0000) and the app slot.
        assert_eq!(w.check_program(0xF_0000, 4), Err(RangeError::OutsideSlots));
        assert_eq!(w.check_erase(0xF_0000, 4), Err(RangeError::OutsideSlots));
        // Settings blocks above the app slot.
        assert_eq!(w.check_program(0x3C_0000, 4), Err(RangeError::OutsideSlots));
        // Straddling the app slot's end.
        assert_eq!(w.check_program(0x3B_FFFE, 4), Err(RangeError::OutsideSlots));
        // Past the chip, and wrapping the 32-bit range.
        assert_eq!(w.check_program(0x40_0000, 4), Err(RangeError::OutsideSlots));
        assert_eq!(
            w.check_program(u32::MAX - 1, 4),
            Err(RangeError::OutsideSlots)
        );
        assert_eq!(
            w.check_erase(u32::MAX - 1, 4),
            Err(RangeError::OutsideSlots)
        );
    }

    #[test]
    fn writes_inside_a_window_go_ahead() {
        let w = windows();
        assert_eq!(w.check_program(0x1_0000, 0x7_0000), Ok(()));
        assert_eq!(w.check_erase(0x8_0000, 0x7_0000), Ok(()));
        assert_eq!(w.check_program(0x8_00FC, 4), Ok(()));
        assert_eq!(w.check_erase(APP_OFFSET, APP_LEN), Ok(()));
        assert_eq!(w.check_program(APP_OFFSET + APP_LEN - 4, 4), Ok(()));
        let mut f = Guarded::new(Fake::new(), w);
        assert_eq!(f.program(0x1_0000, &[]), Ok(()));
        assert!(
            f.raw.calls.borrow().is_empty(),
            "nothing to program is no write"
        );
    }

    fn header(fill: u8) -> [u8; APP_HEADER_LEN] {
        [fill; APP_HEADER_LEN]
    }

    fn body(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 + 1) as u8).collect()
    }

    #[test]
    fn an_app_is_written_body_first_then_header() {
        let mut f = Guarded::new(Fake::new(), windows());
        let b = body(10_000);
        let mut ticks = Vec::new();
        let r = embassy_futures::block_on(program_app(&mut f, &header(0x11), &b, |d, t| {
            ticks.push((d, t));
            async {}
        }));
        assert_eq!(r, Ok(()));
        let at = APP_OFFSET as usize;
        assert_eq!(&f.raw.bytes[at..at + APP_HEADER_LEN], &header(0x11)[..]);
        assert_eq!(
            &f.raw.bytes[at + APP_HEADER_LEN..at + APP_HEADER_LEN + b.len()],
            &b[..]
        );
        let calls = f.raw.calls.borrow();
        assert_eq!(
            calls[0],
            ("erase", APP_OFFSET, (APP_HEADER_LEN + b.len()) as u32)
        );
        assert_eq!(
            *calls.last().unwrap(),
            ("program", APP_OFFSET, APP_HEADER_LEN as u32)
        );
        let total = (APP_HEADER_LEN + b.len()) as u32;
        assert_eq!(ticks.first(), Some(&(0, total)));
        assert_eq!(ticks.len(), 1 + b.len().div_ceil(0x1000));
    }

    #[test]
    fn a_cut_off_body_never_gets_its_header() {
        let mut f = Guarded::new(Fake::new(), windows());
        f.raw.budget = Some(5000);
        let b = body(10_000);
        let r = embassy_futures::block_on(program_app(&mut f, &header(0x11), &b, |_, _| async {}));
        assert_eq!(
            r,
            Err(AppWriteError::Verify((APP_HEADER_LEN + 5000) as u32))
        );
        let at = APP_OFFSET as usize;
        assert!(
            f.raw.bytes[at..at + APP_HEADER_LEN]
                .iter()
                .all(|&x| x == 0xFF),
            "the header stays erased"
        );
    }

    #[test]
    fn an_app_bigger_than_the_slot_is_refused_before_the_erase() {
        let mut f = Guarded::new(Fake::new(), windows());
        let b = body(APP_LEN as usize - APP_HEADER_LEN + 1);
        let r = embassy_futures::block_on(program_app(&mut f, &header(0), &b, |_, _| async {}));
        assert_eq!(r, Err(AppWriteError::TooLarge));
        assert!(f.raw.calls.borrow().is_empty());
    }

    fn slot(seq: u32, confirmed: bool) -> Result<SlotHeader, SlotError> {
        let body = vec![0x5A; 64];
        let mut img = encode_header_with(&body, 0, seq, 0x100, DELUGE)
            .unwrap()
            .to_vec();
        if confirmed {
            img[0xFC..0x100].copy_from_slice(&deluge_image::slot::CONFIRMED.to_le_bytes());
        }
        img.extend_from_slice(&body);
        assert_eq!(img.len(), HEADER_LEN + 64);
        validate_with(&img, DELUGE, &[0])
    }

    const BAD: Result<SlotHeader, SlotError> = Err(SlotError::BadMagic);

    #[test]
    fn the_newest_confirmed_slot_is_kept() {
        assert_eq!(keep_slot(slot(3, true), slot(4, true)), Some(1));
        assert_eq!(keep_slot(slot(5, true), slot(4, true)), Some(0));
        // A newer pending slot is not the one the unit can return to.
        assert_eq!(keep_slot(slot(3, true), slot(4, false)), Some(0));
        assert_eq!(keep_slot(slot(9, false), slot(4, true)), Some(1));
    }

    #[test]
    fn with_none_confirmed_the_newest_valid_is_kept() {
        assert_eq!(keep_slot(slot(3, false), slot(4, false)), Some(1));
        assert_eq!(keep_slot(slot(4, false), slot(4, false)), Some(0));
        assert_eq!(keep_slot(BAD, slot(1, false)), Some(1));
        assert_eq!(keep_slot(slot(1, true), BAD), Some(0));
        assert_eq!(keep_slot(BAD, BAD), None);
    }
}
