//! Persistent app-loader settings, stored in the SPI-flash **settings sector**
//! (`deluge_bsp::flash::SETTINGS_OFFSET`) so they survive a power-cycle and do not
//! depend on the SD card.
//!
//! Two settings are stored:
//!
//! * **Dev mode**: when on, `boot_task` brings up a USB CDC upload listener in
//!   the background (see [`super::devupload`]) and disables auto-boot so an
//!   upload can arrive at any time.  The loader never accepts firmware over USB
//!   unless the user has explicitly turned dev mode on.
//! * **Auto-boot**: how long the boot menu waits before launching the default
//!   entry (see `deluge_image::settings::AutoBoot`).
//!
//! The on-flash format is [`deluge_image::settings`]'s; the write (erase the
//! sector, program the record, read it back) is `deluge_loader::settings`'s,
//! through `deluge_loader::device::settings`, which the probe's settings writer
//! shares.

use deluge_image::settings::Settings;
use deluge_loader::device::settings as sector;

/// The persisted settings, or the defaults for a blank or invalid record (erased
/// flash reads `0xFF` and fails the magic check).
pub fn read() -> Settings {
    sector::read()
}

/// Persist `s`. Returns `true` if the record was programmed and reads back byte
/// for byte; `false` means the chip rejected the erase or program (a
/// write-protected sector, say), which the caller surfaces rather than assume
/// the change persisted.
///
/// # Safety
/// Switches the SPI-flash bus out of memory-mapped read mode (no code may run
/// from flash during the call — true for the app loader, which runs from SRAM).
/// Call only from the boot menu context, like the app-slot store.
pub async unsafe fn write(s: &Settings) -> bool {
    // SAFETY: the caller's contract.
    unsafe { sector::write(s) }.is_ok()
}
