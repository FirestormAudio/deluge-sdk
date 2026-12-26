//! Channels: a channel's record (`.deluge.channels`), the FNV-1a hash of its name that the record carries and a host
//! names it by, and the level command a host sends to set it.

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
