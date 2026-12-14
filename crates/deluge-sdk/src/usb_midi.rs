//! The Deluge as a USB-MIDI device on USB0 (the `usb-midi` feature), device side: the MIDI 1.0 function over the
//! SDK's own [`MidiState`], and the task that runs it. [`Deluge::usb_midi`](crate::Deluge::usb_midi) builds it and
//! hands back its connection halves.

use core::ptr::addr_of_mut;

use embassy_executor::Spawner;
use embassy_futures::join::join3;
use embassy_sync::once_lock::OnceLock;
use embassy_usb::{Builder, Config, UsbDevice};
use rza1_hal::Peri;
use rza1_hal::peripherals::USB0;
use rza1_hal::usb::{Rusb1Driver, init_device_mode};
use usb_classes::midi::{self, BusSpeed, MidiClassHandler, MidiPort, MidiState};
use usb_classes::midi_packets::PacketQueues;

use crate::usb_identity::UsbIdentity;

type Driver = Rusb1Driver<'static>;
type EpOut = <Driver as embassy_usb::driver::Driver<'static>>::EndpointOut;
type EpIn = <Driver as embassy_usb::driver::Driver<'static>>::EndpointIn;

static PACKETS: PacketQueues = PacketQueues::new();
/// The function's host session and queues, read by the port's link.
pub(crate) static STATE: MidiState = MidiState::new(&PACKETS);
static PORTS: OnceLock<[MidiPort; 1]> = OnceLock::new();

// `embassy_usb::Builder` and the class handler need `'static` storage.
static mut USB_CONFIG_DESC: [u8; 256] = [0; 256];
static mut USB_BOS_DESC: [u8; 64] = [0; 64];
static mut USB_MSOS_DESC: [u8; 0] = [];
static mut USB_CONTROL_BUF: [u8; 64] = [0; 64];
static mut HANDLER: Option<MidiClassHandler> = None;

/// Build the USB-MIDI device, one port named `port_name` (at most 30 characters), and spawn its task. Called once,
/// through [`Deluge::usb_midi`](crate::Deluge::usb_midi)'s take-once guard.
pub(crate) fn start(
    spawner: Spawner,
    id: UsbIdentity,
    port_name: &'static str,
    usb0: Peri<'static, USB0>,
) {
    let (_port, driver) = init_device_mode(usb0, crate::usb0::Irqs);
    let ports = PORTS.get_or_init(|| [MidiPort::named(port_name)]);
    let mut config = Config::new(id.vid, id.pid);
    config.manufacturer = Some(id.manufacturer);
    config.product = Some(id.product);
    config.serial_number = Some(id.serial_number);
    config.self_powered = false;
    config.max_power = 250; // 500 mA
    // SAFETY: owning USB0 (`usb0`, taken once from the runtime's stash) makes this the only caller, so the `static mut`
    // buffers and the handler slot are borrowed exactly once.
    let (device, endpoints) = unsafe {
        let mut builder = Builder::new(
            driver,
            config,
            &mut *addr_of_mut!(USB_CONFIG_DESC),
            &mut *addr_of_mut!(USB_BOS_DESC),
            &mut *addr_of_mut!(USB_MSOS_DESC),
            &mut *addr_of_mut!(USB_CONTROL_BUF),
        );
        // The RUSB1 PHY negotiates high speed: 512-byte bulk endpoints.
        let (handler, endpoints) =
            midi::build_midi1_with(&mut builder, BusSpeed::High, &STATE, ports);
        builder.handler((*addr_of_mut!(HANDLER)).insert(handler));
        (builder.build(), endpoints)
    };
    spawner.spawn(usb_run(device, endpoints.ep_out_midi1, endpoints.ep_in_midi1).unwrap());
}

/// Run the USB device stack and the function's endpoints.
#[embassy_executor::task]
async fn usb_run(mut device: UsbDevice<'static, Driver>, ep_out: EpOut, ep_in: EpIn) {
    join3(
        device.run(),
        midi::run_rx_midi1_with::<Driver>(&STATE, ep_out),
        midi::run_tx_midi1_with::<Driver>(&STATE, ep_in),
    )
    .await;
}
