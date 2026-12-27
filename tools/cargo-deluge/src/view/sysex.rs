//! The MIDI debug cable: the event frames a Deluge drains to it in sysex, and the commands that start the drain and
//! set channel levels. Event frames arrive as `F0 00 21 7B 01 03 41 <frames, packed 8 bits to 7> F7`, the same
//! frames a probe reads from RTT up 0.

use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use midir::{Ignore, MidiInput, MidiInputConnection, MidiOutput, MidiOutputConnection};

use super::source::{Read, Source, Transport};

/// The developer sysex header and the debug namespace.
pub(crate) const HEADER: [u8; 6] = [0xF0, 0x00, 0x21, 0x7B, 0x01, 0x03];
/// The debug namespace's commands: start or stop the drain, set a channel's level, and the device's event frames.
const ENABLE: u8 = 0x00;
const LEVEL: u8 = 0x04;
const EVENT_FRAMES: u8 = 0x41;

/// The bytes the device packed 8 bits to 7: groups of a high-bits byte and up to seven low-7 bytes.
pub(crate) fn unpack_8to7(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() * 7 / 8);
    for group in data.chunks(8) {
        let (high, low) = (group[0], &group[1..]);
        out.extend(
            low.iter()
                .enumerate()
                .map(|(i, &b)| b | if high & (1 << i) != 0 { 0x80 } else { 0 }),
        );
    }
    out
}

/// The event frames an event-frames message carries; `None` for any other message.
pub(crate) fn frames_of(message: &[u8]) -> Option<Vec<u8>> {
    let body = message.strip_prefix(HEADER.as_slice())?;
    let (&command, rest) = body.split_first()?;
    let packed = rest.strip_suffix(&[0xF7])?;
    (command == EVENT_FRAMES).then(|| unpack_8to7(packed))
}

/// The command that starts (or stops) the device draining its event ring to the cable it arrives on.
pub(crate) fn enable_message(on: bool) -> Vec<u8> {
    [&HEADER[..], &[ENABLE, u8::from(on), 0xF7]].concat()
}

/// The command that sets the channel whose name hashes to @p hash to @p level: the hash in five 7-bit bytes, low
/// first, then the level.
pub(crate) fn level_message(hash: u32, level: u8) -> Vec<u8> {
    let mut m = HEADER.to_vec();
    m.push(LEVEL);
    m.extend((0..5).map(|i| ((hash >> (7 * i)) & 0x7F) as u8));
    m.extend([level, 0xF7]);
    m
}

/// Whole sysex messages from MIDI input chunks: a backend may split one, and bytes outside a message (real-time
/// bytes, other messages) are not part of any.
#[derive(Default)]
pub(crate) struct Assembler {
    /// The message in progress, from its `F0`; empty between messages.
    buf: Vec<u8>,
}

impl Assembler {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut done = Vec::new();
        for &b in bytes {
            match b {
                0xF0 => self.buf = vec![b],
                0xF7 if !self.buf.is_empty() => {
                    self.buf.push(b);
                    done.push(std::mem::take(&mut self.buf));
                }
                // A real-time byte may come inside a sysex message and is not part of it.
                0xF8..=0xFF => {}
                // Any other status byte ends a message without its F7.
                0x80..=0xF7 => self.buf.clear(),
                _ if !self.buf.is_empty() => self.buf.push(b),
                _ => {}
            }
        }
        done
    }
}

/// How long a vanished port is waited for, how often it is looked for, and how often a present one is checked.
const REOPEN_FOR: Duration = Duration::from_secs(30);
const REOPEN_EVERY: Duration = Duration::from_millis(500);
const CHECK_EVERY: Duration = Duration::from_secs(1);
const CLIENT: &str = "cargo deluge view";

fn midi_error(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("MIDI: {e}"))
}

/// One open cable: the input connection feeding frames to `rx`, the output the commands go out on.
struct Cable {
    name: String,
    _input: MidiInputConnection<Assembler>,
    output: MidiOutputConnection,
    rx: Receiver<Vec<u8>>,
}

impl Cable {
    /// The first input port whose name contains @p hint, and the output port of the same name; the drain started.
    fn open(hint: &str) -> io::Result<Self> {
        let mut input = MidiInput::new(CLIENT).map_err(midi_error)?;
        // The event frames are sysex, which midir filters by default.
        input.ignore(Ignore::None);
        let (port, name) = input
            .ports()
            .into_iter()
            .find_map(|p| {
                input
                    .port_name(&p)
                    .ok()
                    .filter(|n| n.contains(hint))
                    .map(|n| (p, n))
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no MIDI input port named like {hint:?}"),
                )
            })?;
        let output = MidiOutput::new(CLIENT).map_err(midi_error)?;
        let out_port = output
            .ports()
            .into_iter()
            .find(|p| output.port_name(p).is_ok_and(|n| n == name))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no MIDI output port {name:?}"),
                )
            })?;
        let (tx, rx) = mpsc::channel();
        let input = input
            .connect(
                &port,
                "events",
                move |_, bytes, asm: &mut Assembler| {
                    for m in asm.push(bytes) {
                        if let Some(frames) = frames_of(&m) {
                            let _ = tx.send(frames);
                        }
                    }
                },
                Assembler::new(),
            )
            .map_err(midi_error)?;
        let mut output = output.connect(&out_port, "commands").map_err(midi_error)?;
        output.send(&enable_message(true)).map_err(midi_error)?;
        Ok(Self {
            name,
            _input: input,
            output,
            rx,
        })
    }

    fn present(&self) -> bool {
        MidiInput::new(CLIENT)
            .map(|i| {
                i.ports()
                    .iter()
                    .any(|p| i.port_name(p).is_ok_and(|n| n == self.name))
            })
            .unwrap_or(true)
    }
}

pub(crate) struct Sysex {
    hint: String,
    cable: Cable,
    checked: Instant,
}

impl Sysex {
    /// The first MIDI port whose name contains @p port_hint (`Deluge` without one), its drain started.
    pub(crate) fn open(port_hint: Option<&str>) -> io::Result<Self> {
        let hint = port_hint.unwrap_or("Deluge").to_owned();
        Ok(Self {
            cable: Cable::open(&hint)?,
            hint,
            checked: Instant::now(),
        })
    }

    pub(crate) fn port_name(&self) -> &str {
        &self.cable.name
    }

    fn reopen(&mut self) -> io::Result<()> {
        let started = Instant::now();
        loop {
            std::thread::sleep(REOPEN_EVERY);
            match Cable::open(&self.hint) {
                Ok(c) => {
                    self.cable = c;
                    return Ok(());
                }
                Err(e) if started.elapsed() >= REOPEN_FOR => return Err(e),
                Err(_) => {}
            }
        }
    }
}

impl Source for Sysex {
    fn transport(&self) -> Transport {
        Transport::UsbSysex
    }

    fn read(&mut self) -> io::Result<Read> {
        match self.cable.rx.recv_timeout(Duration::from_millis(50)) {
            Ok(frames) => return Ok(Read::Frames(frames)),
            Err(RecvTimeoutError::Disconnected) => {}
            // The backend says nothing when a port goes, so whether it is still there is asked now and then.
            Err(RecvTimeoutError::Timeout) => {
                if self.checked.elapsed() < CHECK_EVERY {
                    return Ok(Read::Idle);
                }
                self.checked = Instant::now();
                if self.cable.present() {
                    return Ok(Read::Idle);
                }
            }
        }
        self.reopen()?;
        Ok(Read::Reconnected)
    }

    fn set_level(&mut self, hash: u32, level: u8) -> io::Result<()> {
        self.cable
            .output
            .send(&level_message(hash, level))
            .map_err(midi_error)
    }
}

impl Drop for Sysex {
    fn drop(&mut self) {
        let _ = self.cable.output.send(&enable_message(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_to_seven_unpacking_restores_high_bits() {
        // A group: a high-bits byte, then up to seven low-7 bytes.
        assert_eq!(
            unpack_8to7(&[0b0000_0101, 0x01, 0x02, 0x03]),
            vec![0x81, 0x02, 0x83]
        );
        let full = [0x7F, 1, 2, 3, 4, 5, 6, 7, 0x01, 0x10];
        assert_eq!(
            unpack_8to7(&full),
            [0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x90]
        );
    }

    #[test]
    fn only_event_frame_messages_carry_frames() {
        let mut m = HEADER.to_vec();
        m.extend([0x41, 0x00, 0x02, 0x10, 0x00, 0xF7]);
        assert_eq!(frames_of(&m), Some(vec![0x02, 0x10, 0x00]));
        let mut other = HEADER.to_vec();
        other.extend([0x04, 0xF7]);
        assert_eq!(frames_of(&other), None);
        assert_eq!(frames_of(&[0xF0, 0x7E, 0xF7]), None);
    }

    #[test]
    fn the_level_and_enable_commands_are_the_firmwares() {
        assert_eq!(
            enable_message(true),
            [&HEADER[..], &[0x00, 1, 0xF7]].concat()
        );
        assert_eq!(
            enable_message(false),
            [&HEADER[..], &[0x00, 0, 0xF7]].concat()
        );
        let h = 0x1234_5678u32;
        let mut want = HEADER.to_vec();
        want.push(0x04);
        want.extend((0..5).map(|i| ((h >> (7 * i)) & 0x7F) as u8));
        want.extend([3, 0xF7]);
        assert_eq!(level_message(h, 3), want);
        // The firmware's `tools/sysex_events.py`: `level_message("audio", "info")`, the channel's hash 0xe0613999.
        assert_eq!(
            level_message(deluge_events::channel_hash(b"audio"), 2),
            [240, 0, 33, 123, 1, 3, 4, 25, 115, 4, 3, 14, 2, 247]
        );
    }

    #[test]
    fn a_message_split_across_chunks_is_reassembled_and_stray_bytes_dropped() {
        let mut a = Assembler::new();
        assert!(a.push(&[0xF8, 0xF0, 0x00, 0x21]).is_empty());
        assert_eq!(
            a.push(&[0x7B, 0xF7, 0x90]),
            vec![vec![0xF0, 0x00, 0x21, 0x7B, 0xF7]]
        );
    }

    #[test]
    fn a_real_time_byte_inside_a_message_is_not_part_of_it_and_a_status_byte_ends_it() {
        let mut a = Assembler::new();
        assert_eq!(
            a.push(&[0xF0, 0x01, 0xF8, 0x02, 0xF7]),
            vec![vec![0xF0, 0x01, 0x02, 0xF7]]
        );
        assert!(a.push(&[0xF0, 0x01, 0x90, 0x40, 0xF7]).is_empty());
    }
}
