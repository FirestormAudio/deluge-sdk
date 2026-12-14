//! The Receiver over a scripted link, and the USB device function's frame codecs.

mod common;

use common::{Din, TestLink, Usb};
use deluge_midi::connection::{
    Decode, Encode, Receiver, UsbFrame, UsbFrameDecoder, UsbFrameEncoder, UsbMode,
};
use deluge_midi::{Stamped, Ump, UsbDecoder};

#[test]
fn receiver_decodes_din_bytes_with_their_stamps() {
    let link = TestLink::<Din>::new();
    for (byte, stamp) in [(0x90, 7), (0x3C, 8), (0x40, 9)] {
        link.receive(byte, stamp);
    }
    let mut rx = Receiver::new(link);
    let want = Stamped {
        stamp: 9,
        ump: Ump {
            words: [0x2090_3C40, 0, 0, 0],
        },
    };
    assert_eq!(rx.try_recv(), Some(want));
    assert_eq!(rx.try_recv(), None);
}

#[test]
fn receiver_keeps_a_frames_second_packet_for_the_next_call() {
    // A SysEx whose last packet completes a full chunk and the End.
    let packets = [[0x04, 0xF0, 1, 2], [0x04, 3, 4, 5], [0x07, 6, 7, 0xF7]];
    let mut reference = UsbDecoder::new();
    let mut want = Vec::new();
    for (i, p) in packets.iter().enumerate() {
        want.extend(reference.push(*p, i as u32));
    }
    assert_eq!(
        want.len(),
        2,
        "the vector needs a frame that gives two packets"
    );

    let link = TestLink::<Usb>::new();
    for (i, p) in packets.iter().enumerate() {
        link.receive(*p, i as u32);
    }
    let mut rx = Receiver::new(link);
    assert_eq!(rx.try_recv(), Some(want[0]));
    assert_eq!(rx.try_recv(), Some(want[1]));
    assert_eq!(rx.try_recv(), None);
}

#[test]
fn receiver_resets_its_decoder_when_the_identity_changes() {
    let link = TestLink::<Din>::new();
    let mut rx = Receiver::new(link.clone());
    for byte in [0xF0, 0x01, 0x02] {
        link.receive(byte, 1);
    }
    assert_eq!(rx.try_recv(), None);
    link.set_identity(Some(2));
    // Data bytes then F7 would end the old SysEx; under the new identity they are orphans and the note decodes alone.
    for byte in [0x03, 0xF7, 0x90, 0x3C, 0x40] {
        link.receive(byte, 2);
    }
    let got: Vec<_> = core::iter::from_fn(|| rx.try_recv()).collect();
    assert_eq!(
        got,
        vec![Stamped {
            stamp: 2,
            ump: Ump {
                words: [0x2090_3C40, 0, 0, 0]
            }
        }]
    );
}

#[test]
fn receiver_reads_nothing_without_a_connection() {
    let link = TestLink::<Din>::new();
    link.set_identity(None);
    for byte in [0x90, 0x3C, 0x40] {
        link.receive(byte, 1);
    }
    let mut rx = Receiver::new(link.clone());
    assert_eq!(rx.try_recv(), None);
    assert_eq!(link.unread(), 3);
}

#[test]
fn read_stops_at_max_frames() {
    let link = TestLink::<Din>::new();
    for i in 0..20u32 {
        link.receive([0x90, 0x3C, 0x40][i as usize % 3], i);
    }
    let mut rx = Receiver::new(link.clone());
    let mut got = Vec::new();
    let frames = rx.read(12, |s| {
        got.push(s);
        true
    });
    assert_eq!(frames, 12);
    assert_eq!(link.unread(), 8);
    assert_eq!(got.len(), 4);
}

#[test]
fn usb_frame_decoder_passes_midi1_ump_and_drops_midi2() {
    let mut dec = UsbFrameDecoder::new(UsbMode::Ump);
    for words in [
        [0x0010_0000, 0, 0, 0],
        [0x10F8_0000, 0, 0, 0],
        [0x2090_3C40, 0, 0, 0],
        [0x3003_0102, 0x0300_0000, 0, 0],
    ] {
        let out = dec.push(UsbFrame::Ump(words), 5);
        assert_eq!(
            out.as_slice(),
            &[Stamped {
                stamp: 5,
                ump: Ump { words }
            }]
        );
    }
    for words in [
        [0x4090_3C00, 0x8000_0000, 0, 0],
        [0x5001_0203, 0x0405_0607, 0x0809_0A0B, 0x0C0D_0E0F],
        [0xF000_0000, 0, 0, 0],
    ] {
        assert!(dec.push(UsbFrame::Ump(words), 5).is_empty());
    }
}

#[test]
fn usb_frame_encoder_writes_packets_or_ump_by_mode() {
    let note = Ump {
        words: [0x2090_3C40, 0, 0, 0],
    };
    let mut out = Vec::new();
    let mut packets = UsbFrameEncoder::new(UsbMode::Packets);
    assert!(packets.encode(&note, &mut |f| {
        out.push(f);
        true
    }));
    assert_eq!(out, vec![UsbFrame::Packet([0x09, 0x90, 0x3C, 0x40])]);
    out.clear();
    let mut ump = UsbFrameEncoder::new(UsbMode::Ump);
    assert!(ump.encode(&note, &mut |f| {
        out.push(f);
        true
    }));
    assert_eq!(out, vec![UsbFrame::Ump([0x2090_3C40, 0, 0, 0])]);
}

#[test]
fn usb_frame_encoder_refuses_midi2_types_in_ump_mode() {
    let mut ump = UsbFrameEncoder::new(UsbMode::Ump);
    let mut calls = 0;
    let midi2_note = Ump {
        words: [0x4090_3C00, 0x8000_0000, 0, 0],
    };
    assert!(!ump.encode(&midi2_note, &mut |_| {
        calls += 1;
        true
    }));
    assert_eq!(calls, 0);
}

/// A link with no connection whose wait is always ready, with a byte still queued: the shape of a device pulled with
/// input unread.
#[derive(Clone)]
struct GoneLink;

impl deluge_midi::connection::Link for GoneLink {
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
    fn send(&mut self, _: u8) -> bool {
        false
    }
    async fn wait_recv(&mut self) {}
    async fn wait_free(&mut self) {}
}

#[test]
fn recv_yields_when_the_links_wait_is_ready_with_nothing_to_read() {
    let mut rx = deluge_midi::connection::Receiver::new(GoneLink);
    let mut recv = core::pin::pin!(rx.recv());
    assert!(embassy_futures::poll_once(recv.as_mut()).is_pending());
}

#[test]
fn usb_frame_decoder_drops_a_malformed_midi1_ump() {
    let mut dec = UsbFrameDecoder::new(UsbMode::Ump);
    for words in [
        [0x10F4_0000, 0, 0, 0],           // an undefined system status
        [0x2070_3C40, 0, 0, 0],           // a voice status below 0x80
        [0x2090_BC40, 0, 0, 0],           // a data byte with its top bit set
        [0x3007_0102, 0x0304_0506, 0, 0], // a SysEx packet of 7 bytes
    ] {
        assert!(dec.push(UsbFrame::Ump(words), 5).is_empty(), "{words:08X?}");
    }
}
