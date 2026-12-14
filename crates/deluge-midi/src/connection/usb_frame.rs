//! The USB-MIDI device function's frames: USB-MIDI 1.0 event packets on its MIDI 1.0 alternate, UMP on its MIDI 2.0
//! one, and the codecs that carry MIDI 1.0 content over either.

use super::codec::{Decode, Encode, packet_starts_message, ump_starts_message};
use crate::wire::{
    FixedVec, Stamped, Sysex7Status, Ump, UsbDecoder, UsbEncoder, kind, sysex7_bytes,
};

/// One frame of the device function.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UsbFrame {
    /// A USB-MIDI 1.0 event packet, its four bytes in wire order (alternate 0).
    Packet([u8; 4]),
    /// A Universal MIDI Packet's words (alternate 1).
    Ump([u32; 4]),
}

/// Which frames a connection carries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UsbMode {
    /// USB-MIDI 1.0 event packets.
    Packets,
    /// UMP.
    Ump,
}

/// Decodes [`UsbFrame`]s: packets through a [`UsbDecoder`], UMP of the carried message types (utility (0), system
/// (1), MIDI 1.0 voice (2), 7-bit SysEx (3)) passed through, malformed ones (other than utility) dropped. MIDI 2.0
/// voice (4), data (5) and stream (0xF) messages are not carried.
#[derive(Clone, Copy, Debug)]
pub struct UsbFrameDecoder {
    packets: UsbDecoder,
}

impl UsbFrameDecoder {
    /// A decoder for a connection in `mode`; either frame decodes in either mode.
    #[must_use]
    pub const fn new(_mode: UsbMode) -> Self {
        Self {
            packets: UsbDecoder::new(),
        }
    }
}

impl Decode<UsbFrame> for UsbFrameDecoder {
    fn push(&mut self, frame: UsbFrame, stamp: u32) -> FixedVec<Stamped, 2> {
        match frame {
            UsbFrame::Packet(packet) => self.packets.push(packet, stamp),
            UsbFrame::Ump(words) => {
                let mut out = FixedVec::new();
                let ump = Ump { words };
                // Utility messages pass as they are; a malformed message of the other carried types (or one of a type
                // not carried) is dropped, as the
                // packet decoder drops a malformed packet, so the app never holds one its sender would refuse.
                if ump.kind() == kind::UTILITY || ump.is_conforming() {
                    out.push(Stamped { stamp, ump });
                }
                out
            }
        }
    }
}

/// Encodes to [`UsbFrame`]s for a connection's mode: packets through a [`UsbEncoder`], or UMP passed through (MIDI
/// 1.0 content only), tracking each group's SysEx as the packet encoder does.
#[derive(Clone, Copy, Debug)]
pub struct UsbFrameEncoder {
    mode: UsbMode,
    packets: UsbEncoder,
    /// Each group's SysEx open in UMP mode.
    open: [bool; 16],
}

impl UsbFrameEncoder {
    #[must_use]
    pub const fn new(mode: UsbMode) -> Self {
        Self {
            mode,
            packets: UsbEncoder::new(),
            open: [false; 16],
        }
    }
}

impl Encode<UsbFrame> for UsbFrameEncoder {
    fn scope(group: u8) -> usize {
        usize::from(group & 0x0F)
    }

    fn sysex_open(&self, group: u8) -> bool {
        match self.mode {
            UsbMode::Packets => self.packets.sysex_open(group),
            UsbMode::Ump => self.open[usize::from(group & 0x0F)],
        }
    }

    fn encode(&mut self, ump: &Ump, out: &mut dyn FnMut(UsbFrame) -> bool) -> bool {
        match self.mode {
            UsbMode::Packets => self
                .packets
                .push(ump)
                .into_iter()
                .all(|p| out(UsbFrame::Packet(p))),
            UsbMode::Ump => {
                // Conforming means a carried type: MT 0 and MT 4 and up are refused.
                if !ump.is_conforming() {
                    return false;
                }
                let open = &mut self.open[usize::from(ump.group())];
                if let Some((status, _)) = sysex7_bytes(ump) {
                    match status {
                        Sysex7Status::Complete => *open = false,
                        Sysex7Status::Start => *open = true,
                        // A Continue or End with no Start on its group is dropped, as the packet encoder does.
                        Sysex7Status::Continue | Sysex7Status::End if !*open => return true,
                        Sysex7Status::Continue => {}
                        Sysex7Status::End => *open = false,
                    }
                }
                out(UsbFrame::Ump(ump.words))
            }
        }
    }

    fn starts_message(frame: &UsbFrame) -> bool {
        match frame {
            UsbFrame::Packet(packet) => packet_starts_message(*packet),
            UsbFrame::Ump(words) => ump_starts_message(&Ump { words: *words }),
        }
    }
}
