//! `cargo deluge uf2`: pack an app or a loader into a `.uf2` for the boot menu's `USB UPDATE`.
//!
//! An app goes into the flash app slot as a DAPP v2 image (`deluge_image::app`): from an ELF
//! (every loadable segment, SDRAM included, stored Raw or Deflate, whichever is smaller) or from a
//! flat `.bin` with the first-stage boot metadata (Community and stock firmware), packed as one
//! Raw SRAM segment. A loader is a boot-slot image (`LOADER.SLT`) taken as-is. Either way the
//! file is UF2 blocks under the unit's family ID.

use std::path::Path;

use crate::frame::crc32;

// The formats below are the device's (`deluge_image::{uf2, app, slot, elf}`), written out here:
// this tool is published and `deluge-image` isn't, so it can't be a dependency. The tests pin
// every one of them against `deluge-image` (a dev-dependency), so the two can't drift.

/// The Deluge's UF2 family IDs (`deluge_image::uf2::{DELUGE_OLED, DELUGE_SEVEN_SEG}`).
const OLED_APP: u32 = 0xA799_ECAC;
const OLED_LOADER: u32 = 0x51B0_2BFD;
const SEVEN_SEG_APP: u32 = 0xC6E8_31B1;
const SEVEN_SEG_LOADER: u32 = 0x9851_DF9D;
/// UF2 (`deluge_image::uf2`).
const UF2_BLOCK: usize = 512;
const UF2_PAYLOAD: usize = 256;
const UF2_MAGIC0: u32 = 0x0A32_4655;
const UF2_MAGIC1: u32 = 0x9E5D_5157;
const UF2_MAGIC_END: u32 = 0x0AB1_6F30;
const UF2_FLAG_FAMILY: u32 = 0x2000;
/// The DAPP app header (`deluge_image::app`).
const APP_MAGIC: u32 = 0x5050_4144;
const APP_VERSION: u16 = 2;
const APP_HEADER_LEN: usize = 0x140;
const MAX_SEGMENTS: usize = 8;
const KIND_LEGACY: u16 = 1;
const KIND_NATIVE: u16 = 2;
const COALESCE_GAP: u32 = 4096;
/// App space (`deluge_image::elf`): SDRAM below the staging window; SRAM is [`SRAM`].
const SDRAM_APP: std::ops::Range<u32> = 0x0C00_0000..0x0FD2_0000;
const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
/// The boot-slot header (`deluge_image::slot`, the Deluge's layout).
const SLOT_MAGIC: u32 = 0x544C_5344;
const SLOT_VERSION: u16 = 1;
const SLOT_HEADER_LEN: usize = 0x100;
const SLOT_LEN: usize = 0x7_0000;
/// The first-stage boot metadata (`deluge_image::elf`).
const FSB_CODE_START: usize = 0x20;
const FSB_CODE_END: usize = 0x24;
const FSB_CODE_EXECUTE: usize = 0x28;
const FSB_SIGNATURE_OFF: usize = 0x2C;
const FSB_SIGNATURE: &[u8] = b".BootLoad_ValidProgramTest.";
/// The SRAM apps load into (`deluge_image::elf::{SRAM_LOAD_ORIGIN, SRAM_HI}`).
const SRAM: std::ops::Range<u32> = 0x2002_0000..0x2030_0000;
/// The Deluge's flash app slot: header and body (pinned to `deluge_image::app::APP_SLOT_LEN` by
/// a test).
const APP_SLOT_LEN: usize = 0x2C_0000;

/// Which front panel the file is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Variant {
    Oled,
    SevenSeg,
}

impl Variant {
    /// The variant code (`deluge_image::slot::{VARIANT_OLED, VARIANT_SEVEN_SEG}`).
    fn code(self) -> u16 {
        match self {
            Variant::Oled => 0,
            Variant::SevenSeg => 1,
        }
    }

    /// (app, loader) family IDs.
    fn families(self) -> (u32, u32) {
        match self {
            Variant::Oled => (OLED_APP, OLED_LOADER),
            Variant::SevenSeg => (SEVEN_SEG_APP, SEVEN_SEG_LOADER),
        }
    }
}

fn le16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// `cargo deluge uf2`'s arguments.
#[derive(Debug)]
pub(crate) struct Opts {
    pub input: String,
    pub loader: bool,
    pub variant: Variant,
    pub out: String,
}

/// Parse `<input> [--loader] [--variant oled|7seg] [-o <out.uf2>]`.
pub(crate) fn parse(args: &[String]) -> Result<Opts, String> {
    let usage = "usage: cargo deluge uf2 <input> [--loader] [--variant oled|7seg] [-o <out.uf2>]";
    let (mut input, mut loader, mut variant, mut out) = (None, false, Variant::Oled, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--loader" => loader = true,
            "--variant" => {
                variant = match it.next().map(String::as_str) {
                    Some("oled") => Variant::Oled,
                    Some("7seg") => Variant::SevenSeg,
                    other => {
                        return Err(format!(
                            "--variant takes oled or 7seg, not {other:?}\n{usage}"
                        ));
                    }
                }
            }
            "-o" | "--out" => {
                out = Some(
                    it.next()
                        .ok_or(format!("-o needs a path\n{usage}"))?
                        .clone(),
                )
            }
            f if f.starts_with('-') => return Err(format!("unknown option {f}\n{usage}")),
            path if input.is_none() => input = Some(path.to_string()),
            extra => return Err(format!("unexpected argument {extra}\n{usage}")),
        }
    }
    let input = input.ok_or(format!("no input file\n{usage}"))?;
    let out = out.unwrap_or_else(|| {
        Path::new(&input)
            .with_extension("uf2")
            .to_string_lossy()
            .into_owned()
    });
    Ok(Opts {
        input,
        loader,
        variant,
        out,
    })
}

pub(crate) fn cmd_uf2(args: &[String]) -> Result<(), String> {
    let o = parse(args)?;
    let input = std::fs::read(&o.input).map_err(|e| format!("reading {}: {e}", o.input))?;
    let file = pack(&input, o.loader, o.variant)?;
    std::fs::write(&o.out, &file).map_err(|e| format!("writing {}: {e}", o.out))?;
    println!(
        "{}: {} blocks ({} for USB UPDATE)",
        o.out,
        file.len() / UF2_BLOCK,
        if o.loader { "a loader" } else { "an app" }
    );
    Ok(())
}

/// `input` as a `.uf2`: an app (ELF or FSB `.bin`) or, with `loader`, a boot-slot image.
pub(crate) fn pack(input: &[u8], loader: bool, variant: Variant) -> Result<Vec<u8>, String> {
    let (app_family, loader_family) = variant.families();
    let (image, family) = if loader {
        check_slot_image(input, variant.code())?;
        (input.to_vec(), loader_family)
    } else {
        (app_image(input, variant.code())?, app_family)
    };
    Ok(uf2_encode(&image, family))
}

/// `image` as UF2 blocks of 256-byte payloads under `family`, `targetAddr` counting from 0.
fn uf2_encode(image: &[u8], family: u32) -> Vec<u8> {
    let num_blocks = image.len().div_ceil(UF2_PAYLOAD) as u32;
    let mut out = Vec::with_capacity(num_blocks as usize * UF2_BLOCK);
    for (i, chunk) in image.chunks(UF2_PAYLOAD).enumerate() {
        let mut b = [0u8; UF2_BLOCK];
        let mut put = |off: usize, v: u32| b[off..off + 4].copy_from_slice(&v.to_le_bytes());
        put(0, UF2_MAGIC0);
        put(4, UF2_MAGIC1);
        put(8, UF2_FLAG_FAMILY);
        put(12, (i * UF2_PAYLOAD) as u32);
        put(16, chunk.len() as u32);
        put(20, i as u32);
        put(24, num_blocks);
        put(28, family);
        put(UF2_BLOCK - 4, UF2_MAGIC_END);
        b[32..32 + chunk.len()].copy_from_slice(chunk);
        out.extend_from_slice(&b);
    }
    out
}

/// A loader slot image's checks, as stage-0 makes them: magic, version, variant, length, both
/// CRCs. (The device checks it again before writing.)
fn check_slot_image(img: &[u8], variant: u16) -> Result<(), String> {
    let bad = |why: &str| Err(format!("not a loader slot image for this variant: {why}"));
    if img.len() < SLOT_HEADER_LEN || le32(img, 0) != SLOT_MAGIC {
        return bad("no slot header");
    }
    if le16(img, 4) != SLOT_VERSION {
        return bad("a slot header version this tool doesn't know");
    }
    if le16(img, 6) != variant {
        return bad("another variant's");
    }
    if le32(img, 0xF8) != crc32(&img[..0xF8]) {
        return bad("the header CRC doesn't match");
    }
    let len = le32(img, 0x0C) as usize;
    if len == 0 || len > SLOT_LEN - SLOT_HEADER_LEN || img.len() < SLOT_HEADER_LEN + len {
        return bad("the body length is wrong");
    }
    if le32(img, 0x10) != crc32(&img[SLOT_HEADER_LEN..SLOT_HEADER_LEN + len]) {
        return bad("the body CRC doesn't match");
    }
    Ok(())
}

/// One segment's run address, bytes and code flag.
struct Seg {
    run: u32,
    bytes: Vec<u8>,
    exec: bool,
}

/// The app-space region holding `addr..addr + len`, if any.
fn region(addr: u32, len: usize) -> Option<std::ops::Range<u32>> {
    let end = u64::from(addr) + len as u64;
    [SDRAM_APP, SRAM]
        .into_iter()
        .find(|r| addr >= r.start && end <= u64::from(r.end))
}

/// An app image: from an ELF its loadable segments, deflated where smaller; from a flat `.bin`
/// (1.x) one Raw SRAM segment.
fn app_image(input: &[u8], variant: u16) -> Result<Vec<u8>, String> {
    let (kind, entry, segs) = if input.starts_with(b"\x7FELF") {
        let (entry, segs) = elf_segments(input)?;
        (KIND_NATIVE, entry, segs)
    } else {
        let (load, entry) = fsb_metadata(input)?;
        if load < SRAM.start || u64::from(load) + input.len() as u64 > u64::from(SRAM.end) {
            return Err(format!("it loads at {load:#x}, outside the app's SRAM"));
        }
        let seg = Seg {
            run: load,
            bytes: input.to_vec(),
            exec: true,
        };
        check_entry(entry, std::slice::from_ref(&seg))?;
        (KIND_LEGACY, entry, vec![seg])
    };
    let image = encode(variant, kind, entry, &segs, kind == KIND_NATIVE);
    if image.len() > APP_SLOT_LEN {
        return Err(format!(
            "{} bytes is too large for the {APP_SLOT_LEN} byte app slot",
            image.len()
        ));
    }
    Ok(image)
}

/// The ELF's file-backed `PT_LOAD`s, coalesced as `deluge_image::app_build::plan_segments` does.
fn elf_segments(elf: &[u8]) -> Result<(u32, Vec<Seg>), String> {
    let (entry, mut loads) = pt_loads(elf)?;
    loads.sort_by_key(|s| s.run);
    let mut out: Vec<Seg> = Vec::new();
    for l in loads {
        let r = region(l.run, l.bytes.len()).ok_or_else(|| {
            format!(
                "a segment at {:#x} lies outside the app's SDRAM and SRAM",
                l.run
            )
        })?;
        if let Some(prev) = out.last_mut() {
            let end = prev.run + prev.bytes.len() as u32;
            if l.run < end {
                return Err(format!("segments overlap at {:#x}", l.run));
            }
            if r.contains(&prev.run) && l.run - end < COALESCE_GAP {
                prev.bytes.resize((l.run - prev.run) as usize, 0);
                prev.bytes.extend_from_slice(&l.bytes);
                prev.exec |= l.exec;
                continue;
            }
        }
        out.push(l);
    }
    if out.len() > MAX_SEGMENTS {
        return Err(format!(
            "{} segments; the loader places at most {MAX_SEGMENTS}",
            out.len()
        ));
    }
    check_entry(entry, &out)?;
    Ok((entry, out))
}

/// The entry as the device checks it: word-aligned, its word wholly inside a code segment.
fn check_entry(entry: u32, segs: &[Seg]) -> Result<(), String> {
    let inside = |s: &Seg| {
        s.exec && s.run <= entry && u64::from(entry) + 4 <= u64::from(s.run) + s.bytes.len() as u64
    };
    if entry % 4 == 0 && segs.iter().any(inside) {
        Ok(())
    } else {
        Err(format!("the entry {entry:#x} is not inside a code segment"))
    }
}

/// An ELF32 LE ARM executable's entry and its file-backed `PT_LOAD`s at their physical
/// addresses, uncached mirror aliases resolved. `.bss` is left to the image's start-up code.
fn pt_loads(elf: &[u8]) -> Result<(u32, Vec<Seg>), String> {
    let ok = elf.len() >= 52
        && elf[4] == 1 // 32-bit
        && elf[5] == 1 // little-endian
        && le16(elf, 16) == 2 // ET_EXEC
        && le16(elf, 18) == 0x28; // EM_ARM
    if !ok {
        return Err("not a 32-bit little-endian ARM executable ELF".into());
    }
    let entry = le32(elf, 24);
    let (phoff, phentsize, phnum) = (
        le32(elf, 28) as usize,
        le16(elf, 42) as usize,
        le16(elf, 44) as usize,
    );
    if phnum != 0 && phentsize < 32 {
        return Err("the program header entries are smaller than 32 bytes".into());
    }
    let mut loads = Vec::new();
    for i in 0..phnum {
        let ph = phoff + i * phentsize;
        let field = |o: usize| {
            elf.get(ph + o..ph + o + 4)
                .map(|_| le32(elf, ph + o))
                .ok_or("program header past the end of the file")
        };
        let (kind, offset, paddr, filesz, flags) =
            (field(0)?, field(4)?, field(12)?, field(16)?, field(24)?);
        if kind != PT_LOAD || filesz == 0 {
            continue; // not PT_LOAD, or memory only
        }
        let bytes = elf
            .get(offset as usize..offset as usize + filesz as usize)
            .ok_or("a segment's file image runs past the end of the file")?;
        loads.push(Seg {
            run: mirror_to_phys(paddr),
            bytes: bytes.to_vec(),
            exec: flags & PF_X != 0,
        });
    }
    if loads.is_empty() {
        return Err("no PT_LOAD segment with file data".into());
    }
    Ok((entry, loads))
}

/// The physical address an uncached mirror alias (`physical + 0x4000_0000`) shadows.
fn mirror_to_phys(addr: u32) -> u32 {
    if (0x6000_0000..0x60A0_0000).contains(&addr) || (0x4C00_0000..0x5000_0000).contains(&addr) {
        addr - 0x4000_0000
    } else {
        addr
    }
}

/// The header and the stored bytes, each segment deflated when `deflate` and smaller.
fn encode(variant: u16, kind: u16, entry: u32, segs: &[Seg], deflate: bool) -> Vec<u8> {
    let mut h = vec![0xFFu8; APP_HEADER_LEN];
    let mut stored: Vec<u8> = Vec::new();
    for (i, s) in segs.iter().enumerate() {
        let packed = deflate
            .then(|| miniz_oxide::deflate::compress_to_vec(&s.bytes, 9))
            .filter(|p| p.len() < s.bytes.len());
        let (enc, body): (u16, &[u8]) = match &packed {
            Some(p) => (1, p),
            None => (0, &s.bytes),
        };
        let e = 0x20 + 0x20 * i;
        let off = (APP_HEADER_LEN + stored.len()) as u32;
        let fields = [
            s.run,
            s.bytes.len() as u32,
            off,
            body.len() as u32,
            crc32(body),
            crc32(&s.bytes),
        ];
        for (k, v) in fields.iter().enumerate() {
            h[e + 4 * k..e + 4 * k + 4].copy_from_slice(&v.to_le_bytes());
        }
        h[e + 0x18..e + 0x1A].copy_from_slice(&enc.to_le_bytes());
        h[e + 0x1A..e + 0x1C].copy_from_slice(&u16::from(s.exec).to_le_bytes());
        stored.extend_from_slice(body);
    }
    let image_len = (APP_HEADER_LEN + stored.len()) as u32;
    h[0..4].copy_from_slice(&APP_MAGIC.to_le_bytes());
    h[4..6].copy_from_slice(&APP_VERSION.to_le_bytes());
    h[6..8].copy_from_slice(&variant.to_le_bytes());
    h[8..12].copy_from_slice(&entry.to_le_bytes());
    h[12..14].copy_from_slice(&kind.to_le_bytes());
    h[14..16].copy_from_slice(&(segs.len() as u16).to_le_bytes());
    h[16..20].copy_from_slice(&image_len.to_le_bytes());
    let crc = crc32(&h[..0x13C]);
    h[0x13C..].copy_from_slice(&crc.to_le_bytes());
    h.extend_from_slice(&stored);
    h
}

/// `(load address, entry)` from a flat image's first-stage boot metadata, checked as the device
/// checks it (`deluge_image::elf::validate_fsb_metadata`).
fn fsb_metadata(bin: &[u8]) -> Result<(u32, u32), String> {
    let bad = |why: &str| {
        Err(format!(
            "not a bootable SRAM image (first-stage boot metadata): {why}"
        ))
    };
    if bin.len() < FSB_SIGNATURE_OFF + FSB_SIGNATURE.len() {
        return bad("too short");
    }
    if &bin[FSB_SIGNATURE_OFF..FSB_SIGNATURE_OFF + FSB_SIGNATURE.len()] != FSB_SIGNATURE {
        return bad("no boot signature");
    }
    let (start, end, entry) = (
        le32(bin, FSB_CODE_START),
        le32(bin, FSB_CODE_END),
        le32(bin, FSB_CODE_EXECUTE),
    );
    if end <= start {
        return bad("the code end is below its start");
    }
    if entry < start || entry >= end {
        return bad("the entry is outside the code");
    }
    if bin.len() > (end - start) as usize {
        return bad("the image is longer than its metadata says");
    }
    Ok((start, entry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use deluge_image::app::{AppKind, Encoding, validate_app};
    use deluge_image::slot::{DELUGE, VARIANT_OLED, VARIANT_SEVEN_SEG, encode_header_with};
    use deluge_image::uf2::{BLOCK_LEN, DELUGE_OLED, DELUGE_SEVEN_SEG, decode};

    const BASE: u32 = 0x2002_0000;

    /// A flat SRAM image with FSB metadata at `+0x20`, `len` bytes long, entry at `+0x100`.
    fn fsb_bin(len: usize) -> Vec<u8> {
        let mut b: Vec<u8> = (0..len).map(|i| (i * 5 + 1) as u8).collect();
        b[0x20..0x24].copy_from_slice(&BASE.to_le_bytes());
        // The linker rounds the end up to 64 KB past the image.
        let end = (BASE + len as u32 + 0xFFFF) & !0xFFFF;
        b[0x24..0x28].copy_from_slice(&end.to_le_bytes());
        b[0x28..0x2C].copy_from_slice(&(BASE + 0x100).to_le_bytes());
        let sig = b".BootLoad_ValidProgramTest.\0";
        b[0x2C..0x2C + sig.len()].copy_from_slice(sig);
        b
    }

    /// An ELF32 LE ARM executable with `segs` as `(paddr, bytes, exec)` `PT_LOAD`s.
    fn elf(entry: u32, segs: &[(u32, &[u8], bool)]) -> Vec<u8> {
        let phoff = 52u32;
        let mut e = vec![0u8; 52];
        e[..4].copy_from_slice(&[0x7F, b'E', b'L', b'F']);
        e[4] = 1;
        e[5] = 1;
        e[6] = 1;
        e[16..18].copy_from_slice(&2u16.to_le_bytes());
        e[18..20].copy_from_slice(&0x28u16.to_le_bytes());
        e[20..24].copy_from_slice(&1u32.to_le_bytes());
        e[24..28].copy_from_slice(&entry.to_le_bytes());
        e[28..32].copy_from_slice(&phoff.to_le_bytes());
        e[40..42].copy_from_slice(&52u16.to_le_bytes());
        e[42..44].copy_from_slice(&32u16.to_le_bytes());
        e[44..46].copy_from_slice(&(segs.len() as u16).to_le_bytes());
        let mut off = phoff + 32 * segs.len() as u32;
        for &(paddr, bytes, exec) in segs {
            let mut ph = [0u8; 32];
            ph[0..4].copy_from_slice(&1u32.to_le_bytes());
            ph[4..8].copy_from_slice(&off.to_le_bytes());
            ph[8..12].copy_from_slice(&paddr.to_le_bytes());
            ph[12..16].copy_from_slice(&paddr.to_le_bytes());
            ph[16..20].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            ph[20..24].copy_from_slice(&(bytes.len() as u32 + 16).to_le_bytes());
            ph[24..28].copy_from_slice(&(if exec { 5u32 } else { 6 }).to_le_bytes());
            e.extend_from_slice(&ph);
            off += bytes.len() as u32;
        }
        for &(_, bytes, _) in segs {
            e.extend_from_slice(bytes);
        }
        e
    }

    /// The payloads of a `.uf2` in order, and every block's family.
    fn unpack(file: &[u8]) -> (Vec<u8>, Vec<u32>) {
        let mut payload = Vec::new();
        let mut families = Vec::new();
        for chunk in file.chunks(BLOCK_LEN) {
            let b = decode(chunk.try_into().unwrap()).expect("a UF2 block");
            assert_eq!(b.target as usize, payload.len());
            payload.extend_from_slice(b.payload);
            families.push(b.family);
        }
        (payload, families)
    }

    const SDRAM: u32 = 0x0C00_0000;

    fn image_of(file: &[u8]) -> Vec<u8> {
        file.chunks(UF2_BLOCK)
            .flat_map(|b| {
                let len = u32::from_le_bytes(b[16..20].try_into().unwrap()) as usize;
                b[32..32 + len].to_vec()
            })
            .collect()
    }

    #[test]
    fn the_app_slot_length_is_the_image_crates() {
        assert_eq!(APP_SLOT_LEN, deluge_image::app::APP_SLOT_LEN as usize);
    }

    #[test]
    fn an_elf_becomes_the_same_v2_image_as_deluge_image_builds() {
        let code: Vec<u8> = (0..4096u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        let data = vec![0u8; 100_000];
        let e = elf(
            SRAM.start,
            &[(SRAM.start, &code, true), (SDRAM, &data, false)],
        );
        let ours = image_of(&pack(&e, false, Variant::Oled).unwrap());
        let (entry, loads) = deluge_image::app_build::elf_loads(&e).unwrap();
        let segs = deluge_image::app_build::plan_segments(&loads).unwrap();
        let theirs = deluge_image::app_build::build_app_image(
            Variant::Oled.code(),
            AppKind::Native,
            entry,
            &segs,
            deluge_image::app_build::Packing::Smallest,
        )
        .unwrap();
        assert_eq!(ours.len(), theirs.len());
        assert_eq!(ours, theirs);
        let h = validate_app(&ours, &[Variant::Oled.code()], APP_SLOT_LEN as u32).unwrap();
        assert_eq!(h.segments()[1].encoding, Encoding::Deflate);
    }

    #[test]
    fn a_bin_becomes_a_legacy_image_of_one_raw_sram_segment() {
        let bin = fsb_bin(10_000);
        let img = image_of(&pack(&bin, false, Variant::Oled).unwrap());
        let h = validate_app(&img, &[Variant::Oled.code()], APP_SLOT_LEN as u32).unwrap();
        assert_eq!(h.kind, AppKind::Legacy);
        assert_eq!(h.segments().len(), 1);
        assert_eq!(h.segments()[0].encoding, Encoding::Raw);
        assert_eq!(&img[APP_HEADER_LEN..APP_HEADER_LEN + bin.len()], &bin[..]);
    }

    #[test]
    fn a_segment_outside_app_space_is_refused() {
        let e = elf(
            SRAM.start,
            &[
                (SRAM.start, &[1u8; 64][..], true),
                (0x2000_0000, &[1u8; 64][..], false),
            ],
        );
        assert!(
            pack(&e, false, Variant::Oled)
                .unwrap_err()
                .contains("outside")
        );
    }

    /// Incompressible (xorshift32), so deflate can't bring it under the slot.
    fn noise(len: usize) -> Vec<u8> {
        let mut x = 0x9E37_79B9u32;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect()
    }

    #[test]
    fn an_image_over_the_slot_is_refused() {
        let noise = noise(APP_SLOT_LEN);
        let e = elf(
            SRAM.start,
            &[
                (SRAM.start, &noise[..0x20_0000], true),
                (SDRAM, &noise, false),
            ],
        );
        assert!(
            pack(&e, false, Variant::Oled)
                .unwrap_err()
                .contains("app slot")
        );
    }

    #[test]
    fn near_loads_coalesce_far_ones_and_mirror_aliases_resolve() {
        let a = vec![1u8; 1000];
        let b = vec![2u8; 500];
        let c = vec![3u8; 64];
        let d = vec![4u8; 64];
        let e = elf(
            SRAM.start,
            &[
                (SRAM.start, &a, true),
                // 24 bytes past the end of `a`: coalesced, zero-filled between.
                (SRAM.start + 1024, &b, false),
                // Far away: its own segment.
                (SRAM.start + 0x10_0000, &c, false),
                // An uncached mirror alias of SDRAM.
                (SDRAM + 0x4000_0000, &d, false),
            ],
        );
        let ours = image_of(&pack(&e, false, Variant::Oled).unwrap());
        let (entry, loads) = deluge_image::app_build::elf_loads(&e).unwrap();
        let segs = deluge_image::app_build::plan_segments(&loads).unwrap();
        let theirs = deluge_image::app_build::build_app_image(
            Variant::Oled.code(),
            AppKind::Native,
            entry,
            &segs,
            deluge_image::app_build::Packing::Smallest,
        )
        .unwrap();
        assert_eq!(ours, theirs);
        let h = validate_app(&ours, &[Variant::Oled.code()], APP_SLOT_LEN as u32).unwrap();
        let runs: Vec<(u32, u32)> = h
            .segments()
            .iter()
            .map(|s| (s.run_addr, s.run_len))
            .collect();
        assert_eq!(
            runs,
            [
                (SDRAM, 64),
                (SRAM.start, 1024 + 500),
                (SRAM.start + 0x10_0000, 64)
            ]
        );
        assert!(h.segments()[1].exec);
    }

    #[test]
    fn nine_separate_segments_are_refused() {
        let blob = [7u8; 64];
        let segs: Vec<(u32, &[u8], bool)> = (0..9u32)
            .map(|i| (SRAM.start + i * 0x1_0000, &blob[..], i == 0))
            .collect();
        let e = elf(SRAM.start, &segs);
        assert!(
            pack(&e, false, Variant::Oled)
                .unwrap_err()
                .contains("segments")
        );
    }

    #[test]
    fn overlapping_segments_are_refused() {
        let blob = [7u8; 64];
        let e = elf(
            SRAM.start,
            &[
                (SRAM.start, &blob[..], true),
                (SRAM.start + 32, &blob[..], false),
            ],
        );
        assert!(
            pack(&e, false, Variant::Oled)
                .unwrap_err()
                .contains("overlap")
        );
    }

    #[test]
    fn an_elf_entry_outside_code_is_refused() {
        let blob = [7u8; 64];
        let segs = [(SRAM.start, &blob[..], true), (SDRAM, &blob[..], false)];
        for entry in [SRAM.start + 2, SDRAM, SRAM.start + 64, SRAM.start + 62] {
            let e = elf(entry, &segs);
            let err = pack(&e, false, Variant::Oled).unwrap_err();
            assert!(err.contains("entry"), "{entry:#x}: {err}");
        }
        assert!(pack(&elf(SRAM.start + 60, &segs), false, Variant::Oled).is_ok());
    }

    #[test]
    fn a_bin_loading_outside_sram_or_entering_off_its_bytes_is_refused() {
        // Code start in SDRAM: the loader only runs Legacy images from SRAM.
        let mut b = fsb_bin(1000);
        b[0x20..0x24].copy_from_slice(&SDRAM.to_le_bytes());
        b[0x24..0x28].copy_from_slice(&(SDRAM + 0x1_0000).to_le_bytes());
        b[0x28..0x2C].copy_from_slice(&(SDRAM + 0x100).to_le_bytes());
        assert!(pack(&b, false, Variant::Oled).unwrap_err().contains("SRAM"));
        // Unaligned entry.
        let mut b = fsb_bin(1000);
        b[0x28..0x2C].copy_from_slice(&(BASE + 0x102).to_le_bytes());
        assert!(
            pack(&b, false, Variant::Oled)
                .unwrap_err()
                .contains("entry")
        );
        // Entry in the 64 KB rounding past the image's bytes.
        let mut b = fsb_bin(1000);
        b[0x28..0x2C].copy_from_slice(&(BASE + 2000).to_le_bytes());
        assert!(
            pack(&b, false, Variant::Oled)
                .unwrap_err()
                .contains("entry")
        );
    }

    #[test]
    fn the_slot_boundary_is_exact() {
        let fits = fsb_bin(APP_SLOT_LEN - APP_HEADER_LEN);
        assert_eq!(
            image_of(&pack(&fits, false, Variant::Oled).unwrap()).len(),
            APP_SLOT_LEN
        );
        let over = fsb_bin(APP_SLOT_LEN - APP_HEADER_LEN + 1);
        assert!(
            pack(&over, false, Variant::Oled)
                .unwrap_err()
                .contains("app slot")
        );
    }

    #[test]
    fn the_dapp_constants_are_the_device_s() {
        assert_eq!(APP_MAGIC, deluge_image::app::APP_MAGIC);
        assert_eq!(APP_VERSION, deluge_image::app::APP_VERSION);
        assert_eq!(APP_HEADER_LEN, deluge_image::app::APP_HEADER_LEN);
        assert_eq!(MAX_SEGMENTS, deluge_image::app::MAX_SEGMENTS);
        assert_eq!(
            SDRAM_APP,
            deluge_image::elf::SDRAM_LO..deluge_image::elf::SDRAM_HI
        );
        assert_eq!(COALESCE_GAP, deluge_image::app_build::COALESCE_GAP);
    }

    #[test]
    fn seven_seg_uses_its_family() {
        let (image, families) = unpack(&pack(&fsb_bin(1000), false, Variant::SevenSeg).unwrap());
        assert_eq!(image[..4], APP_MAGIC.to_le_bytes());
        assert!(families.iter().all(|&f| f == DELUGE_SEVEN_SEG.app));
    }

    #[test]
    fn loader_slot_image_passes_through() {
        let body = vec![0x11u8; 5000];
        let mut slt = encode_header_with(&body, VARIANT_OLED, 1, 0x100, DELUGE)
            .unwrap()
            .to_vec();
        slt.extend_from_slice(&body);
        let (image, families) = unpack(&pack(&slt, true, Variant::Oled).unwrap());
        assert_eq!(image, slt);
        assert!(families.iter().all(|&f| f == DELUGE_OLED.loader));
    }

    #[test]
    fn loader_of_the_wrong_variant_is_refused() {
        let body = vec![0x11u8; 500];
        let mut slt = encode_header_with(&body, VARIANT_OLED, 1, 0x100, DELUGE)
            .unwrap()
            .to_vec();
        slt.extend_from_slice(&body);
        assert!(pack(&slt, true, Variant::SevenSeg).is_err());
    }

    #[test]
    fn garbage_is_refused() {
        assert!(pack(b"not a firmware image at all", false, Variant::Oled).is_err());
        assert!(pack(b"not a firmware image at all", true, Variant::Oled).is_err());
    }

    #[test]
    fn too_large_for_the_slot_is_refused() {
        let bin = fsb_bin(0x2C_0000);
        let e = pack(&bin, false, Variant::Oled).unwrap_err();
        assert!(e.contains("slot"), "{e}");
    }

    #[test]
    fn the_formats_are_the_device_s() {
        use deluge_image::elf::{SRAM_HI, SRAM_LOAD_ORIGIN};
        // Family IDs and variant codes.
        assert_eq!(
            Variant::Oled.families(),
            (DELUGE_OLED.app, DELUGE_OLED.loader)
        );
        assert_eq!(
            Variant::SevenSeg.families(),
            (DELUGE_SEVEN_SEG.app, DELUGE_SEVEN_SEG.loader)
        );
        assert_eq!(Variant::Oled.code(), VARIANT_OLED);
        assert_eq!(Variant::SevenSeg.code(), VARIANT_SEVEN_SEG);
        assert_eq!(SRAM, SRAM_LOAD_ORIGIN..SRAM_HI);
        assert_eq!(SLOT_LEN as u32, DELUGE.slot_len);
        // The UF2 blocks, byte for byte.
        let body: Vec<u8> = (0..1234).map(|i| (i * 7) as u8).collect();
        let device: Vec<u8> = deluge_image::uf2::encode(&body, OLED_APP)
            .flatten()
            .collect();
        assert_eq!(uf2_encode(&body, OLED_APP), device);
    }

    #[test]
    fn slot_checks_agree_with_the_device_s() {
        use deluge_image::slot::validate_with;
        let body = vec![0x22u8; 3000];
        let mut good = encode_header_with(&body, VARIANT_OLED, 1, 0x100, DELUGE)
            .unwrap()
            .to_vec();
        good.extend_from_slice(&body);
        let mut bad_body = good.clone();
        bad_body[SLOT_HEADER_LEN + 5] ^= 1;
        let mut bad_header = good.clone();
        bad_header[0x08] ^= 1;
        for img in [&good, &bad_body, &bad_header, &good[..2000].to_vec()] {
            for v in [VARIANT_OLED, VARIANT_SEVEN_SEG] {
                assert_eq!(
                    check_slot_image(img, v).is_ok(),
                    validate_with(img, DELUGE, &[v]).is_ok(),
                    "variant {v}"
                );
            }
        }
    }

    #[test]
    fn args_parse() {
        let a: Vec<String> = ["fw.bin", "--variant", "7seg", "-o", "x.uf2"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let o = parse(&a).unwrap();
        assert_eq!(o.input, "fw.bin");
        assert_eq!(o.variant, Variant::SevenSeg);
        assert!(!o.loader);
        assert_eq!(o.out, "x.uf2");
        let d = parse(&["dir/fw.elf".to_string()]).unwrap();
        assert_eq!(d.variant, Variant::Oled);
        assert_eq!(d.out, "dir/fw.uf2");
        assert!(parse(&["fw.bin".into(), "--variant".into(), "lcd".into()]).is_err());
        assert!(parse(&[]).is_err());
    }
}
