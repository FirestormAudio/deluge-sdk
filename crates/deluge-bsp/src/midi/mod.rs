//! MIDI connections over the Deluge's transports: each transport as a [`deluge_midi::connection::Link`], and its
//! [`Receiver`](deluge_midi::connection::Receiver) and [`Sender`](deluge_midi::connection::Sender) halves.
//!
//! - [`din()`]: the DIN ports (SCIF0).
//! - [`device()`]: the USB-MIDI device function (`usb_classes::midi`), packets or UMP by the host's alternate.
//! - `usb::host::connection`: a hosted USB-MIDI device.
//!
//! Stamps are the low 32 bits of the Embassy tick a frame arrived at.

mod device;
mod din;

pub use device::{DeviceLink, device};
pub use din::{DinLink, din};
