//! MIDI for the Deluge: the wire codecs and connections over any transport.
//!
//! - [`wire`]: DIN bytes and USB-MIDI 1.0 event packets to stamped Universal MIDI Packets, and back. Fixed-size state
//!   machines, no allocation, no panics on any input; re-exported here.
//! - [`connection`]: a transport's raw frames as stamped UMP, through one generic receiver and sender per link.
#![no_std]

#[cfg(test)]
extern crate std;

pub mod connection;
pub mod wire;

pub use wire::*;
