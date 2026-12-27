//! Channels: a channel's record (`.deluge.channels`), the FNV-1a hash of its name that the record carries and a host
//! names it by, its name record (`.deluge.channel_names`, never loaded) that a host lists it by, and the level command
//! a host sends to set it.

use core::sync::atomic::AtomicU8;

/// The level that silences a channel.
pub const OFF: u8 = 5;

/// FNV-1a (32-bit) of a channel's name: the hash its record carries and a host's level command names it by. Every
/// writer of channel records and every host that sends level commands computes the same.
pub const fn channel_hash(name: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5_u32;
    let mut i = 0;
    while i < name.len() {
        hash ^= name[i] as u32;
        hash = hash.wrapping_mul(0x0100_0193);
        i += 1;
    }
    hash
}

/// A channel's record (`DelugeEventsChannel` in the C header): its name's hash and its runtime level, an atomic byte
/// that outlives the record.
#[repr(C)]
pub struct ChannelRecord {
    pub hash: u32,
    pub level: *const AtomicU8,
}

// SAFETY: the record itself is never written; the level it points at is an atomic.
unsafe impl Sync for ChannelRecord {}

/// The section a channel's name record lies in: never loaded, so names cost the device nothing.
pub const NAMES_SECTION: &str = ".deluge.channel_names";

/// A channel's name record in [`NAMES_SECTION`]: `[len u8][name; len]`, byte-aligned. A host lists an image's
/// channels by these and hashes each name itself ([`channel_hash`]) to find its [`ChannelRecord`]s.
#[repr(C)]
pub struct ChannelName<const N: usize> {
    pub len: u8,
    pub name: [u8; N],
}

impl<const N: usize> ChannelName<N> {
    /// The record for @p name, which is N bytes, 1 to 255 of them.
    pub const fn new(name: &[u8]) -> Self {
        assert!(
            name.len() == N && N > 0 && N <= u8::MAX as usize,
            "a channel's name is its record's N bytes, 1 to 255"
        );
        let mut bytes = [0u8; N];
        let mut i = 0;
        while i < N {
            bytes[i] = name[i];
            i += 1;
        }
        Self {
            len: N as u8,
            name: bytes,
        }
    }
}

/// The names in @p section, a [`NAMES_SECTION`]'s bytes, in order. A zero byte between records is padding a compiler
/// may add and is skipped; a record cut short ends the names.
pub fn channel_names(section: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = section;
    core::iter::from_fn(move || {
        loop {
            let (&len, tail) = rest.split_first()?;
            if len == 0 {
                rest = tail;
                continue;
            }
            let name = tail.get(..usize::from(len))?;
            rest = &tail[usize::from(len)..];
            return Some(name);
        }
    })
}

/// Parses a level command, `L <hash, hex> <level 0..=OFF>` (a trailing CR or LF allowed): the line a host sends to set
/// every channel with that hash to that level.
pub fn parse_level_line(line: &str) -> Option<(u32, u8)> {
    let mut f = line.trim_end_matches(['\r', '\n']).split(' ');
    if f.next()? != "L" {
        return None;
    }
    let hash = u32::from_str_radix(f.next()?, 16).ok()?;
    let level: u8 = f.next()?.parse().ok()?;
    (level <= OFF && f.next().is_none()).then_some((hash, level))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_record_is_its_length_then_its_name() {
        assert_eq!(core::mem::align_of::<ChannelName<5>>(), 1);
        assert_eq!(core::mem::size_of::<ChannelName<5>>(), 6);
        let record = ChannelName::<5>::new(b"audio");
        // SAFETY: a ChannelName<5> is six bytes with no padding, as the asserts above show.
        let bytes: [u8; 6] = unsafe { core::mem::transmute(record) };
        assert_eq!(&bytes, b"\x05audio");
    }

    #[test]
    fn names_read_in_order_past_padding_and_stop_at_a_record_cut_short() {
        assert!(channel_names(b"\x05audio\x00\x00\x04rust").eq([b"audio".as_slice(), b"rust"]));
        assert_eq!(channel_names(b"\x05aud").count(), 0);
        assert_eq!(channel_names(b"").count(), 0);
        assert!(channel_names(b"\x04rust\x09cut").eq([b"rust".as_slice()]));
    }

    #[test]
    fn the_hash_is_fnv1a_32() {
        assert_eq!(channel_hash(b""), 0x811c_9dc5);
        assert_eq!(channel_hash(b"a"), 0xe40c_292c);
        assert_eq!(channel_hash(b"rust"), 0x1d3f_bde7);
        assert_eq!(channel_hash(b"storage"), 0x01ca_9a66);
        assert_eq!(channel_hash(b"memory"), 0x84e9_f1ae);
        assert_eq!(channel_hash(b"stream_bench"), 0xde8a_396c);
    }

    #[test]
    fn the_record_is_the_c_layout() {
        // The hash, then the level's address, aligned as a pointer: 8 bytes on the device, 16 on a 64-bit host.
        let ptr = core::mem::size_of::<*const u8>();
        assert_eq!(core::mem::offset_of!(ChannelRecord, level), ptr.max(4));
        assert_eq!(core::mem::size_of::<ChannelRecord>(), 2 * ptr.max(4));
    }

    #[test]
    fn a_level_line_names_a_hash_in_hex_and_a_level() {
        assert_eq!(parse_level_line("L 1d3fbde7 3"), Some((0x1d3f_bde7, 3)));
        assert_eq!(parse_level_line("L 1D3FBDE7 0\r"), Some((0x1d3f_bde7, 0)));
        assert_eq!(parse_level_line("L 1d3fbde7"), None);
        assert_eq!(parse_level_line("L zz 3"), None);
        assert_eq!(parse_level_line("L 1d3fbde7 6"), None);
        assert_eq!(parse_level_line("L 1d3fbde7 3 x"), None);
        assert_eq!(parse_level_line("B 0 0 1"), None);
    }
}
