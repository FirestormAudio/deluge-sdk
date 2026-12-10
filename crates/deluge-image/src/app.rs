//! The image a loader places in RAM and runs: an app in the flash app slot, or the loader itself
//! inside its boot slot. A header and a table of up to eight segments, then the segments' stored
//! bytes. The loader decodes each segment to its run address, checks it, and branches to the entry.
//! Images are never executed in place. The app zeroes its own `.bss`: segments carry only bytes
//! the image defines.
//!
//! # Header (all little-endian; unused bytes `0xFF`)
//!
//! | Offset | Field | Value |
//! |---|---|---|
//! | `0x000` | `magic` u32 | [`APP_MAGIC`] (`b"DAPP"`) |
//! | `0x004` | `version` u16 | [`APP_VERSION`] |
//! | `0x006` | `variant` u16 | the variant code (as [`crate::slot`]'s) |
//! | `0x008` | `entry` u32 | 4-aligned; the whole word inside an Exec segment's run range |
//! | `0x00C` | `kind` u16 | [`AppKind`] |
//! | `0x00E` | `seg_count` u16 | `1..=8` |
//! | `0x010` | `image_len` u32 | header + stored data; [`APP_HEADER_LEN`]`..=max_image` |
//! | `0x014` | reserved | `0xFF` x 12 |
//! | `0x020` | segment table | 8 entries x `0x20`; entries past `seg_count` are `0xFF` |
//! | `0x120` | reserved | `0xFF` x 28 |
//! | `0x13C` | `header_crc` u32 | `crc32` of `0x000..0x13C` |
//!
//! # Segment entry (`0x20` bytes, at `0x20 + 0x20 * i`)
//!
//! | Offset | Field | Value |
//! |---|---|---|
//! | `+0x00` | `run_addr` u32 | where the decoded bytes run |
//! | `+0x04` | `run_len` u32 | decoded length, at least 1; the run range lies wholly in SDRAM `0x0C000000..0x0FD20000` or SRAM `0x20020000..0x20300000` |
//! | `+0x08` | `stored_off` u32 | from the image start, at least [`APP_HEADER_LEN`] |
//! | `+0x0C` | `stored_len` u32 | at least 1; for Raw, equal to `run_len`; for Deflate any length, since the stream's own end decides (a stream that decodes past or short of `run_len` is refused as it is placed) |
//! | `+0x10` | `stored_crc` u32 | `crc32` of the stored bytes |
//! | `+0x14` | `run_crc` u32 | `crc32` of the decoded bytes |
//! | `+0x18` | `encoding` u16 | [`Encoding`] |
//! | `+0x1A` | `flags` u16 | bit 0 = Exec; other bits must be 0 |
//! | `+0x1C` | reserved | `0xFFFF_FFFF` |

use crate::crc::{Crc32, crc32};
use crate::elf::{LoadTarget, classify_load_range};
use crate::inflate::InflateError;

/// `b"DAPP"` read as a little-endian `u32`.
pub const APP_MAGIC: u32 = 0x5050_4144;
/// The header version this crate writes and accepts.
pub const APP_VERSION: u16 = 2;
/// The header's length, segment table included; stored bytes start at or after it.
pub const APP_HEADER_LEN: usize = 0x140;
/// The flash app slot's length, header included: the largest image `cargo deluge uf2` writes and
/// the loader accepts (`deluge_bsp::flash::SLOT_LEN` is held equal to it at the loader's build).
pub const APP_SLOT_LEN: u32 = 0x2C_0000;
/// The segment table's size.
pub const MAX_SEGMENTS: usize = 8;

const SEG_TABLE: usize = 0x20;
const SEG_LEN: usize = 0x20;
const HEADER_CRC_OFFSET: usize = 0x13C;
const FLAG_EXEC: u16 = 1;

/// What built the image.
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppKind {
    /// A 1.x flat `.bin`: exactly one Raw SRAM segment.
    Legacy = 1,
    /// Built from an ELF's loadable segments.
    Native = 2,
}

/// How a segment's bytes are stored.
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// Stored as they run.
    Raw = 0,
    /// A raw deflate stream (no zlib header) that decodes to exactly `run_len` bytes.
    Deflate = 1,
}

/// One segment-table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub run_addr: u32,
    pub run_len: u32,
    /// From the image's first byte.
    pub stored_off: u32,
    pub stored_len: u32,
    pub stored_crc: u32,
    pub run_crc: u32,
    pub encoding: Encoding,
    /// The segment holds code: the entry must be in one that does.
    pub exec: bool,
}

impl Segment {
    /// The region its run range lies in; `None` if it lies in neither, which no validated
    /// segment does.
    pub fn target(&self) -> Option<LoadTarget> {
        classify_load_range(self.run_addr, self.run_len)
    }

    fn run_end(&self) -> u64 {
        u64::from(self.run_addr) + u64::from(self.run_len)
    }

    fn stored_end(&self) -> u64 {
        u64::from(self.stored_off) + u64::from(self.stored_len)
    }
}

const NO_SEGMENT: Segment = Segment {
    run_addr: 0,
    run_len: 0,
    stored_off: 0,
    stored_len: 0,
    stored_crc: 0,
    run_crc: 0,
    encoding: Encoding::Raw,
    exec: false,
};

/// A header that passed every check [`validate_app_header`] makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppHeader {
    /// The variant code, one the caller accepted.
    pub variant: u16,
    pub kind: AppKind,
    pub entry: u32,
    /// Header plus stored bytes.
    pub image_len: u32,
    /// The header's own CRC: the image's identity in the loader's INFO file.
    pub header_crc: u32,
    segments: [Segment; MAX_SEGMENTS],
    count: u8,
}

impl AppHeader {
    pub fn segments(&self) -> &[Segment] {
        &self.segments[..usize::from(self.count)]
    }

    /// Stored bytes over all segments: the unit of the loader's progress.
    pub fn stored_total(&self) -> u32 {
        self.segments().iter().map(|s| s.stored_len).sum()
    }
}

/// What [`encode_app_header`] writes. `image_len` is where the last stored range ends.
#[derive(Debug, Clone, Copy)]
pub struct AppSpec<'a> {
    pub variant: u16,
    pub kind: AppKind,
    pub entry: u32,
    pub segments: &'a [Segment],
}

/// Why an app image was refused. [`AppError::code`] is the number the loader shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppError {
    /// The magic is wrong: an erased or foreign image.
    BadMagic,
    /// A header version this crate does not read.
    BadVersion,
    /// The header CRC does not match.
    HeaderCrc,
    /// A variant code the caller doesn't accept.
    BadVariant,
    /// An unknown kind, or a Legacy image that is not one Raw SRAM segment.
    BadKind,
    /// No segments, or more than [`MAX_SEGMENTS`].
    SegmentCount,
    /// `image_len` is below the header's or over the caller's bound.
    ImageLen,
    /// An encoding this crate does not decode.
    Encoding,
    /// A flag bit this crate does not know.
    SegmentFlags,
    /// A run range that is empty or not wholly inside SDRAM or SRAM app space.
    RunRange,
    /// Two run ranges overlap.
    RunOverlap,
    /// A stored range that is empty, inside the header, past `image_len`, or (Raw) not `run_len` long.
    StoredRange,
    /// Two stored ranges overlap.
    StoredOverlap,
    /// The entry is misaligned or its word is not wholly inside an Exec segment.
    Entry,
    /// The data given is shorter than the header, or than `image_len`.
    Truncated,
    /// A segment's stored bytes do not match its `stored_crc`.
    StoredCrc,
    /// A segment's placed bytes do not match its `run_crc`.
    RunCrc,
    /// A deflate stream decodes past `run_len`.
    Overrun,
    /// A deflate stream ends short of `run_len`.
    Underrun,
    /// A deflate stream is not valid.
    Corrupt,
}

impl AppError {
    /// A stable number for the error, from 1: the loader shows it, and the shim blinks it.
    pub fn code(self) -> u32 {
        self as u32 + 1
    }
}

impl From<InflateError> for AppError {
    fn from(e: InflateError) -> Self {
        match e {
            InflateError::Overrun => Self::Overrun,
            InflateError::Underrun => Self::Underrun,
            InflateError::Corrupt => Self::Corrupt,
        }
    }
}

fn le16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// The header of an image holding one Raw, Exec segment: `body` run at `run_addr`, stored right
/// after the header, with `entry` inside it. What the loader's store-to-flash writes for a flat
/// image.
pub fn encode_flat_header(
    variant: u16,
    entry: u32,
    run_addr: u32,
    body: &[u8],
) -> Result<[u8; APP_HEADER_LEN], AppError> {
    let crc = crc32(body);
    let len = u32::try_from(body.len()).map_err(|_| AppError::StoredRange)?;
    let segment = Segment {
        run_addr,
        run_len: len,
        stored_off: APP_HEADER_LEN as u32,
        stored_len: len,
        stored_crc: crc,
        run_crc: crc,
        encoding: Encoding::Raw,
        exec: true,
    };
    encode_app_header(&AppSpec {
        variant,
        kind: AppKind::Native,
        entry,
        segments: core::slice::from_ref(&segment),
    })
}

/// The header for `spec`, refused as [`validate_app_header`] would refuse it.
pub fn encode_app_header(spec: &AppSpec) -> Result<[u8; APP_HEADER_LEN], AppError> {
    if spec.segments.is_empty() || spec.segments.len() > MAX_SEGMENTS {
        return Err(AppError::SegmentCount);
    }
    let image_len = spec
        .segments
        .iter()
        .map(Segment::stored_end)
        .max()
        .unwrap_or(0)
        .max(APP_HEADER_LEN as u64);
    let image_len = u32::try_from(image_len).map_err(|_| AppError::StoredRange)?;
    let mut h = [0xFFu8; APP_HEADER_LEN];
    h[0x00..0x04].copy_from_slice(&APP_MAGIC.to_le_bytes());
    h[0x04..0x06].copy_from_slice(&APP_VERSION.to_le_bytes());
    h[0x06..0x08].copy_from_slice(&spec.variant.to_le_bytes());
    h[0x08..0x0C].copy_from_slice(&spec.entry.to_le_bytes());
    h[0x0C..0x0E].copy_from_slice(&(spec.kind as u16).to_le_bytes());
    h[0x0E..0x10].copy_from_slice(&(spec.segments.len() as u16).to_le_bytes());
    h[0x10..0x14].copy_from_slice(&image_len.to_le_bytes());
    for (i, s) in spec.segments.iter().enumerate() {
        let e = SEG_TABLE + i * SEG_LEN;
        let flags = if s.exec { FLAG_EXEC } else { 0 };
        h[e..e + 4].copy_from_slice(&s.run_addr.to_le_bytes());
        h[e + 0x04..e + 0x08].copy_from_slice(&s.run_len.to_le_bytes());
        h[e + 0x08..e + 0x0C].copy_from_slice(&s.stored_off.to_le_bytes());
        h[e + 0x0C..e + 0x10].copy_from_slice(&s.stored_len.to_le_bytes());
        h[e + 0x10..e + 0x14].copy_from_slice(&s.stored_crc.to_le_bytes());
        h[e + 0x14..e + 0x18].copy_from_slice(&s.run_crc.to_le_bytes());
        h[e + 0x18..e + 0x1A].copy_from_slice(&(s.encoding as u16).to_le_bytes());
        h[e + 0x1A..e + 0x1C].copy_from_slice(&flags.to_le_bytes());
    }
    let crc = crc32(&h[..HEADER_CRC_OFFSET]);
    h[HEADER_CRC_OFFSET..].copy_from_slice(&crc.to_le_bytes());
    validate_app_header(&h, &[spec.variant], u32::MAX)?;
    Ok(h)
}

fn parse_segment(h: &[u8], i: usize) -> Result<Segment, AppError> {
    let e = SEG_TABLE + i * SEG_LEN;
    let encoding = match le16(h, e + 0x18) {
        0 => Encoding::Raw,
        1 => Encoding::Deflate,
        _ => return Err(AppError::Encoding),
    };
    let flags = le16(h, e + 0x1A);
    if flags & !FLAG_EXEC != 0 {
        return Err(AppError::SegmentFlags);
    }
    Ok(Segment {
        run_addr: le32(h, e),
        run_len: le32(h, e + 0x04),
        stored_off: le32(h, e + 0x08),
        stored_len: le32(h, e + 0x0C),
        stored_crc: le32(h, e + 0x10),
        run_crc: le32(h, e + 0x14),
        encoding,
        exec: flags & FLAG_EXEC != 0,
    })
}

fn check_segment(s: &Segment, image_len: u32) -> Result<(), AppError> {
    if s.run_len == 0 || classify_load_range(s.run_addr, s.run_len).is_none() {
        return Err(AppError::RunRange);
    }
    let raw_mismatch = s.encoding == Encoding::Raw && s.stored_len != s.run_len;
    if s.stored_len == 0
        || (s.stored_off as usize) < APP_HEADER_LEN
        || s.stored_end() > u64::from(image_len)
        || raw_mismatch
    {
        return Err(AppError::StoredRange);
    }
    Ok(())
}

fn overlap(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// Check an image's header (its first [`APP_HEADER_LEN`] bytes) without its stored bytes: the
/// identity, the CRC, the kind, every segment's ranges and the entry. `max_image` bounds
/// `image_len` (the slot's size).
pub fn validate_app_header(
    header: &[u8],
    accepts: &[u16],
    max_image: u32,
) -> Result<AppHeader, AppError> {
    if header.len() < 8 {
        return Err(AppError::Truncated);
    }
    if le32(header, 0x00) != APP_MAGIC {
        return Err(AppError::BadMagic);
    }
    if le16(header, 0x04) != APP_VERSION {
        return Err(AppError::BadVersion);
    }
    if header.len() < APP_HEADER_LEN {
        return Err(AppError::Truncated);
    }
    let header_crc = le32(header, HEADER_CRC_OFFSET);
    if crc32(&header[..HEADER_CRC_OFFSET]) != header_crc {
        return Err(AppError::HeaderCrc);
    }
    let variant = le16(header, 0x06);
    if !accepts.contains(&variant) {
        return Err(AppError::BadVariant);
    }
    let kind = match le16(header, 0x0C) {
        1 => AppKind::Legacy,
        2 => AppKind::Native,
        _ => return Err(AppError::BadKind),
    };
    let count = usize::from(le16(header, 0x0E));
    if count == 0 || count > MAX_SEGMENTS {
        return Err(AppError::SegmentCount);
    }
    let image_len = le32(header, 0x10);
    if (image_len as usize) < APP_HEADER_LEN || image_len > max_image {
        return Err(AppError::ImageLen);
    }
    let mut segments = [NO_SEGMENT; MAX_SEGMENTS];
    for (i, slot) in segments.iter_mut().enumerate().take(count) {
        *slot = parse_segment(header, i)?;
        check_segment(slot, image_len)?;
    }
    let segs = &segments[..count];
    for (i, a) in segs.iter().enumerate() {
        for b in &segs[i + 1..] {
            if overlap(
                (a.run_addr.into(), a.run_end()),
                (b.run_addr.into(), b.run_end()),
            ) {
                return Err(AppError::RunOverlap);
            }
            if overlap(
                (a.stored_off.into(), a.stored_end()),
                (b.stored_off.into(), b.stored_end()),
            ) {
                return Err(AppError::StoredOverlap);
            }
        }
    }
    if kind == AppKind::Legacy
        && (count != 1
            || segs[0].encoding != Encoding::Raw
            || segs[0].target() != Some(LoadTarget::Sram))
    {
        return Err(AppError::BadKind);
    }
    let entry = le32(header, 0x08);
    let entry_ok = entry % 4 == 0
        && segs
            .iter()
            .any(|s| s.exec && s.run_addr <= entry && u64::from(entry) + 4 <= s.run_end());
    if !entry_ok {
        return Err(AppError::Entry);
    }
    Ok(AppHeader {
        variant,
        kind,
        entry,
        image_len,
        header_crc,
        segments,
        count: count as u8,
    })
}

/// Check a whole image as stored: its header, that `image` holds `image_len` bytes, and every
/// segment's `stored_crc`. What USB UPDATE checks before it erases the slot; the run CRCs are
/// checked when the image is placed.
pub fn validate_app(image: &[u8], accepts: &[u16], max_image: u32) -> Result<AppHeader, AppError> {
    let h = validate_app_header(image, accepts, max_image)?;
    if image.len() < h.image_len as usize {
        return Err(AppError::Truncated);
    }
    for s in h.segments() {
        let start = s.stored_off as usize;
        let mut crc = Crc32::new();
        crc.update(&image[start..start + s.stored_len as usize]);
        if crc.finalize() != s.stored_crc {
            return Err(AppError::StoredCrc);
        }
    }
    Ok(h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::{VARIANT_OLED, VARIANT_SEVEN_SEG};
    use std::vec;
    use std::vec::Vec;

    const SRAM: u32 = 0x2002_0000;
    const SDRAM: u32 = 0x0C00_0000;

    fn raw(run_addr: u32, stored_off: u32, bytes: &[u8], exec: bool) -> Segment {
        let crc = crc32(bytes);
        Segment {
            run_addr,
            run_len: bytes.len() as u32,
            stored_off,
            stored_len: bytes.len() as u32,
            stored_crc: crc,
            run_crc: crc,
            encoding: Encoding::Raw,
            exec,
        }
    }

    /// A two-segment image: 256 code bytes in SRAM, 64 data bytes in SDRAM.
    fn image() -> (Vec<u8>, [Segment; 2]) {
        let code: Vec<u8> = (0..256u32).map(|i| i as u8).collect();
        let data = [0x5Au8; 64];
        let off = APP_HEADER_LEN as u32;
        let segs = [
            raw(SRAM, off, &code, true),
            raw(SDRAM, off + 256, &data, false),
        ];
        let spec = AppSpec {
            variant: VARIANT_OLED,
            kind: AppKind::Native,
            entry: SRAM,
            segments: &segs,
        };
        let mut v = encode_app_header(&spec).unwrap().to_vec();
        v.extend_from_slice(&code);
        v.extend_from_slice(&data);
        (v, segs)
    }

    fn spec_with(segs: &[Segment], entry: u32) -> AppSpec<'_> {
        AppSpec {
            variant: VARIANT_OLED,
            kind: AppKind::Native,
            entry,
            segments: segs,
        }
    }

    #[test]
    fn an_image_round_trips() {
        let (img, segs) = image();
        let h = validate_app(&img, &[VARIANT_OLED], u32::MAX).unwrap();
        assert_eq!(h.variant, VARIANT_OLED);
        assert_eq!(h.kind, AppKind::Native);
        assert_eq!(h.entry, SRAM);
        assert_eq!(h.image_len as usize, img.len());
        assert_eq!(h.segments(), &segs);
        assert_eq!(h.stored_total(), 256 + 64);
        assert_eq!(h.segments()[1].target(), Some(LoadTarget::Sdram));
    }

    #[test]
    fn a_flat_image_is_one_raw_exec_segment() {
        let body: Vec<u8> = (0..200u32).map(|i| (i * 7) as u8).collect();
        let mut img = encode_flat_header(VARIANT_OLED, SRAM + 8, SRAM, &body)
            .unwrap()
            .to_vec();
        img.extend_from_slice(&body);
        let h = validate_app(&img, &[VARIANT_OLED], u32::MAX).unwrap();
        assert_eq!(h.entry, SRAM + 8);
        assert_eq!(h.image_len as usize, APP_HEADER_LEN + 200);
        let s = h.segments();
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].run_addr, s[0].run_len), (SRAM, 200));
        assert_eq!((s[0].encoding, s[0].exec), (Encoding::Raw, true));
        // An entry outside the body, an empty body and an out-of-region address are refused.
        assert_eq!(
            encode_flat_header(VARIANT_OLED, SRAM + 200, SRAM, &body),
            Err(AppError::Entry)
        );
        assert_eq!(
            encode_flat_header(VARIANT_OLED, SRAM, SRAM, &[]),
            Err(AppError::RunRange)
        );
        assert_eq!(
            encode_flat_header(VARIANT_OLED, 0x2000_0000, 0x2000_0000, &body),
            Err(AppError::RunRange)
        );
    }

    #[test]
    fn unused_bytes_are_ff() {
        let (img, _) = image();
        assert!(img[0x14..0x20].iter().all(|&b| b == 0xFF));
        assert!(img[0x20 + 2 * 0x20..0x13C].iter().all(|&b| b == 0xFF));
        assert_eq!(&img[0x20 + 0x1C..0x20 + 0x20], &[0xFF; 4]);
    }

    #[test]
    fn a_v1_image_is_refused_for_its_version_before_its_crc() {
        let mut v1 = vec![0xFFu8; 0x400];
        v1[0..4].copy_from_slice(&APP_MAGIC.to_le_bytes());
        v1[4..6].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(
            validate_app_header(&v1, &[VARIANT_OLED], u32::MAX),
            Err(AppError::BadVersion)
        );
        assert_eq!(AppError::BadVersion.code(), 2);
    }

    #[test]
    fn header_refusals() {
        let (img, _) = image();
        let mut bad = img.clone();
        bad[0] ^= 1;
        assert_eq!(
            validate_app_header(&bad, &[VARIANT_OLED], u32::MAX),
            Err(AppError::BadMagic)
        );
        let mut bad = img.clone();
        bad[0x10] ^= 1;
        assert_eq!(
            validate_app_header(&bad, &[VARIANT_OLED], u32::MAX),
            Err(AppError::HeaderCrc)
        );
        assert_eq!(
            validate_app_header(&img, &[VARIANT_SEVEN_SEG], u32::MAX),
            Err(AppError::BadVariant)
        );
        assert_eq!(
            validate_app_header(&img, &[VARIANT_OLED], img.len() as u32 - 1),
            Err(AppError::ImageLen)
        );
        assert_eq!(
            validate_app_header(&img[..0x100], &[VARIANT_OLED], u32::MAX),
            Err(AppError::Truncated)
        );
    }

    /// `img`'s header with one field rewritten and the CRC fixed up.
    fn patched(img: &[u8], off: usize, bytes: &[u8]) -> Vec<u8> {
        let mut v = img.to_vec();
        v[off..off + bytes.len()].copy_from_slice(bytes);
        let crc = crc32(&v[..0x13C]);
        v[0x13C..0x140].copy_from_slice(&crc.to_le_bytes());
        v
    }

    #[test]
    fn field_refusals() {
        let (img, _) = image();
        let check = |v: &[u8]| validate_app_header(v, &[VARIANT_OLED], u32::MAX);
        assert_eq!(
            check(&patched(&img, 0x0C, &7u16.to_le_bytes())),
            Err(AppError::BadKind)
        );
        assert_eq!(
            check(&patched(&img, 0x0E, &0u16.to_le_bytes())),
            Err(AppError::SegmentCount)
        );
        assert_eq!(
            check(&patched(&img, 0x0E, &9u16.to_le_bytes())),
            Err(AppError::SegmentCount)
        );
        assert_eq!(
            check(&patched(&img, 0x20 + 0x18, &2u16.to_le_bytes())),
            Err(AppError::Encoding)
        );
        assert_eq!(
            check(&patched(&img, 0x20 + 0x1A, &3u16.to_le_bytes())),
            Err(AppError::SegmentFlags)
        );
    }

    #[test]
    fn segment_refusals() {
        let off = APP_HEADER_LEN as u32;
        let a = [1u8; 64];
        let enc = |segs: &[Segment], entry| encode_app_header(&spec_with(segs, entry));
        // Outside both regions: retention RAM, the SDRAM staging window, straddling SRAM's end.
        for addr in [0x2000_0000, 0x0FD2_0000, 0x2030_0000 - 32] {
            assert_eq!(
                enc(&[raw(addr, off, &a, true)], addr),
                Err(AppError::RunRange)
            );
        }
        // Two run ranges overlap.
        let segs = [
            raw(SRAM, off, &a, true),
            raw(SRAM + 32, off + 64, &a, false),
        ];
        assert_eq!(enc(&segs, SRAM), Err(AppError::RunOverlap));
        // Stored bytes inside the header, or overlapping each other.
        assert_eq!(
            enc(&[raw(SRAM, 0x100, &a, true)], SRAM),
            Err(AppError::StoredRange)
        );
        let segs = [raw(SRAM, off, &a, true), raw(SDRAM, off + 32, &a, false)];
        assert_eq!(enc(&segs, SRAM), Err(AppError::StoredOverlap));
        // Raw with a stored length other than its run length.
        let mut s = raw(SRAM, off, &a, true);
        s.stored_len = 63;
        assert_eq!(enc(&[s], SRAM), Err(AppError::StoredRange));
        // The entry: misaligned, in a data segment, its word past the end.
        let segs = [raw(SRAM, off, &a, true), raw(SDRAM, off + 64, &a, false)];
        assert_eq!(enc(&segs, SRAM + 2), Err(AppError::Entry));
        assert_eq!(enc(&segs, SDRAM), Err(AppError::Entry));
        assert_eq!(enc(&segs, SRAM + 62), Err(AppError::Entry));
        assert!(enc(&segs, SRAM + 60).is_ok());
        // An empty run range.
        let mut empty = raw(SRAM, off, &a, true);
        empty.run_len = 0;
        empty.stored_len = 0;
        assert_eq!(enc(&[empty], SRAM), Err(AppError::RunRange));
        // No segments, and more than eight.
        assert_eq!(enc(&[], SRAM), Err(AppError::SegmentCount));
        let nine: Vec<Segment> = (0..9)
            .map(|i| raw(SRAM + i * 64, off + i * 64, &a, true))
            .collect();
        assert_eq!(enc(&nine, SRAM), Err(AppError::SegmentCount));
    }

    #[test]
    fn an_image_length_below_the_header_is_refused() {
        let (img, _) = image();
        let check = |v: &[u8]| validate_app_header(v, &[VARIANT_OLED], u32::MAX);
        let short = (APP_HEADER_LEN as u32 - 1).to_le_bytes();
        assert_eq!(check(&patched(&img, 0x10, &short)), Err(AppError::ImageLen));
        assert_eq!(
            check(&patched(&img, 0x10, &0u32.to_le_bytes())),
            Err(AppError::ImageLen)
        );
    }

    #[test]
    fn a_deflate_segment_may_store_more_than_it_runs() {
        // The stream's own end decides, so the header does not bound it by `run_len`.
        let off = APP_HEADER_LEN as u32;
        let a = [1u8; 8];
        let mut s = raw(SRAM, off, &a, true);
        s.encoding = Encoding::Deflate;
        s.stored_len = 64;
        assert!(encode_app_header(&spec_with(&[s], SRAM)).is_ok());
    }

    #[test]
    fn a_legacy_image_is_one_raw_sram_segment() {
        let off = APP_HEADER_LEN as u32;
        let a = [1u8; 64];
        let mut spec = spec_with(&[], SRAM);
        spec.kind = AppKind::Legacy;
        let one = [raw(SRAM, off, &a, true)];
        spec.segments = &one;
        assert!(encode_app_header(&spec).is_ok());
        let two = [raw(SRAM, off, &a, true), raw(SDRAM, off + 64, &a, false)];
        spec.segments = &two;
        assert_eq!(encode_app_header(&spec), Err(AppError::BadKind));
    }

    #[test]
    fn validate_app_checks_the_length_and_every_stored_crc() {
        let (img, _) = image();
        assert_eq!(
            validate_app(&img[..img.len() - 1], &[VARIANT_OLED], u32::MAX),
            Err(AppError::Truncated)
        );
        let mut bad = img.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0x80;
        assert_eq!(
            validate_app(&bad, &[VARIANT_OLED], u32::MAX),
            Err(AppError::StoredCrc)
        );
    }

    #[test]
    fn codes_are_stable() {
        let all = [
            AppError::BadMagic,
            AppError::BadVersion,
            AppError::HeaderCrc,
            AppError::BadVariant,
            AppError::BadKind,
            AppError::SegmentCount,
            AppError::ImageLen,
            AppError::Encoding,
            AppError::SegmentFlags,
            AppError::RunRange,
            AppError::RunOverlap,
            AppError::StoredRange,
            AppError::StoredOverlap,
            AppError::Entry,
            AppError::Truncated,
            AppError::StoredCrc,
            AppError::RunCrc,
            AppError::Overrun,
            AppError::Underrun,
            AppError::Corrupt,
        ];
        for (i, e) in all.iter().enumerate() {
            assert_eq!(e.code(), i as u32 + 1);
        }
        assert_eq!(
            AppError::from(crate::inflate::InflateError::Overrun),
            AppError::Overrun
        );
    }
}
