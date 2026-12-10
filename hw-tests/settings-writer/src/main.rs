//! Settings writer: a debug probe changes the app-loader's settings sector on a Deluge whose
//! buttons no one can press, through the loader's own settings write.
//!
//! The probe loads this image straight into SRAM, puts a request block at [`REQUEST`], and the
//! writer:
//!
//! 1. parses the request (`deluge_loader::settings::Op`): set dev mode on or off, keeping the
//!    stored auto-boot (a blank or invalid record starts from the defaults, as the loader reads
//!    it); write a 12-byte record, which must decode (the restore of a backed-up record); or erase
//!    the sector (the restore of a blank backup);
//! 2. writes only the settings sector, through `deluge_loader::device::settings`, the write the
//!    loader's `SETTINGS` screen makes: the BSP's guarded flash map erases the sector and programs
//!    the record, and the record (or, for an erase, the whole sector) is read back through the
//!    uncached mirror;
//! 3. reports over RTT (`SETTINGS-WRITER OK ...` or `SETTINGS-WRITER REFUSED code=<n> <reason>`)
//!    and in the result block at [`RESULT`], with what the sector holds after;
//! 4. with [`FLAG_RESET`], resets the board through the watchdog half a second later. Without it
//!    the writer idles: the loader reads its settings as it boots, so the probe resets the board
//!    when it is ready to.
//!
//! A watchdog reset reads to stage-0 as a killed boot: a pending loader is rolled back from at the
//! reset that follows its write (the slot writer's), and gets its try at the next power-on reset.
//!
//! # The request and result blocks
//!
//! Both are in data-retention RAM, clear of the probe mailbox (`deluge_image::probe`,
//! `0x2000_F000..0x2000_F110`), of the slot writer's blocks (`0x2000_F200..0x2000_F238`) and of the
//! loader shim's RAM (`0x2001_0000..`). The probe writes and reads them through the uncached
//! mirror (`+0x4000_0000`), as the writer does.
//!
//! | Address | Field | Written by |
//! |---|---|---|
//! | `0x2000_F300` | request magic [`REQUEST_MAGIC`], written last; `0` once taken | probe |
//! | `0x2000_F304` | the op: `1` set dev mode, `2` write a record, `3` erase | probe |
//! | `0x2000_F308` | set dev mode's argument: `1` on, `0` off | probe |
//! | `0x2000_F30C` | flags: [`FLAG_RESET`] | probe |
//! | `0x2000_F310` | write a record's 12 bytes, in flash order | probe |
//! | `0x2000_F320` | the result word: [`READY`], [`BUSY`], [`DONE`] or [`REFUSED`] | writer |
//! | `0x2000_F324` | the refusal code ([`Refused::code`]), `0` when done | writer |
//! | `0x2000_F328` | what the sector holds after: `0` blank, `1` a record, `2` invalid | writer |
//! | `0x2000_F32C` | the sector's first 12 bytes after, in flash order | writer |
//!
//! The writer clears the request magic and writes [`READY`] once it is up; the probe writes the
//! request after that. The writer takes one request and then idles.

#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]

use core::mem::MaybeUninit;
use core::panic::PanicInfo;
use core::ptr::{read_volatile, write_volatile};

use embassy_executor::{Executor, Spawner};
use log::{error, info};

use deluge_bsp::flash;
use deluge_image::probe::{MAILBOX_ADDR, MAILBOX_LEN};
use deluge_image::settings::{RECORD_LEN, Settings};
use deluge_loader::device::settings::{self as device, sector};
use deluge_loader::settings::{
    Change, Op, Refusal, SettingsSector, Stored, WriteError, apply, plan, stored,
};

/// The request block (see the module docs).
const REQUEST: usize = 0x2000_F300;
const REQUEST_END: usize = REQUEST + 0x1C;
/// The result block (see the module docs).
const RESULT: usize = 0x2000_F320;
const RESULT_END: usize = RESULT + 0x18;
/// The slot writer's blocks (`hw-tests/slot-writer`), which a probe may have left set.
const SLOT_WRITER: core::ops::Range<usize> = 0x2000_F200..0x2000_F238;
/// The shim's RAM, the top of the retention RAM the blocks may use.
const SHIM_RAM: usize = 0x2001_0000;
const _: () = assert!(REQUEST >= MAILBOX_ADDR as usize + MAILBOX_LEN);
const _: () = assert!(REQUEST >= SLOT_WRITER.end && REQUEST_END <= RESULT);
const _: () = assert!(RESULT_END <= SHIM_RAM);

/// `b"SERQ"`: the probe's request is written.
const REQUEST_MAGIC: u32 = u32::from_le_bytes(*b"SERQ");
/// `b"SERD"`: the writer waits for a request.
const READY: u32 = u32::from_le_bytes(*b"SERD");
/// `b"SEBZ"`: the writer has taken the request.
const BUSY: u32 = u32::from_le_bytes(*b"SEBZ");
/// `b"SEOK"`: the sector is written and read back.
const DONE: u32 = u32::from_le_bytes(*b"SEOK");
/// `b"SENO"`: the request was refused; the code says why.
const REFUSED: u32 = u32::from_le_bytes(*b"SENO");

/// Reset through the watchdog once the result is out.
const FLAG_RESET: u32 = 1 << 0;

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
    /// The request does not parse.
    Request(Refusal),
    /// The write or the erase did not read back.
    Write(WriteError),
}

impl Refused {
    /// The stable code in the result block and the RTT line.
    fn code(self) -> u32 {
        match self {
            Refused::Request(r) => match r {
                Refusal::UnknownOp => 1,
                Refusal::BadArgument => 2,
                Refusal::BadRecord => 3,
            },
            Refused::Write(e) => match e {
                WriteError::Verify => 10,
                WriteError::NotBlank => 11,
            },
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Refused::Request(Refusal::UnknownOp) => "not an op this writer knows",
            Refused::Request(Refusal::BadArgument) => "dev mode's argument is neither 0 nor 1",
            Refused::Request(Refusal::BadRecord) => "the record to write does not decode",
            Refused::Write(WriteError::Verify) => "the record did not read back as written",
            Refused::Write(WriteError::NotBlank) => "the sector did not read back blank",
        }
    }
}

/// The sector's first [`RECORD_LEN`] bytes.
fn head(sector: &[u8]) -> [u8; RECORD_LEN] {
    let mut r = [0; RECORD_LEN];
    r.copy_from_slice(&sector[..RECORD_LEN]);
    r
}

/// Say what the sector holds on RTT, after `when`.
fn describe(when: &str, sector: &[u8]) {
    let h = head(sector);
    match stored(sector) {
        Stored::Blank => info!("SETTINGS-WRITER {} blank", when),
        Stored::Record(Settings {
            dev_mode,
            auto_boot,
        }) => info!(
            "SETTINGS-WRITER {} record={:02x?} dev_mode={} auto_boot_byte={}",
            when,
            h,
            if dev_mode { "on" } else { "off" },
            auto_boot.to_byte()
        ),
        Stored::Invalid => info!("SETTINGS-WRITER {} invalid head={:02x?}", when, h),
    }
}

/// Take the request and make its change.
fn write(op: u32, arg: u32, record: [u8; RECORD_LEN]) -> Result<Change, Refused> {
    let op = Op::parse(op, arg, record).map_err(Refused::Request)?;
    // SAFETY: this image runs from SRAM and is the flash's only writer.
    let mut s = unsafe { sector() };
    describe("before", s.read());
    let change = plan(op, s.read());
    apply(&mut s, change).map_err(Refused::Write)?;
    Ok(change)
}

/// Put the outcome and what the sector holds now in the result block (the result word last) and
/// on RTT.
fn report(outcome: Result<Change, Refused>) {
    let now = device::read_sector();
    let h = head(now);
    set_word(
        RESULT + 0x08,
        match stored(now) {
            Stored::Blank => 0,
            Stored::Record(_) => 1,
            Stored::Invalid => 2,
        },
    );
    for (i, w) in h.chunks_exact(4).enumerate() {
        set_word(
            RESULT + 0x0C + 4 * i,
            u32::from_le_bytes([w[0], w[1], w[2], w[3]]),
        );
    }
    match outcome {
        Ok(change) => {
            set_word(RESULT + 0x04, 0);
            set_word(RESULT, DONE);
            info!(
                "SETTINGS-WRITER OK {}",
                match change {
                    Change::Write(_) => "wrote the record",
                    Change::Erase => "erased the sector",
                }
            );
        }
        Err(r) => {
            set_word(RESULT + 0x04, r.code());
            set_word(RESULT, REFUSED);
            error!(
                "SETTINGS-WRITER REFUSED code={} {} ({:?})",
                r.code(),
                r.reason(),
                r
            );
        }
    }
    describe("after", now);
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
        "SETTINGS-WRITER READY sector={:#08x} request={:#010x} result={:#010x}",
        flash::SETTINGS_OFFSET,
        REQUEST,
        RESULT
    );
    while word(REQUEST) != REQUEST_MAGIC {
        embassy_time::Timer::after_millis(10).await;
    }
    let (op, arg, flags) = (word(REQUEST + 4), word(REQUEST + 8), word(REQUEST + 12));
    let mut record = [0u8; RECORD_LEN];
    for (i, chunk) in record.chunks_exact_mut(4).enumerate() {
        chunk.copy_from_slice(&word(REQUEST + 0x10 + 4 * i).to_le_bytes());
    }
    set_word(REQUEST, 0);
    set_word(RESULT, BUSY);
    info!(
        "SETTINGS-WRITER request op={} arg={} flags={:#x} record={:02x?}",
        op, arg, flags, record
    );
    report(write(op, arg, record));
    if flags & FLAG_RESET != 0 {
        info!("SETTINGS-WRITER reset");
        // Time for the probe to read the RTT line before the next boot overwrites the RTT buffer.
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
    info!("settings-writer starting");

    let _board = deluge_bsp::Board::new(rza1_hal::init(deluge_bsp::system::BOARD_CONFIG));
    // An image the probe halted may have left the watchdog running: a write must not be cut off.
    // SAFETY: nothing else in this image uses the watchdog.
    rza1_hal::wdt::Watchdog::new(unsafe { rza1_hal::peripherals::WDT::steal() }).stop();
    // The flash map's chip size, from the JEDEC ID (the AT25's density byte is no log2 size), as
    // the loader primes it before its menu.
    flash::prime_capacity();
    let id = flash::identify();
    info!(
        "SETTINGS-WRITER flash {} {:02x} {:02x} {:02x}",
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
