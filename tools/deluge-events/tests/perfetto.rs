//! The Perfetto writer's encoding of timeline items, read back with a minimal protobuf reader.

use deluge_events_tool::perfetto::Writer;
use deluge_events_tool::timeline::{Item, Sample, Track, TrackKind};

/// One field of a protobuf message: (field number, varint or fixed64 value, length-delimited bytes).
type Field = (u64, u64, Vec<u8>);

fn read_leb(b: &mut &[u8]) -> u64 {
    let mut v = 0u64;
    for i in 0.. {
        let byte = b[0];
        *b = &b[1..];
        v |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            break;
        }
    }
    v
}

fn fields(mut b: &[u8]) -> Vec<Field> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let key = read_leb(&mut b);
        match key & 7 {
            0 => out.push((key >> 3, read_leb(&mut b), vec![])),
            1 => {
                let (word, rest) = b.split_first_chunk::<8>().expect("a fixed64 holds 8 bytes");
                out.push((key >> 3, u64::from_le_bytes(*word), vec![]));
                b = rest;
            }
            2 => {
                let n = read_leb(&mut b) as usize;
                out.push((key >> 3, 0, b[..n].to_vec()));
                b = &b[n..];
            }
            w => panic!("wire type {w}"),
        }
    }
    out
}

fn get(message: &[Field], field: u64) -> Option<&Field> {
    message.iter().find(|f| f.0 == field)
}

fn packets(trace: &[u8]) -> Vec<Vec<Field>> {
    fields(trace)
        .into_iter()
        .inspect(|f| assert_eq!(f.0, 1, "a Trace holds only packets"))
        .map(|f| fields(&f.2))
        .collect()
}

/// Each track descriptor's (uuid, name, is a counter track).
fn tracks(packets: &[Vec<Field>]) -> Vec<(u64, String, bool)> {
    packets
        .iter()
        .filter_map(|p| get(p, 60))
        .map(|d| {
            let d = fields(&d.2);
            (
                get(&d, 1).unwrap().1,
                String::from_utf8(get(&d, 2).unwrap().2.clone()).unwrap(),
                get(&d, 8).is_some(),
            )
        })
        .collect()
}

/// Each track descriptor's (name, its parent's name).
fn parents(packets: &[Vec<Field>]) -> Vec<(String, Option<String>)> {
    let all = tracks(packets);
    let name_of = |uuid: u64| all.iter().find(|t| t.0 == uuid).map(|t| t.1.clone());
    packets
        .iter()
        .filter_map(|p| get(p, 60))
        .map(|d| {
            let d = fields(&d.2);
            (
                String::from_utf8(get(&d, 2).unwrap().2.clone()).unwrap(),
                get(&d, 5).and_then(|f| name_of(f.1)),
            )
        })
        .collect()
}

/// Each track event's (timestamp, type, track uuid, counter value).
fn events(packets: &[Vec<Field>]) -> Vec<(u64, u64, u64, Option<u64>)> {
    packets
        .iter()
        .filter_map(|p| {
            let ev = fields(&get(p, 11)?.2);
            Some((
                get(p, 8)?.1,
                get(&ev, 9)?.1,
                get(&ev, 11)?.1,
                get(&ev, 30).map(|f| f.1),
            ))
        })
        .collect()
}

fn track(id: u32, kind: TrackKind, name: &str, parent: Option<u32>) -> Item {
    Item::NewTrack(Track {
        id,
        kind,
        name: name.into(),
        parent,
        context: None,
    })
}

fn begin(track: u32, ts_ns: u64, name: &str) -> Item {
    Item::Begin {
        track,
        ts_ns,
        name: name.into(),
        site: None,
    }
}

#[test]
fn a_begin_and_end_are_a_slice_on_their_track() {
    let mut w = Writer::new();
    w.add(&track(0, TrackKind::Tier, "audio", None));
    w.add(&begin(0, 1_000, "block"));
    w.add(&Item::End {
        track: 0,
        ts_ns: 3_000,
    });
    let p = packets(&w.finish());
    let t = tracks(&p);
    assert_eq!(t, vec![(1, "audio".to_string(), false)]);
    assert_eq!(events(&p), vec![(1_000, 1, 1, None), (3_000, 2, 1, None)]);
}

#[test]
fn a_track_under_a_parent_is_described_under_it() {
    let mut w = Writer::new();
    w.add(&track(0, TrackKind::Executor, "AUDIO_EXEC", None));
    w.add(&track(1, TrackKind::Task, "task heartbeat_task", Some(0)));
    w.add(&track(
        2,
        TrackKind::Counter,
        "heartbeat_task wait us",
        None,
    ));
    let p = packets(&w.finish());
    assert_eq!(
        parents(&p),
        [
            ("AUDIO_EXEC".to_string(), None),
            (
                "task heartbeat_task".to_string(),
                Some("AUDIO_EXEC".to_string())
            ),
            ("heartbeat_task wait us".to_string(), None),
        ]
    );
    assert!(tracks(&p)[2].2, "the wait is a counter track");
}

#[test]
fn a_counter_sample_lands_on_its_own_counter_track() {
    let mut w = Writer::new();
    w.add(&track(0, TrackKind::Counter, "refill queue", None));
    w.add(&Item::Sample {
        track: 0,
        ts_ns: 5_000,
        value: Sample::Int(7),
    });
    w.add(&Item::Sample {
        track: 0,
        ts_ns: 6_000,
        value: Sample::Int(9),
    });
    let p = packets(&w.finish());
    assert_eq!(tracks(&p), vec![(1, "refill queue".to_string(), true)]);
    assert_eq!(
        events(&p),
        vec![(5_000, 4, 1, Some(7)), (6_000, 4, 1, Some(9))]
    );
}

#[test]
fn a_log_line_is_an_instant_on_the_log_track() {
    let mut w = Writer::new();
    w.add(&track(0, TrackKind::Log, "log", None));
    w.add(&Item::Instant {
        track: 0,
        ts_ns: 10,
        name: "STREAM-BENCH-DONE".into(),
        site: Some(16),
    });
    let p = packets(&w.finish());
    assert_eq!(tracks(&p)[0].1, "log");
    assert_eq!(events(&p)[0].1, 3);
}

#[test]
fn slice_names_are_interned_once_and_the_first_packet_clears_state() {
    let mut w = Writer::new();
    w.add(&track(0, TrackKind::Tier, "interaction", None));
    for t in 0..3 {
        w.add(&begin(0, t * 10, "ui frame"));
        w.add(&Item::End {
            track: 0,
            ts_ns: t * 10 + 5,
        });
    }
    let p = packets(&w.finish());
    let interned: Vec<_> = p.iter().filter_map(|pk| get(pk, 12)).collect();
    assert_eq!(interned.len(), 1);
    let name = fields(&get(&fields(&interned[0].2), 2).unwrap().2);
    assert_eq!(get(&name, 2).unwrap().2, b"ui frame");
    assert_eq!(get(&p[0], 13).unwrap().1, 3);
    assert!(p[1..].iter().all(|pk| get(pk, 13).unwrap().1 == 2));
    assert!(p.iter().all(|pk| get(pk, 10).unwrap().1 == 1));
}

#[test]
fn a_double_sample_is_a_double_counter_value() {
    let mut w = Writer::new();
    w.add(&track(0, TrackKind::Counter, "gain", None));
    w.add(&track(1, TrackKind::Counter, "depth", None));
    w.add(&Item::Sample {
        track: 0,
        ts_ns: 1_000,
        value: Sample::Double(-0.5),
    });
    w.add(&Item::Sample {
        track: 1,
        ts_ns: 2_000,
        value: Sample::Int(-3),
    });
    let p = packets(&w.finish());
    let values: Vec<(Option<u64>, Option<u64>)> = p
        .iter()
        .filter_map(|p| {
            let ev = fields(&get(p, 11)?.2);
            Some((get(&ev, 30).map(|f| f.1), get(&ev, 44).map(|f| f.1)))
        })
        .collect();
    assert_eq!(
        values,
        [
            (None, Some((-0.5f64).to_bits())),
            (Some((-3i64) as u64), None)
        ]
    );
}
