//! `cargo deluge view`: a Deluge's event stream, decoded, recorded and served to a local page.

pub(crate) mod batch;
pub(crate) mod cdc;
pub(crate) mod cmd;
pub(crate) mod dcap;
pub(crate) mod engine;
pub(crate) mod fault;
#[cfg(test)]
mod golden;
pub(crate) mod jlink;
pub(crate) mod launch;
pub(crate) mod protocol;
pub(crate) mod rsp;
pub(crate) mod rtt;
pub(crate) mod server;
pub(crate) mod source;
pub(crate) mod sysex;
#[cfg(test)]
pub(crate) mod testing;

use std::io;

pub(crate) use deluge_events_tool::output::hex;

/// The bytes @p text spells in hex, two digits each.
pub(crate) fn unhex(text: &str) -> io::Result<Vec<u8>> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, format!("not hex: {text:?}"));
    if text.len() % 2 != 0 {
        return Err(invalid());
    }
    text.as_bytes()
        .chunks(2)
        .map(|p| {
            let digit = |c: u8| (c as char).to_digit(16);
            Some((digit(p[0])? << 4 | digit(p[1])?) as u8)
        })
        .collect::<Option<_>>()
        .ok_or_else(invalid)
}
