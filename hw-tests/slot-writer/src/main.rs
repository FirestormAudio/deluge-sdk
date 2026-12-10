//! Slot writer: a debug probe installs a `.uf2` file (a loader or an app) on a Deluge whose
//! buttons no one can press, through the loader's own `USB UPDATE` checks and flash stores.
//!
//! The probe loads this image straight into SRAM (it must work with no loader installed), puts
//! the `.uf2` file's bytes at [`UF2_BUF`] and a request block at [`REQUEST`], and the writer:
//!
//! 1. puts the file back together with `deluge_loader::uf2::Assembler`, and checks it with
//!    `deluge_loader::uf2::validate`, as `USB UPDATE` does (the family decides the target);
//! 2. writes an app into the app slot (`deluge_loader::device::program_app_slot`, header last,
//!    read back), or a loader into the boot slot it doesn't keep (`deluge_loader::update::
//!    self_update`, pending, with a sequence above both): it keeps the newest confirmed valid slot
//!    (`deluge_loader::store::keep_slot`), the loader stage-0 falls back to;
//! 3. with [`FLAG_CONFIRM`], also confirms a written loader, as the loader confirms itself;
//! 4. reports over RTT (`SLOT-WRITER OK target=<loader|app> slot=<A|B|app> ...` or
//!    `SLOT-WRITER REFUSED code=<n> <reason>`) and in the result block at [`RESULT`];
//! 5. with [`FLAG_RESET`], resets the board through the watchdog half a second later.
//!
//! Every erase and program goes through `deluge_loader::store::Guarded`: nothing that starts below
//! boot slot A (stage-0's block) or reaches outside the boot slots and the app slot is written.
//!
//! A watchdog reset reads to stage-0 as a killed boot: a pending loader is rolled back from at the
//! reset that follows its write, and gets its try at the next power-on reset. [`FLAG_CONFIRM`]
//! makes it the loader that boots now, with no rollback for it.
//!
//! # The request and result blocks
//!
//! Both are in data-retention RAM, which the watchdog reset keeps, between the probe mailbox
//! (`deluge_image::probe`, `0x2000_F000..0x2000_F110`) and the loader shim's RAM (`0x2001_0000..`).
//! The probe writes and reads them through the uncached mirror (`+0x4000_0000`), as the writer does.
//!
//! | Address | Field | Written by |
//! |---|---|---|
//! | `0x2000_F200` | request magic [`REQUEST_MAGIC`], written last; `0` once taken | probe |
//! | `0x2000_F204` | the `.uf2` file's length in bytes: whole 512-byte blocks, at most [`UF2_MAX`] | probe |
//! | `0x2000_F208` | `crc32` (IEEE, as zlib) of those bytes | probe |
//! | `0x2000_F20C` | flags: [`FLAG_RESET`], [`FLAG_CONFIRM`] | probe |
//! | `0x2000_F220` | the result word: [`READY`], [`BUSY`], [`DONE`] or [`REFUSED`] | writer |
//! | `0x2000_F224` | the refusal code ([`Refused::code`]), `0` when done | writer |
//! | `0x2000_F228` | the target: `1` app, `2` loader, `0` none | writer |
//! | `0x2000_F22C` | the flash offset written | writer |
//! | `0x2000_F230` | the bytes written | writer |
//! | `0x2000_F234` | a written loader's sequence, else `0` | writer |
//!
//! The writer clears the request magic and writes [`READY`] once SDRAM is up; the probe writes the
//! file and the request after that. The writer takes one request and then idles.

#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]

use core::mem::MaybeUninit;
use core::panic::PanicInfo;
use core::ptr::{read_volatile, write_volatile};

use embassy_executor::{Executor, Spawner};
use log::{error, info};

use deluge_bsp::flash;
use deluge_image::app::APP_HEADER_LEN;
use deluge_image::crc::crc32;
use deluge_image::probe::{MAILBOX_ADDR, MAILBOX_LEN};
use deluge_image::slot::{self, DELUGE, SlotError, SlotHeader, VARIANT_OLED};
use deluge_image::uf2::{BLOCK_LEN, DELUGE_OLED, MAX_BLOCKS};
use deluge_loader::boot::{BootFlash, ConfirmError, Form};
use deluge_loader::device::{self, slots};
use deluge_loader::store::{AppWriteError, keep_slot};
use deluge_loader::uf2::{Assembler, Checks, Event, Limits, Refusal, Target, validate};
use deluge_loader::update::{self, UpdateError, WriteError};

/// The request block (see the module docs).
const REQUEST: usize = 0x2000_F200;
/// The result block (see the module docs).
const RESULT: usize = 0x2000_F220;
const RESULT_END: usize = RESULT + 0x18;
/// The shim's RAM, the top of the retention RAM the blocks may use.
const SHIM_RAM: usize = 0x2001_0000;
const _: () = assert!(REQUEST >= MAILBOX_ADDR as usize + MAILBOX_LEN && RESULT_END <= SHIM_RAM);

/// `b"SWRQ"`: the probe's request is written.
const REQUEST_MAGIC: u32 = u32::from_le_bytes(*b"SWRQ");
/// `b"SWRD"`: the writer waits for a request.
const READY: u32 = u32::from_le_bytes(*b"SWRD");
/// `b"SWBZ"`: the writer has taken the request.
const BUSY: u32 = u32::from_le_bytes(*b"SWBZ");
/// `b"SWOK"`: the file is written and read back.
const DONE: u32 = u32::from_le_bytes(*b"SWOK");
/// `b"SWNO"`: the file was refused; the code says why.
const REFUSED: u32 = u32::from_le_bytes(*b"SWNO");

/// Reset through the watchdog once the result is out.
const FLAG_RESET: u32 = 1 << 0;
/// Confirm a written loader, so stage-0 boots it after a watchdog reset.
const FLAG_CONFIRM: u32 = 1 << 1;

/// Where the probe puts the `.uf2` file, and the largest file it may put there.
const UF2_BUF: usize = 0x0C40_0000;
const UF2_MAX: usize = MAX_BLOCKS as usize * BLOCK_LEN;
/// Where the file's image is put back together: `USB UPDATE`'s buffer.
const IMAGE_BUF: usize = 0x0C00_0000;
const IMAGE_LEN: usize = 4 << 20;
const _: () = assert!(IMAGE_BUF + IMAGE_LEN <= UF2_BUF);
const _: () = assert!(UF2_BUF + UF2_MAX <= deluge_image::elf::SDRAM_STAGE_BASE as usize);

/// The watchdog reset, as 16-bit keyed writes (address, value): clear `WOVF`, stop in watchdog
/// mode at the fastest clock, zero the count, reset on overflow, start.
const WDT_RESET: [(usize, u16); 5] = [
    (0xFCFE_0004, 0xA500),
    (0xFCFE_0000, 0xA558),
    (0xFCFE_0002, 0x5A00),
    (0xFCFE_0004, 0x5A40),
    (0xFCFE_0000, 0xA578),
];

/// A word of retention RAM, through the uncached mirror.
fn word(at: usize) -> u32 {
    // SAFETY: the request and result blocks, inside retention RAM, mapped uncached.
    unsafe { read_volatile((at + rza1_hal::UNCACHED_MIRROR_OFFSET) as *const u32) }
}

fn set_word(at: usize, v: u32) {
    // SAFETY: as `word`; the writer owns the result block, and the request magic once it is set.
    unsafe { write_volatile((at + rza1_hal::UNCACHED_MIRROR_OFFSET) as *mut u32, v) }
}

/// Why a request was refused. Nothing was written, except where a write itself failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refused {
    /// The length isn't whole 512-byte blocks between one and [`UF2_MAX`] bytes.
    Length,
    /// The bytes don't match the request's CRC.
    Crc,
    /// No complete file of this board's in the bytes.
    NoFile,
    /// `USB UPDATE` refuses the file.
    File(Refusal),
    /// The loader's self-update refused or failed.
    Update(UpdateError),
    /// The app slot write failed.
    App(AppWriteError),
    /// The written loader couldn't be confirmed.
    Confirm(ConfirmError),
}

impl Refused {
    /// The stable code in the result block and the RTT line.
    fn code(self) -> u32 {
        match self {
            Refused::Length => 1,
            Refused::Crc => 2,
            Refused::NoFile => 3,
            Refused::File(r) => match r {
                Refusal::WrongBoard => 10,
                Refusal::Damaged => 11,
                Refusal::TooLarge => 12,
                Refusal::NeedsSlotBoot => 13,
            },
            Refused::Update(e) => match e {
                UpdateError::Foreign => 20,
                UpdateError::Invalid(_) => 21,
                UpdateError::NoSequence => 22,
                UpdateError::Locked => 23,
                UpdateError::Write(w) => match w {
                    WriteError::Refused(_) => 24,
                    WriteError::Erase => 25,
                    WriteError::Program => 26,
                    WriteError::Verify => 27,
                    WriteError::OutOfRange(_) => 28,
                },
            },
            Refused::App(e) => match e {
                AppWriteError::TooLarge => 30,
                AppWriteError::Refused(_) => 31,
                AppWriteError::Verify(_) => 32,
            },
            Refused::Confirm(e) => match e {
                ConfirmError::Refused(_) => 40,
                ConfirmError::Program => 41,
                ConfirmError::Verify => 42,
                ConfirmError::OutOfRange(_) => 43,
            },
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Refused::Length => "the length is not whole 512-byte blocks within the buffer",
            Refused::Crc => "the uploaded bytes do not match the request's CRC",
            Refused::NoFile => "no complete .uf2 file of this board's in the upload",
            Refused::File(Refusal::WrongBoard) => "another board's file",
            Refused::File(Refusal::Damaged) => "the file does not check out",
            Refused::File(Refusal::TooLarge) => "the file is bigger than where it goes",
            Refused::File(Refusal::NeedsSlotBoot) => "a loader file, but no boot slot is valid",
            Refused::Update(UpdateError::Locked) => {
                "the protection is locked down: power-cycle the Deluge"
            }
            Refused::Update(UpdateError::Write(WriteError::OutOfRange(_))) => {
                "a boot slot write fell outside the slots"
            }
            Refused::Update(_) => "the loader update failed",
            Refused::App(AppWriteError::Refused(_)) => "an app slot write fell outside the slots",
            Refused::App(AppWriteError::TooLarge) => "the app is bigger than the app slot",
            Refused::App(AppWriteError::Verify(_)) => "the app slot did not read back as written",
            Refused::Confirm(_) => "the written loader could not be confirmed",
        }
    }
}

/// What was written.
struct Written {
    target: Target,
    /// The boot slot, for a loader.
    slot: Option<u8>,
    offset: u32,
    bytes: u32,
    sequence: u32,
}

fn describe(n: u8, r: &Result<SlotHeader, SlotError>) {
    let name = if n == 0 { "A" } else { "B" };
    match r {
        Ok(h) => info!(
            "SLOT-WRITER slot {} seq={} {}",
            name,
            h.sequence,
            if h.confirmed { "confirmed" } else { "pending" }
        ),
        Err(e) => info!("SLOT-WRITER slot {} invalid code={}", name, e.code()),
    }
}

/// Take the `.uf2` file of `len` bytes at [`UF2_BUF`] and write it where it goes.
async fn write(len: usize, crc: u32, flags: u32) -> Result<Written, Refused> {
    if len == 0 || len % BLOCK_LEN != 0 || len > UF2_MAX {
        return Err(Refused::Length);
    }
    // SAFETY: the probe's upload, written through the uncached mirror before the request, and read
    // through it, so no stale line stands in for it.
    let uf2 = unsafe {
        core::slice::from_raw_parts(
            (UF2_BUF + rza1_hal::UNCACHED_MIRROR_OFFSET) as *const u8,
            len,
        )
    };
    if crc32(uf2) != crc {
        return Err(Refused::Crc);
    }
    // SAFETY: SDRAM is up, and nothing else in this image uses `USB UPDATE`'s buffer.
    let buf = unsafe { core::slice::from_raw_parts_mut(IMAGE_BUF as *mut u8, IMAGE_LEN) };
    let limits = Limits {
        families: DELUGE_OLED,
        max_app: flash::SLOT_LEN as usize,
        max_loader: slot::SLOT_LEN as usize,
    };
    let mut asm = Assembler::new(buf, limits);
    let mut complete = None;
    for sector in uf2.chunks_exact(BLOCK_LEN) {
        let sector = sector.try_into().map_err(|_| Refused::Length)?;
        match asm.write(sector) {
            Event::Complete { target, len } => {
                complete = Some((target, len));
                break;
            }
            Event::Refused(r) => return Err(Refused::File(r)),
            Event::Ignored | Event::Progress { .. } => {}
        }
    }
    let (target, len) = complete.ok_or(Refused::NoFile)?;
    let image = asm.image_mut();
    let kept = len.min(image.len());
    let image = &mut image[..kept];

    let (a, b) = (slots::read_slot(0), slots::read_slot(1));
    describe(0, &a);
    describe(1, &b);
    let keep = keep_slot(a, b);
    // With no valid boot slot there is no stage-0 layout to write a loader into (`USB UPDATE`'s
    // stock form); the reason is not one `validate` reads.
    let form = match keep {
        Some(slot) => Form::Slot {
            slot,
            reason: slot::Reason::OnlyValid,
        },
        None => Form::Stock,
    };
    let checks = Checks {
        form,
        variant: VARIANT_OLED,
        layout: DELUGE,
        max_app_image: flash::SLOT_LEN,
    };
    let n = validate(target, image, &checks).map_err(Refused::File)?;
    let image = &mut image[..n];
    match target {
        Target::App => {
            let (header, body) = image
                .split_first_chunk::<APP_HEADER_LEN>()
                .ok_or(Refused::App(AppWriteError::TooLarge))?;
            // SAFETY: this image runs from SRAM and is the flash's only writer.
            unsafe { device::program_app_slot(header, body, |_, _| async {}) }
                .await
                .map_err(Refused::App)?;
            Ok(Written {
                target,
                slot: None,
                offset: flash::SLOT_OFFSET,
                bytes: n as u32,
                sequence: 0,
            })
        }
        Target::Loader => {
            let keep = keep.ok_or(Refused::File(Refusal::NeedsSlotBoot))?;
            let plan = update::self_update(
                &mut slots::DelugeSlots::new(keep),
                image,
                &[VARIANT_OLED],
                DELUGE,
            )
            .map_err(Refused::Update)?;
            if flags & FLAG_CONFIRM != 0 {
                slots::DelugeFlash::new()
                    .confirm_own_slot(plan.slot)
                    .map_err(Refused::Confirm)?;
            }
            Ok(Written {
                target,
                slot: Some(plan.slot),
                offset: DELUGE.slot_offsets[plan.slot as usize],
                bytes: n as u32,
                sequence: plan.sequence,
            })
        }
    }
}

/// Put the outcome in the result block (the result word last) and on RTT.
fn report(outcome: Result<Written, Refused>, confirmed: bool) {
    match outcome {
        Ok(w) => {
            let (target, code) = match w.target {
                Target::App => ("app", 1),
                Target::Loader => ("loader", 2),
            };
            let slot = match w.slot {
                Some(0) => "A",
                Some(_) => "B",
                None => "app",
            };
            set_word(RESULT + 0x04, 0);
            set_word(RESULT + 0x08, code);
            set_word(RESULT + 0x0C, w.offset);
            set_word(RESULT + 0x10, w.bytes);
            set_word(RESULT + 0x14, w.sequence);
            set_word(RESULT, DONE);
            info!(
                "SLOT-WRITER OK target={} slot={} offset={:#08x} bytes={} seq={}{}",
                target,
                slot,
                w.offset,
                w.bytes,
                w.sequence,
                if w.slot.is_some() && confirmed {
                    " confirmed"
                } else {
                    ""
                }
            );
        }
        Err(r) => {
            set_word(RESULT + 0x04, r.code());
            set_word(RESULT, REFUSED);
            error!(
                "SLOT-WRITER REFUSED code={} {} ({:?})",
                r.code(),
                r.reason(),
                r
            );
        }
    }
}

/// The watchdog's keyed reset sequence; the overflow follows within microseconds.
fn reset_through_watchdog() -> ! {
    cortex_ar::interrupt::disable();
    for (at, v) in WDT_RESET {
        // SAFETY: the watchdog's registers, written as the manual's keyed 16-bit accesses.
        unsafe { write_volatile(at as *mut u16, v) }
    }
    loop {
        core::hint::spin_loop();
    }
}

async fn serve() {
    for at in (RESULT..RESULT_END).step_by(4) {
        set_word(at, 0);
    }
    set_word(REQUEST, 0);
    set_word(RESULT, READY);
    info!(
        "SLOT-WRITER READY uf2={:#010x} max={} request={:#010x} result={:#010x}",
        UF2_BUF, UF2_MAX, REQUEST, RESULT
    );
    while word(REQUEST) != REQUEST_MAGIC {
        embassy_time::Timer::after_millis(10).await;
    }
    let (len, crc, flags) = (word(REQUEST + 4), word(REQUEST + 8), word(REQUEST + 12));
    set_word(REQUEST, 0);
    set_word(RESULT, BUSY);
    info!(
        "SLOT-WRITER request len={} crc={:#010x} flags={:#x}",
        len, crc, flags
    );
    let outcome = write(len as usize, crc, flags).await;
    report(outcome, flags & FLAG_CONFIRM != 0);
    if flags & FLAG_RESET != 0 {
        info!("SLOT-WRITER reset");
        // Time for the probe to read the RTT line before the reset clears SRAM.
        embassy_time::Timer::after_millis(500).await;
        reset_through_watchdog();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    error!("PANIC: {}", info);
    loop {
        core::hint::spin_loop();
    }
}

#[embassy_executor::task]
async fn writer_task() {
    serve().await;
    loop {
        embassy_time::Timer::after_secs(60).await;
    }
}

static mut EXECUTOR: MaybeUninit<Executor> = MaybeUninit::uninit();

#[deluge_bsp::entry]
fn main() -> ! {
    let channels = rtt_target::rtt_init! {
        up: {
            0: {
                size: 16384,
                name: "Terminal",
                section: ".rtt_buffer"
            }
        }
        section_cb: ".rtt_buffer"
    };
    rtt_target::set_print_channel(channels.up.0);
    rtt_target::init_logger_with_level(log::LevelFilter::Info);
    info!("slot-writer starting");

    let _board = deluge_bsp::Board::new(rza1_hal::init(deluge_bsp::system::BOARD_CONFIG));
    // An image the probe halted may have left the watchdog running: a write must not be cut off.
    // SAFETY: nothing else in this image uses the watchdog.
    rza1_hal::wdt::Watchdog::new(unsafe { rza1_hal::peripherals::WDT::steal() }).stop();
    // The write guard's chip size, from the JEDEC ID (the AT25's density byte is no log2 size).
    flash::prime_capacity();
    let id = flash::identify();
    info!(
        "SLOT-WRITER flash {} {:02x} {:02x} {:02x}",
        id.model, id.raw[0], id.raw[1], id.raw[2]
    );

    unsafe { cortex_ar::interrupt::enable() };

    #[allow(static_mut_refs)]
    let executor = unsafe {
        EXECUTOR.write(Executor::new());
        EXECUTOR.assume_init_mut()
    };
    executor.run(|spawner: Spawner| {
        spawner.spawn(writer_task().unwrap());
    });
}
