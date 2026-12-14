//! MIDI connections over the Deluge's transports: each transport as a [`deluge_midi::connection::Link`], and its
//! [`Receiver`](deluge_midi::connection::Receiver) and [`Sender`](deluge_midi::connection::Sender) halves.
//!
//! - [`din()`]: the DIN ports (SCIF0).
//!
//! Stamps are the low 32 bits of the Embassy tick a frame arrived at.

mod din;

pub use din::{DinLink, din};
