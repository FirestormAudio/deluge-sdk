//! The mailbox through which a debug probe has the loader launch an image the probe wrote.
//!
//! A probe cannot write SRAM under the running loader, and cannot do the trampoline's cache work
//! itself. So the loader does both:
//!
//! 1. The probe writes [`HOLD_REQUEST`] and resets the board.
//! 2. The loader sees the request, keeps its menu up with no auto-boot, cleans its caches, clears
//!    [`REFUSAL_CODE`] and writes [`HELD`].
//! 3. The probe writes each segment through the uncached mirror: SDRAM ones in place, SRAM ones
//!    into the staging window. It then writes the request whole, from `0x04` (the CRC, entry,
//!    count and descriptors), and, last, [`LAUNCH_REQUEST`]. Each request is written whole after
//!    [`HELD`], never patched over an earlier one: a refusal overwrites the entry word.
//! 4. The loader checks the request, invalidates the written ranges and launches through its
//!    trampoline.
//!
//! The mailbox is in data-retention RAM, which no reset clears and nothing else uses at this
//! address.
//!
//! | Offset | Field | Value |
//! |---|---|---|
//! | `0x00` | `state` u32 | [`HOLD_REQUEST`], [`HELD`], [`LAUNCH_REQUEST`]; `0` once consumed |
//! | `0x04` | `crc` u32 | `crc32` of `0x08..0x10 + 16 * count` |
//! | `0x08` | `entry` u32 | the app's entry; while held, the refusal code ([`REFUSAL_CODE`]) |
//! | `0x0C` | `count` u32 | `1..=MAX_PHDRS` |
//! | `0x10` | descriptors | `count` × `SegDesc { src, dst, filesz, zero_extra }` |
//!
//! An SRAM `dst` has `src` at its staging address; an SDRAM `dst` has `src == dst` (written in
//! place, listed so the loader can invalidate it). Each descriptor covers `filesz + zero_extra`
//! bytes at `dst`, at least one, and no two descriptors overlap. The entry is compared with each
//! `dst` as written, so a mirror-addressed segment needs a mirror-addressed entry.
//!
//! The state word is the handshake: the loader writes `0` as soon as it has copied a launch
//! request out. `0` means consumed, not accepted: if the loader refuses the request, it writes the
//! refusal's code ([`ProbeError::code`], or 36 for a request the hand-off could not route) at
//! [`REFUSAL_CODE`] and then [`HELD`] again a moment later, before it shows `PROBE BAD` /
//! `CODE nn`; the probe may then write a corrected request. The launch itself never answers.

use crate::crc::crc32;
use crate::elf::{MAX_PHDRS, SegDesc, SegmentPlacement, mirror_to_phys, place_segment};

/// The mailbox's address in data-retention RAM.
pub const MAILBOX_ADDR: u32 = 0x2000_F000;
/// The mailbox's largest extent.
pub const MAILBOX_LEN: usize = 0x10 + 16 * MAX_PHDRS;
/// `b"PHLD"`: the probe asks the next boot to hold in the menu.
pub const HOLD_REQUEST: u32 = u32::from_le_bytes(*b"PHLD");
/// `b"LHLD"`: the loader holds, its caches clean.
pub const HELD: u32 = u32::from_le_bytes(*b"LHLD");
/// `b"PLCH"`: the probe's image and descriptors are written.
pub const LAUNCH_REQUEST: u32 = u32::from_le_bytes(*b"PLCH");
/// The word that, while the state word reads [`HELD`], holds why the last request was refused:
/// `0` when none was, else the code `PROBE BAD` shows (31–34 or 36). It holds the code only until
/// the probe starts its next request, whose entry overwrites it; so the probe writes each request
/// whole, from `0x04`, after [`HELD`].
pub const REFUSAL_CODE: usize = 0x08;

/// What the mailbox's first word says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailboxState {
    /// No request.
    Empty,
    /// The probe asked for a hold.
    HoldRequest,
    /// The loader is holding.
    Held,
    /// The probe's image is written and awaits launch.
    LaunchRequest,
}

/// The state its first word names; anything else is [`MailboxState::Empty`].
pub fn mailbox_state(word: u32) -> MailboxState {
    match word {
        HOLD_REQUEST => MailboxState::HoldRequest,
        HELD => MailboxState::Held,
        LAUNCH_REQUEST => MailboxState::LaunchRequest,
        _ => MailboxState::Empty,
    }
}

/// Why a launch request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeError {
    /// The CRC over the entry, count and descriptors does not match.
    Crc,
    /// No descriptors, or more than [`MAX_PHDRS`].
    Count,
    /// This descriptor is not where the loader would put its segment.
    Move(u8),
    /// The entry is misaligned or not inside a described segment.
    Entry,
    /// The request is shorter than its own count says.
    Truncated,
}

impl ProbeError {
    /// A stable number for the refusal, from 31: 31 CRC, 32 count, 33 a descriptor, 34 entry,
    /// 35 truncated. The loader parses the whole mailbox, which is never short, so only a host
    /// parser of a partial request ever sees 35.
    pub fn code(self) -> u32 {
        match self {
            Self::Crc => 31,
            Self::Count => 32,
            Self::Move(_) => 33,
            Self::Entry => 34,
            Self::Truncated => 35,
        }
    }
}

/// A checked launch request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeLaunch {
    /// The app's entry address.
    pub entry: u32,
    descs: [SegDesc; MAX_PHDRS],
    count: u8,
}

impl ProbeLaunch {
    /// The segments the probe wrote.
    pub fn descs(&self) -> &[SegDesc] {
        &self.descs[..usize::from(self.count)]
    }
}

fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// The physical range a descriptor's segment runs in.
fn run_range(dst: u32, mem: u32) -> (u64, u64) {
    let lo = u64::from(mirror_to_phys(dst));
    (lo, lo + u64::from(mem))
}

fn check(entry: u32, descs: &[SegDesc]) -> Result<(), ProbeError> {
    if descs.is_empty() || descs.len() > MAX_PHDRS {
        return Err(ProbeError::Count);
    }
    for (i, d) in descs.iter().enumerate() {
        let bad = ProbeError::Move(i as u8);
        let mem = d.filesz.checked_add(d.zero_extra).ok_or(bad)?;
        if mem == 0 {
            return Err(bad);
        }
        match place_segment(d.dst, mem) {
            Ok(SegmentPlacement::Write { write_addr, .. }) if write_addr == d.src => {}
            _ => return Err(bad),
        }
        let (lo, hi) = run_range(d.dst, mem);
        let overlaps = descs[..i].iter().any(|e| {
            let (elo, ehi) = run_range(e.dst, e.filesz + e.zero_extra);
            lo < ehi && elo < hi
        });
        if overlaps {
            return Err(bad);
        }
    }
    let inside = descs
        .iter()
        .any(|d| d.dst <= entry && u64::from(entry) + 4 <= u64::from(d.dst) + u64::from(d.filesz));
    if entry % 4 != 0 || !inside {
        return Err(ProbeError::Entry);
    }
    Ok(())
}

/// Read and check a launch request (the state word is the caller's).
pub fn parse_launch(mailbox: &[u8]) -> Result<ProbeLaunch, ProbeError> {
    if mailbox.len() < 0x10 {
        return Err(ProbeError::Truncated);
    }
    let count = le32(mailbox, 0x0C) as usize;
    if count == 0 || count > MAX_PHDRS {
        return Err(ProbeError::Count);
    }
    let end = 0x10 + 16 * count;
    if mailbox.len() < end {
        return Err(ProbeError::Truncated);
    }
    if crc32(&mailbox[0x08..end]) != le32(mailbox, 0x04) {
        return Err(ProbeError::Crc);
    }
    let mut descs = [SegDesc::default(); MAX_PHDRS];
    for (i, d) in descs.iter_mut().enumerate().take(count) {
        let o = 0x10 + 16 * i;
        *d = SegDesc {
            src: le32(mailbox, o),
            dst: le32(mailbox, o + 4),
            filesz: le32(mailbox, o + 8),
            zero_extra: le32(mailbox, o + 12),
        };
    }
    let entry = le32(mailbox, 0x08);
    check(entry, &descs[..count])?;
    Ok(ProbeLaunch {
        entry,
        descs,
        count: count as u8,
    })
}

/// The request's bytes with [`LAUNCH_REQUEST`] in the state word, and how many are used: what a
/// probe writes (the state word last). Refused as [`parse_launch`] would refuse it.
pub fn encode_launch(
    entry: u32,
    descs: &[SegDesc],
) -> Result<([u8; MAILBOX_LEN], usize), ProbeError> {
    check(entry, descs)?;
    let mut m = [0u8; MAILBOX_LEN];
    m[0x00..0x04].copy_from_slice(&LAUNCH_REQUEST.to_le_bytes());
    m[0x08..0x0C].copy_from_slice(&entry.to_le_bytes());
    m[0x0C..0x10].copy_from_slice(&(descs.len() as u32).to_le_bytes());
    for (i, d) in descs.iter().enumerate() {
        let o = 0x10 + 16 * i;
        for (k, v) in [d.src, d.dst, d.filesz, d.zero_extra].iter().enumerate() {
            m[o + 4 * k..o + 4 * k + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    let len = 0x10 + 16 * descs.len();
    let crc = crc32(&m[0x08..len]);
    m[0x04..0x08].copy_from_slice(&crc.to_le_bytes());
    Ok((m, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sram_desc() -> SegDesc {
        SegDesc {
            src: 0x0FD9_2060,
            dst: 0x2009_2060,
            filesz: 0x10,
            zero_extra: 0,
        }
    }

    #[test]
    fn the_launch_request_matches_the_python_golden_vector() {
        let (bytes, len) = encode_launch(0x2009_2060, &[sram_desc()]).unwrap();
        let hex: std::string::String = bytes[..len]
            .iter()
            .map(|b| std::format!("{b:02x}"))
            .collect();
        assert_eq!(
            hex,
            "504c4348a758a11560200920010000006020d90f602009201000000000000000"
        );
        let req = parse_launch(&bytes).unwrap();
        assert_eq!(req.entry, 0x2009_2060);
        assert_eq!(req.descs(), &[sram_desc()]);
    }

    #[test]
    fn refusal_codes_are_stable() {
        let codes = [
            ProbeError::Crc,
            ProbeError::Count,
            ProbeError::Move(3),
            ProbeError::Entry,
            ProbeError::Truncated,
        ]
        .map(ProbeError::code);
        assert_eq!(codes, [31, 32, 33, 34, 35]);
    }

    #[test]
    fn states_read_from_the_first_word() {
        assert_eq!(
            mailbox_state(u32::from_le_bytes(*b"PHLD")),
            MailboxState::HoldRequest
        );
        assert_eq!(
            mailbox_state(u32::from_le_bytes(*b"LHLD")),
            MailboxState::Held
        );
        assert_eq!(
            mailbox_state(u32::from_le_bytes(*b"PLCH")),
            MailboxState::LaunchRequest
        );
        assert_eq!(mailbox_state(0xDEAD_BEEF), MailboxState::Empty);
    }

    #[test]
    fn sdram_descriptors_are_written_in_place() {
        let d = SegDesc {
            src: 0x0C10_0000,
            dst: 0x0C10_0000,
            filesz: 0x100,
            zero_extra: 0,
        };
        let (bytes, _) = encode_launch(0x2009_2060, &[sram_desc(), d]).unwrap();
        assert!(parse_launch(&bytes).is_ok());
    }

    #[test]
    fn a_short_mailbox_is_refused_not_read_past() {
        let (bytes, len) = encode_launch(0x2009_2060, &[sram_desc()]).unwrap();
        assert_eq!(
            parse_launch(&bytes[..0x0F]).err(),
            Some(ProbeError::Truncated)
        );
        assert_eq!(
            parse_launch(&bytes[..len - 1]).err(),
            Some(ProbeError::Truncated)
        );
        assert!(parse_launch(&bytes[..len]).is_ok());
    }

    #[test]
    fn an_empty_descriptor_is_refused() {
        let empty = SegDesc {
            src: 0x0C10_0000,
            dst: 0x0C10_0000,
            filesz: 0,
            zero_extra: 0,
        };
        assert_eq!(
            encode_launch(0x2009_2060, &[sram_desc(), empty]).err(),
            Some(ProbeError::Move(1))
        );
    }

    #[test]
    fn overlapping_descriptors_are_refused() {
        let sdram = |dst: u32, filesz: u32| SegDesc {
            src: dst,
            dst,
            filesz,
            zero_extra: 0,
        };
        // Abutting is fine; one byte of overlap is not, nor is a zero-fill tail running into the
        // next segment, nor a segment inside another.
        assert!(
            encode_launch(
                0x2009_2060,
                &[
                    sram_desc(),
                    sdram(0x0C10_0000, 0x100),
                    sdram(0x0C10_0100, 8)
                ]
            )
            .is_ok()
        );
        assert_eq!(
            encode_launch(
                0x2009_2060,
                &[
                    sram_desc(),
                    sdram(0x0C10_0000, 0x100),
                    sdram(0x0C10_00FF, 8)
                ]
            )
            .err(),
            Some(ProbeError::Move(2))
        );
        let tail = SegDesc {
            zero_extra: 0x10,
            ..sdram(0x0C10_0000, 0x100)
        };
        assert_eq!(
            encode_launch(0x2009_2060, &[sram_desc(), tail, sdram(0x0C10_0100, 8)]).err(),
            Some(ProbeError::Move(2))
        );
        assert_eq!(
            encode_launch(
                0x2009_2060,
                &[
                    sdram(0x0C10_0000, 0x100),
                    sram_desc(),
                    sdram(0x0C10_0010, 4)
                ]
            )
            .err(),
            Some(ProbeError::Move(2))
        );
    }

    #[test]
    fn the_entry_word_must_be_wholly_inside_a_segment() {
        // sram_desc covers 0x2009_2060..0x2009_2070.
        assert!(encode_launch(0x2009_2060, &[sram_desc()]).is_ok());
        assert!(encode_launch(0x2009_206C, &[sram_desc()]).is_ok());
        assert_eq!(
            encode_launch(0x2009_2070, &[sram_desc()]).err(),
            Some(ProbeError::Entry)
        );
        assert_eq!(
            encode_launch(0x2009_205C, &[sram_desc()]).err(),
            Some(ProbeError::Entry)
        );
    }

    #[test]
    fn a_count_over_the_limit_is_refused() {
        let (mut bytes, _) = encode_launch(0x2009_2060, &[sram_desc()]).unwrap();
        bytes[0x0C] = (MAX_PHDRS + 1) as u8;
        assert_eq!(parse_launch(&bytes).err(), Some(ProbeError::Count));
        bytes[0x0C] = 0;
        assert_eq!(parse_launch(&bytes).err(), Some(ProbeError::Count));
    }

    #[test]
    fn refusals() {
        let (mut bytes, _) = encode_launch(0x2009_2060, &[sram_desc()]).unwrap();
        bytes[0x08] ^= 4;
        assert_eq!(parse_launch(&bytes).err(), Some(ProbeError::Crc));
        assert_eq!(
            encode_launch(0x2009_2060, &[]).err(),
            Some(ProbeError::Count)
        );
        let wrong_stage = SegDesc {
            src: 0x0C00_0000,
            ..sram_desc()
        };
        assert_eq!(
            encode_launch(0x2009_2060, &[wrong_stage]).err(),
            Some(ProbeError::Move(0))
        );
        let moved_sdram = SegDesc {
            src: 0x0C00_0000,
            dst: 0x0C10_0000,
            filesz: 4,
            zero_extra: 0,
        };
        assert_eq!(
            encode_launch(0x2009_2060, &[sram_desc(), moved_sdram]).err(),
            Some(ProbeError::Move(1))
        );
        let retention = SegDesc {
            src: 0x2000_0000,
            dst: 0x2000_0000,
            filesz: 4,
            zero_extra: 0,
        };
        assert_eq!(
            encode_launch(0x2009_2060, &[retention]).err(),
            Some(ProbeError::Move(0))
        );
        assert_eq!(
            encode_launch(0x2009_2062, &[sram_desc()]).err(),
            Some(ProbeError::Entry)
        );
        assert_eq!(
            encode_launch(0x2009_2070, &[sram_desc()]).err(),
            Some(ProbeError::Entry)
        );
    }
}
