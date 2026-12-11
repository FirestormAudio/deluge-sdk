//! Deluge Overbridge host **validation** firmware.
//!
//! Brings USB0 up in host mode and runs `usb_host_supervisor`, which binds an Elektron
//! device in Overbridge mode to `usb_classes::host::overbridge`. Once a second it logs the
//! device, the stream counters and every stem's peak; it sends a 1 kHz tone to the device.

#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]

mod tasks;

use core::mem::MaybeUninit;
use core::panic::PanicInfo;

use embassy_executor::{Executor, Spawner};
use log::{error, info};

use deluge_bsp::heap as allocator;
use deluge_bsp::uart as bsp_uart;
use rza1_hal::usb::init_host_mode;

rza1_hal::bind_interrupts!(struct UsbIrqs {
    USB0 => rza1_hal::usb::HostInterruptHandler<rza1_hal::peripherals::USB0>;
});

#[cfg(not(feature = "cpu-rx"))]
rza1_hal::bind_interrupts!(struct RxDmaIrqs {
    DMAINT1 => rza1_hal::dmac::InterruptHandler<deluge_bsp::board::Usb0RxDma>;
});

unsafe extern "C" {
    static __sram_heap_start: u8;
    static __sram_heap_end: u8;
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    error!("PANIC: {}", info);
    loop {
        core::hint::spin_loop();
    }
}

static mut EXECUTOR: MaybeUninit<Executor> = MaybeUninit::uninit();

#[deluge_bsp::entry]
fn main() -> ! {
    #[cfg(feature = "rtt")]
    {
        let channels = rtt_target::rtt_init! {
            up: { 0: { size: 16384, name: "Terminal", section: ".rtt_buffer" } }
            section_cb: ".rtt_buffer"
        };
        rtt_target::set_print_channel(channels.up.0);
        rtt_target::init_logger_with_level(log::LevelFilter::Debug);
    }
    info!("Overbridge host validation firmware starting");

    unsafe {
        let start = core::ptr::addr_of!(__sram_heap_start) as *mut u8;
        let size = core::ptr::addr_of!(__sram_heap_end) as usize - start as usize;
        allocator::SRAM.init(start, size);
    }
    let board = deluge_bsp::Board::new(rza1_hal::init(deluge_bsp::system::BOARD_CONFIG));
    unsafe { allocator::SDRAM.init(0x0C00_0000 as *mut u8, 64 * 1024 * 1024) };

    let sync_led = rza1_hal::gpio::Output::new(board.pins.sync_led, rza1_hal::gpio::Level::Low);
    bsp_uart::init_pic(
        board.pic_uart,
        board.pins.pic,
        board.dma.pic_rx,
        board.dma.pic_tx,
        31_250,
    );

    let (_port, host_driver) = init_host_mode(board.usb0, UsbIrqs);
    // The Overbridge stream's receive pipe is drained by DMA; `cpu-rx` keeps the byte-wise CPU
    // path, for comparing the two.
    #[cfg(not(feature = "cpu-rx"))]
    host_driver.enable_rx_dma(rza1_hal::dmac::Dma::new(board.dma.scux_ffu0, RxDmaIrqs));
    info!("USB: host driver ready (USB0 host mode)");

    unsafe { cortex_ar::interrupt::enable() };
    info!("IRQ enabled — starting tasks");

    #[allow(static_mut_refs)]
    let executor = unsafe {
        EXECUTOR.write(Executor::new());
        EXECUTOR.assume_init_mut()
    };
    // This firmware stays a host: nothing stops the supervisor.
    static NEVER_STOP: deluge_bsp::usb::host::SupervisorStop =
        deluge_bsp::usb::host::SupervisorStop::new();
    executor.run(|spawner: Spawner| {
        spawner.spawn(deluge_bsp::cpu_load::spin_task().unwrap());
        spawner.spawn(deluge_bsp::cpu_load::report_task().unwrap());
        spawner.spawn(tasks::blink::blink_task(sync_led).unwrap());
        spawner.spawn(tasks::pic::pic_task().unwrap());
        spawner.spawn(tasks::report::report_task().unwrap());
        spawner.spawn(tasks::tone::tone_task().unwrap());
        // The supervisor enumerates and binds the Overbridge driver, which spawns the stream
        // task. It needs the spawner for that.
        spawner.spawn(
            deluge_bsp::usb::host::usb_host_supervisor(host_driver, spawner, &NEVER_STOP)
                .expect("supervisor task pool full"),
        );
    })
}
