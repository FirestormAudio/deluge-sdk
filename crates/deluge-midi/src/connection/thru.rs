//! Passing one connection's input to another's [`Sender`](super::Sender).

use crate::wire::{Sysex7Status, Ump, kind, sysex7_bytes};

/// Tracks the SysEx open in each group of a stream passed through, to say when its source broke one off: a message of
/// that group arriving inside it (a status byte inside a DIN dump), or a new SysEx starting there (a host gone
/// mid-dump, then back). A receiver ends such a SysEx unclosed, and the sender passing it on would hold every later
/// message of its scope behind it; ending it there first ([`Sender::end_sysex`](super::Sender::end_sysex)) is what
/// the source's own wire did.
#[derive(Clone, Copy, Debug, Default)]
pub struct Thru {
    open: u16,
}

impl Thru {
    pub const fn new() -> Self {
        Self { open: 0 }
    }

    /// Notes `ump`, about to be passed on, and returns the group whose SysEx it broke off, to end at the destination
    /// before `ump` goes; `None` when nothing was broken off. Real-time messages break nothing.
    pub fn broken(&mut self, ump: &Ump) -> Option<u8> {
        let group = ump.group() & 0x0F;
        let bit = 1u16 << group;
        let was_open = self.open & bit != 0;
        match sysex7_bytes(ump).map(|(status, _)| status) {
            Some(Sysex7Status::Start) => {
                self.open |= bit;
                was_open.then_some(group)
            }
            Some(Sysex7Status::Complete) => {
                self.open &= !bit;
                was_open.then_some(group)
            }
            Some(Sysex7Status::End) => {
                self.open &= !bit;
                None
            }
            Some(Sysex7Status::Continue) => None,
            None if is_realtime(ump) => None,
            None => {
                self.open &= !bit;
                was_open.then_some(group)
            }
        }
    }
}

fn is_realtime(ump: &Ump) -> bool {
    ump.kind() == kind::SYSTEM && (ump.words[0] >> 16) & 0xFF >= 0xF8
}
