//! A Perfetto trace (`protos/perfetto/trace/trace.proto`), written by hand: the TracePacket subset a capture needs.
//! Track descriptors, slices, counters, instants and interned slice names, all on one packet sequence.

use std::collections::HashMap;

use crate::timeline::{Item, Sample, TrackKind};

/// The one packet sequence's id.
const SEQUENCE: u64 = 1;

// TracePacket fields.
const PACKET: u64 = 1;
const TIMESTAMP: u64 = 8;
const SEQUENCE_ID: u64 = 10;
const TRACK_EVENT: u64 = 11;
const INTERNED_DATA: u64 = 12;
const SEQUENCE_FLAGS: u64 = 13;
const TRACK_DESCRIPTOR: u64 = 60;
// sequence_flags values.
const INCREMENTAL_STATE_CLEARED: u64 = 1;
const NEEDS_INCREMENTAL_STATE: u64 = 2;
// TrackDescriptor fields.
const UUID: u64 = 1;
const NAME: u64 = 2;
const PARENT_UUID: u64 = 5;
const COUNTER: u64 = 8;
// TrackEvent fields and types.
const TYPE: u64 = 9;
const NAME_IID: u64 = 10;
const TRACK_UUID: u64 = 11;
const COUNTER_VALUE: u64 = 30;
const DOUBLE_COUNTER_VALUE: u64 = 44;
const SLICE_BEGIN: u64 = 1;
const SLICE_END: u64 = 2;
const INSTANT: u64 = 3;
const COUNTER_SAMPLE: u64 = 4;
// InternedData and EventName fields.
const EVENT_NAMES: u64 = 2;
const IID: u64 = 1;

fn put_leb(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn varint(out: &mut Vec<u8>, field: u64, v: u64) {
    put_leb(out, field << 3);
    put_leb(out, v);
}

fn fixed64(out: &mut Vec<u8>, field: u64, v: u64) {
    put_leb(out, (field << 3) | 1);
    out.extend_from_slice(&v.to_le_bytes());
}

fn bytes(out: &mut Vec<u8>, field: u64, b: &[u8]) {
    put_leb(out, (field << 3) | 2);
    put_leb(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// One trace, built in memory from timeline items; `finish` gives its bytes.
#[derive(Default)]
pub struct Writer {
    out: Vec<u8>,
    /// Each timeline track's uuid.
    uuid_of: HashMap<u32, u64>,
    names: HashMap<String, u64>,
    started: bool,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Encodes @p item: a new track as its descriptor (under its parent's), the rest as track events on it.
    pub fn add(&mut self, item: &Item) {
        match item {
            Item::NewTrack(t) => {
                let parent = t.parent.map(|p| self.uuid_of[&p]);
                let uuid = self.descriptor(&t.name, t.kind == TrackKind::Counter, parent);
                self.uuid_of.insert(t.id, uuid);
            }
            Item::Begin {
                track, ts_ns, name, ..
            } => self.event(*ts_ns, self.uuid_of[track], SLICE_BEGIN, Some(name), None),
            Item::End { track, ts_ns } => {
                self.event(*ts_ns, self.uuid_of[track], SLICE_END, None, None)
            }
            Item::Sample {
                track,
                ts_ns,
                value,
            } => self.event(
                *ts_ns,
                self.uuid_of[track],
                COUNTER_SAMPLE,
                None,
                Some(*value),
            ),
            Item::Instant {
                track, ts_ns, name, ..
            } => self.event(*ts_ns, self.uuid_of[track], INSTANT, Some(name), None),
        }
    }

    /// The trace's bytes.
    pub fn finish(self) -> Vec<u8> {
        self.out
    }

    /// Appends a packet with @p body: every packet is on the one sequence, and the first clears its interned state.
    fn packet(&mut self, mut body: Vec<u8>) {
        varint(&mut body, SEQUENCE_ID, SEQUENCE);
        let flags = if std::mem::replace(&mut self.started, true) {
            NEEDS_INCREMENTAL_STATE
        } else {
            INCREMENTAL_STATE_CLEARED | NEEDS_INCREMENTAL_STATE
        };
        varint(&mut body, SEQUENCE_FLAGS, flags);
        bytes(&mut self.out, PACKET, &body);
    }

    /// Writes a track's descriptor, under @p parent's track when it has one, and returns its uuid.
    fn descriptor(&mut self, name: &str, counter: bool, parent: Option<u64>) -> u64 {
        let uuid = self.uuid_of.len() as u64 + 1;
        let mut descriptor = Vec::new();
        varint(&mut descriptor, UUID, uuid);
        bytes(&mut descriptor, NAME, name.as_bytes());
        if let Some(parent) = parent {
            varint(&mut descriptor, PARENT_UUID, parent);
        }
        if counter {
            bytes(&mut descriptor, COUNTER, &[]);
        }
        let mut body = Vec::new();
        bytes(&mut body, TRACK_DESCRIPTOR, &descriptor);
        self.packet(body);
        uuid
    }

    /// A track event; a name is interned, its entry in the packet that first uses it.
    fn event(
        &mut self,
        ts_ns: u64,
        track: u64,
        kind: u64,
        name: Option<&str>,
        value: Option<Sample>,
    ) {
        let mut body = Vec::new();
        varint(&mut body, TIMESTAMP, ts_ns);
        let mut event = Vec::new();
        varint(&mut event, TYPE, kind);
        if let Some(name) = name {
            let next = self.names.len() as u64 + 1;
            let iid = *self.names.entry(name.to_owned()).or_insert(next);
            if iid == next {
                let mut entry = Vec::new();
                varint(&mut entry, IID, iid);
                bytes(&mut entry, NAME, name.as_bytes());
                let mut interned = Vec::new();
                bytes(&mut interned, EVENT_NAMES, &entry);
                bytes(&mut body, INTERNED_DATA, &interned);
            }
            varint(&mut event, NAME_IID, iid);
        }
        varint(&mut event, TRACK_UUID, track);
        match value {
            Some(Sample::Int(v)) => varint(&mut event, COUNTER_VALUE, v as u64),
            Some(Sample::Double(v)) => fixed64(&mut event, DOUBLE_COUNTER_VALUE, v.to_bits()),
            None => {}
        }
        bytes(&mut body, TRACK_EVENT, &event);
        self.packet(body);
    }
}
