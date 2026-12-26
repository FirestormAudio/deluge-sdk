//! The device-form call-site record (`DelugeEventsDeviceSite` in the C header): what a device-side writer puts in
//! `.deluge.sites` for each call site, from [`crate::site::FIRST_RECORD`] on at 4-byte steps. A record is its header,
//! its argument type codes, its channel's name, its format text and, with [`HAS_LOCATION`], its source location.

/// A log line's site kind (`DELUGE_EVENTS_KIND_LOG`).
pub const KIND_LOG: u8 = 1;
/// A contract check's site kind (`DELUGE_EVENTS_KIND_CONTRACT`): its frame is a violation, after which the device
/// halts.
pub const KIND_CONTRACT: u8 = 2;
/// A synchronous span's site kind (`DELUGE_EVENTS_KIND_SPAN`): its begin frame holds its arguments then the context
/// id; its end frame only the context id, its top bit set.
pub const KIND_SPAN: u8 = 3;
/// A counter's site kind (`DELUGE_EVENTS_KIND_COUNTER`): each frame is one sample, its single value.
pub const KIND_COUNTER: u8 = 4;
/// A stat's site kind (`DELUGE_EVENTS_KIND_STAT`): each frame reports count, min, max (u32) and sum (u64).
pub const KIND_STAT: u8 = 5;

/// The level names, by level: 0 (trace) to 4 (error), then 5, off.
pub const LEVEL_NAMES: [&str; 6] = ["trace", "debug", "info", "warn", "error", "off"];

/// The record header, field for field as the C header declares it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub at: u32,
    pub kind: u8,
    pub level: u8,
    pub arg_count: u8,
    pub channel_len: u8,
    pub format_len: u16,
    pub flags: u16,
}

/// `flags`' bit for a record that carries its source location after its format: at the next 2-byte boundary the
/// file's length (u16) and the file, then at the next 4-byte boundary the line (u32).
pub const HAS_LOCATION: u16 = 1;

/// The header's size: the type codes start here.
pub const HEADER_SIZE: usize = 12;

impl Header {
    /// The header at the start of @p bytes; None when they are shorter than one.
    pub fn read(bytes: &[u8]) -> Option<Self> {
        let b = bytes.get(..HEADER_SIZE)?;
        Some(Self {
            at: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            kind: b[4],
            level: b[5],
            arg_count: b[6],
            channel_len: b[7],
            format_len: u16::from_le_bytes([b[8], b[9]]),
            flags: u16::from_le_bytes([b[10], b[11]]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_reads_the_fields_in_c_order() {
        let bytes = [0x10, 0x20, 0x30, 0x40, 1, 2, 3, 5, 7, 0, 0, 0];
        let h = Header::read(&bytes).unwrap();
        assert_eq!(
            h,
            Header {
                at: 0x4030_2010,
                kind: 1,
                level: 2,
                arg_count: 3,
                channel_len: 5,
                format_len: 7,
                flags: 0
            }
        );
        assert_eq!(core::mem::size_of::<Header>(), HEADER_SIZE);
        assert_eq!(core::mem::offset_of!(Header, format_len), 8);
    }
}
