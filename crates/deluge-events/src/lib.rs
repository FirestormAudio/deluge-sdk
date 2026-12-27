//! The Deluge event stream's wire format, which its writers (`deluge-events-emit`, the Deluge firmware's C++ sites)
//! and its decoder (`deluge-events-decode`) share: a frame is `[len u8][site LEB128][Δt LEB128][payload]`; sites below
//! [`site::FIRST_RECORD`] are reserved and the rest name call-site records; site, channel and stat records have the C
//! layouts here.
#![no_std]

pub mod channel;
pub mod frame;
pub mod site;
pub mod site_record;
pub mod stat;
pub mod types;

pub use channel::{ChannelName, ChannelRecord, channel_hash};
pub use stat::DelugeStat;
pub use types::ArgType;
