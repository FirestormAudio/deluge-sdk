//! Placement probe: runs `deluge_loader::place::AppPlacement` on the device over images built by
//! `build.rs` (Raw and deflated SDRAM and SRAM segments), checks the placed bytes, and confirms a
//! corrupted image and a v1 image are refused. Output is over RTT.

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

/// Placement checked every run CRC through the cache. Clean it, then compare one byte per segment
/// through the uncached mirror, to show the bytes reached memory for the trampoline (which runs with
/// the caches off) to read.
fn reached_memory(h: &AppHeader) -> bool {
    h.segments().iter().all(|s| {
        let at = if s.run_addr >= 0x2000_0000 {
            sram_stage_addr(s.run_addr)
        } else {
            s.run_addr
        } as usize;
        // SAFETY: cache maintenance over a placed range, then reads of a placed byte through both
        // of its aliases.
        unsafe {
            rza1_hal::cache::dma_clean_range(at, at + s.run_len as usize);
            core::ptr::read_volatile((at + 0x4000_0000) as *const u8)
                == core::ptr::read_volatile(at as *const u8)
        }
    })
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
    match place(CORRUPT) {
        Err(e) => info!("PLACE-PROBE corrupt refused code={}", e.code()),
        Ok(_) => error!("PLACE-PROBE FAIL corrupt was placed"),
    }
    match place(V1) {
        Err(e) => info!("PLACE-PROBE v1 refused code={}", e.code()),
        Ok(_) => error!("PLACE-PROBE FAIL v1 was placed"),
    }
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
