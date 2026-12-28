//! The view's WebSocket messages: what the command sends the page (`Out`) and what the page asks (`In`), as JSON
//! objects tagged by `type`. The command decodes; the page draws what it is sent and never formats a frame.

use deluge_events_tool::timeline::TrackKind;
use serde::{Deserialize, Serialize};

use super::source::Transport;

#[derive(Serialize, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Out {
    /// The session: the image, how it is read, and whether it is live or a capture played back.
    Hello {
        build_id: String,
        elf: String,
        /// The ELF decoding the stream has the stream's build id.
        elf_matches: bool,
        transport: Transport,
        live: bool,
        tick_hz: u32,
        capture_start_ms: u64,
    },
    /// Every site the image has, once per image.
    Sites {
        sites: Vec<SiteInfo>,
    },
    /// Tracks as they first appear.
    Tracks {
        tracks: Vec<TrackInfo>,
    },
    /// Each channel's level on the device.
    Channels {
        channels: Vec<ChannelLevel>,
    },
    Batch(Batch),
    Fault(Fault),
    /// A request the command could not carry out.
    Error {
        message: String,
    },
    /// The link's health, about once a second.
    Status {
        bytes_per_s: u64,
        frames_per_s: u64,
        drops: u64,
        capture_bytes: u64,
        link: String,
        /// The newest device time seen, in ns; none before the first frame.
        now_ns: Option<u64>,
        /// The image's first device time the command saw, in ns: the capture holds nothing before it.
        first_ns: Option<u64>,
        /// What the ring still held after a fault, once the command has halted the core and read it.
        #[serde(skip_serializing_if = "Option::is_none")]
        postmortem: Option<PostmortemRead>,
    },
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub(crate) struct SiteInfo {
    pub id: u64,
    pub kind: &'static str,
    pub channel: String,
    pub level: &'static str,
    /// The event the format names (its first word in capitals), which tools find it by.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub format: String,
    pub fields: Vec<FieldInfo>,
    pub file: Option<String>,
    pub line: Option<u32>,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub(crate) struct FieldInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub(crate) struct TrackInfo {
    pub id: u32,
    pub kind: TrackKind,
    pub name: String,
    pub parent: Option<u32>,
    /// Where the page draws it among the tracks, from the top.
    pub order: u32,
    /// The stream context whose spans the track holds (the tiers 0–2, an interrupt's slot); none for an executor's,
    /// a task's, a counter's or the log's.
    pub context: Option<u8>,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub(crate) struct ChannelLevel {
    pub channel: String,
    /// The channel's FNV-1a hash in hex, as a level command names it.
    pub hash: String,
    pub level: String,
}

/// An event row: `[t_ns, site, text, fields]`. A log frame names no context, so a row carries none; spans name
/// theirs, and their tracks say which.
pub(crate) type EventRow = (u64, Option<u64>, String, serde_json::Value);
/// A span row: `[track, t_begin, t_end or null while open, site, text]`.
pub(crate) type SpanRow = (u32, u64, Option<u64>, Option<u64>, String);

/// Arrays rather than objects per row: a busy stream sends thousands a second.
#[derive(Serialize, Default, Debug, Clone, PartialEq)]
pub(crate) struct Batch {
    pub events: Vec<EventRow>,
    pub spans: Vec<SpanRow>,
    /// `[track, t_ns, value]`
    pub samples: Vec<(u32, u64, f64)>,
    /// `[t_ns, frames lost]`
    pub drops: Vec<(u64, u32)>,
    /// `[t_ns, label]`: marks put in the capture, each also a line among the events.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<(u64, String)>,
    /// The time range a range query asked for, when this batch answers one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
}

impl Batch {
    pub(crate) fn is_empty(&self) -> bool {
        self.events.is_empty()
            && self.spans.is_empty()
            && self.samples.is_empty()
            && self.drops.is_empty()
            && self.marks.is_empty()
    }
}

/// The rows read from the halted core after a fault: the first one's time (none when the ring held nothing the stream
/// had not brought already) and how many log lines there were.
#[derive(Serialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PostmortemRead {
    pub from_ns: Option<u64>,
    pub events: u64,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub t0: u64,
    pub t1: u64,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub(crate) struct Fault {
    pub t_ns: u64,
    pub site: Option<u64>,
    pub text: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    /// A contract's E-code, from its message.
    pub ecode: Option<String>,
    pub build_id: String,
    pub backtrace: Vec<Frame>,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub(crate) struct Frame {
    pub addr: String,
    pub function: Option<String>,
    pub file: Option<String>,
    pub line: Option<u32>,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum In {
    SetLevel { channel: String, level: String },
    Range { t0: u64, t1: u64 },
    Record { action: RecordAction },
    Mark { label: String },
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RecordAction {
    Start,
    Stop,
    Split,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_row_is_time_site_text_and_fields() {
        let b = Batch {
            events: vec![(
                5,
                Some(16),
                "OPEN a".into(),
                serde_json::json!({"path": "a"}),
            )],
            ..Batch::default()
        };
        let v = serde_json::to_value(Out::Batch(b)).unwrap();
        assert_eq!(
            v["events"][0],
            serde_json::json!([5, 16, "OPEN a", {"path": "a"}])
        );
    }

    #[test]
    fn status_carries_the_newest_device_time() {
        let v = serde_json::to_value(Out::Status {
            bytes_per_s: 0,
            frames_per_s: 0,
            drops: 0,
            capture_bytes: 0,
            link: "up".into(),
            now_ns: Some(7),
            postmortem: None,
            first_ns: None,
        })
        .unwrap();
        assert_eq!(v["now_ns"], 7);
    }

    #[test]
    fn messages_serialize_with_their_type_tag() {
        let s = serde_json::to_string(&Out::Status {
            bytes_per_s: 1,
            frames_per_s: 2,
            drops: 0,
            capture_bytes: 3,
            link: "up".into(),
            now_ns: None,
            postmortem: None,
            first_ns: None,
        })
        .unwrap();
        assert!(s.starts_with(r#"{"type":"status""#), "{s}");
        let i: In =
            serde_json::from_str(r#"{"type":"set_level","channel":"storage","level":"trace"}"#)
                .unwrap();
        assert_eq!(
            i,
            In::SetLevel {
                channel: "storage".into(),
                level: "trace".into()
            }
        );
        let i: In = serde_json::from_str(r#"{"type":"record","action":"split"}"#).unwrap();
        assert_eq!(
            i,
            In::Record {
                action: RecordAction::Split
            }
        );
    }

    #[test]
    fn a_batch_is_rows_of_arrays_and_leaves_out_what_it_does_not_answer() {
        let b = Batch {
            spans: vec![(3, 10, None, Some(16), "render".into())],
            drops: vec![(12, 7)],
            ..Batch::default()
        };
        let s = serde_json::to_string(&Out::Batch(b)).unwrap();
        assert_eq!(
            s,
            r#"{"type":"batch","events":[],"spans":[[3,10,null,16,"render"]],"samples":[],"drops":[[12,7]]}"#
        );
    }

    #[test]
    fn hello_names_its_transport_as_the_header_does() {
        let s = serde_json::to_string(&Out::Hello {
            build_id: "ab".into(),
            elf: "x.elf".into(),
            elf_matches: true,
            transport: Transport::JlinkRtt,
            live: true,
            tick_hz: 1_000_000,
            capture_start_ms: 5,
        })
        .unwrap();
        assert!(s.contains(r#""transport":"jlink-rtt""#), "{s}");
    }
}
