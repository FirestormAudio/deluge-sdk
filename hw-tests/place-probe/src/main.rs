//! Placement probe: runs `deluge_loader::place::AppPlacement` on the device over images built by
//! `build.rs` (Raw and deflated SDRAM and SRAM segments), checks the placed bytes, and confirms a
//! corrupted image and a v1 image are refused with the right codes. Output is over RTT. The `us=`
//! figures time the placement only: the cache clean and the byte-for-byte check come after.

#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]

use core::mem::MaybeUninit;
use core::panic::PanicInfo;

use embassy_executor::{Executor, Spawner};
use log::{error, info};

use deluge_image::app::{AppHeader, validate_app_header};
use deluge_image::elf::sram_stage_addr;
use deluge_loader::place::{AppPlacement, PlaceError, Ram};

static GOOD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/good.dapp"));
static CORRUPT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/corrupt.dapp"));
static V1: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/v1.dapp"));
static BIG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/big.dapp"));

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    error!("PANIC: {}", info);
    loop {
        core::hint::spin_loop();
    }
}

struct Phys;

impl Ram for Phys {
    fn window(&mut self, addr: u32, len: u32) -> &mut [u8] {
        // SAFETY: the images run in SDRAM at 0x0D000000.. and stage SRAM at 0x0FD20000..,
        // neither of which this test uses for anything else.
        unsafe { core::slice::from_raw_parts_mut(addr as usize as *mut u8, len as usize) }
    }
}

fn place(image: &[u8]) -> Result<(AppHeader, u64), PlaceError> {
    let h = validate_app_header(image, &[0], u32::MAX)?;
    let t0 = embassy_time::Instant::now();
    let mut p = AppPlacement::new(image, h)?;
    loop {
        if let Some(r) = p.step(&mut Phys, 64 * 1024) {
            r?;
            return Ok((h, t0.elapsed().as_micros()));
        }
    }
}

/// Placement checked every run CRC through the cache. Clean and invalidate the L1 and the PL310,
/// then compare every placed byte through the uncached mirror with what the cached window holds,
/// to show the bytes reached memory for the trampoline (which runs with the caches off) to read.
fn reached_memory(h: &AppHeader) -> bool {
    // The PL310's clean-and-invalidate-by-way and cache-sync registers.
    const L2C_CLEAN_INV_WAY: *mut u32 = 0x3FFF_F7FC as *mut u32;
    const L2C_CACHE_SYNC: *mut u32 = 0x3FFF_F730 as *mut u32;
    const WAYS: u32 = 0xFF;
    h.segments().iter().all(|s| {
        let at = if s.run_addr >= 0x2000_0000 {
            sram_stage_addr(s.run_addr)
        } else {
            s.run_addr
        } as usize;
        let len = s.run_len as usize;
        // SAFETY: cache maintenance over a placed range, then reads of the placed bytes through
        // both of their aliases (no one else writes them meanwhile).
        unsafe {
            rza1_hal::cache::dma_clean_inv_range(at, at + len);
            L2C_CLEAN_INV_WAY.write_volatile(WAYS);
            while L2C_CLEAN_INV_WAY.read_volatile() & WAYS != 0 {}
            L2C_CACHE_SYNC.write_volatile(0);
            (0..len).all(|i| {
                core::ptr::read_volatile((at + 0x4000_0000 + i) as *const u8)
                    == core::ptr::read_volatile((at + i) as *const u8)
            })
        }
    })
}

/// Expect `image` refused with `want`: say so, or fail on a different code or a placement.
fn expect_refused(name: &str, image: &[u8], want: u32) {
    match place(image) {
        Err(e) if e.code() == want => info!("PLACE-PROBE {} refused code={}", name, e.code()),
        Err(e) => error!(
            "PLACE-PROBE FAIL {}: refused with code {}, wanted {}",
            name,
            e.code(),
            want
        ),
        Ok(_) => error!("PLACE-PROBE FAIL {} was placed", name),
    }
}

async fn run() {
    match place(GOOD) {
        Ok((h, us)) if reached_memory(&h) => {
            info!(
                "PLACE-PROBE good segments={} stored={} us={} OK",
                h.segments().len(),
                h.stored_total(),
                us
            )
        }
        Ok(_) => error!("PLACE-PROBE FAIL good: cached and uncached bytes differ"),
        Err(e) => error!("PLACE-PROBE FAIL good: {:?}", e),
    }
    match place(BIG) {
        Ok((h, us)) => info!(
            "PLACE-PROBE big sdram=1048576 stored={} us={} OK",
            h.stored_total(),
            us
        ),
        Err(e) => error!("PLACE-PROBE FAIL big: {:?}", e),
    }
    // StoredCrc (16) for a damaged stored byte; BadVersion (2) for a v1 header.
    expect_refused("corrupt", CORRUPT, 16);
    expect_refused("v1", V1, 2);
    info!("PLACE-PROBE DONE");
}

#[embassy_executor::task]
async fn probe_task() {
    run().await;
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
    info!("place-probe starting");

    let _board = deluge_bsp::Board::new(rza1_hal::init(deluge_bsp::system::BOARD_CONFIG));

    unsafe { cortex_ar::interrupt::enable() };

    #[allow(static_mut_refs)]
    let executor = unsafe {
        EXECUTOR.write(Executor::new());
        EXECUTOR.assume_init_mut()
    };
    executor.run(|spawner: Spawner| {
        spawner.spawn(probe_task().unwrap());
    });
}
