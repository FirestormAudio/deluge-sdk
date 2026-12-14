//! Native Linux backend ops (real `libdeluge`, via `libdeluge`).
//!
//! Implemented: audio, OLED, pads, indicator/gold/sync LEDs, pad brightness,
//! input, jacks, CV/gate, DIN MIDI, trigger-clock input.
//!
//! Not implemented (`unimplemented!()`): `Sd` (`SdCard`, `SdFile`). The SDK's `Sd` is a
//! sector-backed FAT abstraction, but on this backend the kernel has already
//! mounted the card (`/init` mounts it as vfat on `/sd`), so raw sector access
//! would contend with the VFS. What this backend should expose instead is an
//! open design question.
//!
//! Two conventions apply throughout this file:
//!
//! - **Coordinate origins differ.** libdeluge/the kernel are top-origin for the
//!   pad grid; the SDK is bottom-origin (set by the device backend). Anything
//!   touching pad coordinates must flip, on *both* the input and output paths —
//!   see `pads_flush` and the input pump.
//! - **Errors log rather than propagate.** Most `plat` ops are infallible in the
//!   SDK's signatures, because the device backend cannot fail at them (a GPIO
//!   write has no error path). Here they can, so they `log::warn!` and continue
//!   with the least-surprising fallback rather than panicking an app over, say,
//!   an absent LED.
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use deluge_bsp::oled::FrameBuffer;
use deluge_bsp::rgb::PadLeds;
use embassy_executor::Spawner;
use embassy_time::Instant;

/// Linux: hand the DSP closure to `libdeluge`, which runs it on its own audio
/// thread, then park.
///
/// This is the ring-free path: the app's closure executes *inside* libdeluge's
/// per-period callback, so there is no buffer or queue between the DSP and the
/// codec — only [`adapt_block`](crate::audio::adapt_block)'s single memcpy that
/// converts libdeluge's split slices to the SDK's in-place block contract.
pub(crate) async fn audio_run<F: FnMut(&mut [crate::audio::StereoFrame]) + Send + 'static>(
    mut f: F,
) -> ! {
    let mut rt_checked = false;

    let shim = move |inp: &[[f32; 2]], out: &mut [[f32; 2]]| {
        // libdeluge's audio thread elevates itself to SCHED_FIFO, but a failure
        // only prints a stderr warning nobody sees, and at 128-frame periods a
        // non-RT thread xruns under load. So check once, from inside the
        // callback (which runs on that thread). `shim` is only ever called from
        // that one thread, so a captured local is enough for the once-latch; a
        // `static` in this generic fn would be shared across every `F`.
        if !core::mem::replace(&mut rt_checked, true) {
            // A hard assert, not `debug_assert!` (`cargo deluge linux` builds
            // `--release`): apps size fixed scratch buffers off
            // `EXPECTED_BLOCK_FRAMES`, so a different libdeluge period
            // (`DELUGE_PERIOD`) would overflow them. Checked once, on the first
            // callback.
            assert_eq!(
                inp.len(),
                crate::audio::EXPECTED_BLOCK_FRAMES,
                "libdeluge's period (DELUGE_PERIOD) no longer matches the SDK's \
                 assumed block length ({} frames) — got {} frames per callback; \
                 apps that size fixed buffers off this assumption will overflow \
                 them",
                crate::audio::EXPECTED_BLOCK_FRAMES,
                inp.len(),
            );

            // SAFETY: `sched_getscheduler(0)` queries the calling thread and has
            // no preconditions.
            match unsafe { libc::sched_getscheduler(0) } {
                -1 => log::warn!(
                    "sched_getscheduler query failed: {}",
                    std::io::Error::last_os_error()
                ),
                libc::SCHED_FIFO | libc::SCHED_RR => {} // real-time: as expected, nothing to report
                _ => log::warn!(
                    "audio thread is NOT real-time (SCHED_FIFO/SCHED_RR) — expect \
                     xruns under load (missing CAP_SYS_NICE?)"
                ),
            }
        }
        crate::audio::adapt_block(&mut f, inp, out);
    };

    if let Err(e) = crate::linux::dev().audio_start(shim) {
        // Unlike the sync LED and input pump, missing audio is not survivable:
        // an app that called `.audio()` needs it, and silent no-sound is harder
        // to diagnose than an abort naming the cause.
        panic!("linux audio unavailable: {e} (is the ALSA 'Deluge' card present?)");
    }

    // The DSP now lives on libdeluge's thread. This task has no further work but
    // must not return (`-> !`).
    core::future::pending().await
}

/// Linux: no panel init sequence needed — `libdeluge` owns the display.
pub(crate) async fn oled_init_panel() {}
/// Linux: push the framebuffer to the OLED over `libdeluge`.
///
/// The SDK's [`FrameBuffer`] is page-major SSD1309 (128×48; the top
/// `VISIBLE_TOP` rows sit behind the faceplate). The Linux `deluge-oled` fb is
/// linear/row-major 1bpp — the 43 visible rows × 16 bytes (128 px/row, MSB =
/// leftmost pixel), the format `deluge-linux-ui::OledTarget` targets. Transpose
/// the visible rows into that layout before handing it to `libdeluge`.
pub(crate) async fn oled_flush(fb: &FrameBuffer) {
    use deluge_bsp::oled::{VISIBLE_HEIGHT, VISIBLE_TOP, WIDTH};
    const LINE_BYTES: usize = WIDTH / 8; // 16
    let mut out = [0u8; VISIBLE_HEIGHT * LINE_BYTES]; // 43 × 16 = 688
    for y in 0..VISIBLE_HEIGHT {
        for x in 0..WIDTH {
            if fb.get_pixel(x, y + VISIBLE_TOP) {
                out[y * LINE_BYTES + x / 8] |= 1 << (7 - (x % 8));
            }
        }
    }
    if let Err(e) = crate::linux::dev().oled_write(&out) {
        log::warn!("oled_write failed: {e}");
    }
}

/// Bytes per pad-fb row: 18 px × 3 (24bpp RGB). libdeluge calls this the fb's
/// `line_length`; `DELUGE_PADS_BYTES` (432) is `ROWS * LINE_BYTES`.
const PAD_LINE_BYTES: usize = deluge_bsp::rgb::COLS * 3;
/// Full pad-fb frame size. Must equal libdeluge's `DELUGE_PADS_BYTES` — a
/// mismatch is rejected by `deluge_display_pads_write`, which requires the
/// exact frame length, so this would fail at run time rather than silently
/// blit garbage.
const PAD_FRAME_BYTES: usize = deluge_bsp::rgb::ROWS * PAD_LINE_BYTES;
const _: () = assert!(PAD_FRAME_BYTES == 432);

/// Linux: push the pad-LED grid to the `deluge-pad` framebuffer.
///
/// Transposes like [`oled_flush`], for the same reason: the SDK's [`PadLeds`]
/// stores `grid[col][row]` (the PIC's column-pair wire order), while
/// libdeluge's pad fb is **row-major** 24bpp RGB — 8 rows of 18 pixels,
/// `line_length` 54.
///
/// **Flips the row axis**, because the two backends anchor row 0 to opposite
/// physical rows and the SDK coordinate must mean the same pad on both:
///
/// - Device: `PadLeds::pack_pair` copies `grid[col][0..8]` straight into the
///   PIC wire order, and PIC rows run bottom-up — so SDK row 0 is the
///   **bottom** row.
/// - Linux: the `deluge-pad` fb is documented top-left origin, y-down, and the
///   driver re-flips it (`led_index = (PAD_H-1) - row`) — so fb row 0 is the
///   **top** row.
///
/// Nothing type-checks this: a mirrored frame is as valid as a correct one.
///
/// Blits the whole frame every call, ignoring `PadLeds`' `last_sent` /
/// `dirty_all` cache. That cache exists to skip unchanged column-pairs on the
/// device's slow 31250-baud PIC link; here the whole frame is a 432-byte write
/// to a memory-mapped fb.
pub(crate) async fn pads_flush(leds: &mut PadLeds) {
    use deluge_bsp::rgb::{COLS, ROWS};
    let mut out = [0u8; PAD_FRAME_BYTES];
    let grid = leds.grid();
    for y in 0..ROWS {
        for x in 0..COLS {
            let [r, g, b] = grid[x][y];
            let o = (ROWS - 1 - y) * PAD_LINE_BYTES + x * 3;
            out[o] = r;
            out[o + 1] = g;
            out[o + 2] = b;
        }
    }
    if let Err(e) = crate::linux::dev().pads_write(&out) {
        log::warn!("pads_write failed: {e}");
    }
}

/// Linux: set the PIC's pad-LED refresh interval, matching the device backend.
///
/// The same PIC command as `plat::device`'s `pic::set_refresh_time` (command
/// 19, interval in ms, **lower is brighter**: a shorter refresh period is a
/// higher duty cycle), sent via libdeluge to the `deluge-pic` driver's
/// `refresh_time` sysfs attribute.
///
/// Not to be confused with `deluge-pad`'s `fb_deferred_io` delay, which controls
/// how often Linux flushes a frame — a different knob.
///
/// The kernel rejects values above 25, so the interval is clamped.
pub(crate) async fn pads_set_brightness_interval(interval: u8) {
    let clamped = interval.min(25);
    if let Err(e) = crate::linux::dev().pads_set_refresh(clamped as i32) {
        log::warn!("pads_set_refresh({clamped}) failed: {e}");
    }
}

pub(crate) async fn leds_set(id: u8, on: bool) {
    if let Err(e) = crate::linux::dev().leds_indicator(id as i32, on) {
        log::warn!("leds_indicator({id}) failed: {e}");
    }
}
pub(crate) async fn leds_clear() {
    for id in 0..crate::leds::Leds::NUM_INDICATOR_LEDS {
        leds_set(id, false).await;
    }
}
/// Linux: set a gold-knob column's four indicator LEDs.
///
/// `brightness[i]` maps to libdeluge's `deluge_leds_gold(col, i, brightness)`
/// (col 0..1, i 0..3, brightness 0..255) — the SDK's per-knob array is exactly
/// that column's four LEDs, so this is a straight fan-out.
pub(crate) async fn leds_gold_knob(knob: u8, brightness: [u8; 4]) {
    for (i, b) in brightness.iter().enumerate() {
        if let Err(e) = crate::linux::dev().leds_gold(knob as i32, i as i32, *b as i32) {
            log::warn!("leds_gold(knob {knob}, {i}) failed: {e}");
            break;
        }
    }
}

/// Linux: no PIC co-processor to wait on.
pub(crate) async fn pic_wait_ready() {}
/// Linux: no PIC co-processor to bring up.
pub(crate) fn pic_ensure_started(_spawner: Spawner) {}

pub(crate) fn sync_led_init() -> bool {
    // Initialize the LED to off; the returned bool is the initial on/off state
    // (mirrors the sim), not an availability flag. A missing LED is non-fatal —
    // `sync_led_set` logs and no-ops.
    if let Err(e) = crate::linux::dev().leds_sync(false) {
        log::warn!("sync LED unavailable: {e}");
    }
    false
}
pub(crate) fn sync_led_set(on: bool) {
    if let Err(e) = crate::linux::dev().leds_sync(on) {
        log::warn!("sync_led set failed: {e}");
    }
}
pub(crate) fn sync_led_is_set_high(state: bool) -> bool {
    state
}
pub(crate) fn sync_led_is_set_low(state: bool) -> bool {
    !state
}

/// Linux: nothing to configure — the kernel owns the CV DAC and gate GPIOs, and
/// libdeluge opened them when the handle was created. (On device this runs the
/// DAC's ~10 ms linearity init over RSPI0.)
pub(crate) fn cv_gate_init() {}

/// Linux: set a CV channel from a raw DAC code.
///
/// `code` is the same 16-bit DAC code the device backend writes, so an app
/// computing codes itself gets identical output on both backends. libdeluge also
/// offers a volts-based setter; deliberately not used here, because the SDK's
/// `cv_set` contract is raw codes and routing it through a float conversion
/// would quantise differently from device.
pub(crate) async fn cv_set(ch: u8, code: u16) {
    if let Err(e) = crate::linux::dev().cv_set_raw(ch as i32, code) {
        log::warn!("cv_set(ch {ch}) failed: {e}");
    }
}
pub(crate) fn gate_set(ch: u8, on: bool) {
    if let Err(e) = crate::linux::dev().gate_set(ch as i32, on) {
        log::warn!("gate_set(ch {ch}) failed: {e}");
    }
}

/// The clock out: libdeluge has no timer for it, so a task times it with `Timer`s (see `clock::soft`).
pub(crate) use crate::clock::soft::{
    clock_out_init, clock_out_pulse, clock_out_retime, clock_out_running, clock_out_start,
    clock_out_stop,
};

/// Received DIN-MIDI bytes not yet handed to the app, each with the stamp it arrived at.
///
/// libdeluge's MIDI reader thread blocks in `poll()` on the rawmidi descriptors and hands bytes over as they arrive;
/// they wait here, stamped on arrival, for the [`MidiLink`]. A `std::sync::Mutex`: the reader is another thread.
static MIDI_RX: std::sync::Mutex<std::collections::VecDeque<(u8, u32)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

/// Woken by libdeluge's MIDI reader thread when bytes land in [`MIDI_RX`].
static MIDI_WAKER: embassy_sync::waitqueue::AtomicWaker =
    embassy_sync::waitqueue::AtomicWaker::new();
static MIDI_PUMP_STARTED: AtomicBool = AtomicBool::new(false);

/// Linux: start libdeluge's MIDI reader thread. If it cannot start, the link reads the rawmidi device itself each
/// millisecond instead: MIDI keeps working, so this logs rather than panics.
pub(crate) fn midi_init() {
    if MIDI_PUMP_STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let cb = |bytes: &[u8]| {
        let stamp = crate::midi::now();
        let mut q = MIDI_RX.lock().unwrap_or_else(|e| e.into_inner());
        // Bound the queue so MIDI no task reads cannot grow it without limit. Drop the oldest bytes (a stream that far
        // behind is unrecoverable anyway), and log it so the loss is visible.
        const MAX_QUEUED: usize = 4096;
        if q.len() + bytes.len() > MAX_QUEUED {
            let drop_n = (q.len() + bytes.len()) - MAX_QUEUED;
            log::warn!("midi rx queue full — dropping {drop_n} oldest byte(s)");
            let n = drop_n.min(q.len());
            q.drain(..n);
        }
        q.extend(bytes.iter().map(|&b| (b, stamp)));
        drop(q);
        MIDI_WAKER.wake();
    };
    if let Err(e) = crate::linux::dev().midi_start(cb) {
        log::warn!("midi_start failed: {e} — falling back to polled reads");
        MIDI_PUMP_STARTED.store(false, Ordering::Relaxed);
    }
}

/// Bytes the link hands the rawmidi device between waits: once they are written (or a write comes up short, the
/// device being non-blocking with its output buffer full) the link reports no room, and the pump waits a millisecond
/// before the next 32. So a pump makes at most 32 writes, a syscall each, and the port's lock is not held through a
/// long queue.
const MIDI_TX_ROOM: usize = 32;

/// What is left of [`MIDI_TX_ROOM`] until the next wait.
static MIDI_TX_BUDGET: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(MIDI_TX_ROOM);

/// The DIN ports through libdeluge's rawmidi device. Its identity is `Some(0)`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MidiLink;

pub(crate) const MIDI_LINK: MidiLink = MidiLink;

impl deluge_midi::connection::Link for MidiLink {
    type Frame = u8;
    type Decoder = deluge_midi::DinDecoder;
    type Encoder = deluge_midi::DinEncoder;

    fn identity(&self) -> Option<u32> {
        Some(0)
    }

    fn decoder(&self) -> deluge_midi::DinDecoder {
        deluge_midi::DinDecoder::new()
    }

    fn encoder(&self) -> deluge_midi::DinEncoder {
        deluge_midi::DinEncoder::new()
    }

    fn try_recv(&mut self) -> Option<(u8, u32)> {
        let mut q = MIDI_RX.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(b) = q.pop_front() {
            return Some(b);
        }
        // Only read the device directly when the reader thread is NOT running: with it up, it is the rawmidi handle's
        // sole reader, and a second one here would split the stream between them.
        if MIDI_PUMP_STARTED.load(Ordering::Relaxed) {
            return None;
        }
        let mut buf = [0u8; 64];
        match crate::linux::dev().midi_read(&mut buf) {
            Ok(n) => {
                let stamp = crate::midi::now();
                q.extend(buf[..n].iter().map(|&b| (b, stamp)));
                q.pop_front()
            }
            Err(e) => {
                log::warn!("midi_read failed: {e}");
                None
            }
        }
    }

    fn free(&self) -> usize {
        MIDI_TX_BUDGET.load(Ordering::Relaxed)
    }

    fn send(&mut self, frame: u8) -> bool {
        if MIDI_TX_BUDGET.load(Ordering::Relaxed) == 0 {
            return false;
        }
        let written = match crate::linux::dev().midi_write(&[frame]) {
            Ok(n) => n == 1,
            Err(e) => {
                log::warn!("midi_write failed: {e}");
                false
            }
        };
        if written {
            MIDI_TX_BUDGET.fetch_sub(1, Ordering::Relaxed);
        } else {
            MIDI_TX_BUDGET.store(0, Ordering::Relaxed); // the device is full: wait before trying again
        }
        written
    }

    /// Parks on the reader thread's waker; polls each millisecond when it is not running.
    async fn wait_recv(&mut self) {
        if !MIDI_PUMP_STARTED.load(Ordering::Relaxed) {
            return embassy_time::Timer::after_millis(1).await;
        }
        core::future::poll_fn(|cx| {
            // Register before the check, so a byte landing in between still wakes this.
            MIDI_WAKER.register(cx.waker());
            if MIDI_RX.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                core::task::Poll::Pending
            } else {
                core::task::Poll::Ready(())
            }
        })
        .await
    }

    async fn wait_free(&mut self) {
        embassy_time::Timer::after_millis(1).await;
        MIDI_TX_BUDGET.store(MIDI_TX_ROOM, Ordering::Relaxed);
    }
}

// ── Trigger-clock input ───────────────────────────────────────────────────────
//
// The kernel exposes the clock-in pin as an input device ("Deluge Clock In"),
// so edges arrive through libdeluge's input stream as `EventKind::Clock` (`DELUGE_EV_CLOCK`)
// rather than needing an API of their own. `input_start_pump` routes them here
// instead of dropping them. Mirrors the device backend's `trigger_clock`
// statics, so the SDK-facing semantics are identical — only the edge source
// differs (evdev callback vs IRQ handler).

static CLOCK_COUNT: AtomicU32 = AtomicU32::new(0);
/// Embassy tick of the most recent edge; 0 = none seen yet (matching the device
/// backend's sentinel, where tick 0 is likewise treated as "no edge").
static CLOCK_LAST_TICKS: AtomicU64 = AtomicU64::new(0);
static CLOCK_WAKER: embassy_sync::waitqueue::AtomicWaker =
    embassy_sync::waitqueue::AtomicWaker::new();

/// Record one clock edge. Called from libdeluge's input thread.
fn clock_note_edge() {
    CLOCK_LAST_TICKS.store(Instant::now().as_ticks(), Ordering::Relaxed);
    CLOCK_COUNT.fetch_add(1, Ordering::Relaxed);
    CLOCK_WAKER.wake();
}

/// Linux: nothing to arm — the kernel owns the IRQ and the input pump is already
/// running (the runtime starts it at boot, before any app code).
pub(crate) fn clock_in_init() {}

pub(crate) async fn clock_in_wait_edge() -> u64 {
    // Sample the count first and compare rather than waiting for a "next" flag:
    // an edge landing between this load and the first poll must still satisfy
    // the wait, otherwise a fast clock can be missed entirely.
    let start = CLOCK_COUNT.load(Ordering::Relaxed);
    core::future::poll_fn(|cx| {
        CLOCK_WAKER.register(cx.waker());
        if CLOCK_COUNT.load(Ordering::Relaxed) != start {
            core::task::Poll::Ready(())
        } else {
            core::task::Poll::Pending
        }
    })
    .await;
    CLOCK_LAST_TICKS.load(Ordering::Relaxed)
}
pub(crate) fn clock_in_count() -> u32 {
    CLOCK_COUNT.load(Ordering::Relaxed)
}
pub(crate) fn clock_in_last_edge() -> Option<Instant> {
    match CLOCK_LAST_TICKS.load(Ordering::Relaxed) {
        0 => None,
        t => Some(Instant::from_ticks(t)),
    }
}

// `deluge_jack` discriminants (deluge/jacks.h), ordered to match
// `deluge_bsp::jacks::Jack` so both backends enumerate identically.
const JACK_HEADPHONE: u32 = 0;
const JACK_LINE_IN: u32 = 1;
const JACK_MIC: u32 = 2;
const JACK_LINE_OUT_L: u32 = 3;
const JACK_LINE_OUT_R: u32 = 4;

/// Read one jack-detect line, reporting "not inserted" if it cannot be read.
///
/// These are plain GPIO inputs with no interrupt, so every call samples the pin
/// — the same polling model as the device backend, just via the sound card's
/// read-only jack kcontrols instead of a direct register read.
///
/// A read failure returns `false` rather than propagating: the SDK's jack API is
/// infallible `-> bool` (set by the device backend, where a GPIO read cannot
/// fail), and "no jack detected" is the safe answer — for the speaker policy it
/// errs toward leaving the speaker enabled rather than silently muting it.
fn jack_inserted(jack: u32) -> bool {
    match crate::linux::dev().jack_inserted(jack) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("jack {jack} read failed: {e}");
            false
        }
    }
}

/// Linux: nothing to configure — the kernel owns the detect GPIOs and exports
/// them as card controls; libdeluge opened them when the handle was created.
pub(crate) fn jacks_init() {}
pub(crate) fn jacks_headphone() -> bool {
    jack_inserted(JACK_HEADPHONE)
}
pub(crate) fn jacks_line_in() -> bool {
    jack_inserted(JACK_LINE_IN)
}
pub(crate) fn jacks_mic() -> bool {
    jack_inserted(JACK_MIC)
}
pub(crate) fn jacks_line_out_left() -> bool {
    jack_inserted(JACK_LINE_OUT_L)
}
pub(crate) fn jacks_line_out_right() -> bool {
    jack_inserted(JACK_LINE_OUT_R)
}
/// Linux: request the on-board speaker amplifier on/off.
///
/// **Advisory here, authoritative on device.** On device the SDK drives the
/// amp GPIO directly, so `set_speaker(true)` energises it unconditionally. On
/// Linux the kernel owns the policy (`deluge-audio.c`: amp on = this request AND
/// no *output* jack inserted, re-evaluated by a poll), and this sets only the
/// request, via the card's "Speaker Playback Switch" — so with headphones
/// plugged in, `set_speaker(true)` leaves the speaker muted. The SDK does not
/// bypass the kernel's policy, which its other ALSA users rely on. Apps that
/// need the true state should read the jacks, which works on both backends.
pub(crate) fn jacks_set_speaker(on: bool) {
    if let Err(e) = crate::linux::dev().jacks_set_speaker(on) {
        log::warn!("jacks_set_speaker({on}) failed: {e}");
    }
}

/// Not on the linux backend yet.
pub(crate) struct SdCard;

pub(crate) async fn sd_mount() -> Result<SdCard, crate::sd::SdError> {
    unimplemented!("Sd is not on the linux backend yet")
}

impl SdCard {
    pub(crate) async fn read(
        &mut self,
        _name: &str,
        _buf: &mut [u8],
    ) -> Result<usize, crate::sd::FatError> {
        unimplemented!("Sd is not on the linux backend yet")
    }
    pub(crate) async fn write(
        &mut self,
        _name: &str,
        _data: &[u8],
    ) -> Result<(), crate::sd::FatError> {
        unimplemented!("Sd is not on the linux backend yet")
    }
    pub(crate) async fn open(&mut self, _name: &str) -> Result<SdFile<'_>, crate::sd::FatError> {
        unimplemented!("Sd is not on the linux backend yet")
    }
    pub(crate) async fn list(
        &mut self,
        _dir: &str,
        _f: &mut dyn FnMut(&crate::sd::DirEntry<'_>),
    ) -> Result<(), crate::sd::FatError> {
        unimplemented!("Sd is not on the linux backend yet")
    }
    pub(crate) async fn open_in(
        &mut self,
        _dir: &str,
        _name: &str,
    ) -> Result<SdFile<'_>, crate::sd::FatError> {
        unimplemented!("Sd is not on the linux backend yet")
    }
}

/// Not on the linux backend yet.
pub(crate) struct SdFile<'a>(core::marker::PhantomData<&'a mut SdCard>);

impl SdFile<'_> {
    pub(crate) fn len(&self) -> u32 {
        unimplemented!("Sd is not on the linux backend yet")
    }
    pub(crate) async fn read(&mut self, _buf: &mut [u8]) -> Result<usize, crate::sd::FatError> {
        unimplemented!("Sd is not on the linux backend yet")
    }
    pub(crate) async fn seek(&mut self, _offset: u32) -> Result<(), crate::sd::FatError> {
        unimplemented!("Sd is not on the linux backend yet")
    }
    pub(crate) async fn close(self) -> Result<(), crate::sd::FatError> {
        unimplemented!("Sd is not on the linux backend yet")
    }
}

static INPUT_PUMP_STARTED: AtomicBool = AtomicBool::new(false);

/// Linux: start `libdeluge`'s input delivery thread, mapping decoded events
/// into the SDK's [`crate::input::EVENTS`] queue. `spawner` is unused —
/// `libdeluge` owns the delivery thread, not the SDK's executor. Idempotent:
/// the runtime calls this unconditionally at startup, and `Deluge::input()`
/// may call it again — only the first call actually starts the thread.
pub(crate) fn input_start_pump(_spawner: Spawner) {
    if INPUT_PUMP_STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let cb = |ev: libdeluge::Event| {
        // Clock is not an `Event` variant — it feeds the
        // trigger-clock statics instead, which is how `clock_in_*` is served on
        // this backend (the kernel exposes the clock pin as an input device, so
        // edges arrive here rather than through an IRQ of our own).
        if ev.kind == libdeluge::EventKind::Clock {
            clock_note_edge();
            return;
        }
        let mapped = match ev.kind {
            libdeluge::EventKind::Pad => crate::input::Event::Pad {
                x: ev.x as u8,
                // Flip the row axis, as `pads_flush` does: libdeluge reports
                // pads top-origin (the kernel's `pad_id_to_coord`), while the
                // SDK's y=0 is the bottom row. Input and output must flip
                // together, or a pressed pad lights up its mirror image.
                y: (deluge_bsp::rgb::ROWS as isize - 1 - ev.y as isize)
                    .clamp(0, deluge_bsp::rgb::ROWS as isize - 1) as u8,
                pressed: ev.value != 0,
            },
            libdeluge::EventKind::Button => crate::input::Event::Button {
                id: ev.id,
                pressed: ev.value != 0,
            },
            libdeluge::EventKind::Encoder => crate::input::Event::Encoder {
                index: ev.id,
                delta: ev.value as i8,
            },
            _ => return,
        };
        let _ = crate::input::EVENTS.try_send(mapped);
    };
    if let Err(e) = crate::linux::dev().input_start(cb) {
        // No input device is non-fatal (e.g. running off-device or without
        // the input nodes present) — log and keep going.
        log::warn!("linux input_start failed: {e}");
    }
}

/// Linux has no USB-MIDI device function: `Deluge::usb_midi` gives a pair with no connection.
#[cfg(feature = "usb-midi")]
#[derive(Clone, Copy, Debug)]
pub(crate) struct UsbMidiLink;

#[cfg(feature = "usb-midi")]
pub(crate) const USB_MIDI_LINK: UsbMidiLink = UsbMidiLink;

#[cfg(feature = "usb-midi")]
impl deluge_midi::connection::Link for UsbMidiLink {
    type Frame = u8;
    type Decoder = deluge_midi::DinDecoder;
    type Encoder = deluge_midi::DinEncoder;

    fn identity(&self) -> Option<u32> {
        None
    }

    fn decoder(&self) -> deluge_midi::DinDecoder {
        deluge_midi::DinDecoder::new()
    }

    fn encoder(&self) -> deluge_midi::DinEncoder {
        deluge_midi::DinEncoder::new()
    }

    fn try_recv(&mut self) -> Option<(u8, u32)> {
        None
    }

    fn free(&self) -> usize {
        0
    }

    fn send(&mut self, _frame: u8) -> bool {
        false
    }

    async fn wait_recv(&mut self) {
        core::future::pending().await
    }

    async fn wait_free(&mut self) {
        core::future::pending().await
    }
}

#[cfg(feature = "usb-midi")]
pub(crate) type UsbMidiPort =
    crate::midi::Port<UsbMidiLink, deluge_midi::connection::EntryQueue<4, 16>, 4>;

#[cfg(feature = "usb-midi")]
pub(crate) const fn usb_midi_port() -> UsbMidiPort {
    crate::midi::Port::new(USB_MIDI_LINK, deluge_midi::connection::EntryQueue::new())
}
