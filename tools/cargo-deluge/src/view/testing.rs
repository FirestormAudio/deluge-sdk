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

/// Copies the capture at @p input to @p output up to host time @p until_us: its header, then its chunks until the
/// first Frames chunk after that time, and any post-mortem read. A fixture keeps its start, where the stream's time
/// and the spans it ends begin.
pub(crate) fn trim(
    input: &std::path::Path,
    output: &std::path::Path,
    until_us: u64,
) -> io::Result<()> {
    let reader = dcap::Reader::open(input)?;
    let mut writer = dcap::Writer::create(std::fs::File::create(output)?, reader.header())?;
    let mut past = false;
    for chunk in reader.chunks() {
        past |= matches!(chunk, dcap::Chunk::Frames { host_us, .. } if *host_us > until_us);
        if !past || matches!(chunk, dcap::Chunk::Postmortem { .. }) {
            writer.chunk(chunk)?;
        }
    }
    writer.flush()
}

#[test]
fn a_trimmed_capture_keeps_its_start_and_its_postmortem_read() {
    let dir = scratch();
    let header = dcap::Header {
        build_id: vec![1, 2],
        elf_path: "x.elf".into(),
        elf_sha256: [0; 32],
        transport: "jlink-rtt".into(),
        wall_start_ms: 7,
        tick_hz: 1_000_000,
    };
    let path = dir.0.join("in.dcap");
    let mut w = dcap::Writer::create(std::fs::File::create(&path).unwrap(), &header).unwrap();
    w.frames(100, 0, &hb(1)).unwrap();
    w.frames(2_000_000, 1_000, &hb(2)).unwrap();
    w.chunk(&dcap::Chunk::Mark {
        device_ns: 2,
        label: "late".into(),
    })
    .unwrap();
    w.chunk(&dcap::Chunk::Postmortem { bytes: vec![9] })
        .unwrap();
    w.flush().unwrap();
    drop(w);
    let out = dir.0.join("out.dcap");
    trim(&path, &out, 1_000_000).unwrap();
    let r = dcap::Reader::open(&out).unwrap();
    assert_eq!(r.header(), &header);
    let kept: Vec<_> = r.chunks().cloned().collect();
    assert!(matches!(kept[0], dcap::Chunk::Index { .. }));
    assert_eq!(
        kept[1],
        dcap::Chunk::Frames {
            host_us: 100,
            bytes: hb(1)
        }
    );
    assert_eq!(kept[2], dcap::Chunk::Postmortem { bytes: vec![9] });
    assert_eq!(kept.len(), 3);
}

/// The fixture ELF for the capture at @p capture, from the image at @p image: of the image, what decoding the
/// capture reads, and nothing else. That is its build id, its site and channel records, the bytes Rust sites' files and
/// channels' levels are read from, and the symbols its tasks' and backtraces' addresses lie in: a golden decodes the
/// same against the fixture as against the image read without DWARF.
pub(crate) fn fixture_elf(
    image: &std::path::Path,
    capture: &std::path::Path,
    output: &std::path::Path,
) -> io::Result<()> {
    use std::collections::{BTreeMap, BTreeSet};

    use deluge_events_decode::stream::Event;
    use deluge_events_tool::elf::{SymbolKind, with_symbols};
    use deluge_events_tool::session::{Session, Step};

    let ctx = deluge_events_tool::load(image).map_err(io::Error::other)?;
    let elf = ctx.elf.clone().expect("a loaded image has its ELF");
    let (mut data, mut code) = (BTreeSet::new(), BTreeSet::new());
    // Bytes read by address: where each read starts, and its longest length.
    let mut reads: BTreeMap<u32, usize> = BTreeMap::new();
    let mut read = |at: u32, len: usize| {
        let longest = reads.entry(at).or_default();
        *longest = (*longest).max(len);
    };
    let mut session = Session::new(Some(ctx), Vec::new());
    for chunk in dcap::Reader::open(capture)?.chunks() {
        let (dcap::Chunk::Frames { bytes, .. } | dcap::Chunk::Postmortem { bytes }) = chunk else {
            continue;
        };
        session.feed(bytes, |step| {
            let Step::Event(_, _, event) = step else {
                return;
            };
            match event {
                Event::Task { executor, task, .. } => data.extend([executor, task]),
                // A return address is past its call, which is named by the byte before.
                Event::Backtrace { pcs, .. } => {
                    code.extend(pcs.iter().flat_map(|&pc| [pc, pc.saturating_sub(1)]));
                }
                Event::RustLog { file, file_len, .. } => read(file, file_len.into()),
                _ => {}
            }
        });
    }
    let channels = elf.section(".deluge.channels").unwrap_or(&[]);
    for record in channels.as_chunks::<8>().0 {
        read(
            u32::from_le_bytes([record[4], record[5], record[6], record[7]]),
            1,
        );
    }

    let mut sections: Vec<(&str, u32, u32, u32, &[u8])> = Vec::new();
    for name in [
        ".note.gnu.build-id",
        ".deluge.sites",
        ".deluge.channels",
        ".deluge.channel_names",
    ] {
        let header = elf.sections.iter().find(|s| s.name == name);
        if let (Some(h), Some(bytes)) = (header, elf.section(name)) {
            sections.push((name, h.kind, h.flags, h.addr, bytes));
        }
    }
    const PROGBITS: u32 = 1;
    const ALLOC: u32 = 2;
    for (&at, &len) in &reads {
        if let Some(bytes) = elf.read(at, len) {
            sections.push((".rodata", PROGBITS, ALLOC, at, bytes));
        }
    }
    let mut symbols = Vec::new();
    for (addresses, kind) in [(&data, SymbolKind::Data), (&code, SymbolKind::Function)] {
        for &at in addresses {
            if let Some(f) = elf.symbol_at(at, kind) {
                let symbol = (f.name, f.start, f.size, kind);
                if !symbols.contains(&symbol) {
                    symbols.push(symbol);
                }
            }
        }
    }
    std::fs::write(output, with_symbols(&sections, &symbols))
}

#[test]
fn a_fixture_elf_keeps_only_what_its_capture_reads() {
    use deluge_events::site::{TaskEvent, task_body};
    use deluge_events_tool::elf::{Elf, SymbolKind, build_id_note, with_symbols};

    let dir = scratch();
    let note = build_id_note(&[1; 20]);
    let mut channels = 0xe061_3999u32.to_le_bytes().to_vec();
    channels.extend(0x2000_1004u32.to_le_bytes());
    let image = dir.0.join("image.elf");
    std::fs::write(
        &image,
        with_symbols(
            &[
                (".note.gnu.build-id", 7, 2, 0x2000_0000, &note),
                (".deluge.channels", 1, 2, 0x2000_0100, &channels),
                (".deluge.channel_names", 1, 0, 0, b"\x05audio"),
                (".data", 1, 3, 0x2000_1000, &[9, 9, 9, 9, 3, 9, 9, 9]),
            ],
            &[
                ("pool", 0x2004_0000, 0x40, SymbolKind::Data),
                ("exec", 0x2004_0100, 0x20, SymbolKind::Data),
                ("unread", 0x2004_0200, 0x20, SymbolKind::Data),
                ("faulted", 0x0ff1, 0x20, SymbolKind::Function),
                ("elsewhere", 0x3001, 0x20, SymbolKind::Function),
            ],
        ),
    )
    .unwrap();
    let frames = [
        hb(1),
        framed(&task_body(TaskEvent::Begin, 0x2004_0100, 0x2004_0010), 5),
        panic_and_backtrace(),
    ]
    .concat();
    let fixture = dir.0.join("fixture.elf");
    fixture_elf(&image, &capture(&dir.0, &frames), &fixture).unwrap();

    let elf = Elf::parse(std::fs::read(&fixture).unwrap()).unwrap();
    assert_eq!(elf.build_id(), Some(vec![1; 20]));
    assert_eq!(elf.section(".deluge.channels"), Some(&channels[..]));
    assert_eq!(
        elf.section(".deluge.channel_names"),
        Some(&b"\x05audio"[..])
    );
    let name = |at, kind| elf.symbol_at(at, kind).map(|f| f.name);
    assert_eq!(name(0x2004_0010, SymbolKind::Data), Some("pool"));
    assert_eq!(name(0x2004_0100, SymbolKind::Data), Some("exec"));
    assert_eq!(name(0x0fff, SymbolKind::Function), Some("faulted"));
    assert_eq!(elf.symbol("unread"), None);
    assert_eq!(elf.symbol("elsewhere"), None);
    // The channel's level byte, and nothing around it.
    assert_eq!(elf.read(0x2000_1004, 1), Some(&[3][..]));
    assert_eq!(elf.read(0x2000_1000, 1), None);
}

/// Makes a fixture from a device capture and its image: `DCAP_IN=<capture> DCAP_UNTIL_S=<seconds> IMAGE=<elf>
/// FIXTURE=<dir>/<name> cargo test … make_fixture -- --ignored` writes `<name>.dcap` and `<name>.elf`.
#[test]
#[ignore = "makes a fixture from a device capture"]
fn make_fixture() {
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("set {n}"));
    let until: f64 = var("DCAP_UNTIL_S").parse().unwrap();
    let fixture = PathBuf::from(var("FIXTURE"));
    let dcap = fixture.with_extension("dcap");
    trim(var("DCAP_IN").as_ref(), &dcap, (until * 1e6) as u64).unwrap();
    fixture_elf(var("IMAGE").as_ref(), &dcap, &fixture.with_extension("elf")).unwrap();
}
