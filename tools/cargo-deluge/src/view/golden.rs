//! The view's output over captures from the device, against reviewed goldens: `tests/fixtures/<name>.dcap` read
//! against `tests/fixtures/<name>.elf` (the image's sites, channels, build id and symbols, nothing else) gives
//! `tests/golden/<name>.jsonl`. `UPDATE_GOLDEN=1` writes the goldens instead.
//!
//! A golden holds what does not depend on the host's timing: the messages in order without `status`, each batch
//! row on a line of its own (how rows group into batches follows the host's ticks), and one range query's answer. Of
//! the image's sites it keeps how many there are and, a line each, the ones its rows and its fault name.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::cmd::{engine, headless};
use super::protocol::In;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests")
}

/// @p out's messages as a golden holds them.
fn normalize(out: &[u8]) -> String {
    let messages: Vec<Value> = String::from_utf8(out.to_vec())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // The sites named: an event row's second field, a span row's fourth, a fault's own.
    let mut named = std::collections::BTreeSet::new();
    for m in &messages {
        let rows = |kind: &str, at: usize| {
            m.get(kind)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(move |r| r[at].as_u64())
        };
        named.extend(rows("events", 1).chain(rows("spans", 3)));
        named.extend(m.get("site").and_then(Value::as_u64));
    }
    // A message goes out when the engine's clock ticks, so which messages share a tick, and how they interleave, is
    // the host's timing: each kind keeps its stream order in a section of its own, and a track, a row or the last
    // channel levels stand alone.
    let mut hellos = Vec::new();
    let mut sites = Vec::new();
    let mut tracks = std::collections::BTreeMap::new();
    let mut channels = None;
    let mut others = Vec::new();
    let mut rows: std::collections::BTreeMap<(u8, &str), Vec<Value>> = Default::default();
    for mut m in messages {
        match m["type"].as_str().unwrap() {
            "status" => {}
            "hello" => {
                // Where the test found the ELF, not what it is.
                m.as_object_mut().unwrap().remove("elf");
                hellos.push(m.to_string());
            }
            "sites" => {
                let all = m["sites"].as_array().unwrap();
                sites.push(json!({"sites": all.len()}).to_string());
                for site in all
                    .iter()
                    .filter(|s| named.contains(&s["id"].as_u64().unwrap()))
                {
                    sites.push(json!({"site": site}).to_string());
                }
            }
            "tracks" => {
                for t in m["tracks"].as_array().unwrap() {
                    tracks.insert(t["id"].as_u64().unwrap(), json!({"track": t}).to_string());
                }
            }
            "channels" => channels = Some(m.to_string()),
            "batch" => {
                // The range query's answer last: it is read from the capture, whenever the request is taken.
                let (order, tag) = if m.get("range").is_some() {
                    (2, "range")
                } else if m.get("postmortem").is_some() {
                    (1, "postmortem")
                } else {
                    (0, "live")
                };
                if let Some(r) = m.get("range") {
                    rows.entry((order, ""))
                        .or_default()
                        .push(json!({"batch": tag, "range": r}));
                }
                for kind in ["events", "spans", "samples", "drops"] {
                    for row in m[kind].as_array().unwrap() {
                        let line = json!({"batch": tag, kind: row});
                        let section = rows.entry((order, kind)).or_default();
                        // A span open across a tick is sent open, then again closed: it stands as it was last sent.
                        let same = |l: &&mut Value| {
                            kind == "spans" && l[kind][0] == row[0] && l[kind][1] == row[1]
                        };
                        match section.iter_mut().find(same) {
                            Some(earlier) => *earlier = line,
                            None => section.push(line),
                        }
                    }
                }
            }
            _ => others.push(m.to_string()),
        }
    }
    // Spans stand in the order they began: when one is sent, open or closed, is the host's timing.
    for ((_, kind), section) in &mut rows {
        if *kind == "spans" {
            section.sort_by_key(|l| (l["spans"][1].as_u64(), l["spans"][0].as_u64()));
        }
    }
    let lines: Vec<String> = hellos
        .into_iter()
        .chain(sites)
        .chain(tracks.into_values())
        .chain(channels)
        .chain(others)
        .chain(rows.into_values().flatten().map(|v| v.to_string()))
        .collect();
    lines.join("\n") + "\n"
}

/// Replays fixture @p name, then asks for device time [@p t0, @p t1) ns as a page would after drawing it, against
/// its golden.
fn golden(name: &str, t0: u64, t1: u64) -> Vec<Value> {
    let dir = fixtures();
    let fixture = dir.join(format!("fixtures/{name}.dcap"));
    let elf = dir.join(format!("fixtures/{name}.elf"));
    let (_tx, rx) = std::sync::mpsc::channel();
    let mut out = Vec::new();
    let args: Vec<String> = [
        "--open",
        fixture.to_str().unwrap(),
        "--elf",
        elf.to_str().unwrap(),
        "--headless",
    ]
    .map(String::from)
    .into();
    let (mut e, _server) = engine(&args).unwrap();
    headless(&mut e, &rx, &mut out).unwrap();
    let range: In = serde_json::from_value(json!({"type": "range", "t0": t0, "t1": t1})).unwrap();
    let answer = e.handle(range).unwrap().expect("a range answers");
    out.extend(serde_json::to_string(&answer).unwrap().bytes());
    out.push(b'\n');
    let got = normalize(&out);
    let path = dir.join(format!("golden/{name}.jsonl"));
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(
        got == want,
        "{name}: the output differs from {}; UPDATE_GOLDEN=1 rewrites it",
        path.display()
    );
    got.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The messages of @p golden whose `type` is @p kind.
fn of<'a>(golden: &'a [Value], kind: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
    golden.iter().filter(move |m| m["type"] == kind)
}

/// The rows of @p golden's batches of @p tag holding @p kind (`events`, `spans`, `samples`, `drops`).
fn rows<'a>(
    golden: &'a [Value],
    tag: &'a str,
    kind: &'a str,
) -> impl Iterator<Item = &'a Value> + 'a {
    golden
        .iter()
        .filter(move |m| m["batch"] == tag)
        .filter_map(move |m| m.get(kind))
}

/// Each track's name by id.
fn track_names(golden: &[Value]) -> std::collections::HashMap<u64, String> {
    golden
        .iter()
        .filter_map(|m| m.get("track"))
        .map(|t| {
            (
                t["id"].as_u64().unwrap(),
                t["name"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn audio_spans_pair_on_their_contexts_track() {
    let g = golden("audio-spans", 12_600_000_000, 12_610_000_000);
    let hello = of(&g, "hello").next().unwrap();
    assert_eq!(hello["transport"], "replay");
    assert_eq!(hello["live"], false);
    assert_eq!(hello["tick_hz"], 1_000_000);
    // The image names its channels, Rust-only ones too, before anything sets them.
    let channels = of(&g, "channels").last().unwrap()["channels"]
        .as_array()
        .unwrap();
    let named: Vec<&str> = channels
        .iter()
        .map(|c| c["channel"].as_str().unwrap())
        .collect();
    assert!(
        named.contains(&"tasks") && named.contains(&"bench"),
        "{named:?}"
    );
    assert!(!named.contains(&"(unnamed)"), "{named:?}");
    let names = track_names(&g);
    let spans: Vec<&Value> = rows(&g, "live", "spans").collect();
    assert!(spans.len() > 500, "{} spans", spans.len());
    for s in &spans {
        let (track, begin, end) = (
            s[0].as_u64().unwrap(),
            s[1].as_u64().unwrap(),
            s[2].as_u64(),
        );
        assert!(names.contains_key(&track), "span on unnamed track {track}");
        // A capture's spans have all ended: none is left open, none ends before it begins.
        assert!(end.is_some_and(|e| e >= begin), "{s}");
    }
    let range: Vec<&Value> = rows(&g, "range", "spans").collect();
    assert!(!range.is_empty());
    assert!(
        range
            .iter()
            .all(|s| s[1].as_u64() < Some(12_610_000_000) && s[2].as_u64() >= Some(12_600_000_000))
    );
}

#[test]
fn tasks_run_on_tracks_under_their_executors_and_none_runs_past_a_drop() {
    let g = golden("tasks-trace", 7_214_000_000, 7_218_000_000);
    let tracks: Vec<&Value> = g.iter().filter_map(|m| m.get("track")).collect();
    let by_id = |id: &Value| tracks.iter().find(|t| t["id"] == *id).unwrap();
    let tasks: Vec<&&Value> = tracks
        .iter()
        .filter(|t| t["name"].as_str().unwrap().starts_with("task "))
        .collect();
    assert!(tasks.len() >= 3, "{tasks:?}");
    for t in &tasks {
        let parent = by_id(&t["parent"]);
        assert!(
            ["EXECUTOR", "AUDIO_EXEC"].contains(&parent["name"].as_str().unwrap()),
            "{t} under {parent}"
        );
    }
    let drops: Vec<u64> = rows(&g, "live", "drops")
        .map(|d| d[0].as_u64().unwrap())
        .collect();
    assert_eq!(drops.len(), 1);
    // The drop ends whatever ran: no span begun before it runs past it, and none stays open. (This capture's drop
    // came with no span open; the batcher's tests close one at a drop.)
    let spans: Vec<&Value> = rows(&g, "live", "spans").collect();
    assert!(spans.iter().all(|s| s[2].is_u64()), "a span left open");
    let before: Vec<&&Value> = spans
        .iter()
        .filter(|s| s[1].as_u64() < Some(drops[0]))
        .collect();
    assert!(!before.is_empty());
    assert!(
        before.iter().all(|s| s[2].as_u64() <= Some(drops[0])),
        "a span runs past the drop"
    );
    assert!(rows(&g, "range", "drops").count() == 1);
}

#[test]
fn a_failed_check_carries_its_text_and_named_backtrace_and_the_rings_rest() {
    let g = golden("failed-check", 7_290_000_000, 7_320_000_000);
    let fault = of(&g, "fault").next().unwrap();
    assert_eq!(fault["text"], "TEST IMAGE forced check after 1000 runs");
    let functions: Vec<&str> = fault["backtrace"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["function"].as_str().unwrap_or("?"))
        .collect();
    assert_eq!(functions.first(), Some(&"deluge_contract_violated"));
    assert_eq!(functions.last(), Some(&"main"));
    assert!(functions.contains(&"deluge_app_service"), "{functions:?}");
    // The ring's rest is read once after the fault; its replay adds rows exactly when the read found bytes (this
    // capture's stream had carried everything, so its read is empty).
    let capture =
        super::dcap::Reader::open(&fixtures().join("fixtures/failed-check.dcap")).unwrap();
    let reads: Vec<usize> = capture
        .chunks()
        .filter_map(|c| match c {
            super::dcap::Chunk::Postmortem { bytes } => Some(bytes.len()),
            _ => None,
        })
        .collect();
    assert_eq!(reads.len(), 1);
    assert_eq!(rows(&g, "postmortem", "events").count() > 0, reads[0] > 0);
    assert!(rows(&g, "range", "events").any(|e| e[2].as_str().unwrap().contains("TEST IMAGE")));
}
