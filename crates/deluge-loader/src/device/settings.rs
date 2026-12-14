//! The loader's settings sector on the Deluge ([`flash::SETTINGS_OFFSET`]): the hands of
//! [`crate::settings`], which the loader's `SETTINGS` screen and the probe's settings writer
//! (`hw-tests/settings-writer`) both write through.
//!
//! Erase and program go through the BSP's [`flash::MAP`], whose writable windows refuse anything
//! outside the app slot and the settings blocks; both mask interrupts for their manual-mode window
//! and bound their wait for the chip (taking the OLED's SPI-DMA interrupt mid-erase freezes the
//! Deluge). Reads go through the uncached mirror of the flash window ([`super::uncached`]): the
//! RZ/A1L's caches ignore maintenance, so the cached window could still hold the bytes from
//! before a write.

use deluge_bsp::flash;
use deluge_image::settings::{RECORD_LEN, Settings};

use super::uncached;
use crate::settings::{self, SettingsSector, WriteError};

/// The settings sector through [`flash::MAP`]. Only [`sector`] makes one.
pub struct Sector(());

impl SettingsSector for Sector {
    fn erase(&mut self) {
        // SAFETY: `sector`'s contract; the map refuses anything outside its writable windows.
        unsafe { flash::MAP.erase_range(flash::SETTINGS_OFFSET, flash::PAGE as u32) }
    }

    fn program(&mut self, record: &[u8; RECORD_LEN]) {
        // SAFETY: as `erase`.
        unsafe { flash::MAP.program(flash::SETTINGS_OFFSET, record) }
    }

    fn read(&self) -> &[u8] {
        read_sector()
    }
}

/// The settings sector, for writing.
///
/// # Safety
/// The SPI-flash bus leaves memory-mapped read mode while it is written: nothing may execute from
/// the flash window then (the loader and the settings writer run from SRAM), and the caller is the
/// flash's only writer.
pub unsafe fn sector() -> Sector {
    Sector(())
}

/// The stored settings, or the defaults for a blank or invalid record.
pub fn read() -> Settings {
    settings::read(&Sector(()))
}

/// The whole settings sector as the flash holds it.
pub fn read_sector() -> &'static [u8] {
    uncached(flash::SETTINGS_OFFSET, flash::SECTOR_SIZE as usize)
}

/// Store `s`, and read the record back.
///
/// # Safety
/// As [`sector`].
pub unsafe fn write(s: &Settings) -> Result<(), WriteError> {
    // SAFETY: the caller's contract.
    settings::write(&mut unsafe { sector() }, s)
}
