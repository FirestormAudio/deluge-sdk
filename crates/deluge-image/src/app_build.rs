//! Building DAPP images on a host: an ELF's loadable bytes as segments, deflated where that
//! helps. Used by `mkslot` (the loader's payload, Raw only) and the place-probe hw-test.
//! `cargo deluge uf2` writes the same bytes with its own copy, pinned to this one by its tests.

use std::vec::Vec;

use miniz_oxide::deflate::compress_to_vec;

use crate::app::{
    APP_HEADER_LEN, AppError, AppKind, AppSpec, Encoding, MAX_SEGMENTS, Segment, encode_app_header,
};
use crate::crc::crc32;
use crate::elf::{PT_LOAD, PlanError, classify_load_range, le32, mirror_to_phys, validate_header};

/// Two loads of one region closer than this become one segment, the gap zero-filled.
pub const COALESCE_GAP: u32 = 4096;
/// The deflate level: miniz's best.
const LEVEL: u8 = 9;
const PF_X: u32 = 1;

/// One `PT_LOAD`'s file bytes at the physical address they run at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Load<'a> {
    pub addr: u32,
    pub bytes: &'a [u8],
    pub exec: bool,
}

/// One segment's decoded bytes, ready to encode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub run_addr: u32,
    pub bytes: Vec<u8>,
    pub exec: bool,
}

/// How [`build_app_image`] stores each segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packing {
    /// Every segment Raw: for readers with no inflater (the loader shim).
    RawOnly,
    /// Deflate where the stream is shorter than the bytes.
    Smallest,
}

/// The entry and the file-backed `PT_LOAD`s of a little-endian ARM ELF32 executable.
///
/// The entry is returned as the ELF gives it, not resolved through the uncached mirror: it must
/// lie, as written, in the physical range of a code segment (the `cargo deluge uf2` writer takes
/// the same rule). A load with no file bytes is skipped (the app zeroes its own `.bss`). An
/// ELF whose program-header entries are smaller than 32 bytes is [`PlanError::WrongFormat`].
pub fn elf_loads(elf: &[u8]) -> Result<(u32, Vec<Load<'_>>), PlanError> {
    validate_header(elf)?;
    let entry = le32(elf, 24);
    let phoff = le32(elf, 28) as usize;
    let phentsize = usize::from(u16::from_le_bytes([elf[42], elf[43]]));
    let phnum = usize::from(u16::from_le_bytes([elf[44], elf[45]]));
    if phnum != 0 && phentsize < 32 {
        return Err(PlanError::WrongFormat);
    }
    let mut loads = Vec::new();
    for i in 0..phnum {
        let p = i
            .checked_mul(phentsize)
            .and_then(|o| o.checked_add(phoff))
            .filter(|&p| p.checked_add(32).is_some_and(|end| end <= elf.len()))
            .ok_or(PlanError::Truncated)?;
        let (p_type, off, paddr, filesz, flags) = (
            le32(elf, p),
            le32(elf, p + 4) as usize,
            le32(elf, p + 12),
            le32(elf, p + 16) as usize,
            le32(elf, p + 24),
        );
        if p_type != PT_LOAD || filesz == 0 {
            continue;
        }
        let bytes = off
            .checked_add(filesz)
            .and_then(|end| elf.get(off..end))
            .ok_or(PlanError::Truncated)?;
        loads.push(Load {
            addr: mirror_to_phys(paddr),
            bytes,
            exec: flags & PF_X != 0,
        });
    }
    Ok((entry, loads))
}

/// `loads` as at most [`MAX_SEGMENTS`] segments, in address order.
pub fn plan_segments(loads: &[Load]) -> Result<Vec<Planned>, AppError> {
    let mut sorted: Vec<&Load> = loads.iter().collect();
    sorted.sort_by_key(|l| l.addr);
    let mut out: Vec<Planned> = Vec::new();
    for l in sorted {
        let target = classify_load_range(l.addr, l.bytes.len() as u32).ok_or(AppError::RunRange)?;
        if let Some(prev) = out.last_mut() {
            let end = prev.run_addr + prev.bytes.len() as u32;
            if l.addr < end {
                return Err(AppError::RunOverlap);
            }
            let same = classify_load_range(prev.run_addr, prev.bytes.len() as u32) == Some(target);
            if same && l.addr - end < COALESCE_GAP {
                prev.bytes.resize((l.addr - prev.run_addr) as usize, 0);
                prev.bytes.extend_from_slice(l.bytes);
                prev.exec |= l.exec;
                continue;
            }
        }
        out.push(Planned {
            run_addr: l.addr,
            bytes: l.bytes.to_vec(),
            exec: l.exec,
        });
    }
    if out.len() > MAX_SEGMENTS {
        return Err(AppError::SegmentCount);
    }
    Ok(out)
}

/// The image: the header, then each segment's stored bytes in order.
pub fn build_app_image(
    variant: u16,
    kind: AppKind,
    entry: u32,
    segs: &[Planned],
    packing: Packing,
) -> Result<Vec<u8>, AppError> {
    let mut stored: Vec<u8> = Vec::new();
    let mut table: Vec<Segment> = Vec::with_capacity(segs.len());
    for s in segs {
        let packed = match packing {
            Packing::Smallest => {
                Some(compress_to_vec(&s.bytes, LEVEL)).filter(|p| p.len() < s.bytes.len())
            }
            Packing::RawOnly => None,
        };
        let (encoding, body) = match &packed {
            Some(p) => (Encoding::Deflate, p.as_slice()),
            None => (Encoding::Raw, s.bytes.as_slice()),
        };
        table.push(Segment {
            run_addr: s.run_addr,
            run_len: s.bytes.len() as u32,
            stored_off: (APP_HEADER_LEN + stored.len()) as u32,
            stored_len: body.len() as u32,
            stored_crc: crc32(body),
            run_crc: crc32(&s.bytes),
            encoding,
            exec: s.exec,
        });
        stored.extend_from_slice(body);
    }
    let header = encode_app_header(&AppSpec {
        variant,
        kind,
        entry,
        segments: &table,
    })?;
    let mut image = header.to_vec();
    image.extend_from_slice(&stored);
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::validate_app;
    use crate::elf::LoadTarget;
    use crate::slot::VARIANT_OLED;

    const SRAM: u32 = 0x2002_0000;
    const SDRAM: u32 = 0x0C00_0000;

    #[test]
    fn neighbours_closer_than_the_gap_coalesce_with_zeros_between() {
        let a = [1u8; 16];
        let b = [2u8; 16];
        let loads = [
            Load {
                addr: SRAM,
                bytes: &a,
                exec: true,
            },
            Load {
                addr: SRAM + 16 + 100,
                bytes: &b,
                exec: false,
            },
        ];
        let p = plan_segments(&loads).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].run_addr, SRAM);
        assert_eq!(p[0].bytes.len(), 16 + 100 + 16);
        assert!(p[0].bytes[16..116].iter().all(|&x| x == 0));
        assert!(p[0].exec);
    }

    #[test]
    fn regions_and_far_neighbours_stay_apart() {
        let a = [1u8; 16];
        let loads = [
            Load {
                addr: SDRAM,
                bytes: &a,
                exec: false,
            },
            Load {
                addr: SRAM,
                bytes: &a,
                exec: true,
            },
            Load {
                addr: SRAM + 16 + COALESCE_GAP,
                bytes: &a,
                exec: false,
            },
        ];
        let p = plan_segments(&loads).unwrap();
        assert_eq!(
            p.iter().map(|s| s.run_addr).collect::<Vec<_>>(),
            [SDRAM, SRAM, SRAM + 16 + COALESCE_GAP]
        );
    }

    #[test]
    fn overlapping_loads_and_bad_addresses_are_refused() {
        let a = [1u8; 16];
        let over = [
            Load {
                addr: SRAM,
                bytes: &a,
                exec: true,
            },
            Load {
                addr: SRAM + 8,
                bytes: &a,
                exec: false,
            },
        ];
        assert_eq!(plan_segments(&over).err(), Some(AppError::RunOverlap));
        let bad = [Load {
            addr: 0x2000_0000,
            bytes: &a,
            exec: true,
        }];
        assert_eq!(plan_segments(&bad).err(), Some(AppError::RunRange));
        let many: Vec<Load> = (0..9)
            .map(|i| Load {
                addr: SRAM + i * 0x10_000,
                bytes: &a,
                exec: true,
            })
            .collect();
        assert_eq!(plan_segments(&many).err(), Some(AppError::SegmentCount));
    }

    #[test]
    fn smallest_deflates_what_shrinks_and_keeps_the_rest_raw() {
        let zeros = vec![0u8; 8192];
        let noise: Vec<u8> = (0..64u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        let segs = [
            Planned {
                run_addr: SRAM,
                bytes: noise.clone(),
                exec: true,
            },
            Planned {
                run_addr: SDRAM,
                bytes: zeros.clone(),
                exec: false,
            },
        ];
        let img = build_app_image(
            VARIANT_OLED,
            AppKind::Native,
            SRAM,
            &segs,
            Packing::Smallest,
        )
        .unwrap();
        let h = validate_app(&img, &[VARIANT_OLED], u32::MAX).unwrap();
        assert_eq!(h.segments()[0].encoding, Encoding::Raw);
        assert_eq!(h.segments()[1].encoding, Encoding::Deflate);
        assert_eq!(h.segments()[1].run_crc, crate::crc::crc32(&zeros));
        assert_eq!(h.segments()[1].target(), Some(LoadTarget::Sdram));
        let raw =
            build_app_image(VARIANT_OLED, AppKind::Native, SRAM, &segs, Packing::RawOnly).unwrap();
        let h = validate_app(&raw, &[VARIANT_OLED], u32::MAX).unwrap();
        assert!(h.segments().iter().all(|s| s.encoding == Encoding::Raw));
        assert_eq!(raw.len(), APP_HEADER_LEN + noise.len() + zeros.len());
    }

    /// A minimal ELF32 ARM executable: one PT_LOAD of 8 bytes at SRAM (R+X), one empty PT_LOAD.
    fn minimal_elf() -> Vec<u8> {
        let mut elf = vec![0u8; 0x100];
        elf[..4].copy_from_slice(b"\x7FELF");
        elf[4] = 1;
        elf[5] = 1;
        elf[6] = 1;
        elf[16..18].copy_from_slice(&2u16.to_le_bytes());
        elf[18..20].copy_from_slice(&0x28u16.to_le_bytes());
        elf[20..24].copy_from_slice(&1u32.to_le_bytes());
        elf[24..28].copy_from_slice(&SRAM.to_le_bytes());
        elf[28..32].copy_from_slice(&52u32.to_le_bytes());
        elf[42..44].copy_from_slice(&32u16.to_le_bytes());
        elf[44..46].copy_from_slice(&2u16.to_le_bytes());
        let ph = |e: &mut Vec<u8>, at: usize, off: u32, addr: u32, filesz: u32, flags: u32| {
            for (k, v) in [1, off, addr, addr, filesz, filesz, flags, 4]
                .iter()
                .enumerate()
            {
                e[at + k * 4..at + k * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
        };
        ph(&mut elf, 52, 0xF0, SRAM, 8, 5);
        ph(&mut elf, 84, 0, SDRAM, 0, 6);
        elf[0xF0..0xF8].copy_from_slice(&[9; 8]);
        elf
    }

    #[test]
    fn elf_loads_reads_pt_loads_with_file_bytes() {
        let elf = minimal_elf();
        let (entry, loads) = elf_loads(&elf).unwrap();
        assert_eq!(entry, SRAM);
        assert_eq!(loads.len(), 1);
        assert_eq!(
            (loads[0].addr, loads[0].bytes, loads[0].exec),
            (SRAM, &[9u8; 8][..], true)
        );
    }

    #[test]
    fn elf_loads_refuses_a_malformed_program_header_table() {
        // Entries smaller than a program header.
        let mut elf = minimal_elf();
        elf[42..44].copy_from_slice(&16u16.to_le_bytes());
        assert_eq!(elf_loads(&elf).err(), Some(PlanError::WrongFormat));
        // A table that runs past the file, or whose offset arithmetic would wrap.
        let mut elf = minimal_elf();
        elf[28..32].copy_from_slice(&0xF0u32.to_le_bytes());
        assert_eq!(elf_loads(&elf).err(), Some(PlanError::Truncated));
        let mut elf = minimal_elf();
        elf[28..32].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(elf_loads(&elf).err(), Some(PlanError::Truncated));
        // A segment whose file range runs past the file, or wraps.
        let mut elf = minimal_elf();
        elf[52 + 16..52 + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        assert_eq!(elf_loads(&elf).err(), Some(PlanError::Truncated));
        let mut elf = minimal_elf();
        elf[52 + 4..52 + 8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(elf_loads(&elf).err(), Some(PlanError::Truncated));
    }

    #[test]
    fn elf_loads_gives_the_entry_unresolved_and_skips_empty_loads() {
        let mut elf = minimal_elf();
        let mirrored = SRAM + 0x4000_0000;
        elf[24..28].copy_from_slice(&mirrored.to_le_bytes());
        let (entry, loads) = elf_loads(&elf).unwrap();
        assert_eq!(entry, mirrored);
        assert_eq!(loads.len(), 1);
    }

    #[test]
    fn an_empty_plan_has_no_segments_to_encode() {
        assert_eq!(plan_segments(&[]).unwrap(), vec![]);
        assert_eq!(
            build_app_image(VARIANT_OLED, AppKind::Native, SRAM, &[], Packing::RawOnly).err(),
            Some(AppError::SegmentCount)
        );
    }

    #[test]
    fn a_planned_segment_that_leaves_its_region_is_refused() {
        let a = [1u8; 16];
        // The staging window's first byte is not app space.
        let in_window = [Load {
            addr: 0x0FD2_0000,
            bytes: &a,
            exec: false,
        }];
        assert_eq!(plan_segments(&in_window).err(), Some(AppError::RunRange));
    }

    #[test]
    fn a_built_image_places_back_to_the_loads() {
        let zeros = vec![0u8; 5000];
        let segs = [Planned {
            run_addr: SRAM,
            bytes: zeros.clone(),
            exec: true,
        }];
        let img = build_app_image(
            VARIANT_OLED,
            AppKind::Native,
            SRAM,
            &segs,
            Packing::Smallest,
        )
        .unwrap();
        let h = validate_app(&img, &[VARIANT_OLED], u32::MAX).unwrap();
        let s = h.segments()[0];
        assert_eq!(s.encoding, Encoding::Deflate);
        let stored = &img[s.stored_off as usize..(s.stored_off + s.stored_len) as usize];
        let mut out = vec![0u8; s.run_len as usize];
        let mut inf = crate::inflate::Inflate::new();
        assert_eq!(
            inf.feed(stored, true, &mut out),
            Ok(crate::inflate::Progress::Done)
        );
        assert_eq!(out, zeros);
        assert_eq!(crate::crc::crc32(&out), s.run_crc);
    }
}
