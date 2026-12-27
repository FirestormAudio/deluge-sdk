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
