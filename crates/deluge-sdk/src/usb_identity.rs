//! How the Deluge identifies itself to a USB host, for the capability that owns USB0 (`usb-serial`, `usb-midi`).

/// How the Deluge identifies itself to the USB host.
#[derive(Clone, Copy, Debug)]
pub struct UsbIdentity {
    /// USB vendor ID — e.g. an allocation from [pid.codes](https://pid.codes)
    /// for open-source hardware.
    pub vid: u16,
    /// USB product ID.
    pub pid: u16,
    /// Manufacturer string descriptor, shown by the host.
    pub manufacturer: &'static str,
    /// Product string descriptor, shown by the host.
    pub product: &'static str,
    /// Serial-number string descriptor, shown by the host.
    pub serial_number: &'static str,
}
