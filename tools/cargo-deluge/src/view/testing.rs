//! Streams and sources for the view's tests.

use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use deluge_events::frame::{MAX_FRAME, frame};
use deluge_events::site::{BACKTRACE, DROP, PANIC, RECORD, RUST_LOG, heartbeat_body};
use deluge_events::site_record::KIND_SPAN;

use super::dcap;
use super::source::{Read, Source, Transport};

/// The levels a scripted source was asked to set, by channel hash.
pub(crate) type Levels = Arc<Mutex<Vec<(u32, u8)>>>;

/// A source that yields the given reads, then `Ended` (or, live, `Idle` for ever); the levels it is asked to set go to
/// the shared list.
pub(crate) struct Script {
    reads: VecDeque<Read>,
    levels: Levels,
    live: bool,
}

impl Script {
    pub(crate) fn new(reads: Vec<Read>, levels: Levels) -> Self {
        Self {
            reads: reads.into(),
            levels,
            live: false,
        }
    }

    pub(crate) fn live(reads: Vec<Read>, levels: Levels) -> Self {
        Self {
            reads: reads.into(),
            levels,
            live: true,
        }
    }
}

impl Source for Script {
    fn transport(&self) -> Transport {
        Transport::JlinkRtt
    }

    fn read(&mut self) -> io::Result<Read> {
        Ok(match self.reads.pop_front() {
            Some(r) => r,
            None if self.live => {
                std::thread::sleep(Duration::from_millis(5));
                Read::Idle
            }
            None => Read::Ended,
        })
    }

    /// Records the command and answers it as the device does.
    fn set_level(&mut self, hash: u32, level: u8) -> io::Result<()> {
        self.levels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((hash, level));
        let answer = format!("CHANNEL-LEVEL hash={hash:08x} level={level} records=1");
        self.reads.push_back(Read::Frames(rust_log(&answer)));
        Ok(())
    }
}

pub(crate) fn framed(body: &[u8], delta: u64) -> Vec<u8> {
    let mut out = [0u8; MAX_FRAME];
    let n = frame(body, delta, &mut out).expect("a test frame fits");
    out[..n].to_vec()
}

/// A heartbeat naming build id `[n; 20]` at 1 MHz, at device time 0, and the inline record of span site 16
/// (`audio`, `render`), as a stream with no ELF carries it.
pub(crate) fn hb(n: u8) -> Vec<u8> {
    let mut body = [0u8; 64];
    let len = heartbeat_body(&mut body, &[n; 20], 1_000_000, 0, 0);
    let mut s = framed(&body[..len], 0);
    let mut record = vec![RECORD, 16, KIND_SPAN, 2, 0, 5];
    record.extend(b"audio");
    record.extend(6u16.to_le_bytes());
    record.extend(b"render");
    s.extend(framed(&record, 0));
    s
}

/// Site 16's begin at device µs @p begin and end at @p end, on context 2, after a stream left at @p after µs.
pub(crate) fn span_frames_after(after: u64, begin: u64, end: u64) -> Vec<u8> {
    [
        framed(&[16, 2], begin - after),
        framed(&[16, 0x82], end - begin),
    ]
    .concat()
}

pub(crate) fn span_frames(begin: u64, end: u64) -> Vec<u8> {
    span_frames_after(0, begin, end)
}

/// A `log` record at info on target `deluge::log`, as the emitter's `log` backend writes it.
pub(crate) fn rust_log(message: &str) -> Vec<u8> {
    let target = b"deluge::log";
    let mut body = vec![RUST_LOG, 2, target.len() as u8];
    body.extend(target);
    body.extend(0u32.to_le_bytes());
    body.extend(0u16.to_le_bytes());
    body.extend(0u32.to_le_bytes());
    body.push(message.len() as u8);
    body.extend(message.as_bytes());
    framed(&body, 1)
}

pub(crate) fn panic_and_backtrace() -> Vec<u8> {
    let mut panic = vec![PANIC, 4];
    panic.extend(b"boom");
    let mut bt = vec![BACKTRACE, 0, 2];
    bt.extend(0x1000u32.to_le_bytes());
    bt.extend(0x2004u32.to_le_bytes());
    [framed(&panic, 10), framed(&bt, 0)].concat()
}

/// A stream with two spans, a third begun and then cut off by a drop at 5 ms.
pub(crate) fn spans_and_a_drop() -> Vec<u8> {
    let mut s = [
        hb(1),
        span_frames(1_000, 1_500),
        span_frames_after(1_500, 2_000, 2_500),
    ]
    .concat();
    s.extend(framed(&[16, 2], 500));
    let mut drop = vec![DROP];
    drop.extend(7u32.to_le_bytes());
    drop.push(0);
    s.extend(framed(&drop, 2_000));
    s
}

/// A directory removed when dropped.
pub(crate) struct Scratch(pub PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn scratch() -> Scratch {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("cargo-deluge-view-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    Scratch(dir)
}

/// A capture of @p frames in @p dir, as the view writes one with no ELF; its path.
pub(crate) fn capture(dir: &std::path::Path, frames: &[u8]) -> PathBuf {
    let header = dcap::Header {
        build_id: vec![1; 20],
        elf_path: String::new(),
        elf_sha256: [0; 32],
        transport: "jlink-rtt".into(),
        wall_start_ms: 0,
        tick_hz: 1_000_000,
    };
    let path = dir.join("fixture.dcap");
    let mut w = dcap::Writer::create(std::fs::File::create(&path).unwrap(), &header).unwrap();
    w.frames(0, 0, frames).unwrap();
    w.flush().unwrap();
    path
}
