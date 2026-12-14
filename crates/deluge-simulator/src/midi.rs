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
                    loop {
                        let bytes = drain();
                        if !bytes.is_empty() {
                            let _ = conn.send(&bytes);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                })
                .ok();
        }
        Err(e) => log::warn!("MIDI bridge: no output port '{out_name}' ({e})"),
    }
    input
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
