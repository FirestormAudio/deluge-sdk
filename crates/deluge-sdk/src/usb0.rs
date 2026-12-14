//! USB0: its interrupt binding for whichever SDK feature owns the port (`usb-log`, `usb-serial`, `usb-midi` in
//! device mode, `usb-midi-host` in host mode; only one), and the port itself, held for the app's capability.

#[cfg(any(feature = "usb-log", feature = "usb-serial", feature = "usb-midi"))]
rza1_hal::bind_interrupts!(pub(crate) struct Irqs {
    USB0 => rza1_hal::usb::DeviceInterruptHandler<rza1_hal::peripherals::USB0>;
});

// USB0 in host mode (`usb-midi-host`).
#[cfg(feature = "usb-midi-host")]
rza1_hal::bind_interrupts!(pub(crate) struct HostIrqs {
    USB0 => rza1_hal::usb::HostInterruptHandler<rza1_hal::peripherals::USB0>;
});

#[cfg(any(
    feature = "usb-serial",
    feature = "usb-midi",
    feature = "usb-midi-host"
))]
mod port {
    use core::cell::RefCell;

    use embassy_sync::blocking_mutex::Mutex;
    use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
    use rza1_hal::Peri;
    use rza1_hal::peripherals::USB0;

    /// USB0, held from the runtime until the app's USB capability takes it.
    static PORT: Mutex<CriticalSectionRawMutex, RefCell<Option<Peri<'static, USB0>>>> =
        Mutex::new(RefCell::new(None));

    /// Hold USB0 for the app's USB capability. The runtime calls this before interrupts are enabled.
    pub(crate) fn stash(usb0: Peri<'static, USB0>) {
        PORT.lock(|port| *port.borrow_mut() = Some(usb0));
    }

    /// Take the stashed USB0, once.
    pub(crate) fn take_port() -> Option<Peri<'static, USB0>> {
        PORT.lock(|port| port.borrow_mut().take())
    }
}
#[cfg(any(
    feature = "usb-serial",
    feature = "usb-midi",
    feature = "usb-midi-host"
))]
pub(crate) use port::{stash, take_port};
