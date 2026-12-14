//! The Sender. The cases named as in DelugeFirmware's `src/platform/device/tests/timed_output_host.rs` are its MIDI
//! cases, moved with their inputs and expected outputs unchanged: `Svc` stands in for the firmware's `Service` (a DIN
//! and a USB sender, fired together, stats summed) and `Rec` for its `Outputs`, so each body reads as it did there.

mod common;

use common::{Din, Frames, TestLink, Usb};
use deluge_midi::connection::{
    DinSender, EntryQueue, Next, STAMP_NOW, SendError, Sender, UsbFrame, UsbMode, UsbSender, When,
};
use deluge_midi::{Sysex7Status, Ump, message_to_ump, sysex7};

// ---- the firmware's clock, as a `When` ----

/// Microseconds per frame at 44.1 kHz, Q16.
const MICROS_PER_FRAME_Q16: u64 = 1_486_078;
const RETRY_MICROS: u64 = 100;
const USB_PACKETS_PER_FIRE: usize = 32;
const DIN: usize = 0;
const USB: usize = 1;

struct Config {
    max_ahead_frames: u32,
    tolerance_micros: u64,
}

const CFG: Config = Config {
    max_ahead_frames: 640,
    tolerance_micros: 22,
};

#[derive(Clone, Copy)]
struct Clock {
    frame: u32,
    micros: u64,
}

fn at(frame: u32, micros: u64) -> Clock {
    Clock { frame, micros }
}

fn frames_until(stamp: u32, play_now: u32, max_ahead: u32) -> u32 {
    if stamp == STAMP_NOW {
        return 0;
    }
    let ahead = stamp.wrapping_sub(play_now) as i32;
    if ahead <= 0 || ahead as u32 > max_ahead {
        0
    } else {
        ahead as u32
    }
}

fn micros_for_frames(frames: u32) -> u64 {
    (u64::from(frames) * MICROS_PER_FRAME_Q16) >> 16
}

/// The firmware's dueness: `Config::until`, due within the tolerance; late more than a frame past.
struct FrameClock<'a> {
    config: &'a Config,
    frame: u32,
}

impl When for FrameClock<'_> {
    fn until(&self, stamp: u32) -> u64 {
        let until = micros_for_frames(frames_until(
            stamp,
            self.frame,
            self.config.max_ahead_frames,
        ));
        if until > self.config.tolerance_micros {
            until
        } else {
            0
        }
    }

    fn late(&self, stamp: u32) -> bool {
        (self.frame.wrapping_sub(stamp) as i32) > 1
    }
}

/// A pump's answer as the firmware's `fire` gave it: when to fire again on `now.micros`'s clock.
fn fire_time(next: Next, now: Clock) -> Option<u64> {
    match next {
        Next::Idle => None,
        Next::In(wait) => Some(now.micros + wait),
        Next::Room(wait) => Some(now.micros + wait.unwrap_or(u64::MAX).min(RETRY_MICROS)),
    }
}

/// The hardware: what went out on each port, and the room the test gives it.
struct Rec {
    din: Vec<u8>,
    din_room: usize,
    usb: Vec<[u8; 4]>,
    usb_room: usize,
}

impl Rec {
    fn new() -> Self {
        Self {
            din: Vec::new(),
            din_room: usize::MAX,
            usb: Vec::new(),
            usb_room: usize::MAX,
        }
    }
}

#[derive(Default, Debug, PartialEq)]
struct Stats {
    late: u32,
    dropped: u32,
}

/// The firmware's two MIDI ports, as two senders.
struct Svc {
    din_link: TestLink<Din>,
    usb_link: TestLink<Usb>,
    din: DinSender<TestLink<Din>>,
    usb: UsbSender<TestLink<Usb>>,
}

impl Svc {
    fn new() -> Self {
        let din_link = TestLink::<Din>::new();
        let usb_link = TestLink::<Usb>::new();
        Self {
            din: Sender::new(din_link.clone()),
            usb: Sender::new(usb_link.clone()),
            din_link,
            usb_link,
        }
    }

    fn push_ump(&mut self, port: usize, packets: &[Ump], stamp: u32) -> bool {
        match port {
            DIN => self.din.try_send_at(stamp, packets).is_ok(),
            _ => self.usb.try_send_at(stamp, packets).is_ok(),
        }
    }

    fn fire(&mut self, config: &Config, now: Clock, out: &mut Rec) -> Option<u64> {
        let when = FrameClock {
            config,
            frame: now.frame,
        };
        self.din_link.set_free(out.din_room);
        self.usb_link.set_free(out.usb_room);
        let din = fire_time(self.din.pump(&when), now);
        let usb = fire_time(self.usb.pump(&when), now);
        out.din.extend(self.din_link.take_sent());
        out.usb.extend(self.usb_link.take_sent());
        out.din_room = self.din_link.free();
        out.usb_room = self.usb_link.free();
        match (din, usb) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn ump_room(&self, port: usize) -> usize {
        match port {
            DIN => self.din.room(),
            _ => self.usb.room(),
        }
    }

    /// The USB connection went: a new identity.
    fn reset_usb_encoder(&mut self) {
        let next = self.usb_link.identity().map_or(1, |i| i + 1);
        self.usb_link.set_identity(Some(next));
    }

    fn stats(&self) -> Stats {
        let (d, u) = (self.din.stats(), self.usb.stats());
        Stats {
            late: d.late + u.late,
            dropped: d.dropped + u.dropped,
        }
    }
}

use deluge_midi::connection::Link as _;

fn msg(status: u8, data1: u8, data2: u8) -> Ump {
    message_to_ump(status, data1, data2, 0).unwrap()
}

fn note(group: u8) -> Ump {
    message_to_ump(0x90, 0x3C, 0x40, group).unwrap()
}

fn note_off(group: u8) -> Ump {
    message_to_ump(0x80, 60, 0, group).unwrap()
}

fn clock_ump() -> Ump {
    message_to_ump(0xF8, 0, 0, 0).unwrap()
}

/// A MIDI 1.0 voice packet that no port can carry: its data byte has the top bit set.
fn non_conforming() -> Ump {
    Ump {
        words: [0x2090_8040, 0, 0, 0],
    }
}

/// One SysEx of `total` bytes (F0 and F7 included) as one batch on group 0.
fn sysex_batch(total: usize) -> Vec<Ump> {
    let payload: Vec<u8> = (0..total - 2).map(|i| (i & 0x7F) as u8).collect();
    let chunks: Vec<&[u8]> = payload.chunks(6).collect();
    if chunks.len() <= 1 {
        return vec![sysex7(
            0,
            Sysex7Status::Complete,
            chunks.first().copied().unwrap_or(&[]),
        )];
    }
    chunks
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let status = match i {
                0 => Sysex7Status::Start,
                _ if i + 1 == chunks.len() => Sysex7Status::End,
                _ => Sysex7Status::Continue,
            };
            sysex7(0, status, c)
        })
        .collect()
}

/// Fills `bytes` of the DIN byte queue in a few entries.
fn fill_din(s: &mut Svc, mut bytes: usize) {
    while bytes > 0 {
        let n = bytes.min(386);
        assert!(s.push_ump(DIN, &sysex_batch(n), STAMP_NOW));
        bytes -= n;
    }
}

/// Everything queued, sent now: fires until the service asks for none sooner than a retry.
fn drain(s: &mut Svc, r: &mut Rec) {
    for _ in 0..64 {
        if s.fire(&CFG, at(100_000, 0), r) != Some(RETRY_MICROS) {
            return;
        }
    }
}

// ---- moved from timed_output_host.rs ----

#[test]
fn midi_waits_for_its_stamp_then_goes_out_in_order() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    assert!(s.push_ump(DIN, &[msg(0x90, 60, 100)], 1441));
    assert!(s.push_ump(DIN, &[clock_ump()], 1441));
    // 441 frames ahead: due in 10 ms.
    assert_eq!(s.fire(&CFG, at(1000, 0), &mut r), Some(10_000));
    assert!(r.din.is_empty());
    assert_eq!(s.fire(&CFG, at(1441, 10_000), &mut r), None);
    assert_eq!(r.din, [0x90, 60, 100, 0xF8]);
}

#[test]
fn a_message_not_yet_due_holds_back_the_ones_behind_it() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    s.push_ump(DIN, &[msg(0x90, 60, 100)], 1441);
    s.push_ump(DIN, &[clock_ump()], STAMP_NOW);
    s.fire(&CFG, at(1000, 0), &mut r);
    assert!(r.din.is_empty());
}

#[test]
fn din_short_of_room_sends_what_fits_and_retries() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    r.din_room = 2;
    s.push_ump(DIN, &[msg(0x90, 60, 100)], STAMP_NOW);
    assert_eq!(
        s.fire(&CFG, at(1000, 5_000), &mut r),
        Some(5_000 + RETRY_MICROS)
    );
    assert_eq!(r.din, [0x90, 60]);
    r.din_room = 16;
    assert_eq!(s.fire(&CFG, at(1005, 5_100), &mut r), None);
    assert_eq!(r.din, [0x90, 60, 100]);
}

#[test]
fn a_message_split_across_the_byte_ring_goes_out_whole() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    // Walk the byte ring's start to near its end, so the next message wraps.
    for _ in 0..340 {
        s.push_ump(DIN, &[msg(0x90, 60, 100)], STAMP_NOW);
        s.fire(&CFG, at(0, 0), &mut r);
    }
    r.din.clear();
    s.push_ump(DIN, &[msg(0xB0, 7, 99)], STAMP_NOW);
    s.push_ump(DIN, &[msg(0xB0, 8, 98)], STAMP_NOW);
    s.fire(&CFG, at(0, 0), &mut r);
    assert_eq!(r.din, [0xB0, 7, 99, 0xB0, 8, 98]);
}

#[test]
fn usb_sends_whole_packets_until_the_queue_refuses() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    r.usb_room = 1;
    assert!(s.push_ump(USB, &[msg(0x90, 60, 100)], STAMP_NOW));
    assert!(s.push_ump(USB, &[msg(0x80, 60, 0)], STAMP_NOW));
    assert_eq!(s.fire(&CFG, at(0, 0), &mut r), Some(RETRY_MICROS));
    assert_eq!(r.usb, [[0x09, 0x90, 60, 100]]);
    r.usb_room = 4;
    s.fire(&CFG, at(5, 100), &mut r);
    assert_eq!(r.usb.len(), 2);
}

#[test]
fn a_fire_sends_at_most_its_usb_share_and_comes_back_for_the_rest() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    assert!(s.push_ump(USB, &sysex_batch(1024), STAMP_NOW)); // 1,024 bytes, three a packet
    assert_eq!(s.fire(&CFG, at(0, 0), &mut r), Some(RETRY_MICROS));
    assert_eq!(r.usb.len(), USB_PACKETS_PER_FIRE);
    let mut fires = 1;
    loop {
        fires += 1;
        if s.fire(&CFG, at(0, 0), &mut r).is_none() {
            break;
        }
    }
    assert_eq!(r.usb.len(), 342);
    assert_eq!(fires, 342usize.div_ceil(USB_PACKETS_PER_FIRE));
}

#[test]
fn a_batch_that_is_neither_one_message_nor_sysex_is_refused() {
    let mut s = Svc::new();
    assert!(!s.push_ump(USB, &[note(0), note(0)], STAMP_NOW));
    assert!(!s.push_ump(DIN, &[], STAMP_NOW));
    assert_eq!(
        s.stats().dropped,
        1,
        "an empty write is not a dropped message"
    );
}

#[test]
fn a_sysex_batch_larger_than_its_queue_is_refused_whole() {
    let mut s = Svc::new();
    assert!(!s.push_ump(DIN, &sysex_batch(1100), STAMP_NOW));
    assert_eq!(s.ump_room(DIN), 1024);
}

/// The MIDI counterpart of the firmware's `an_event_sent_more_than_a_sample_after_its_stamp_counts_as_late`, whose
/// events are a gate and a CV word.
#[test]
fn a_message_sent_more_than_a_sample_after_its_stamp_counts_as_late() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    s.push_ump(DIN, &[note(0)], 1000);
    s.push_ump(USB, &[note(0)], 1000);
    s.push_ump(DIN, &[note(0)], 1009);
    s.fire(&CFG, at(1010, 0), &mut r);
    assert_eq!(r.din.len(), 6);
    assert_eq!(r.usb.len(), 1);
    assert_eq!(s.stats().late, 2);
}

#[test]
fn ump_note_encodes_as_today() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    assert!(s.push_ump(DIN, &[note(0)], STAMP_NOW));
    assert!(s.push_ump(USB, &[note(1)], STAMP_NOW));
    drain(&mut s, &mut r);
    assert_eq!(r.din, [0x90, 0x3C, 0x40]);
    assert_eq!(r.usb, [[0x19, 0x90, 0x3C, 0x40]]);
}

#[test]
fn sysex_batch_is_one_entry_at_its_stamp() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    let batch = [
        sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6]),
        sysex7(0, Sysex7Status::Continue, &[7, 8, 9, 10, 11, 12]),
        sysex7(0, Sysex7Status::End, &[13]),
    ];
    assert!(s.push_ump(DIN, &batch, 1441));
    s.fire(&CFG, at(1000, 0), &mut r);
    assert!(r.din.is_empty());
    s.fire(&CFG, at(1441, 10_000), &mut r);
    assert_eq!(
        r.din,
        [0xF0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 0xF7]
    );
}

#[test]
fn refused_batch_queues_nothing_and_leaves_encoder_closed() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    fill_din(&mut s, 1020);
    // 1,020 bytes queued: a Start and an End (14 bytes framed) do not fit.
    let batch = [
        sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6]),
        sysex7(0, Sysex7Status::End, &[7, 8, 9, 10, 11, 12]),
    ];
    let dropped = s.stats().dropped;
    assert!(!s.push_ump(DIN, &batch, STAMP_NOW));
    assert_eq!(
        s.stats().dropped,
        dropped,
        "a refused SysEx batch is tried again, not lost"
    );
    drain(&mut s, &mut r);
    r.din.clear();
    assert!(s.push_ump(DIN, &[note(0)], STAMP_NOW));
    drain(&mut s, &mut r);
    assert_eq!(r.din, [0x90, 0x3C, 0x40]);
}

#[test]
fn exact_fit_is_queued_whole() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    fill_din(&mut s, 1010);
    // 1,010 bytes queued: a 14-byte SysEx fills the queue exactly.
    let batch = [
        sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6]),
        sysex7(0, Sysex7Status::End, &[7, 8, 9, 10, 11, 12]),
    ];
    assert!(s.push_ump(DIN, &batch, STAMP_NOW));
    assert_eq!(s.ump_room(DIN), 0);
    drain(&mut s, &mut r);
    assert_eq!(r.din.len(), 1024);
    assert_eq!(
        r.din[1010..],
        [0xF0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 0xF7]
    );
}

#[test]
fn held_messages_follow_the_end_in_order() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    assert!(s.push_ump(
        DIN,
        &[sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])],
        1100
    ));
    assert!(s.push_ump(DIN, &[note(0)], 1110));
    assert!(s.push_ump(DIN, &[message_to_ump(0x80, 0x3C, 0x00, 0).unwrap()], 1120));
    assert!(s.push_ump(DIN, &[sysex7(0, Sysex7Status::End, &[7])], 1105));
    s.fire(&CFG, at(1105, 0), &mut r);
    assert_eq!(r.din, [0xF0, 1, 2, 3, 4, 5, 6, 7, 0xF7]);
    s.fire(&CFG, at(1110, 0), &mut r);
    assert_eq!(r.din[9..], [0x90, 0x3C, 0x40]);
    s.fire(&CFG, at(1120, 0), &mut r);
    assert_eq!(r.din[12..], [0x80, 0x3C, 0x00]);
}

#[test]
fn realtime_passes_an_open_sysex() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    assert!(s.push_ump(
        DIN,
        &[sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])],
        STAMP_NOW
    ));
    assert!(s.push_ump(DIN, &[clock_ump()], STAMP_NOW));
    drain(&mut s, &mut r);
    assert_eq!(r.din, [0xF0, 1, 2, 3, 4, 5, 6, 0xF8]);
}

#[test]
fn usb_holds_only_the_open_group() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    assert!(s.push_ump(
        USB,
        &[sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])],
        STAMP_NOW
    ));
    assert!(s.push_ump(USB, &[note(1)], STAMP_NOW));
    assert!(s.push_ump(USB, &[note(0)], STAMP_NOW));
    drain(&mut s, &mut r);
    // The Start's first six bytes go (F0 + five), its sixth byte waits in the encoder's carry.
    assert_eq!(
        r.usb,
        [
            [0x04, 0xF0, 1, 2],
            [0x04, 3, 4, 5],
            [0x19, 0x90, 0x3C, 0x40]
        ]
    );
    assert!(s.push_ump(USB, &[sysex7(0, Sysex7Status::End, &[7])], STAMP_NOW));
    drain(&mut s, &mut r);
    assert_eq!(r.usb[3..], [[0x07, 6, 7, 0xF7], [0x09, 0x90, 0x3C, 0x40]]);
}

#[test]
fn full_holding_queue_refuses() {
    let mut s = Svc::new();
    assert!(s.push_ump(
        DIN,
        &[sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])],
        STAMP_NOW
    ));
    // Note-offs, which may take the slots kept for them too.
    for _ in 0..64 {
        assert!(s.push_ump(DIN, &[note_off(0)], STAMP_NOW));
    }
    let dropped = s.stats().dropped;
    assert!(!s.push_ump(DIN, &[note_off(0)], STAMP_NOW));
    assert_eq!(s.stats().dropped, dropped + 1);
}

/// Moved from `reset_usb_encoder_drops_open_sysex_and_held`: the reset is now an identity change.
#[test]
fn an_identity_change_drops_open_sysex_and_held() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    assert!(s.push_ump(
        USB,
        &[sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])],
        STAMP_NOW
    ));
    assert!(s.push_ump(USB, &[note(0)], STAMP_NOW));
    drain(&mut s, &mut r);
    r.usb.clear();
    s.reset_usb_encoder();
    assert!(s.push_ump(USB, &[sysex7(0, Sysex7Status::Complete, &[9])], STAMP_NOW));
    drain(&mut s, &mut r);
    assert_eq!(r.usb, [[0x07, 0xF0, 9, 0xF7]]);
}

#[test]
fn ump_room_counts_din_bytes_and_usb_packets_times_three() {
    let mut s = Svc::new();
    assert_eq!(s.ump_room(DIN), 1024);
    assert_eq!(s.ump_room(USB), 3072);
    assert!(s.push_ump(DIN, &[note(0)], 1441));
    assert_eq!(s.ump_room(DIN), 1021);
    for _ in 0..255 {
        assert!(s.push_ump(DIN, &[clock_ump()], STAMP_NOW));
    }
    assert_eq!(s.ump_room(DIN), 0);
}

#[test]
fn a_message_no_port_can_carry_is_refused_not_held() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    let open = sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6]);
    assert!(s.push_ump(DIN, &[open], STAMP_NOW));
    assert!(!s.push_ump(DIN, &[non_conforming()], STAMP_NOW));
    assert!(s.push_ump(USB, &[open], STAMP_NOW));
    assert!(!s.push_ump(USB, &[non_conforming()], STAMP_NOW));
    assert_eq!(s.stats().dropped, 2);
    assert!(s.push_ump(DIN, &[note(0)], STAMP_NOW));
    assert!(s.push_ump(DIN, &[sysex7(0, Sysex7Status::End, &[7])], STAMP_NOW));
    drain(&mut s, &mut r);
    assert_eq!(r.din, [0xF0, 1, 2, 3, 4, 5, 6, 7, 0xF7, 0x90, 60, 64]);
}

#[test]
fn a_full_holding_queue_keeps_room_for_note_offs() {
    let mut s = Svc::new();
    let open = sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6]);
    assert!(s.push_ump(DIN, &[open], STAMP_NOW));
    let mut held = 0;
    while s.push_ump(DIN, &[note(0)], STAMP_NOW) {
        held += 1;
    }
    assert!(held < 64, "note-ons stop short of the holding queue's end");
    assert!(s.push_ump(DIN, &[note_off(0)], STAMP_NOW));
    assert!(s.push_ump(USB, &[open], STAMP_NOW));
    let mut held = 0;
    while s.push_ump(USB, &[note(0)], STAMP_NOW) {
        held += 1;
    }
    assert!(held < 256, "note-ons stop short of the holding queue's end");
    assert!(s.push_ump(USB, &[note_off(0)], STAMP_NOW));
}

#[test]
fn a_detach_drops_the_packets_still_queued_for_the_gone_connection() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    assert!(s.push_ump(USB, &[note(1)], STAMP_NOW));
    assert!(s.push_ump(USB, &sysex_batch(600), STAMP_NOW));
    s.reset_usb_encoder();
    assert!(s.push_ump(USB, &[sysex7(0, Sysex7Status::Complete, &[9])], STAMP_NOW));
    drain(&mut s, &mut r);
    assert_eq!(r.usb, [[0x07, 0xF0, 9, 0xF7]]);
}

#[test]
fn after_a_detach_a_group_that_held_messages_holds_none() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    let open = sysex7(2, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6]);
    assert!(s.push_ump(USB, &[open], STAMP_NOW));
    assert!(s.push_ump(USB, &[note(2)], STAMP_NOW));
    s.reset_usb_encoder();
    assert!(s.push_ump(USB, &[note(2)], STAMP_NOW));
    drain(&mut s, &mut r);
    assert_eq!(r.usb, [[0x29, 0x90, 60, 64]]);
}

#[test]
fn a_long_sysex_sent_over_several_fires_is_late_only_if_its_start_is() {
    let mut s = Svc::new();
    let mut r = Rec::new();
    assert!(s.push_ump(USB, &sysex_batch(1024), 1000));
    let mut micros = 10_000;
    let mut frame = 1000;
    while s.fire(&CFG, at(frame, micros), &mut r).is_some() {
        micros += RETRY_MICROS;
        frame += 5;
    }
    assert_eq!(r.usb.len(), 342);
    assert_eq!(s.stats().late, 0);
}

// ---- new ----

/// Every stamp due: the facade's view, with no lateness.
struct Now;

impl When for Now {
    fn until(&self, _stamp: u32) -> u64 {
        0
    }
    fn late(&self, _stamp: u32) -> bool {
        false
    }
}

#[test]
fn an_immediate_send_waits_behind_queued_sysex() {
    let link = TestLink::<Din>::new();
    let mut tx: DinSender<_> = Sender::new(link.clone());
    let batch = [
        sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6]),
        sysex7(0, Sysex7Status::End, &[7]),
    ];
    tx.try_send_at(100, &batch).unwrap();
    tx.try_send(&[note(0)]).unwrap();
    let when = FrameClock {
        config: &CFG,
        frame: 50,
    };
    tx.pump(&when);
    assert!(
        link.take_sent().is_empty(),
        "the note waits behind the SysEx queued before it"
    );
    let when = FrameClock {
        config: &CFG,
        frame: 100,
    };
    tx.pump(&when);
    assert_eq!(
        link.take_sent(),
        [0xF0, 1, 2, 3, 4, 5, 6, 7, 0xF7, 0x90, 0x3C, 0x40]
    );
}

#[test]
fn an_immediate_send_during_open_sysex_is_held_and_realtime_passes() {
    let link = TestLink::<Usb>::new();
    let mut tx: UsbSender<_> = Sender::new(link.clone());
    tx.try_send_at(100, &[sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])])
        .unwrap();
    tx.try_send(&[note(0)]).unwrap();
    tx.try_send(&[clock_ump()]).unwrap();
    tx.try_send_at(100, &[sysex7(0, Sysex7Status::End, &[7])])
        .unwrap();
    let when = FrameClock {
        config: &CFG,
        frame: 100,
    };
    while !matches!(tx.pump(&when), Next::Idle) {}
    assert_eq!(
        link.take_sent(),
        [
            [0x04, 0xF0, 1, 2],
            [0x04, 3, 4, 5],
            [0x0F, 0xF8, 0, 0],
            [0x07, 6, 7, 0xF7],
            [0x09, 0x90, 0x3C, 0x40]
        ]
    );
}

#[test]
fn nothing_queued_for_a_gone_connection_reaches_the_next() {
    let link = TestLink::<Din>::new();
    let mut tx: DinSender<_> = Sender::new(link.clone());
    tx.try_send_at(100, &[sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])])
        .unwrap();
    tx.try_send(&[note(0)]).unwrap();
    link.set_identity(Some(2));
    tx.try_send(&[msg(0x90, 0x3D, 0x41)]).unwrap();
    tx.pump(&Now);
    assert_eq!(link.take_sent(), [0x90, 0x3D, 0x41]);
}

#[test]
fn a_din_batch_wider_than_the_fifo_goes_out_over_pumps() {
    let link = TestLink::<Din>::new();
    let mut tx: DinSender<_> = Sender::new(link.clone());
    // 48 bytes framed: F0, 46 data bytes, F7.
    tx.try_send_at(1000, &sysex_batch(48)).unwrap();
    let mut answers = Vec::new();
    for frame in [1000, 1005, 1010] {
        link.set_free(16);
        answers.push(tx.pump(&FrameClock {
            config: &CFG,
            frame,
        }));
    }
    assert_eq!(answers, [Next::Room(None), Next::Room(None), Next::Idle]);
    let sent = link.take_sent();
    assert_eq!(sent.len(), 48);
    assert_eq!((sent[0], sent[47]), (0xF0, 0xF7));
    assert_eq!(
        tx.stats().late,
        0,
        "on time at its start, though its end goes out ten frames later"
    );
}

#[test]
fn no_connection_refuses_and_queues_nothing() {
    let link = TestLink::<Din>::new();
    link.set_identity(None);
    let mut tx: DinSender<_> = Sender::new(link.clone());
    assert_eq!(tx.try_send(&[note(0)]), Err(SendError::NoConnection));
    assert_eq!(tx.room(), 0);
    assert_eq!(tx.pump(&Now), Next::Idle);
    assert!(link.take_sent().is_empty());
}

#[test]
fn usb_frame_sender_refuses_midi2_types() {
    let link = TestLink::<Frames>::new();
    link.set_mode(UsbMode::Ump);
    let mut tx: UsbSender<_> = Sender::new(link.clone());
    let midi2_note = Ump {
        words: [0x4090_3C00, 0x8000_0000, 0, 0],
    };
    assert_eq!(tx.try_send(&[midi2_note]), Err(SendError::Unsupported));
    tx.try_send(&[note(0)]).unwrap();
    tx.pump(&Now);
    assert_eq!(link.take_sent(), [UsbFrame::Ump([0x2090_3C40, 0, 0, 0])]);
}

#[test]
fn a_full_queue_is_full_and_counts_the_drop() {
    let link = TestLink::<Usb>::new();
    let mut tx: Sender<_, deluge_midi::connection::PacketQueue<[u8; 4], 2>, 4> =
        Sender::new(link.clone());
    tx.try_send(&[note(0)]).unwrap();
    tx.try_send(&[note(0)]).unwrap();
    assert_eq!(tx.try_send(&[note(0)]), Err(SendError::Full));
    assert_eq!(tx.stats().dropped, 1);
}

#[test]
fn send_waits_for_room_then_queues() {
    let link = TestLink::<Usb>::new();
    let mut tx: Sender<_, deluge_midi::connection::PacketQueue<[u8; 4], 2>, 4> =
        Sender::new(link.clone());
    link.set_free(0);
    link.state.borrow_mut().free_on_wait = 8;
    tx.try_send(&[note(0)]).unwrap();
    tx.try_send(&[note(1)]).unwrap();
    embassy_futures::block_on(tx.send(&[note(2)], &Now)).unwrap();
    assert!(
        link.state.borrow().free_waits >= 2,
        "it waited for the link's room"
    );
    tx.pump(&Now);
    let sent = link.take_sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2], [0x29, 0x90, 0x3C, 0x40]);
}

#[test]
fn send_returns_at_once_when_the_batch_can_never_go() {
    let link = TestLink::<Din>::new();
    let mut tx: DinSender<_> = Sender::new(link.clone());
    let r = embassy_futures::block_on(tx.send(&[note(0), note(0)], &Now));
    assert_eq!(r, Err(SendError::Unsupported));
    let r = embassy_futures::block_on(tx.send(&sysex_batch(2000), &Now));
    assert_eq!(r, Err(SendError::Full), "larger than the empty queue");
}

#[test]
fn a_message_behind_held_ones_waits_even_after_its_sysex_ends() {
    let link = TestLink::<Usb>::new();
    let mut tx: Sender<_, deluge_midi::connection::PacketQueue<[u8; 4], 3>, 8> =
        Sender::new(link.clone());
    // The Start takes two packets and the End one: the queue is full, so the note held behind the SysEx stays held.
    tx.try_send(&[sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])])
        .unwrap();
    tx.try_send(&[note(0)]).unwrap();
    tx.try_send(&[sysex7(0, Sysex7Status::End, &[7])]).unwrap();
    // The SysEx has ended, but this note may not pass the one still held.
    tx.try_send(&[msg(0x90, 0x3D, 0x41)]).unwrap();
    while !matches!(tx.pump(&Now), Next::Idle) {}
    let sent = link.take_sent();
    assert_eq!(
        sent[3..],
        [[0x09, 0x90, 0x3C, 0x40], [0x09, 0x90, 0x3D, 0x41]]
    );
}

#[test]
fn a_retrying_send_refused_behind_queued_frames_is_not_counted() {
    let link = TestLink::<Din>::new();
    link.set_free(0);
    let mut tx: DinSender<_> = Sender::new(link.clone());
    while tx.try_send(&[note(0)]).is_ok() {}
    let dropped = tx.stats().dropped;
    assert!(tx.pending());
    assert_eq!(tx.try_send_retrying(&[note(0)]), Err(SendError::Full));
    assert_eq!(
        tx.stats().dropped,
        dropped,
        "room comes back as the queue drains"
    );
}

#[test]
fn a_retrying_send_refused_with_nothing_queued_is_counted() {
    // The holding queue is full behind an open SysEx that has gone out: only the caller's own End frees it, so
    // waiting would never end.
    let mut tx: DinSender<_> = Sender::new(TestLink::<Din>::new());
    tx.try_send(&[sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])])
        .unwrap();
    while tx.try_send(&[note(0)]).is_ok() {}
    while tx.pump(&Now) != Next::Idle {}
    assert!(!tx.pending(), "held messages are not queued frames");
    let dropped = tx.stats().dropped;
    assert_eq!(tx.try_send_retrying(&[note(0)]), Err(SendError::Full));
    assert_eq!(tx.stats().dropped, dropped + 1);
}

#[test]
fn end_sysex_closes_a_broken_off_sysex_and_releases_what_it_held() {
    let link = TestLink::<Din>::new();
    let mut tx: DinSender<_> = Sender::new(link.clone());
    tx.try_send(&[sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])])
        .unwrap();
    assert!(tx.sysex_open(0));
    tx.try_send(&[note(0)]).unwrap(); // held behind it
    assert_eq!(tx.end_sysex(0), Ok(()));
    assert!(!tx.sysex_open(0));
    while tx.pump(&Now) != Next::Idle {}
    assert_eq!(
        link.take_sent(),
        [0xF0, 1, 2, 3, 4, 5, 6, 0xF7, 0x90, 0x3C, 0x40],
        "the SysEx ends, then the held note goes"
    );
    assert_eq!(
        tx.end_sysex(0),
        Err(SendError::Unsupported),
        "nothing open to end"
    );
}

#[test]
fn end_sysex_on_usb_closes_its_groups_sysex_only() {
    let link = TestLink::<Usb>::new();
    let mut tx: UsbSender<_> = Sender::new(link.clone());
    tx.try_send(&[sysex7(2, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])])
        .unwrap();
    assert!(tx.sysex_open(2));
    assert!(!tx.sysex_open(0));
    assert_eq!(tx.end_sysex(2), Ok(()));
    assert!(!tx.sysex_open(2));
    while tx.pump(&Now) != Next::Idle {}
    let sent = link.take_sent();
    assert_eq!(
        sent.last().map(|p| p[0]),
        Some(0x26),
        "cable 2, a SysEx ending with two bytes (6, F7)"
    );
}

#[test]
fn an_end_with_no_sysex_open_is_refused_on_either_wire() {
    let end = [sysex7(0, Sysex7Status::End, &[])];
    let mut din: DinSender<_> = Sender::new(TestLink::<Din>::new());
    assert_eq!(din.try_send(&end), Err(SendError::Unsupported));
    let mut usb: UsbSender<_> = Sender::new(TestLink::<Usb>::new());
    assert_eq!(usb.try_send(&end), Err(SendError::Unsupported));
    assert!(!usb.pending());
}

#[test]
fn a_new_sysex_waits_for_the_messages_held_behind_the_last() {
    let link = TestLink::<Din>::new();
    link.set_free(0);
    let mut tx: Sender<_, EntryQueue<8, 16>, 8> =
        Sender::with_queue(link.clone(), EntryQueue::new());
    tx.try_send(&[sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])])
        .unwrap(); // 7 bytes
    tx.try_send(&[note(0)]).unwrap(); // held
    tx.try_send(&[sysex7(0, Sysex7Status::End, &[1, 2, 3, 4, 5, 6])])
        .unwrap(); // 7 bytes: 2 free, the note needs 3
    assert_eq!(
        tx.try_send(&[sysex7(0, Sysex7Status::Start, &[9])]),
        Err(SendError::Full),
        "the held note goes first"
    );
    link.set_free(usize::MAX);
    while tx.pump(&Now) != Next::Idle {}
    tx.try_send(&[sysex7(0, Sysex7Status::Complete, &[9])])
        .unwrap();
    while tx.pump(&Now) != Next::Idle {}
    let sent = link.take_sent();
    assert_eq!(&sent[14..], [0x90, 0x3C, 0x40, 0xF0, 9, 0xF7]);
}
