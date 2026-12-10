//! The loader's side of the probe-launch mailbox ([`deluge_image::probe`]): what it writes when it
//! starts holding, what it does with a launch request, and how a hold ends.
//!
//! A refused request is answered in the mailbox before anything is shown: its code at
//! [`REFUSAL_CODE`], then [`HELD`]. Whatever the loader does next (the refusal screen, or the
//! menu winning and ending the hold), the probe never reads a stale `0`.

use deluge_image::probe::{
    HELD, MAILBOX_LEN, MailboxState, ProbeError, ProbeLaunch, REFUSAL_CODE, mailbox_state,
    parse_launch,
};

use crate::place::{Handoff, PlaceError};

/// The mailbox, word by word, as the probe also reaches it.
pub trait Mailbox {
    /// The word at `offset`, read after every access before it.
    fn read(&mut self, offset: usize) -> u32;
    /// Write `word` at `offset`, visible to the probe before any access after it.
    fn write(&mut self, offset: usize, word: u32);
}

/// The code a request the hand-off could not route shows.
pub const ROUTE_CODE: u32 = 36;

/// Why a launch request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The request failed its own checks.
    Request(ProbeError),
    /// A descriptor the hand-off could not route.
    Route(PlaceError),
}

impl Refusal {
    /// The number `PROBE BAD` shows and [`REFUSAL_CODE`] holds: [`ProbeError::code`], or
    /// [`ROUTE_CODE`].
    pub fn code(self) -> u32 {
        match self {
            Self::Request(e) => e.code(),
            Self::Route(_) => ROUTE_CODE,
        }
    }
}

/// An accepted request: what the probe wrote, and the hand-off that launches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// The checked request; its descriptors are the ranges to invalidate before the launch.
    pub request: ProbeLaunch,
    /// What the trampoline needs.
    pub handoff: Handoff,
}

/// Start holding: no refusal yet, then [`HELD`].
pub fn hold(mb: &mut impl Mailbox) {
    mb.write(REFUSAL_CODE, 0);
    mb.write(0, HELD);
}

/// The probe's launch request, if it has written one: `None` while there is none. A request is
/// consumed (the state word `0`) once copied out; a refused one is answered at once, its code
/// at [`REFUSAL_CODE`] and then [`HELD`].
pub fn take_request(mb: &mut impl Mailbox) -> Option<Result<Launch, Refusal>> {
    if mailbox_state(mb.read(0)) != MailboxState::LaunchRequest {
        return None;
    }
    let mut snapshot = [0u8; MAILBOX_LEN];
    for (i, chunk) in snapshot.chunks_exact_mut(4).enumerate() {
        chunk.copy_from_slice(&mb.read(i * 4).to_le_bytes());
    }
    mb.write(0, 0);
    let result = parse_launch(&snapshot)
        .map_err(Refusal::Request)
        .and_then(|request| {
            Handoff::from_probe(&request)
                .map(|handoff| Launch { request, handoff })
                .map_err(Refusal::Route)
        });
    if let Err(refusal) = result {
        mb.write(REFUSAL_CODE, refusal.code());
        mb.write(0, HELD);
    }
    Some(result)
}

/// End the hold: the menu took over, so the probe must not write the staging window. Only a
/// [`HELD`] mailbox is ended, and a request already written when the menu wins is left alone.
/// The read and the write are not atomic against the probe's writes: a request written between
/// them is erased, and the probe reads `0` as it would for a launch.
pub fn release(mb: &mut impl Mailbox) {
    if mailbox_state(mb.read(0)) == MailboxState::Held {
        mb.write(0, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deluge_image::elf::SegDesc;
    use deluge_image::probe::{HOLD_REQUEST, LAUNCH_REQUEST, encode_launch};
    use std::vec::Vec;

    /// The mailbox as words, logging every write in order.
    struct Fake {
        words: [u32; MAILBOX_LEN / 4],
        writes: Vec<(usize, u32)>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                words: [0; MAILBOX_LEN / 4],
                writes: Vec::new(),
            }
        }

        fn with_bytes(bytes: &[u8]) -> Self {
            let mut f = Self::new();
            for (w, c) in f.words.iter_mut().zip(bytes.chunks_exact(4)) {
                *w = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            }
            f
        }
    }

    impl Mailbox for Fake {
        fn read(&mut self, offset: usize) -> u32 {
            self.words[offset / 4]
        }
        fn write(&mut self, offset: usize, word: u32) {
            self.words[offset / 4] = word;
            self.writes.push((offset, word));
        }
    }

    const ENTRY: u32 = 0x2009_2060;

    fn sram() -> SegDesc {
        SegDesc {
            src: 0x0FD9_2060,
            dst: ENTRY,
            filesz: 0x10,
            zero_extra: 0,
        }
    }

    fn request() -> Fake {
        let (bytes, _) = encode_launch(ENTRY, &[sram()]).unwrap();
        Fake::with_bytes(&bytes)
    }

    #[test]
    fn holding_clears_the_refusal_before_it_says_held() {
        let mut mb = Fake::new();
        mb.words[0] = HOLD_REQUEST;
        mb.words[REFUSAL_CODE / 4] = 0xDEAD_BEEF;
        hold(&mut mb);
        assert_eq!(mb.writes, [(REFUSAL_CODE, 0), (0, HELD)]);
    }

    #[test]
    fn no_request_is_no_answer() {
        for state in [0, HOLD_REQUEST, HELD] {
            let mut mb = Fake::new();
            mb.words[0] = state;
            assert!(take_request(&mut mb).is_none());
            assert!(mb.writes.is_empty());
        }
    }

    #[test]
    fn an_accepted_request_is_consumed_and_handed_over() {
        let mut mb = request();
        let launch = take_request(&mut mb).unwrap().unwrap();
        assert_eq!(launch.request.descs(), &[sram()]);
        assert_eq!(launch.handoff.entry(), ENTRY);
        assert_eq!(launch.handoff.moves(), &[sram()]);
        assert_eq!(mb.writes, [(0, 0)]);
    }

    #[test]
    fn a_refused_request_answers_held_with_its_code() {
        let mut mb = request();
        mb.words[0x08 / 4] ^= 4; // the entry, under the CRC
        let refusal = take_request(&mut mb).unwrap().unwrap_err();
        assert_eq!(refusal, Refusal::Request(ProbeError::Crc));
        // Consumed first, then the code, then HELD last: the probe reads the code once it sees
        // HELD.
        assert_eq!(mb.writes, [(0, 0), (REFUSAL_CODE, 31), (0, HELD)]);
    }

    #[test]
    fn a_bad_count_is_refused_with_its_code() {
        let mut mb = request();
        mb.words[0x0C / 4] = 0;
        assert_eq!(
            take_request(&mut mb).unwrap().unwrap_err().code(),
            ProbeError::Count.code()
        );
        assert_eq!(mb.words[REFUSAL_CODE / 4], 32);
        assert_eq!(mb.words[0], HELD);
    }

    #[test]
    fn refusal_codes() {
        assert_eq!(Refusal::Request(ProbeError::Move(2)).code(), 33);
        assert_eq!(Refusal::Request(ProbeError::Entry).code(), 34);
        assert_eq!(Refusal::Route(PlaceError::TooMany).code(), ROUTE_CODE);
        assert_eq!(ROUTE_CODE, 36);
    }

    #[test]
    fn after_a_refusal_the_menu_still_ends_the_hold() {
        let mut mb = request();
        mb.words[0x08 / 4] ^= 4;
        let _ = take_request(&mut mb);
        release(&mut mb);
        assert_eq!(mb.words[0], 0);
    }

    #[test]
    fn release_ends_only_a_hold() {
        let mut mb = Fake::new();
        mb.words[0] = HELD;
        release(&mut mb);
        assert_eq!(mb.writes, [(0, 0)]);
        for state in [LAUNCH_REQUEST, HOLD_REQUEST, 0] {
            let mut mb = Fake::new();
            mb.words[0] = state;
            release(&mut mb);
            assert!(mb.writes.is_empty(), "{state:#x}");
        }
    }
}
