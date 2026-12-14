//! USB-MIDI ↔ DIN MIDI bridge, in messages.
//!
//! The USB side is `usb_classes::midi`'s MIDI 1.0 function over [`STATE`]; both sides are `deluge-midi`
//! connections, so the bridge moves whole messages: each direction's receiver decodes its wire into UMP packets
//! and the other side's sender encodes them again. A message sent while a SysEx is still going out waits for its
//! end, and real-time messages pass; a SysEx its source broke off (a status byte inside a dump, a host gone mid-dump)
//! is ended before what broke it goes on, so it holds nothing for good. Every message goes out at once (`STAMP_NOW`).
//!
//! One task a direction: [`din_to_usb_task`] and [`usb_to_din_task`], each owning its sender and handing it to the
//! wire as the wire takes it. The USB function's endpoints run in [`midi_rx_task`] and [`midi_tx_task`].

use deluge_bsp::midi::{DeviceLink, DinLink};
use deluge_midi::connection::{DinSender, Link, Next, Receiver, Sender, Thru, UsbSender, When};
use deluge_midi::{Sysex7Status, sysex7};
use embassy_futures::select::{Either, select};
use rza1_hal::usb::{Rusb1Driver, Rusb1EndpointIn, Rusb1EndpointOut};
use usb_classes::midi::{self, MidiPort, MidiState};
use usb_classes::midi_packets::PacketQueues;

static PACKETS: PacketQueues = PacketQueues::new();
/// The USB-MIDI function's host session and queues.
pub(crate) static STATE: MidiState = MidiState::new(&PACKETS);
/// One port, a jack pair on cable 0.
pub(crate) static PORTS: [MidiPort; 1] = [MidiPort::named("Deluge")];

/// Every message is sent at once: due now, never late.
struct Now;

impl When for Now {
    fn until(&self, _stamp: u32) -> u64 {
        0
    }

    fn late(&self, _stamp: u32) -> bool {
        false
    }
}

/// Moves every message `rx` receives to `tx`, handing `tx`'s queue to its wire as the wire takes it. Messages for a
/// side with no connection (no USB host) are dropped.
async fn bridge<
    A: Link,
    B: Link,
    Q: deluge_midi::connection::FrameQueue<B::Frame>,
    const HELD: usize,
>(
    mut rx: Receiver<A>,
    mut tx: Sender<B, Q, HELD>,
) -> ! {
    let mut wire = tx.link().clone();
    let mut thru = Thru::new();
    loop {
        let msg = match tx.pump(&Now) {
            Next::Idle => rx.recv().await,
            // Queued frames wait for the wire's room.
            Next::In(_) | Next::Room(_) => match select(rx.recv(), wire.wait_free()).await {
                Either::First(msg) => msg,
                Either::Second(()) => continue,
            },
        };
        if let Some(group) = thru.broken(&msg.ump)
            && tx.sysex_open(group)
        {
            let _ = tx
                .send(&[sysex7(group, Sysex7Status::End, &[])], &Now)
                .await;
        }
        let _ = tx.send(&[msg.ump], &Now).await;
    }
}

/// DIN MIDI in → the USB host.
#[embassy_executor::task]
pub(crate) async fn din_to_usb_task() {
    let usb: UsbSender<DeviceLink> = Sender::new(DeviceLink::new(&STATE));
    bridge(Receiver::new(DinLink), usb).await
}

/// The USB host → DIN MIDI out.
#[embassy_executor::task]
pub(crate) async fn usb_to_din_task() {
    let din: DinSender<DinLink> = Sender::new(DinLink);
    bridge(Receiver::new(DeviceLink::new(&STATE)), din).await
}

/// The USB-MIDI function's bulk OUT endpoint (host → device).
#[embassy_executor::task]
pub(crate) async fn midi_rx_task(ep_out: Rusb1EndpointOut) {
    midi::run_rx_midi1_with::<Rusb1Driver<'static>>(&STATE, ep_out).await
}

/// The USB-MIDI function's bulk IN endpoint (device → host).
#[embassy_executor::task]
pub(crate) async fn midi_tx_task(ep_in: Rusb1EndpointIn) {
    midi::run_tx_midi1_with::<Rusb1Driver<'static>>(&STATE, ep_in).await
}
