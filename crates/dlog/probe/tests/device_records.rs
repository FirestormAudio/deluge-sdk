//! The probe's device records: built for armv7a-none-eabihf, its objects' `.deluge.sites`, `.deluge.channels`,
//! `.deluge.channel_names` and `.deluge.stats` hold what the macros promise. Each log site's record is the format's
//! site header, its argument type codes in order, its channel and format, and its location tail (file at a 2-byte
//! boundary, line at a 4-byte one); a span's and a stat's records are trace sites of their kinds; a stat's accumulator
//! is an empty 32-byte `DelugeStat` in `.deluge.stats`; the channel's record holds the FNV-1a hash of its name, and its
//! name record its name. Built below the trace floor, no stat keeps a record.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use deluge_events::site_record::{HAS_LOCATION, HEADER_SIZE, KIND_LOG, KIND_SPAN, KIND_STAT};
use object::read::archive::ArchiveFile;
use object::{Object, ObjectSection};

const TARGET: &str = "armv7a-none-eabihf";
/// A `DelugeStat` on the 32-bit device: site and level pointers, four u32 words, a u64 sum.
const DEVICE_STAT_SIZE: usize = 4 + 4 + 4 * 4 + 8;

#[derive(Default)]
struct Sections {
    sites: Vec<u8>,
    channels: Vec<u8>,
    names: Vec<u8>,
    stats: Vec<u8>,
}

/// Builds the probe for the device with @p args, in a target directory of its own inside the workspace's (the outer
/// test build holds that one's lock); its objects' three sections, each concatenated.
fn probe(args: &[&str]) -> Sections {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let target = dir
        .join("../target/device-records")
        .join(if args.is_empty() {
            "default"
        } else {
            "below-trace"
        });
    let out = Command::new(env!("CARGO"))
        .current_dir(dir)
        .args([
            "build",
            "-p",
            "dlog-probe",
            "--lib",
            "--target",
            TARGET,
            "--message-format=json",
            "--target-dir",
        ])
        .arg(&target)
        .args(args)
        .output()
        .expect("cargo runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rlib: PathBuf = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| {
            l.contains("\"reason\":\"compiler-artifact\"") && l.contains("\"name\":\"dlog_probe\"")
        })
        .flat_map(|l| {
            l.split('"')
                .filter(|s| s.ends_with(".rlib"))
                .map(PathBuf::from)
                .collect::<Vec<_>>()
        })
        .next()
        .expect("the probe's rlib");
    let data = std::fs::read(rlib).unwrap();
    let mut s = Sections::default();
    for member in ArchiveFile::parse(&*data).unwrap().members() {
        let member = member.unwrap();
        if !member.name().ends_with(b".o") {
            continue;
        }
        let obj = object::File::parse(member.data(&*data).unwrap()).unwrap();
        for (name, into) in [
            (".deluge.sites", &mut s.sites),
            (".deluge.channels", &mut s.channels),
            (".deluge.channel_names", &mut s.names),
            (".deluge.stats", &mut s.stats),
        ] {
            if let Some(sec) = obj.section_by_name(name) {
                into.extend_from_slice(sec.data().unwrap());
            }
        }
    }
    s
}

/// The probe at its default, the trace floor: built once for the tests that read it.
fn traced() -> &'static Sections {
    static S: OnceLock<Sections> = OnceLock::new();
    S.get_or_init(|| probe(&[]))
}

#[derive(Debug)]
struct Record {
    kind: u8,
    level: u8,
    codes: Vec<u8>,
    channel: String,
    format: String,
    file: Option<String>,
    line: Option<u32>,
}

/// The records from offset 0 (an object's section; a linked image's start at 16).
fn records(sec: &[u8]) -> Vec<Record> {
    let u16_at = |p: usize| usize::from(u16::from_le_bytes([sec[p], sec[p + 1]]));
    let text = |a: usize, b: usize| String::from_utf8(sec[a..b].to_vec()).unwrap();
    let mut out = vec![];
    let mut at = 0;
    while at + HEADER_SIZE <= sec.len() {
        let (kind, level, n, cl) = (
            sec[at + 4],
            sec[at + 5],
            usize::from(sec[at + 6]),
            usize::from(sec[at + 7]),
        );
        let (fl, flags) = (u16_at(at + 8), u16_at(at + 10) as u16);
        let p = at + HEADER_SIZE;
        let mut r = Record {
            kind,
            level,
            codes: sec[p..p + n].to_vec(),
            channel: text(p + n, p + n + cl),
            format: text(p + n + cl, p + n + cl + fl),
            file: None,
            line: None,
        };
        let mut end = p + n + cl + fl;
        if flags & HAS_LOCATION != 0 {
            end = (end + 1) & !1;
            let file_len = u16_at(end);
            r.file = Some(text(end + 2, end + 2 + file_len));
            end = (end + 2 + file_len + 3) & !3;
            r.line = Some(u32::from_le_bytes(sec[end..end + 4].try_into().unwrap()));
            end += 4;
        }
        out.push(r);
        at = (end + 3) & !3;
    }
    out
}

#[test]
fn each_site_writes_its_record_with_its_types_in_order() {
    let mut recs = records(&traced().sites);
    recs.sort_by_key(|r| r.line);
    assert_eq!(
        recs.iter().map(|r| (r.kind, r.level)).collect::<Vec<_>>(),
        [(KIND_LOG, 2), (KIND_LOG, 3), (KIND_SPAN, 0), (KIND_STAT, 0)]
    );
    assert_eq!(
        recs.iter().map(|r| r.codes.clone()).collect::<Vec<_>>(),
        [vec![3, 6], vec![6, 3, 12], vec![6], vec![3, 3, 3, 4]]
    );
    assert!(recs.iter().all(|r| r.channel == "probe"), "{recs:?}");
    assert_eq!(
        recs.iter().map(|r| r.format.as_str()).collect::<Vec<_>>(),
        ["a={} b={}", "b={} a={count} s={}", "sum {}", "sum"]
    );
}

#[test]
fn each_record_carries_its_file_and_line() {
    let source =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs")).unwrap();
    let lines: Vec<u32> = source
        .lines()
        .enumerate()
        .filter(|(_, t)| t.contains("dlog::") && t.contains("!("))
        .map(|(i, _)| i as u32 + 1)
        .collect();
    let recs = records(&traced().sites);
    let mut got: Vec<u32> = recs.iter().map(|r| r.line.expect("a location")).collect();
    got.sort_unstable();
    assert_eq!(got, lines[lines.len() - 4..]);
    for r in &recs {
        let file = r.file.as_deref().unwrap();
        assert!(file.ends_with("probe/src/lib.rs"), "{file}");
        assert!(
            !file.starts_with('/'),
            "the build names files relative to the workspace: {file}"
        );
    }
}

#[test]
fn a_stat_is_an_empty_device_stat_record_in_its_section() {
    let stats = &traced().stats;
    assert_eq!(stats.len(), DEVICE_STAT_SIZE);
    let u32_at = |p: usize| u32::from_le_bytes(stats[p..p + 4].try_into().unwrap());
    let sum = u64::from_le_bytes(stats[24..32].try_into().unwrap());
    assert_eq!(
        (u32_at(8), u32_at(12), u32_at(16), sum),
        (0, 0xffff_ffff, 0, 0)
    );
}

#[test]
fn the_channel_record_holds_its_names_hash() {
    let channels = &traced().channels;
    assert_eq!(channels.len(), 8);
    assert_eq!(
        u32::from_le_bytes(channels[..4].try_into().unwrap()),
        deluge_events::channel_hash(b"probe")
    );
}

#[test]
fn the_channel_names_itself_in_an_unloaded_record() {
    let names: Vec<&[u8]> = deluge_events::channel::channel_names(&traced().names).collect();
    assert_eq!(names, [b"probe".as_slice()]);
}

#[test]
fn below_the_trace_floor_a_stat_site_keeps_no_record() {
    // The probe's `trace` feature off: dlog at its device default, the debug floor.
    assert!(probe(&["--no-default-features"]).stats.is_empty());
}
