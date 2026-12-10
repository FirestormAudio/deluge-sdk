//! Placing an image's segments where they run, for every way an app reaches the loader: the
//! flash slot and USB UPDATE (a DAPP image), SD `/APPS/` and the dev upload (an ELF, streamed),
//! and a debug probe (the mailbox).
//!
//! SDRAM segments are written at their run address. SRAM segments, where the loader itself runs,
//! are written into the SDRAM staging window, and [`Handoff`] lists them for the trampoline,
//! which moves them once the loader has stopped. A DAPP image is placed whole and checked whole
//! before a [`Handoff`] exists, so a refused image never runs.

use deluge_image::app::{AppError, AppHeader, Encoding, MAX_SEGMENTS};
use deluge_image::crc::Crc32;
use deluge_image::elf::{MAX_PHDRS, SegDesc, SegmentPlacement, place_segment};
use deluge_image::inflate::Inflate;
use deluge_image::probe::ProbeLaunch;

/// The memory placement writes, addressed physically.
pub trait Ram {
    /// `len` bytes at `addr`, which placement has already routed into SDRAM or the staging window.
    fn window(&mut self, addr: u32, len: u32) -> &mut [u8];
}

/// Why an image can't be placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceError {
    /// A segment's run range is not one the loader can place.
    BadLoadAddress,
    /// More SRAM segments than the trampoline's table holds.
    TooMany,
    /// The image failed a check.
    Image(AppError),
}

impl PlaceError {
    /// The number the loader shows: the image's own codes, then 21 and 22.
    pub fn code(self) -> u32 {
        match self {
            Self::Image(e) => e.code(),
            Self::BadLoadAddress => 21,
            Self::TooMany => 22,
        }
    }
}

impl From<AppError> for PlaceError {
    fn from(e: AppError) -> Self {
        Self::Image(e)
    }
}

/// Everything the trampoline needs: the entry and the staged SRAM segments to move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handoff {
    entry: u32,
    moves: heapless::Vec<SegDesc, MAX_PHDRS>,
}

impl Handoff {
    /// An empty hand-off for an app that starts at `entry`.
    pub fn new(entry: u32) -> Self {
        Self {
            entry,
            moves: heapless::Vec::new(),
        }
    }

    /// Where to write the `file_len` bytes of a segment that runs at `run_addr` and spans
    /// `mem_len`: `None` for one in data-retention RAM (skipped), else the address. An SRAM
    /// segment is staged, and its move recorded.
    pub fn route(
        &mut self,
        run_addr: u32,
        file_len: u32,
        mem_len: u32,
    ) -> Result<Option<u32>, PlaceError> {
        match place_segment(run_addr, mem_len).map_err(|_| PlaceError::BadLoadAddress)? {
            SegmentPlacement::Skip => Ok(None),
            SegmentPlacement::Write {
                write_addr,
                sram: false,
            } => Ok(Some(write_addr)),
            SegmentPlacement::Write {
                write_addr,
                sram: true,
            } => {
                let desc = SegDesc {
                    src: write_addr,
                    dst: run_addr,
                    filesz: file_len,
                    zero_extra: mem_len
                        .checked_sub(file_len)
                        .ok_or(PlaceError::BadLoadAddress)?,
                };
                self.moves.push(desc).map_err(|_| PlaceError::TooMany)?;
                Ok(Some(write_addr))
            }
        }
    }

    /// A probe's checked request: its SRAM moves (its SDRAM writes need none).
    pub fn from_probe(req: &ProbeLaunch) -> Result<Self, PlaceError> {
        let mut h = Self::new(req.entry);
        for d in req.descs() {
            h.route(d.dst, d.filesz, d.filesz + d.zero_extra)?;
        }
        Ok(h)
    }

    /// Where the app starts.
    pub fn entry(&self) -> u32 {
        self.entry
    }

    /// The staged SRAM segments the trampoline moves into place, in the order they were routed.
    pub fn moves(&self) -> &[SegDesc] {
        &self.moves
    }
}

enum Phase {
    /// Decoding segment `seg`, `at` of its stored bytes done.
    Place {
        seg: usize,
        at: u32,
    },
    /// Checking segment `seg`'s run CRC.
    Verify {
        seg: usize,
    },
    Finished,
}

/// A DAPP image placed a chunk of stored bytes at a time, so the caller can show progress.
pub struct AppPlacement<'i> {
    image: &'i [u8],
    header: AppHeader,
    write_addr: [u32; MAX_SEGMENTS],
    handoff: Option<Handoff>,
    phase: Phase,
    crc: Crc32,
    inflate: Inflate,
    done: u32,
}

impl<'i> AppPlacement<'i> {
    /// `image` holds the image from its header on (the slot's window, or a received file), and
    /// `header` is what [`deluge_image::app::validate_app_header`] returned for it.
    pub fn new(image: &'i [u8], header: AppHeader) -> Result<Self, PlaceError> {
        if image.len() < header.image_len as usize {
            return Err(AppError::Truncated.into());
        }
        let mut handoff = Handoff::new(header.entry);
        let mut write_addr = [0; MAX_SEGMENTS];
        for (w, s) in write_addr.iter_mut().zip(header.segments()) {
            *w = handoff
                .route(s.run_addr, s.run_len, s.run_len)?
                .ok_or(PlaceError::BadLoadAddress)?;
        }
        Ok(Self {
            image,
            header,
            write_addr,
            handoff: Some(handoff),
            phase: Phase::Place { seg: 0, at: 0 },
            crc: Crc32::new(),
            inflate: Inflate::new(),
            done: 0,
        })
    }

    /// Stored bytes placed so far.
    pub fn done(&self) -> u32 {
        self.done
    }

    /// Stored bytes in all.
    pub fn total(&self) -> u32 {
        self.header.stored_total()
    }

    /// Place up to `chunk` more stored bytes (at least one; 0 is treated as 1), or check one
    /// segment's run CRC, which covers the whole segment in a single step. `None` while there
    /// is more to do; then the hand-off or the refusal.
    ///
    /// The result is yielded once. After a refusal every later call returns `None` and a
    /// hand-off is never produced; after the hand-off, later calls also return `None`.
    pub fn step(
        &mut self,
        ram: &mut impl Ram,
        chunk: usize,
    ) -> Option<Result<Handoff, PlaceError>> {
        match self.advance(ram, chunk) {
            Ok(false) => None,
            Ok(true) => self.handoff.take().map(Ok),
            Err(e) => {
                self.handoff = None;
                self.phase = Phase::Finished;
                Some(Err(e))
            }
        }
    }

    fn advance(&mut self, ram: &mut impl Ram, chunk: usize) -> Result<bool, PlaceError> {
        let segs = self.header.segments();
        match self.phase {
            Phase::Place { seg, at } => {
                let s = segs[seg];
                let chunk = u32::try_from(chunk.max(1)).unwrap_or(u32::MAX);
                let take = (s.stored_len - at).min(chunk);
                let from = (s.stored_off + at) as usize;
                let input = &self.image[from..from + take as usize];
                self.crc.update(input);
                let out = ram.window(self.write_addr[seg], s.run_len);
                let last = at + take == s.stored_len;
                match s.encoding {
                    Encoding::Raw => out[at as usize..(at + take) as usize].copy_from_slice(input),
                    Encoding::Deflate => {
                        // A stream that ends before its stored bytes do is refused by the next
                        // `feed`: bytes after `Done` are `Corrupt`.
                        self.inflate
                            .feed(input, last, out)
                            .map_err(AppError::from)?;
                    }
                }
                self.done += take;
                if !last {
                    self.phase = Phase::Place { seg, at: at + take };
                    return Ok(false);
                }
                if core::mem::take(&mut self.crc).finalize() != s.stored_crc {
                    return Err(AppError::StoredCrc.into());
                }
                self.inflate.reset();
                self.phase = if seg + 1 < segs.len() {
                    Phase::Place {
                        seg: seg + 1,
                        at: 0,
                    }
                } else {
                    Phase::Verify { seg: 0 }
                };
                Ok(false)
            }
            Phase::Verify { seg } => {
                let s = segs[seg];
                let mut crc = Crc32::new();
                crc.update(ram.window(self.write_addr[seg], s.run_len));
                if crc.finalize() != s.run_crc {
                    return Err(AppError::RunCrc.into());
                }
                if seg + 1 < segs.len() {
                    self.phase = Phase::Verify { seg: seg + 1 };
                    Ok(false)
                } else {
                    self.phase = Phase::Finished;
                    Ok(true)
                }
            }
            Phase::Finished => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deluge_image::app::{AppKind, validate_app_header};
    use deluge_image::app_build::{Packing, Planned, build_app_image};
    use deluge_image::elf::{SDRAM_STAGE_BASE, sram_stage_addr};
    use deluge_image::slot::VARIANT_OLED;
    use std::vec;
    use std::vec::Vec;

    const SRAM: u32 = 0x2009_0000;
    const SDRAM: u32 = 0x0C10_0000;

    /// SDRAM `0x0C000000..+4 MiB` and the staging window, as two buffers.
    struct FakeRam {
        sdram: Vec<u8>,
        stage: Vec<u8>,
    }

    impl FakeRam {
        fn new() -> Self {
            Self {
                sdram: vec![0xEE; 4 << 20],
                stage: vec![0xEE; 0x2E_0000],
            }
        }
    }

    impl Ram for FakeRam {
        fn window(&mut self, addr: u32, len: u32) -> &mut [u8] {
            let (base, buf) = if addr >= SDRAM_STAGE_BASE {
                (SDRAM_STAGE_BASE, &mut self.stage)
            } else {
                (0x0C00_0000, &mut self.sdram)
            };
            let at = (addr - base) as usize;
            &mut buf[at..at + len as usize]
        }
    }

    /// Compressible: runs of 64 equal bytes.
    fn bytes(len: usize, seed: u32) -> Vec<u8> {
        (0..len as u32)
            .map(|i| ((i / 64).wrapping_mul(seed) >> 3) as u8)
            .collect()
    }

    /// Incompressible (xorshift32), so it is stored Raw.
    fn noise(len: usize) -> Vec<u8> {
        let mut x = 0x1234_5678u32;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect()
    }

    /// Four segments, raw and deflated, in SDRAM and SRAM.
    fn segments() -> Vec<Planned> {
        vec![
            Planned {
                run_addr: SRAM,
                bytes: noise(20_000),
                exec: true,
            },
            Planned {
                run_addr: SRAM + 0x1_0000,
                bytes: vec![7; 30_000],
                exec: false,
            },
            Planned {
                run_addr: SDRAM,
                bytes: bytes(50_000, 40_503),
                exec: true,
            },
            Planned {
                run_addr: SDRAM + 0x10_0000,
                bytes: vec![0; 200_000],
                exec: false,
            },
        ]
    }

    fn image(segs: &[Planned]) -> (Vec<u8>, AppHeader) {
        let img =
            build_app_image(VARIANT_OLED, AppKind::Native, SRAM, segs, Packing::Smallest).unwrap();
        let h = validate_app_header(&img, &[VARIANT_OLED], u32::MAX).unwrap();
        (img, h)
    }

    fn place_all(
        img: &[u8],
        h: AppHeader,
        ram: &mut FakeRam,
        chunk: usize,
    ) -> (Result<Handoff, PlaceError>, Vec<u32>) {
        let mut p = AppPlacement::new(img, h).unwrap();
        let mut seen = Vec::new();
        loop {
            match p.step(ram, chunk) {
                None => seen.push(p.done()),
                Some(r) => return (r, seen),
            }
        }
    }

    #[test]
    fn every_byte_lands_and_sram_segments_are_staged_for_the_trampoline() {
        let segs = segments();
        let (img, h) = image(&segs);
        assert!(h.segments().iter().any(|s| s.encoding == Encoding::Deflate));
        assert!(h.segments().iter().any(|s| s.encoding == Encoding::Raw));
        let mut ram = FakeRam::new();
        let (r, progress) = place_all(&img, h, &mut ram, 4096);
        let handoff = r.unwrap();
        assert_eq!(handoff.entry(), SRAM);
        for s in &segs {
            let at = if s.run_addr >= 0x2000_0000 {
                sram_stage_addr(s.run_addr)
            } else {
                s.run_addr
            };
            assert_eq!(
                ram.window(at, s.bytes.len() as u32),
                &s.bytes[..],
                "{:#x}",
                s.run_addr
            );
        }
        let moves = handoff.moves();
        assert_eq!(moves.len(), 2);
        assert_eq!(
            moves[0],
            SegDesc {
                src: sram_stage_addr(SRAM),
                dst: SRAM,
                filesz: 20_000,
                zero_extra: 0
            }
        );
        assert!(progress.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(*progress.last().unwrap(), h.stored_total());
    }

    #[test]
    fn a_damaged_raw_segment_is_refused_by_its_stored_crc() {
        let segs = segments();
        let (mut img, h) = image(&segs);
        let s = h
            .segments()
            .iter()
            .find(|s| s.encoding == Encoding::Raw)
            .unwrap();
        img[s.stored_off as usize + 5] ^= 1;
        let (r, _) = place_all(&img, h, &mut FakeRam::new(), 4096);
        assert_eq!(r.err(), Some(PlaceError::Image(AppError::StoredCrc)));
    }

    #[test]
    fn a_wrong_run_crc_is_refused_after_placing() {
        let segs = segments();
        let (img, h) = image(&segs);
        let mut table: Vec<_> = h.segments().to_vec();
        table[2].run_crc ^= 1;
        let spec = deluge_image::app::AppSpec {
            variant: VARIANT_OLED,
            kind: AppKind::Native,
            entry: SRAM,
            segments: &table,
        };
        let mut bad = deluge_image::app::encode_app_header(&spec)
            .unwrap()
            .to_vec();
        bad.extend_from_slice(&img[deluge_image::app::APP_HEADER_LEN..]);
        let h = validate_app_header(&bad, &[VARIANT_OLED], u32::MAX).unwrap();
        let (r, _) = place_all(&bad, h, &mut FakeRam::new(), 4096);
        assert_eq!(r.err(), Some(PlaceError::Image(AppError::RunCrc)));
    }

    #[test]
    fn a_deflate_stream_longer_than_its_run_is_an_overrun() {
        let segs = segments();
        let (img, h) = image(&segs);
        let mut table: Vec<_> = h.segments().to_vec();
        let i = table
            .iter()
            .position(|s| s.encoding == Encoding::Deflate)
            .unwrap();
        table[i].run_len -= 1;
        let spec = deluge_image::app::AppSpec {
            variant: VARIANT_OLED,
            kind: AppKind::Native,
            entry: SRAM,
            segments: &table,
        };
        let mut bad = deluge_image::app::encode_app_header(&spec)
            .unwrap()
            .to_vec();
        bad.extend_from_slice(&img[deluge_image::app::APP_HEADER_LEN..]);
        let h = validate_app_header(&bad, &[VARIANT_OLED], u32::MAX).unwrap();
        let (r, _) = place_all(&bad, h, &mut FakeRam::new(), 4096);
        assert_eq!(r.err(), Some(PlaceError::Image(AppError::Overrun)));
    }

    #[test]
    fn an_image_shorter_than_its_length_is_refused_up_front() {
        let (img, h) = image(&segments());
        assert_eq!(
            AppPlacement::new(&img[..img.len() - 1], h).err(),
            Some(PlaceError::Image(AppError::Truncated))
        );
    }

    #[test]
    fn handoff_routes_like_the_elf_paths() {
        let mut h = Handoff::new(SRAM);
        assert_eq!(h.route(0x2000_1000, 16, 16), Ok(None));
        assert_eq!(h.route(SDRAM, 16, 32), Ok(Some(SDRAM)));
        assert_eq!(h.route(SRAM, 16, 32), Ok(Some(sram_stage_addr(SRAM))));
        assert_eq!(
            h.moves(),
            &[SegDesc {
                src: sram_stage_addr(SRAM),
                dst: SRAM,
                filesz: 16,
                zero_extra: 16
            }]
        );
        assert_eq!(
            h.route(0x1000_0000, 16, 16),
            Err(PlaceError::BadLoadAddress)
        );
        // File bytes beyond the segment's memory size: refused, not wrapped into a huge zero-fill.
        assert_eq!(h.route(SRAM, 32, 16), Err(PlaceError::BadLoadAddress));
        for i in 1..MAX_PHDRS as u32 {
            h.route(SRAM + i * 64, 16, 16).unwrap();
        }
        assert_eq!(h.route(SRAM + 0x10_0000, 16, 16), Err(PlaceError::TooMany));
        assert_eq!(PlaceError::Image(AppError::RunCrc).code(), 17);
        assert_eq!(PlaceError::BadLoadAddress.code(), 21);
    }

    #[test]
    fn a_probe_request_becomes_a_handoff_of_its_sram_moves() {
        let sram = SegDesc {
            src: sram_stage_addr(SRAM),
            dst: SRAM,
            filesz: 64,
            zero_extra: 0,
        };
        let sdram = SegDesc {
            src: SDRAM,
            dst: SDRAM,
            filesz: 64,
            zero_extra: 0,
        };
        let (m, _) = deluge_image::probe::encode_launch(SRAM, &[sdram, sram]).unwrap();
        let req = deluge_image::probe::parse_launch(&m).unwrap();
        let h = Handoff::from_probe(&req).unwrap();
        assert_eq!((h.entry(), h.moves()), (SRAM, &[sram][..]));
    }

    #[test]
    fn after_a_refusal_no_later_step_yields_a_handoff() {
        let (mut img, h) = image(&segments());
        let s = h
            .segments()
            .iter()
            .find(|s| s.encoding == Encoding::Raw)
            .unwrap();
        img[s.stored_off as usize + 5] ^= 1;
        let mut ram = FakeRam::new();
        let mut p = AppPlacement::new(&img, h).unwrap();
        let first = loop {
            if let Some(r) = p.step(&mut ram, 4096) {
                break r;
            }
        };
        assert_eq!(first.err(), Some(PlaceError::Image(AppError::StoredCrc)));
        for _ in 0..8 {
            assert!(p.step(&mut ram, 4096).is_none());
        }
    }

    #[test]
    fn after_the_handoff_later_steps_yield_nothing() {
        let (img, h) = image(&segments());
        let mut ram = FakeRam::new();
        let mut p = AppPlacement::new(&img, h).unwrap();
        while p.step(&mut ram, 4096).is_none() {}
        assert!(p.step(&mut ram, 4096).is_none());
    }

    #[test]
    fn a_zero_chunk_still_makes_progress() {
        let segs = vec![Planned {
            run_addr: SDRAM,
            bytes: noise(40),
            exec: true,
        }];
        let img = build_app_image(
            VARIANT_OLED,
            AppKind::Native,
            SDRAM,
            &segs,
            Packing::Smallest,
        )
        .unwrap();
        let h = validate_app_header(&img, &[VARIANT_OLED], u32::MAX).unwrap();
        let (r, _) = place_all(&img, h, &mut FakeRam::new(), 0);
        assert!(r.is_ok());
    }

    #[test]
    fn deflate_placed_in_small_odd_chunks_matches() {
        let segs = segments();
        let (img, h) = image(&segs);
        let mut ram = FakeRam::new();
        let (r, progress) = place_all(&img, h, &mut ram, 7);
        r.unwrap();
        assert_eq!(*progress.last().unwrap(), h.stored_total());
        for s in &segs {
            let at = if s.run_addr >= 0x2000_0000 {
                sram_stage_addr(s.run_addr)
            } else {
                s.run_addr
            };
            assert_eq!(ram.window(at, s.bytes.len() as u32), &s.bytes[..]);
        }
    }

    #[test]
    fn a_deflate_stream_with_stored_bytes_after_its_end_is_corrupt() {
        use deluge_image::crc::crc32;
        let run = vec![9u8; 4000];
        let segs = [Planned {
            run_addr: SDRAM,
            bytes: run.clone(),
            exec: true,
        }];
        let good = build_app_image(
            VARIANT_OLED,
            AppKind::Native,
            SDRAM,
            &segs,
            Packing::Smallest,
        )
        .unwrap();
        let g = validate_app_header(&good, &[VARIANT_OLED], u32::MAX)
            .unwrap()
            .segments()[0];
        assert_eq!(g.encoding, Encoding::Deflate);
        let mut stored =
            good[g.stored_off as usize..(g.stored_off + g.stored_len) as usize].to_vec();
        let split = stored.len();
        stored.extend_from_slice(&[1, 2, 3, 4]);
        let seg = deluge_image::app::Segment {
            stored_len: stored.len() as u32,
            stored_crc: crc32(&stored),
            ..g
        };
        let spec = deluge_image::app::AppSpec {
            variant: VARIANT_OLED,
            kind: AppKind::Native,
            entry: SDRAM,
            segments: &[seg],
        };
        let mut img = deluge_image::app::encode_app_header(&spec)
            .unwrap()
            .to_vec();
        img.extend_from_slice(&stored);
        let h = validate_app_header(&img, &[VARIANT_OLED], u32::MAX).unwrap();
        // The first chunk ends exactly where the deflate stream does.
        let (r, _) = place_all(&img, h, &mut FakeRam::new(), split);
        assert_eq!(r.err(), Some(PlaceError::Image(AppError::Corrupt)));
    }
}
