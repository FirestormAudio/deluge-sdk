//! USB CDC-ACM debug serial (the `usb-log` feature): the app's event stream over the USB cable, no probe needed.
//!
//! USB0 shows one CDC-ACM interface. While a host has the port open (DTR set), one task moves whole frames from the
//! event ring ([`deluge_events_emit::drain`]) out the IN endpoint, and another reads level lines (`L <hash> <level>`)
//! from the OUT endpoint and applies them, as RTT down 0's are. With no host, frames stay in the ring, which counts
//! what it drops. `cargo deluge log` and `cargo deluge view --usb` decode the stream.
//!
//! A panic's frame reaches the ring, but no task runs after a panic to send it: a probe reads it there.

use embassy_executor::Spawner;
use embassy_time::Timer;
use embassy_usb::class::cdc_acm::{CdcAcmClass, Receiver, Sender, State};
use embassy_usb::{Builder, Config, UsbDevice};

use deluge_events_emit::channels::{LineReader, apply};
use rza1_hal::usb::{Rusb1Driver, init_device_mode};

use crate::usb_outbox::Outbox;

// ── USB descriptor / class `'static` backing storage ─────────────────────────
//
// `embassy_usb::Builder` and `CdcAcmClass` need `'static` buffers. A single CDC
// interface is small, so 256 B of config descriptor is plenty (the controller
// firmware uses 768 B only because it also carries UAC2 + MIDI).

static mut USB_CONFIG_DESC: [u8; 256] = [0; 256];
static mut USB_BOS_DESC: [u8; 64] = [0; 64];
static mut USB_MSOS_DESC: [u8; 0] = [];
static mut USB_CONTROL_BUF: [u8; 64] = [0; 64];
static mut CDC_ACM_STATE: State = State::new();

/// What [`build`] hands [`spawn`]: the device and the CDC interface's two endpoints.
pub struct UsbLog {
    device: UsbDevice<'static, Rusb1Driver<'static>>,
    tx: Sender<'static, Rusb1Driver<'static>>,
    rx: Receiver<'static, Rusb1Driver<'static>>,
}

/// Builds the USB-debug device: USB0, one CDC-ACM interface.
///
/// Must be called from the runtime **before** `cortex_ar::interrupt::enable()`: it registers the USB0 ISR and then
/// `builder.build()` calls `driver.start()`, which enables the USB interrupt source (the same ordering the controller
/// firmware uses). Takes USB0: only one of `usb-log` and `usb-serial` can own it.
pub fn build(usb0: rza1_hal::Peri<'static, rza1_hal::peripherals::USB0>) -> UsbLog {
    let (_port, driver) = init_device_mode(usb0, crate::usb0::Irqs);

    let mut config = Config::new(0x16D0, 0x0EDA);
    config.manufacturer = Some("Synthstrom Audible");
    config.product = Some("Deluge (SDK log)");
    config.self_powered = false;
    config.max_power = 250; // 500 mA

    let mut builder = Builder::new(
        driver,
        config,
        unsafe { &mut *core::ptr::addr_of_mut!(USB_CONFIG_DESC) },
        unsafe { &mut *core::ptr::addr_of_mut!(USB_BOS_DESC) },
        unsafe { &mut *core::ptr::addr_of_mut!(USB_MSOS_DESC) },
        unsafe { &mut *core::ptr::addr_of_mut!(USB_CONTROL_BUF) },
    );

    // 512-byte bulk endpoints: the RUSB1 PHY negotiates high speed, and USB 2.0
    // requires HS bulk endpoints to advertise wMaxPacketSize 512.
    let cdc = CdcAcmClass::new(
        &mut builder,
        unsafe { &mut *core::ptr::addr_of_mut!(CDC_ACM_STATE) },
        512,
    );
    let (tx, rx) = cdc.split();
    UsbLog {
        device: builder.build(),
        tx,
        rx,
    }
}

/// Spawns the device, the stream's sender and the level reader. Call from the executor closure.
pub fn spawn(spawner: Spawner, usb: UsbLog) {
    spawner.spawn(usb_run(usb.device).unwrap());
    spawner.spawn(send(usb.tx).unwrap());
    spawner.spawn(levels(usb.rx).unwrap());
}

/// Run the USB device stack (enumeration, control transfers, endpoints).
#[embassy_executor::task]
async fn usb_run(mut device: UsbDevice<'static, Rusb1Driver<'static>>) {
    device.run().await;
}

/// How often an idle sender looks at the ring again.
const IDLE_MS: u64 = 5;

/// Sends the ring's frames out the IN endpoint while a host has the port open.
#[embassy_executor::task]
async fn send(mut tx: Sender<'static, Rusb1Driver<'static>>) {
    let mut out = Outbox::new();
    // Packets shorter than the endpoint's: a short packet ends the host's transfer, so each arrives at once instead
    // of waiting for the next to fill the host's read.
    let packet = usize::from(tx.max_packet_size()) - 1;
    loop {
        tx.wait_connection().await;
        while tx.dtr() {
            if out.len() < packet {
                let n = deluge_events_emit::drain(out.room());
                out.filled(n);
            }
            if out.len() == 0 {
                Timer::after_millis(IDLE_MS).await;
                continue;
            }
            let p = out.next_packet(packet);
            let n = p.len();
            if tx.write_packet(p).await.is_err() {
                break;
            }
            out.sent(n);
        }
        // No host has the port open: the frames wait in the ring.
        out.host_gone();
        Timer::after_millis(50).await;
    }
}

/// Applies the level lines the host writes to the OUT endpoint.
#[embassy_executor::task]
async fn levels(mut rx: Receiver<'static, Rusb1Driver<'static>>) {
    let mut line = LineReader::new();
    let mut buf = [0u8; 512];
    loop {
        rx.wait_connection().await;
        while let Ok(n) = rx.read_packet(&mut buf).await {
            line.feed(&buf[..n], &mut |hash, level| apply(hash, level));
        }
    }
}
