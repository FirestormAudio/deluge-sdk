//! The hands of the loader's flash stores on the Deluge: the SPI flash's raw erase and program,
//! reached only through [`crate::store::Guarded`] with the Deluge's [`WINDOWS`], the boot slots
//! (`slots`) and the app slot (`program_app_slot`), all under feature `device`; and the settings
//! sector ([`settings`]), under feature `device-settings` too. The app-loader and the probe's
//! writers (`hw-tests/slot-writer`, `hw-tests/settings-writer`) write through them.
//!
//! The raw erase and program are the HAL's unlocked ones (`unlock-bootloader`), so only feature
//! `device` builds them; the settings sector writes through the BSP's flash map and needs no
//! unlock.

pub mod settings;
#[cfg(feature = "device")]
pub mod slots;

#[cfg(feature = "device")]
use core::future::Future;

use deluge_bsp::flash;
#[cfg(feature = "device")]
use deluge_image::app::APP_HEADER_LEN;
use deluge_image::slot::DELUGE;
#[cfg(feature = "device")]
use rza1_hal::spibsc;
use rza1_hal::spibsc::SPI_FLASH_BASE;

use crate::boot::Form;
use crate::store::Windows;
#[cfg(feature = "device")]
use crate::store::{AppWriteError, Guarded, RawFlash};
use crate::uf2::{Checks, Limits};

/// Where the stores may write: the boot slots stage-0 is frozen with, and the BSP's app slot.
/// Nothing below boot slot A, stage-0's block.
pub const WINDOWS: Windows = Windows::new(
    DELUGE,
    flash::SLOT_OFFSET,
    flash::SLOT_LEN,
    flash::SECTOR_SIZE,
);

const _: () = assert!(
    DELUGE.slot_offsets[0] >= flash::SECTOR_SIZE && DELUGE.slot_offsets[1] >= flash::SECTOR_SIZE
);

/// What a `.uf2` is put back together against on this Deluge, its app slot the BSP's.
pub const LIMITS: Limits = Limits::deluge_oled(flash::SLOT_LEN);

/// What a completed `.uf2` is checked against on this Deluge, by a loader started as `form`.
pub const fn checks(form: Form) -> Checks {
    Checks::deluge_oled(form, flash::SLOT_LEN)
}

/// `len` bytes of the flash at `offset`, through the uncached mirror of its window: the raw
/// programming path reports nothing itself, and the cached window could still hold old bytes.
pub fn uncached(offset: u32, len: usize) -> &'static [u8] {
    let at = SPI_FLASH_BASE as usize + rza1_hal::UNCACHED_MIRROR_OFFSET + offset as usize;
    // SAFETY: inside the 4 MB window, read only while the controller is in read mode (every
    // `spibsc` call returns to it), and the stores are the flash's only writer.
    unsafe { core::slice::from_raw_parts(at as *const u8, len) }
}

/// The SPI flash's raw erase and program, which reach the boot region too. Only [`flash`] makes
/// one, inside a [`Guarded`].
#[cfg(feature = "device")]
pub struct Spibsc(());

#[cfg(feature = "device")]
impl RawFlash for Spibsc {
    fn erase(&mut self, offset: u32, len: u32) {
        // SAFETY: `flash`'s contract; the guard has checked the blocks this touches.
        unsafe { spibsc::force_erase_range(offset, len, flash::SECTOR_SIZE) }
    }

    fn program(&mut self, offset: u32, data: &[u8]) {
        // SAFETY: as `erase`.
        unsafe { spibsc::force_program(offset, data, flash::PAGE) }
    }

    fn read(&self, offset: u32, len: usize) -> &[u8] {
        uncached(offset, len)
    }
}

/// The flash, writable inside [`WINDOWS`] only.
///
/// # Safety
/// Nothing may execute from the flash window while it is written (the loader and the slot writer
/// run from SRAM), and the caller is the flash's only writer.
#[cfg(feature = "device")]
pub unsafe fn flash() -> Guarded<Spibsc> {
    Guarded::new(Spibsc(()), WINDOWS)
}

/// Erase the app slot and program `header` and `body` into it, header last
/// ([`crate::store::program_app`]); `on_progress(done, total)` is awaited between 4 KB chunks.
/// Leaves the cached window as it was: a caller that reads the slot through it maintains the
/// caches first.
///
/// # Safety
/// As [`flash`].
#[cfg(feature = "device")]
pub async unsafe fn program_app_slot<F, Fut>(
    header: &[u8; APP_HEADER_LEN],
    body: &[u8],
    on_progress: F,
) -> Result<(), AppWriteError>
where
    F: FnMut(u32, u32) -> Fut,
    Fut: Future<Output = ()>,
{
    // SAFETY: the caller's contract.
    let mut f = unsafe { flash() };
    crate::store::program_app(&mut f, header, body, on_progress).await
}
