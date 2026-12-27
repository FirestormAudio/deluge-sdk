//! Loading an image onto a Deluge through a debug probe, through the app-loader's menu and never around it
//! (`deluge_image::probe`):
//!
//! 1. Before the reset, the trace pins are checked: while ICEREG JTTRCSEL.TRCMUX_SEL is set the SPI flash reads all
//!    0xFF and the core boots into the undefined-instruction vector. A set bit is cleared and both read again.
//! 2. A hold request goes into the loader's mailbox (data-retention RAM, which no reset clears) and the watchdog
//!    resets the board.
//! 3. The loader answers that it holds in its menu, SDRAM up and its caches clean.
//! 4. The image's segments are written through the uncached mirror: SDRAM ones where they run, SRAM ones (where the
//!    loader itself runs) into its staging window. The launch request goes last.
//! 5. The loader checks the request, moves the staged segments with its trampoline and branches. It empties the
//!    state word as soon as it has copied the request out; on a refusal it then writes the refusal's code and HELD
//!    again. So the state word is watched for a while: HELD again is a refusal, an empty word throughout a launch.

use std::io;
use std::time::Duration;

use deluge_events_tool::elf::Elf;
use deluge_image::elf::{
    MAX_PHDRS, SegDesc, SegmentPlacement, UNCACHED_MIRROR_OFFSET, mirror_to_phys, place_segment,
};
use deluge_image::probe::{
    HELD, HOLD_REQUEST, LAUNCH_REQUEST, MAILBOX_ADDR, REFUSAL_CODE, encode_launch,
};

/// The mailbox through the uncached mirror: what the probe reads and writes.
const BOX: u32 = MAILBOX_ADDR + UNCACHED_MIRROR_OFFSET;
/// CPG.SYSCR3: write-enables the data-retention RAM banks, whatever the running firmware left.
const SYSCR3: u32 = 0xFCFE_0408;
/// The watchdog reset, as 16-bit writes (rza1-hal's wdt): clear WOVF; stop; zero the count; reset on overflow; start
/// at the fastest clock.
const WDT_RESET: [(u32, u16); 5] = [
    (0xFCFE_0004, 0xA500),
    (0xFCFE_0000, 0xA558),
    (0xFCFE_0002, 0x5A00),
    (0xFCFE_0004, 0x5A40),
    (0xFCFE_0000, 0xA578),
];
/// The CoreSight registers that route the trace port's pins, and the key that unlocks them.
const ICEREG_JTTRCSEL: u32 = 0xFC00_F004;
const ICEREG_LOCKACCESS: u32 = 0xFC00_FFB0;
const LAR_KEY: u32 = 0xC5AC_CE55;
const TRCMUX_SEL: u32 = 1 << 20;
/// The SPI flash, memory-mapped: the loader runs from it.
const XIP_BASE: u32 = 0x1800_0000;
/// How long the loader takes from the reset to its menu, then how often and how many times its answer is looked for.
const HOLD_WAIT: Duration = Duration::from_secs(3);
const HOLD_POLL: Duration = Duration::from_millis(250);
const HOLD_POLLS: usize = 40;
/// How the state word is watched after the launch request: the loader polls every 20 ms and answers a refusal within
/// a few more. The watch ends early once the word has read empty this many polls running (a refusal's HELD would
/// have come back by then), since each poll halts the launched image.
const LAUNCH_POLL: Duration = Duration::from_millis(100);
const LAUNCH_POLLS: usize = 20;
const LAUNCH_EMPTY_POLLS: usize = 3;

const TRACE_PINS: &str = "trace pins hold the SPI flash (ICEREG JTTRCSEL.TRCMUX_SEL): power-cycle the Deluge, then load again";
const BLANK_FLASH: &str =
    "the SPI flash reads all 0xFF with the trace pins released: it is blank or unreadable";

/// What the loader's refusal codes (the display's `CODE nn`) mean.
fn refusal_reason(code: u32) -> &'static str {
    match code {
        31 => "the request's CRC does not match",
        32 => "no descriptors, or more than the loader takes",
        33 => "a descriptor is not where the loader would put its segment",
        34 => "the entry is misaligned or outside every segment",
        36 => "a descriptor the hand-off could not route",
        _ => "not a code the loader gives",
    }
}

/// An image as the loader takes it: the bytes to write (at physical addresses), and the launch request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Plan<'a> {
    pub writes: Vec<(u32, &'a [u8])>,
    /// The mailbox's bytes from its state word on, the state word reading LAUNCH_REQUEST.
    pub request: Vec<u8>,
}

/// @p elf's file-backed segments placed as the loader places them (retention-RAM ones skipped), checked as it checks
/// a launch request.
pub(crate) fn plan(elf: &Elf) -> Result<Plan<'_>, String> {
    let mut writes = Vec::new();
    let mut descs: Vec<SegDesc> = Vec::new();
    for s in elf.segments() {
        let len = s.data.len() as u32;
        let what = || format!("{:#010x}+{len:#x}", s.paddr);
        match place_segment(s.paddr, len) {
            Ok(SegmentPlacement::Skip) => {}
            Ok(SegmentPlacement::Write { write_addr, sram }) => {
                let dst = if sram {
                    mirror_to_phys(s.paddr)
                } else {
                    s.paddr
                };
                writes.push((mirror_to_phys(write_addr), s.data));
                descs.push(SegDesc {
                    src: write_addr,
                    dst,
                    filesz: len,
                    zero_extra: 0,
                });
            }
            Err(_) => return Err(format!("{} is neither SDRAM nor SRAM app space", what())),
        }
    }
    if descs.is_empty() || descs.len() > MAX_PHDRS {
        return Err(format!(
            "{} segments; the loader takes 1 to {MAX_PHDRS}",
            descs.len()
        ));
    }
    for (i, d) in descs.iter().enumerate() {
        if let Some(e) = descs[..i]
            .iter()
            .find(|e| d.dst < e.dst + e.filesz && e.dst < d.dst + d.filesz)
        {
            return Err(format!(
                "segments at {:#010x} and {:#010x} overlap",
                e.dst, d.dst
            ));
        }
    }
    let (mailbox, len) = encode_launch(elf.entry(), &descs).map_err(|e| {
        format!(
            "the loader would refuse this image: CODE {}, {}",
            e.code(),
            refusal_reason(e.code())
        )
    })?;
    Ok(Plan {
        writes,
        request: mailbox[..len].to_vec(),
    })
}

/// What a load needs of a probe; the J-Link GDB server's client is one.
pub(crate) trait Target {
    fn read_word(&mut self, addr: u32) -> io::Result<u32>;
    fn write_word(&mut self, addr: u32, value: u32) -> io::Result<()>;
    fn write(&mut self, addr: u32, data: &[u8]) -> io::Result<()>;
    /// A J-Link monitor command (`memU8`, `memU16`, `go`, `halt`).
    fn monitor(&mut self, cmd: &str) -> io::Result<()>;
    /// The halted core's PC and CPSR, for saying where it was.
    fn pc_cpsr(&mut self) -> io::Result<(u32, u32)>;
    /// Lets the core run for @p d, then halts it.
    fn run_for(&mut self, d: Duration) -> io::Result<()> {
        self.monitor("go")?;
        std::thread::sleep(d);
        self.monitor("halt")
    }
}

impl Target for super::rsp::Client {
    fn read_word(&mut self, addr: u32) -> io::Result<u32> {
        let b = self.read_memory(addr, 4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn write_word(&mut self, addr: u32, value: u32) -> io::Result<()> {
        self.write_memory(addr, &value.to_le_bytes())
    }

    fn write(&mut self, addr: u32, data: &[u8]) -> io::Result<()> {
        self.write_memory(addr, data)
    }

    fn monitor(&mut self, cmd: &str) -> io::Result<()> {
        super::rsp::Client::monitor(self, cmd).map(drop)
    }

    fn pc_cpsr(&mut self) -> io::Result<(u32, u32)> {
        Ok((self.register(15)?, self.register(25)?))
    }
}

fn refused(message: String) -> io::Error {
    io::Error::other(message)
}

/// Frees the SPI flash from the trace port's pins, or says why the loader cannot boot. The core is halted.
fn preflight(t: &mut impl Target) -> io::Result<()> {
    t.monitor("halt")?;
    let mut cleared = false;
    loop {
        let (jttrcsel, vector0) = (t.read_word(ICEREG_JTTRCSEL)?, t.read_word(XIP_BASE)?);
        if jttrcsel & TRCMUX_SEL != 0 {
            if cleared {
                return Err(refused(TRACE_PINS.into()));
            }
            t.write_word(ICEREG_LOCKACCESS, LAR_KEY)?;
            t.write_word(ICEREG_JTTRCSEL, jttrcsel & !TRCMUX_SEL)?;
            cleared = true;
            continue;
        }
        if vector0 == u32::MAX {
            return Err(refused(
                if cleared { TRACE_PINS } else { BLANK_FLASH }.into(),
            ));
        }
        return Ok(());
    }
}

/// What the core was doing when the loader never answered, and the likely cause. A read that failed is said as
/// `not read`, never guessed.
fn diagnose_hold_timeout(t: &mut impl Target) -> String {
    let core = t.pc_cpsr().ok();
    let jttrcsel = t.read_word(ICEREG_JTTRCSEL).ok();
    let vectors: Option<Vec<u32>> = (0..4).map(|i| t.read_word(XIP_BASE + 4 * i).ok()).collect();
    let mailbox = t.read_word(BOX).ok();
    let mux = jttrcsel.is_some_and(|j| j & TRCMUX_SEL != 0);
    let flash_ff = vectors
        .as_ref()
        .is_some_and(|v| v.iter().all(|&w| w == u32::MAX));
    let mode = core.map(|(_, cpsr)| match cpsr & 0x1F {
        0x10 => "USR".to_owned(),
        0x11 => "FIQ".to_owned(),
        0x12 => "IRQ".to_owned(),
        0x13 => "SVC".to_owned(),
        0x17 => "ABT".to_owned(),
        0x1B => "UND".to_owned(),
        0x1F => "SYS".to_owned(),
        bits => format!("mode {bits:#x}"),
    });
    let core_text = match (core, &mode) {
        (Some((pc, _)), Some(m)) => format!("core at {pc:#010x} in {m} mode"),
        _ => "core state not read".to_owned(),
    };
    let flash = match &vectors {
        None => "not read",
        Some(_) if flash_ff => "reads all 0xFF",
        Some(_) => "is not all 0xFF",
    };
    let trcmux = match jttrcsel {
        None => "not read",
        Some(_) if mux => "set",
        Some(_) => "clear",
    };
    let mailbox = match mailbox {
        None => "not read".to_owned(),
        Some(0) => "empty".to_owned(),
        Some(HOLD_REQUEST) => "PHLD, the hold request the loader never took".to_owned(),
        Some(HELD) => "LHLD, the loader holding".to_owned(),
        Some(LAUNCH_REQUEST) => "PLCH, a launch request not yet consumed".to_owned(),
        Some(w) => format!("{w:#010x}"),
    };
    let waited = HOLD_WAIT + HOLD_POLL * HOLD_POLLS as u32;
    let facts = format!(
        "the loader did not hold within {} s: {core_text}; flash at {XIP_BASE:#x} {flash}; TRCMUX_SEL {trcmux}; \
         mailbox {mailbox}.",
        waited.as_secs_f32()
    );
    let in_und_vector = mode.as_deref() == Some("UND")
        && core.is_some_and(|(pc, _)| pc & 0xFFFF_FF00 == 0xFFFF_0000);
    if in_und_vector && flash_ff && mux {
        format!("{facts} Likely cause: {TRACE_PINS}.")
    } else if flash_ff && mux {
        format!("{facts} Probable cause: {TRACE_PINS}.")
    } else if flash_ff {
        format!(
            "{facts} Likely cause: the flash is unreadable or blank with the trace pins released."
        )
    } else {
        format!(
            "{facts} Likely cause: the loader did not answer (no loader in flash, or it crashed before its menu)."
        )
    }
}

/// Loads @p plan through the loader; on success the image has been launched and the core is halted, for the caller
/// to set up RTT and let it run.
pub(crate) fn load(t: &mut impl Target, plan: &Plan<'_>) -> io::Result<()> {
    preflight(t)?;
    t.monitor(&format!("memU8 {SYSCR3:#x} = 0x0f"))?;
    t.write_word(BOX, HOLD_REQUEST)?;
    for (addr, value) in WDT_RESET {
        t.monitor(&format!("memU16 {addr:#x} = {value:#x}"))?;
    }
    t.run_for(HOLD_WAIT)?;
    let mut polls = 0;
    while t.read_word(BOX)? != HELD {
        if polls == HOLD_POLLS {
            return Err(refused(diagnose_hold_timeout(t)));
        }
        t.run_for(HOLD_POLL)?;
        polls += 1;
    }
    for &(addr, data) in &plan.writes {
        t.write(addr + UNCACHED_MIRROR_OFFSET, data)?;
    }
    // The request whole from its CRC on, then the state word: a refusal overwrites the entry word, so a request is
    // never patched over an earlier one.
    t.write(BOX + 4, &plan.request[4..])?;
    t.write_word(BOX, LAUNCH_REQUEST)?;
    let mut states = Vec::new();
    loop {
        t.run_for(LAUNCH_POLL)?;
        states.push(t.read_word(BOX)?);
        let empty_run = states.len() >= LAUNCH_EMPTY_POLLS
            && states[states.len() - LAUNCH_EMPTY_POLLS..]
                .iter()
                .all(|&s| s == 0);
        if states.last() == Some(&HELD) || states.len() == LAUNCH_POLLS || empty_run {
            break;
        }
    }
    match states.last() {
        Some(&HELD) => {
            let code = t.read_word(BOX + REFUSAL_CODE as u32)?;
            Err(refused(format!(
                "the loader refused the launch request: CODE {code}, {}",
                refusal_reason(code)
            )))
        }
        Some(0) => Ok(()),
        _ => Err(refused(format!(
            "the loader never took the launch request within {} s: the core is halted or the loader is not polling",
            (LAUNCH_POLL * LAUNCH_POLLS as u32).as_secs_f32()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A board whose loader answers as the mailbox protocol says, its memory as words and byte writes.
    #[derive(Default)]
    struct FakeBoard {
        words: BTreeMap<u32, u32>,
        writes: Vec<(u32, Vec<u8>)>,
        monitors: Vec<String>,
        /// The watchdog was started: the next run is a reset into the loader.
        reset: bool,
        /// Runs after the reset before the loader holds; `None`: it never does.
        hold_after: Option<usize>,
        runs_since_reset: usize,
        /// The code the loader refuses a launch request with; 0 takes it.
        refuse_with: u32,
        /// Clearing TRCMUX_SEL does not take.
        pins_stuck: bool,
    }

    impl FakeBoard {
        fn new() -> Self {
            let mut b = Self {
                hold_after: Some(2),
                ..Self::default()
            };
            b.words.insert(XIP_BASE, 0xEA00_0006);
            b
        }
    }

    impl Target for FakeBoard {
        fn read_word(&mut self, addr: u32) -> io::Result<u32> {
            Ok(self.words.get(&addr).copied().unwrap_or(0))
        }
        fn write_word(&mut self, addr: u32, value: u32) -> io::Result<()> {
            if addr == ICEREG_JTTRCSEL && self.pins_stuck {
                return Ok(());
            }
            if addr == ICEREG_JTTRCSEL && value & TRCMUX_SEL == 0 {
                // The flash reads again once the pins are released.
                self.words.insert(XIP_BASE, 0xEA00_0006);
            }
            self.words.insert(addr, value);
            Ok(())
        }
        fn write(&mut self, addr: u32, data: &[u8]) -> io::Result<()> {
            self.writes.push((addr, data.to_vec()));
            Ok(())
        }
        fn monitor(&mut self, cmd: &str) -> io::Result<()> {
            if cmd == format!("memU16 {:#x} = {:#x}", WDT_RESET[4].0, WDT_RESET[4].1) {
                self.reset = true;
            }
            self.monitors.push(cmd.to_owned());
            Ok(())
        }
        fn pc_cpsr(&mut self) -> io::Result<(u32, u32)> {
            Ok((0xFFFF_0004, 0x1DB))
        }
        fn run_for(&mut self, _d: Duration) -> io::Result<()> {
            if self.reset {
                self.runs_since_reset += 1;
                if self.hold_after == Some(self.runs_since_reset)
                    && self.words.get(&BOX) == Some(&HOLD_REQUEST)
                {
                    self.words.insert(BOX, HELD);
                }
            }
            if self.words.get(&BOX) == Some(&LAUNCH_REQUEST) {
                if self.refuse_with == 0 {
                    self.words.insert(BOX, 0);
                } else {
                    self.words
                        .insert(BOX + REFUSAL_CODE as u32, self.refuse_with);
                    self.words.insert(BOX, HELD);
                }
            }
            Ok(())
        }
    }

    use deluge_events_tool::elf::{PT_LOAD, build_elf, with_segments};
    use deluge_image::elf::SDRAM_STAGE_BASE;

    fn elf(entry: u32, segments: &[(u32, u32, &[u8], u32)]) -> Elf {
        Elf::parse(with_segments(build_elf(&[]), entry, segments)).unwrap()
    }

    #[test]
    fn sdram_segments_load_in_place_sram_ones_into_staging_and_retention_ones_not_at_all() {
        let e = elf(
            0x2002_0000,
            &[
                (PT_LOAD, 0x0C00_0000, b"sdram", 5),
                (PT_LOAD, 0x2002_0000, b"sram", 64),
                (PT_LOAD, 0x2000_1000, b"keep", 4),
            ],
        );
        let p = plan(&e).unwrap();
        assert_eq!(
            p.writes,
            [
                (0x0C00_0000, &b"sdram"[..]),
                (SDRAM_STAGE_BASE, &b"sram"[..])
            ]
        );
        let descs = [
            SegDesc {
                src: 0x0C00_0000,
                dst: 0x0C00_0000,
                filesz: 5,
                zero_extra: 0,
            },
            SegDesc {
                src: SDRAM_STAGE_BASE,
                dst: 0x2002_0000,
                filesz: 4,
                zero_extra: 0,
            },
        ];
        let (want, len) = encode_launch(0x2002_0000, &descs).unwrap();
        assert_eq!(p.request, &want[..len]);
    }

    #[test]
    fn an_image_the_loader_would_refuse_is_refused_before_the_board_is_touched() {
        let outside = elf(0, &[(PT_LOAD, 0x1000_0000, b"x", 1)]);
        assert_eq!(
            plan(&outside).unwrap_err(),
            "0x10000000+0x1 is neither SDRAM nor SRAM app space"
        );
        let bad_entry = elf(0x0C00_0002, &[(PT_LOAD, 0x0C00_0000, b"code", 4)]);
        assert_eq!(
            plan(&bad_entry).unwrap_err(),
            "the loader would refuse this image: CODE 34, the entry is misaligned or outside every segment"
        );
        let overlapping = elf(
            0x0C00_0000,
            &[
                (PT_LOAD, 0x0C00_0000, b"code", 4),
                (PT_LOAD, 0x0C00_0002, b"more", 4),
            ],
        );
        assert_eq!(
            plan(&overlapping).unwrap_err(),
            "segments at 0x0c000000 and 0x0c000002 overlap"
        );
    }

    /// Prints the plan for the ELF at `DELUGE_VIEW_ELF`: each write's address and length, then the request in hex,
    /// to compare with the firmware's `tools/probe_load.py`.
    #[test]
    #[ignore = "needs an image's ELF"]
    fn print_the_plan_of_an_image() {
        let data = std::fs::read(std::env::var("DELUGE_VIEW_ELF").unwrap()).unwrap();
        let e = Elf::parse(data).unwrap();
        let p = plan(&e).unwrap();
        for (addr, data) in &p.writes {
            println!("write {addr:#010x} {:#x}", data.len());
        }
        println!(
            "request {}",
            p.request
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
    }

    fn a_plan() -> Plan<'static> {
        Plan {
            writes: vec![(0x0C00_0000, b"code"), (0x0FD2_0000, b"data")],
            request: vec![0; 0x30],
        }
    }

    #[test]
    fn a_load_holds_the_loader_then_writes_the_image_through_the_mirror_and_the_request_last() {
        let mut b = FakeBoard::new();
        load(&mut b, &a_plan()).unwrap();
        assert_eq!(b.monitors[1], "memU8 0xfcfe0408 = 0x0f");
        let addrs: Vec<u32> = b.writes.iter().map(|w| w.0).collect();
        assert_eq!(addrs, [0x4C00_0000, 0x4FD2_0000, BOX + 4]);
        assert_eq!(b.writes[2].1.len(), 0x2C);
        assert_eq!(b.words[&BOX], 0);
    }

    #[test]
    fn a_refused_launch_says_the_loaders_code() {
        let mut b = FakeBoard {
            refuse_with: 34,
            ..FakeBoard::new()
        };
        let e = load(&mut b, &a_plan()).unwrap_err().to_string();
        assert_eq!(
            e,
            "the loader refused the launch request: CODE 34, the entry is misaligned or outside every segment"
        );
    }

    #[test]
    fn a_loader_that_never_holds_is_diagnosed() {
        let mut b = FakeBoard {
            hold_after: None,
            ..FakeBoard::new()
        };
        let e = load(&mut b, &a_plan()).unwrap_err().to_string();
        assert!(
            e.starts_with("the loader did not hold within 13 s: core at 0xffff0004 in UND mode;"),
            "{e}"
        );
        assert!(e.contains("mailbox PHLD"), "{e}");
        assert!(b.writes.is_empty());
    }

    #[test]
    fn set_trace_pins_are_cleared_before_the_reset() {
        let mut b = FakeBoard::new();
        b.words.insert(ICEREG_JTTRCSEL, TRCMUX_SEL | 3);
        b.words.insert(XIP_BASE, u32::MAX);
        load(&mut b, &a_plan()).unwrap();
        assert_eq!(b.words[&ICEREG_LOCKACCESS], LAR_KEY);
        assert_eq!(b.words[&ICEREG_JTTRCSEL], 3);
    }

    #[test]
    fn trace_pins_that_stay_set_refuse_the_load() {
        let mut b = FakeBoard {
            pins_stuck: true,
            ..FakeBoard::new()
        };
        b.words.insert(ICEREG_JTTRCSEL, TRCMUX_SEL);
        assert_eq!(load(&mut b, &a_plan()).unwrap_err().to_string(), TRACE_PINS);
        assert!(!b.reset);
    }

    #[test]
    fn a_blank_flash_refuses_the_load() {
        let mut b = FakeBoard::new();
        b.words.insert(XIP_BASE, u32::MAX);
        assert_eq!(
            load(&mut b, &a_plan()).unwrap_err().to_string(),
            BLANK_FLASH
        );
    }
}
