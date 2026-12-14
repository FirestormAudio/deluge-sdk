//! Host MIDI bridge: virtual MIDI ports wired to the in-process panel.
//!
//! Creates four virtual ports (ALSA on Linux, CoreMIDI on macOS):
//!   - **Deluge Sim In** — connect a keyboard / DAW *to* this port; incoming
//!     bytes are pushed to the app via [`SharedPanel::push_midi_in`], so the
//!     app's `midi().recv()` receives them (and the rack's MIDI-IN dot flashes).
//!   - **Deluge Sim Out** — the app's `midi().send()` bytes are drained from the
//!     panel and forwarded here, so a DAW connected to this port hears them.
//!   - **Deluge Sim USB In** / **Deluge Sim USB Out** — the same for the app's
//!     USB-MIDI port (`usb_midi()`), a port of its own.
//!
//! Virtual ports mean no device picking: the user wires their gear to the
//! sim's ports. On platforms without virtual-port support the bridge is a no-op.

use crate::link::SharedPanel;

/// Keeps the MIDI connections alive for the simulator's lifetime (dropping the
/// input connection closes the virtual port; the output thread is detached).
pub struct MidiBridge {
    _input: Option<midir::MidiInputConnection<()>>,
    _usb_input: Option<midir::MidiInputConnection<()>>,
}

/// Start the bridge, creating the virtual ports: "Deluge Sim In"/"Deluge Sim Out" for the DIN ports and
/// "Deluge Sim USB In"/"Deluge Sim USB Out" for the app's USB-MIDI port. Failures are logged and the bridge degrades
/// to a no-op so the simulator still runs.
#[cfg(unix)]
pub fn start(panel: SharedPanel) -> MidiBridge {
    let din = {
        let (into, from) = (panel.clone(), panel.clone());
        port_pair(
            "Deluge Sim In",
            "Deluge Sim Out",
            move |msg| into.push_midi_in(msg),
            move || from.drain_midi_out(),
        )
    };
    let usb = {
        let (into, from) = (panel.clone(), panel);
        port_pair(
            "Deluge Sim USB In",
            "Deluge Sim USB Out",
            move |msg| into.push_usb_midi_in(msg),
            move || from.drain_usb_midi_out(),
        )
    };
    MidiBridge {
        _input: din,
        _usb_input: usb,
    }
}

/// One virtual port pair: what arrives on `in_name` goes to `into`; what `drain` returns goes out on `out_name`.
#[cfg(unix)]
fn port_pair(
    in_name: &'static str,
    out_name: &'static str,
    into: impl Fn(&[u8]) + Send + 'static,
    drain: impl Fn() -> Vec<u8> + Send + 'static,
) -> Option<midir::MidiInputConnection<()>> {
    use midir::os::unix::{VirtualInput, VirtualOutput};

    // Input: a virtual port the user's gear connects to; forward bytes to the app.
    let input = match midir::MidiInput::new("deluge-sim") {
        Ok(mi) => match mi.create_virtual(in_name, move |_ts, msg, _| into(msg), ()) {
            Ok(conn) => {
                log::info!("MIDI bridge: virtual input port '{in_name}' ready");
                Some(conn)
            }
            Err(e) => {
                log::warn!("MIDI bridge: no input port '{in_name}' ({e})");
                None
            }
        },
        Err(e) => {
            log::warn!("MIDI bridge: MIDI input unavailable ({e})");
            None
        }
    };

    // Output: drain the app's MIDI-out and forward to a virtual output port.
    let out = midir::MidiOutput::new("deluge-sim")
        .map_err(|e| e.to_string())
        .and_then(|mo| mo.create_virtual(out_name).map_err(|e| e.to_string()));
    match out {
        Ok(mut conn) => {
            log::info!("MIDI bridge: virtual output port '{out_name}' ready");
            std::thread::Builder::new()
                .name("deluge-midi-out".into())
                .spawn(move || {
                    // midir's backends take one whole message a send; a drain may end mid-message.
                    let mut splitter = Splitter::default();
                    loop {
                        splitter.push(&drain(), |msg| {
                            let _ = conn.send(msg);
                        });
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                })
                .ok();
        }
        Err(e) => log::warn!("MIDI bridge: no output port '{out_name}' ({e})"),
    }
    input
}

/// Cuts the app's MIDI-out byte stream into whole messages, as midir sends them: a message cut by a drain waits for
/// its rest, a SysEx is sent whole once its F7 arrives, and real-time bytes go at once, inside a SysEx too. Data bytes
/// with no status are dropped (the SDK's encoder uses no running status).
#[derive(Default)]
#[cfg_attr(not(unix), allow(dead_code))] // the bridge that uses it is unix-only
struct Splitter {
    msg: Vec<u8>,
    /// Bytes the message being gathered takes; 0 while none is, `usize::MAX` for a SysEx.
    want: usize,
}

impl Splitter {
    fn push(&mut self, bytes: &[u8], mut send: impl FnMut(&[u8])) {
        for &b in bytes {
            if b >= 0xF8 {
                send(&[b]);
                continue;
            }
            if b == 0xF7 && self.want == usize::MAX {
                self.msg.push(b);
                send(&self.msg);
                self.msg.clear();
                self.want = 0;
                continue;
            }
            if b & 0x80 != 0 {
                self.msg.clear();
                self.msg.push(b);
                self.want = match b {
                    0xF0 => usize::MAX,
                    0xC0..=0xDF | 0xF1 | 0xF3 => 2,
                    0xF2 | 0x80..=0xEF => 3,
                    _ => 1, // F6, and F4/F5/F7 that carry no data
                };
            } else if self.want != 0 {
                self.msg.push(b);
            }
            if self.want != usize::MAX && self.want != 0 && self.msg.len() == self.want {
                send(&self.msg);
                self.msg.clear();
                self.want = 0;
            }
        }
    }
}

/// No-op bridge on platforms without virtual-port support.
#[cfg(not(unix))]
pub fn start(_panel: SharedPanel) -> MidiBridge {
    log::info!("MIDI bridge: virtual ports are not supported on this platform");
    MidiBridge {
        _input: None,
        _usb_input: None,
    }
}

#[cfg(test)]
mod tests {
    use super::Splitter;

    fn split(s: &mut Splitter, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        s.push(bytes, |m| out.push(m.to_vec()));
        out
    }

    #[test]
    fn whole_messages_come_out_one_at_a_time() {
        let mut s = Splitter::default();
        assert_eq!(
            split(
                &mut s,
                &[0x90, 0x3C, 0x40, 0xC0, 0x05, 0xF8, 0x80, 0x3C, 0x00]
            ),
            [
                vec![0x90, 0x3C, 0x40],
                vec![0xC0, 0x05],
                vec![0xF8],
                vec![0x80, 0x3C, 0x00]
            ]
        );
    }

    #[test]
    fn a_message_split_across_drains_comes_out_whole() {
        let mut s = Splitter::default();
        assert!(split(&mut s, &[0x90, 0x3C]).is_empty());
        assert_eq!(split(&mut s, &[0x40]), [vec![0x90, 0x3C, 0x40]]);
    }

    #[test]
    fn a_sysex_comes_out_whole_with_real_time_passing_it() {
        let mut s = Splitter::default();
        assert!(split(&mut s, &[0xF0, 1, 2]).is_empty());
        assert_eq!(split(&mut s, &[3, 0xF8, 4]), [vec![0xF8]]);
        assert_eq!(split(&mut s, &[0xF7]), [vec![0xF0, 1, 2, 3, 4, 0xF7]]);
    }

    #[test]
    fn a_stray_data_byte_is_dropped() {
        let mut s = Splitter::default();
        assert_eq!(split(&mut s, &[0x40, 0xFE]), [vec![0xFE]]);
    }
}
