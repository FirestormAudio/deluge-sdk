//! The link trait and the codec traits the wire codecs implement for it.

use crate::wire::{
    DinDecoder, DinEncoder, FixedVec, Stamped, Sysex7Status, Ump, UsbDecoder, UsbEncoder,
    sysex7_bytes,
};

/// The stamp for "as soon as possible": due at once, before every real stamp, and never late.
pub const STAMP_NOW: u32 = 0;

/// A decoder for a link's frames.
pub trait Decode<F> {
    /// Takes the next frame, which arrived at `stamp`; returns the packets it completes, stamped with `stamp`.
    fn push(&mut self, frame: F, stamp: u32) -> FixedVec<Stamped, 2>;
}

/// An encoder for a link's frames. Cloned for a trial encode: a batch that does not fit leaves the encoder as it was.
pub trait Encode<F>: Clone {
    /// The index of the SysEx scope `group` belongs to: 0 for a wire with one SysEx at a time (DIN), the group for
    /// one with a SysEx per group (USB). A message waits behind an open SysEx in its scope.
    fn scope(group: u8) -> usize;
    /// Whether a SysEx is open in `group`'s scope.
    fn sysex_open(&self, group: u8) -> bool;
    /// Encodes `ump` and hands each frame to `out`. Returns false, encoding no further, when `out` refuses a frame or
    /// the packet is one this wire does not carry (then `out` is not called).
    fn encode(&mut self, ump: &Ump, out: &mut dyn FnMut(F) -> bool) -> bool;
    /// Whether `frame` starts a message, so lateness counts once a message: every frame but a SysEx's second and
    /// later ones.
    fn starts_message(_frame: &F) -> bool {
        true
    }
}

/// A transport's raw frames. Clones share the transport: one goes to the [`Receiver`](super::Receiver), one to the
/// [`Sender`](super::Sender).
#[allow(async_fn_in_trait)] // single-core executors: the futures need not be Send
pub trait Link: Clone {
    /// What the wire carries: `u8` (DIN), `[u8; 4]` (USB-MIDI 1.0), or a link's own type.
    type Frame: Copy;
    type Decoder: Decode<Self::Frame>;
    type Encoder: Encode<Self::Frame>;
    /// The current connection's identity; `None` while there is none. A change resets both halves' codecs.
    fn identity(&self) -> Option<u32>;
    /// A fresh decoder for the current connection; called at each identity change.
    fn decoder(&self) -> Self::Decoder;
    /// A fresh encoder for the current connection; called at each identity change.
    fn encoder(&self) -> Self::Encoder;
    /// The next received frame and the stamp it arrived at.
    fn try_recv(&mut self) -> Option<(Self::Frame, u32)>;
    /// Frames the link takes now.
    fn free(&self) -> usize;
    /// Hands one frame to the wire; called only after [`Link::free`] said it fits. False if it did not go.
    fn send(&mut self, frame: Self::Frame) -> bool;
    /// Resolves when a frame may be waiting (spurious wakes allowed).
    async fn wait_recv(&mut self);
    /// Resolves when [`Link::free`] may have grown (spurious wakes allowed).
    async fn wait_free(&mut self);
}

impl Decode<u8> for DinDecoder {
    fn push(&mut self, frame: u8, stamp: u32) -> FixedVec<Stamped, 2> {
        let mut out = FixedVec::new();
        if let Some(packet) = DinDecoder::push(self, frame, stamp) {
            out.push(packet);
        }
        out
    }
}

impl Decode<[u8; 4]> for UsbDecoder {
    fn push(&mut self, frame: [u8; 4], stamp: u32) -> FixedVec<Stamped, 2> {
        UsbDecoder::push(self, frame, stamp)
    }
}

impl Encode<u8> for DinEncoder {
    fn scope(_group: u8) -> usize {
        0
    }

    fn sysex_open(&self, _group: u8) -> bool {
        DinEncoder::sysex_open(self)
    }

    fn encode(&mut self, ump: &Ump, out: &mut dyn FnMut(u8) -> bool) -> bool {
        self.push(ump).into_iter().all(out)
    }
}

impl Encode<[u8; 4]> for UsbEncoder {
    fn scope(group: u8) -> usize {
        usize::from(group & 0x0F)
    }

    fn sysex_open(&self, group: u8) -> bool {
        UsbEncoder::sysex_open(self, group)
    }

    fn encode(&mut self, ump: &Ump, out: &mut dyn FnMut([u8; 4]) -> bool) -> bool {
        self.push(ump).into_iter().all(out)
    }

    fn starts_message(packet: &[u8; 4]) -> bool {
        packet_starts_message(*packet)
    }
}

/// Whether the USB-MIDI packet `p` starts a message: everything but a SysEx's second and later packets.
pub(crate) fn packet_starts_message(p: [u8; 4]) -> bool {
    !matches!(p[0] & 0x0F, 0x4..=0x7) || p[1] == 0xF0
}

/// Whether the UMP `ump` starts a message: everything but a SysEx's Continue and End packets.
pub(crate) fn ump_starts_message(ump: &Ump) -> bool {
    !matches!(
        sysex7_bytes(ump),
        Some((Sysex7Status::Continue | Sysex7Status::End, _))
    )
}
