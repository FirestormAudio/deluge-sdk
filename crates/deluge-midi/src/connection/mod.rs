//! Connections: a transport's raw frames as stamped UMP, and UMP back to frames.
//!
//! A transport implements [`Link`]: its frame type and codecs, the identity of its current connection, and
//! non-blocking frame reads and writes. Two halves sit on a link, each owning its half of the codec state:
//!
//! - [`Receiver`] decodes the frames into [`Stamped`](crate::Stamped) packets.
//! - [`Sender`] is the link's only encoder: it encodes each batch at once into one ordered queue and hands the frames
//!   to the link as their stamps fall due ([`Sender::pump`]).
//!
//! Each half resets its codec when the link's identity changes, so nothing decoded or encoded for one connection
//! carries into the next; with no connection a receiver reads nothing and a sender refuses.
//!
//! Every operation returns at once and allocates nothing; the async forms only wait on the link's
//! [`Link::wait_recv`] and [`Link::wait_free`].

mod codec;
mod queue;
mod receiver;
mod sender;
mod thru;
mod usb_frame;

pub use codec::{Decode, Encode, Link, STAMP_NOW};
pub use queue::{Drained, EntryQueue, FrameQueue, PacketQueue};
pub use receiver::Receiver;
pub use sender::{DinSender, Next, SendError, Sender, SenderStats, UsbSender, When};
pub use thru::Thru;
pub use usb_frame::{UsbFrame, UsbFrameDecoder, UsbFrameEncoder, UsbMode};
