//! Hosted USB-MIDI devices (the `usb-midi-host` feature): USB0 as a USB host, and each MIDI device plugged into it
//! (through a hub too) as a connection like [`Deluge::midi`](crate::Deluge::midi)'s. Under `cargo deluge sim` and on
//! linux there are none.

use crate::midi::{MidiIn, MidiOut};

/// Identifies one hosted device for as long as it stays attached: a device that leaves and comes back, or another in
/// its place, gets a new one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DeviceId(Id);

#[cfg(target_os = "none")]
type Id = deluge_bsp::usb::host::DeviceId;
/// No device is ever attached off the device.
#[cfg(not(target_os = "none"))]
type Id = core::convert::Infallible;

/// A hosted device came or went.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeviceEvent {
    /// The device is attached: [`MidiHost::connection`] and [`MidiHost::info`] answer for it.
    Attached(DeviceId),
    /// The device has left: its connection's halves read nothing and send nothing from now on.
    Detached(DeviceId),
    /// Events were dropped while nothing read them; [`MidiHost::attached`] gives the devices there are now.
    Lost,
}

/// An attached device's details, from [`MidiHost::info`].
#[derive(Clone, Debug)]
pub struct MidiDeviceInfo(Info);

#[cfg(target_os = "none")]
type Info = deluge_bsp::usb::host::MidiDeviceInfo;
#[cfg(not(target_os = "none"))]
type Info = core::convert::Infallible;

impl MidiDeviceInfo {
    pub fn id(&self) -> DeviceId {
        #[cfg(target_os = "none")]
        return DeviceId(self.0.id);
        #[cfg(not(target_os = "none"))]
        match self.0 {}
    }

    pub fn vendor_id(&self) -> u16 {
        #[cfg(target_os = "none")]
        return self.0.vendor_id;
        #[cfg(not(target_os = "none"))]
        match self.0 {}
    }

    pub fn product_id(&self) -> u16 {
        #[cfg(target_os = "none")]
        return self.0.product_id;
        #[cfg(not(target_os = "none"))]
        match self.0 {}
    }

    /// The device's product string, else its manufacturer string, else empty (at most 32 bytes).
    pub fn name(&self) -> &str {
        #[cfg(target_os = "none")]
        return &self.0.name;
        #[cfg(not(target_os = "none"))]
        match self.0 {}
    }

    /// Cables the device sends on: messages from cable n arrive in UMP group n.
    pub fn cables_from_device(&self) -> u8 {
        #[cfg(target_os = "none")]
        return self.0.cables.from_device;
        #[cfg(not(target_os = "none"))]
        match self.0 {}
    }

    /// Cables the device receives on: messages sent in UMP group n go out on cable n.
    pub fn cables_to_device(&self) -> u8 {
        #[cfg(target_os = "none")]
        return self.0.cables.to_device;
        #[cfg(not(target_os = "none"))]
        match self.0 {}
    }

    /// Cable `cable`'s name from the device's descriptors, else empty (at most 16 bytes).
    pub fn cable_name(&self, cable: u8) -> &str {
        #[cfg(target_os = "none")]
        return self
            .0
            .cable_names
            .get(usize::from(cable))
            .map_or("", |n| n.as_str());
        #[cfg(not(target_os = "none"))]
        match self.0 {}
    }
}

/// The hosted MIDI devices, from [`Deluge::usb_midi_host`](crate::Deluge::usb_midi_host).
pub struct MidiHost {
    #[cfg(target_os = "none")]
    spawner: embassy_executor::Spawner,
    _not_send: crate::NotSend,
}

impl MidiHost {
    /// The next device event, oldest first, waiting for one; never resolves off the device.
    pub async fn next_event(&mut self) -> DeviceEvent {
        #[cfg(target_os = "none")]
        return event(deluge_bsp::usb::host::next_device_event().await);
        #[cfg(not(target_os = "none"))]
        core::future::pending().await
    }

    /// The next device event, if any, without waiting.
    pub fn try_next_event(&mut self) -> Option<DeviceEvent> {
        #[cfg(target_os = "none")]
        return deluge_bsp::usb::host::try_next_device_event().map(event);
        #[cfg(not(target_os = "none"))]
        None
    }

    /// The attached devices, by ascending USB address.
    pub fn attached(&self) -> impl Iterator<Item = DeviceId> {
        #[cfg(target_os = "none")]
        return deluge_bsp::usb::host::attached().into_iter().map(DeviceId);
        #[cfg(not(target_os = "none"))]
        core::iter::empty()
    }

    /// The details of the attached device `id`; `None` once it has left.
    pub fn info(&self, id: DeviceId) -> Option<MidiDeviceInfo> {
        #[cfg(target_os = "none")]
        return deluge_bsp::usb::host::info(id.0).map(MidiDeviceInfo);
        #[cfg(not(target_os = "none"))]
        match id.0 {}
    }

    /// The attached device `id`'s connection, as [`Deluge::midi`](crate::Deluge::midi)'s halves. Once per attachment:
    /// `None` when its connection was already taken, once it has left, or while four devices' connections are in use
    /// (a connection is free again once its device leaves).
    pub fn connection(&mut self, id: DeviceId) -> Option<(MidiIn, MidiOut)> {
        #[cfg(target_os = "none")]
        return device::connection(self.spawner, id.0);
        #[cfg(not(target_os = "none"))]
        match id.0 {}
    }
}

#[cfg(target_os = "none")]
fn event(e: deluge_bsp::usb::host::DeviceEvent) -> DeviceEvent {
    use deluge_bsp::usb::host::DeviceEvent as E;
    match e {
        E::Attached(id) => DeviceEvent::Attached(DeviceId(id)),
        E::Detached(id) => DeviceEvent::Detached(DeviceId(id)),
        E::Lost => DeviceEvent::Lost,
    }
}

/// Bring USB0 up as a host and start its supervisor, once.
#[cfg(target_os = "none")]
pub(crate) fn start(
    spawner: embassy_executor::Spawner,
    usb0: rza1_hal::Peri<'static, rza1_hal::peripherals::USB0>,
) -> MidiHost {
    static STOP: deluge_bsp::usb::host::SupervisorStop =
        deluge_bsp::usb::host::SupervisorStop::new();
    let (_port, driver) = rza1_hal::usb::init_host_mode(usb0, crate::usb0::HostIrqs);
    spawner.spawn(deluge_bsp::usb::host::usb_host_supervisor(driver, spawner, &STOP).unwrap());
    MidiHost {
        spawner,
        _not_send: crate::NOT_SEND,
    }
}

/// Off the device there is no USB host: a `MidiHost` with no devices.
#[cfg(not(target_os = "none"))]
pub(crate) fn start() -> MidiHost {
    MidiHost {
        _not_send: crate::NOT_SEND,
    }
}

#[cfg(not(target_os = "none"))]
impl MidiHost {
    #[cfg(test)]
    fn new() -> Self {
        start()
    }
}

/// The send side's ports, one a connection, lent to one device after another.
#[cfg(target_os = "none")]
mod device {
    use core::cell::Cell;
    use core::sync::atomic::{AtomicU8, Ordering};

    use deluge_bsp::usb::host::{self as bsp, HostLink, MAX_MIDI_DEVICES};
    use deluge_midi::connection::{Link, PacketQueue};
    use deluge_midi::{UsbDecoder, UsbEncoder};
    use embassy_sync::blocking_mutex::Mutex;
    use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;

    use crate::midi::{Leased, MidiIn, MidiOut, Port};

    const PORTS: usize = 4;
    const _: () = assert!(PORTS == MAX_MIDI_DEVICES);

    /// The device each port is lent to.
    static LENT: Mutex<CriticalSectionRawMutex, Cell<[Option<bsp::DeviceId>; PORTS]>> =
        Mutex::new(Cell::new([None; PORTS]));

    /// Port `n`'s link: the device it is lent to, while that one stays attached.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct LentLink(usize);

    impl LentLink {
        fn device(&self) -> Option<HostLink> {
            LENT.lock(|lent| lent.get()[self.0]).map(HostLink::new)
        }
    }

    impl Leased for LentLink {
        fn holds(&self, lease: u32) -> bool {
            self.identity() == Some(lease)
        }
    }

    impl Link for LentLink {
        type Frame = [u8; 4];
        type Decoder = UsbDecoder;
        type Encoder = UsbEncoder;

        fn identity(&self) -> Option<u32> {
            self.device()?.identity()
        }

        fn decoder(&self) -> UsbDecoder {
            UsbDecoder::new()
        }

        fn encoder(&self) -> UsbEncoder {
            UsbEncoder::new()
        }

        /// A connection receives through its own [`HostLink`]: this port only sends.
        fn try_recv(&mut self) -> Option<([u8; 4], u32)> {
            None
        }

        fn free(&self) -> usize {
            self.device().map_or(0, |d| d.free())
        }

        fn send(&mut self, frame: [u8; 4]) -> bool {
            self.device().is_some_and(|mut d| d.send(frame))
        }

        async fn wait_recv(&mut self) {
            core::future::pending().await
        }

        async fn wait_free(&mut self) {
            match self.device() {
                Some(mut d) => d.wait_free().await,
                // The pump also wakes for a new batch, which a newly lent port's first send queues.
                None => core::future::pending().await,
            }
        }
    }

    type HostPort = Port<LentLink, PacketQueue<[u8; 4]>, 256>;

    static SENDERS: [HostPort; PORTS] = [
        Port::new(LentLink(0), PacketQueue::new()),
        Port::new(LentLink(1), PacketQueue::new()),
        Port::new(LentLink(2), PacketQueue::new()),
        Port::new(LentLink(3), PacketQueue::new()),
    ];

    /// Which ports' pumps run, by bit.
    static PUMPING: AtomicU8 = AtomicU8::new(0);

    #[embassy_executor::task(pool_size = 4)]
    async fn pump(n: usize) {
        SENDERS[n].run().await
    }

    pub(super) fn connection(
        spawner: embassy_executor::Spawner,
        id: bsp::DeviceId,
    ) -> Option<(MidiIn, MidiOut)> {
        let link = HostLink::new(id);
        let lease = link.identity()?;
        let n = LENT.lock(|lent| {
            let mut ports = lent.get();
            if ports.contains(&Some(id)) {
                return None; // taken already
            }
            // A port is free once its device has left: its sender drops what was queued for it at its next use.
            let free = ports
                .iter()
                .position(|d| d.is_none_or(|d| HostLink::new(d).identity().is_none()))?;
            ports[free] = Some(id);
            lent.set(ports);
            Some(free)
        })?;
        if PUMPING.fetch_or(1 << n, Ordering::AcqRel) & (1 << n) == 0 {
            spawner.spawn(pump(n).expect("one pump a port"));
        }
        Some((MidiIn::host(link), MidiOut::leased(&SENDERS[n], lease)))
    }
}

#[cfg(all(test, feature = "sim", not(target_os = "none")))]
mod tests {
    use core::task::{Context, Poll, Waker};

    use super::*;

    #[test]
    fn sim_host_reports_no_devices() {
        let mut host = MidiHost::new();
        assert_eq!(host.attached().count(), 0);
        assert_eq!(host.try_next_event(), None);
        let mut next = core::pin::pin!(host.next_event());
        assert_eq!(
            next.as_mut().poll(&mut Context::from_waker(Waker::noop())),
            Poll::Pending
        );
    }
}
