//! Where a view's stream comes from: the J-Link RTT port, the MIDI debug cable, the SDK's CDC port, or a capture
//! played back. Each hands over the stream's bytes as they come and, where the transport has a way back, sets a
//! channel's level on the device.

use std::io;

use super::dcap::{self, Chunk};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) enum Transport {
    #[serde(rename = "jlink-rtt")]
    JlinkRtt,
    #[serde(rename = "usb-sysex")]
    UsbSysex,
    #[serde(rename = "usb-cdc")]
    UsbCdc,
    #[serde(rename = "replay")]
    Replay,
}

impl Transport {
    /// The name the protocol and the capture header give it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Transport::JlinkRtt => "jlink-rtt",
            Transport::UsbSysex => "usb-sysex",
            Transport::UsbCdc => "usb-cdc",
            Transport::Replay => "replay",
        }
    }
}

/// One wait on a source.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Read {
    /// The stream's next bytes.
    Frames(Vec<u8>),
    /// What the ring held after a fault, read from the halted core: a replay's, as its capture recorded it.
    Postmortem(Vec<u8>),
    /// Nothing arrived in the wait.
    Idle,
    /// The connection was lost (a reset, an unplug) and is back: the stream starts again, with a heartbeat.
    Reconnected,
    /// There will be no more: a replay's end.
    Ended,
}

pub(crate) trait Source: Send {
    fn transport(&self) -> Transport;
    /// Waits up to about 50 ms for bytes.
    fn read(&mut self) -> io::Result<Read>;
    /// Sets the channel whose name hashes (FNV-1a) to @p hash to level @p level on the device; an error when this
    /// source has no way to the device.
    fn set_level(&mut self, hash: u32, level: u8) -> io::Result<()>;
}

/// A capture's frames and post-mortem reads, each chunk once in its place, then `Ended`.
pub(crate) struct Replay {
    reads: std::vec::IntoIter<Read>,
}

impl Replay {
    pub(crate) fn new(reader: &dcap::Reader) -> Self {
        let reads: Vec<Read> = reader
            .chunks()
            .filter_map(|c| match c {
                Chunk::Frames { bytes, .. } => Some(Read::Frames(bytes.clone())),
                Chunk::Postmortem { bytes } => Some(Read::Postmortem(bytes.clone())),
                _ => None,
            })
            .collect();
        Self {
            reads: reads.into_iter(),
        }
    }
}

impl Source for Replay {
    fn transport(&self) -> Transport {
        Transport::Replay
    }

    fn read(&mut self) -> io::Result<Read> {
        Ok(self.reads.next().unwrap_or(Read::Ended))
    }

    fn set_level(&mut self, _hash: u32, _level: u8) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "a replay has no device to set a level on",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::dcap::{Header, Writer};

    #[test]
    fn replay_yields_each_frames_and_postmortem_chunk_once_then_ends() {
        let header = Header {
            build_id: vec![1],
            elf_path: String::new(),
            elf_sha256: [0; 32],
            transport: "jlink-rtt".into(),
            wall_start_ms: 0,
            tick_hz: 1000,
        };
        let mut w = Writer::create(Vec::new(), &header).unwrap();
        w.frames(0, 0, &[1, 2]).unwrap();
        w.chunk(&Chunk::Mark {
            device_ns: 1,
            label: "m".into(),
        })
        .unwrap();
        w.frames(1, 5, &[3]).unwrap();
        w.chunk(&Chunk::Postmortem { bytes: vec![4] }).unwrap();
        let reader = dcap::Reader::parse(&w.into_inner()).unwrap();
        let mut r = Replay::new(&reader);
        assert_eq!(r.read().unwrap(), Read::Frames(vec![1, 2]));
        assert_eq!(r.read().unwrap(), Read::Frames(vec![3]));
        assert_eq!(r.read().unwrap(), Read::Postmortem(vec![4]));
        assert_eq!(r.read().unwrap(), Read::Ended);
        assert_eq!(r.read().unwrap(), Read::Ended);
        assert!(r.set_level(1, 2).is_err());
    }
}
