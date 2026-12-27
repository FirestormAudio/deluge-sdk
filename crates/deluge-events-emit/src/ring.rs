//! The device's ring: up 0 of the emitter's RTT block, written with IRQ and FIQ masked so a frame is never split by
//! another context's.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use deluge_events::site::heartbeat_body;

use crate::mask::Masked;
use crate::rtt::{self, EVENTS};
use crate::writer::Writer;

struct Shared(UnsafeCell<Writer>);

// SAFETY: the writer is touched only inside `with_writer`, with IRQ and FIQ masked, on the one core.
unsafe impl Sync for Shared {}

static WRITER: Shared = Shared(UnsafeCell::new(Writer::new()));

/// Set while a context is inside `with_writer`. Interrupts are masked there, so the one way in while it is set is a
/// panic raised inside, whose report must not take the ring a second time.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Runs @p f on the writer with interrupts masked; None, without running it, when the ring is already held.
fn with_writer<R>(f: impl FnOnce(&mut Writer) -> R) -> Option<R> {
    let _masked = Masked::new();
    if BUSY.swap(true, Ordering::Relaxed) {
        return None;
    }
    // SAFETY: interrupts are masked and BUSY was clear, so nothing else holds the writer.
    let r = f(unsafe { &mut *WRITER.0.get() });
    BUSY.store(false, Ordering::Relaxed);
    Some(r)
}

/// The stream's clock: embassy-time's monotonic count, which runs while the core sleeps, as the cycle counter does
/// not. Read inside the mask, the time is the frame's own.
fn clock() -> u64 {
    embassy_time::Instant::now().as_ticks()
}

fn write(writer: &mut Writer, now: impl FnOnce() -> u64, body: &[u8]) -> bool {
    let up = rtt::block().map(|b| &b.up[EVENTS]);
    writer.emit(now, body, &mut |frame| {
        up.is_some_and(|u| u.write_whole(frame))
    })
}

/// The MMU is on and embassy-time runs: from now on frames are written. Starts the stream with a heartbeat and the
/// interrupt slots' names.
pub fn ready() {
    let _ = with_writer(Writer::set_ready);
    heartbeat();
    crate::irq::announce();
}

/// Writes one event frame, @p body being `[site LEB128][payload]`. A panic raised while the ring is held loses its
/// frame.
pub fn emit(body: &[u8]) {
    let _ = with_writer(|w| write(w, clock, body));
}

/// As [`emit`]; whether the frame was written.
pub fn emit_written(body: &[u8]) -> bool {
    with_writer(|w| write(w, clock, body)).unwrap_or(false)
}

/// Moves the whole frames in the ring into @p out and frees their room; the bytes moved. 0 when the ring is empty,
/// held (a panic report inside it), or not set up. A probe moves the same read offset, so the two readers must not
/// overlap: either may skip or repeat the other's frames, and a frame boundary is no longer certain.
pub fn drain(out: &mut [u8]) -> usize {
    with_writer(|_| {
        let Some(up) = rtt::block().map(|b| &b.up[EVENTS]) else {
            return 0;
        };
        let Some((bytes, write, read)) = up.ring() else {
            return 0;
        };
        let (n, read) = crate::drain::take(bytes, write, read, out);
        up.read.store(read, Ordering::Release);
        n
    })
    .unwrap_or(0)
}

/// The stream's 64-bit tick count, at embassy-time's TICK_HZ.
pub fn now() -> u64 {
    clock()
}

/// Writes the heartbeat: build id, tick rate, the 64-bit tick count and the drop total. Its reader re-anchors its
/// clock on it and checks it has the right ELF.
pub fn heartbeat() {
    let _ = with_writer(|w| {
        let ticks = clock();
        let mut body = [0u8; 64];
        let n = heartbeat_body(
            &mut body,
            crate::build_id(),
            embassy_time::TICK_HZ as u32,
            ticks,
            w.total_drops(),
        );
        let _ = write(w, || ticks, &body[..n]);
    });
}
