//! Deluge SDK example: a DIN MIDI → CV/gate converter.
//!
//! Note-on sets CV channel 0 to the note's pitch (1 V/oct) and raises gate 0;
//! note-off (or note-on with velocity 0) drops the gate. Exercises `midi()`,
//! `cv()`, and `gate()` together.
//!
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![feature(impl_trait_in_assoc_type)]

use deluge::prelude::*;

/// MIDI note → volts at 1 V/octave (note 0 = 0 V, +1 V per 12 semitones).
fn note_to_volts(note: u8) -> f32 {
    note as f32 / 12.0
}

#[deluge::app]
async fn main(dlg: Deluge) {
    let (mut midi_in, _midi_out) = dlg.midi();
    let mut cv = dlg.cv();
    let mut gate = dlg.gate();

    loop {
        // Each message arrives whole, as a UMP packet: running status and the
        // real-time bytes that may interleave a message are the decoder's job.
        let msg = midi_in.recv().await;
        let w0 = msg.ump.words[0];
        if msg.ump.kind() != deluge::midi::kind::MIDI1_VOICE {
            continue; // not a channel voice message
        }
        let (status, note, velocity) = ((w0 >> 16) as u8 & 0xF0, (w0 >> 8) as u8, w0 as u8);
        match status {
            0x90 if velocity > 0 => {
                cv.set_volts(0, note_to_volts(note)).await;
                gate.set(0, true);
            }
            // Note off, or note on at velocity 0.
            0x80 | 0x90 => gate.set(0, false),
            _ => {}
        }
    }
}
