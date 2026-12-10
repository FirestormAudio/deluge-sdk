//! Boot-from-flash support.
//!
//! Besides the SD card's `/APPS/` images, the loader launches the image in the SPI flash's app
//! slot ([`flash::SLOT_OFFSET`]), so a unit boots with no card, like the original Deluge
//! bootloader. The slot holds a DAPP image ([`deluge_image::app`]). [`probe`] checks its header
//! when the menu is built. [`place_with_progress`] decodes every segment to where it runs
//! (SRAM ones staged), checks every CRC, and hands back what the trampoline needs. The app zeroes
//! its own `.bss`.

use deluge_bsp::flash;
use deluge_image::app::{APP_HEADER_LEN, AppHeader, validate_app_header};
use deluge_image::slot::VARIANT_OLED;
use deluge_loader::place::{AppPlacement, Handoff, PlaceError};

use super::place::PhysRam;

/// The largest image the slot holds, header included.
pub const MAX_IMAGE: u32 = flash::SLOT_LEN;

// The host tool sizes its images by the image crate's constant: the two must be one number.
const _: () = assert!(flash::SLOT_LEN == deluge_image::app::APP_SLOT_LEN);

/// The slot's first `len` bytes, through the memory-mapped window.
fn window(len: usize) -> &'static [u8] {
    // SAFETY: the app slot is inside the always-mapped SPIBSC read window, and `len` never
    // exceeds the slot (callers bound it by a checked header).
    unsafe { core::slice::from_raw_parts(flash::SLOT_ADDR as *const u8, len) }
}

/// The flash app's header, if the slot holds one this loader can place.
pub fn probe() -> Option<AppHeader> {
    validate_app_header(window(APP_HEADER_LEN), &[VARIANT_OLED], MAX_IMAGE).ok()
}

/// Stored bytes placed between progress reports.
const PROGRESS_CHUNK: usize = 64 * 1024;

/// Place the flash app: every segment decoded where it runs and checked, through the flash window.
/// `on_progress(done, total)` (stored bytes) is awaited after each [`PROGRESS_CHUNK`], and not
/// at all for the chunk that finds the image bad.
pub async fn place_with_progress<F, Fut>(
    h: &AppHeader,
    mut on_progress: F,
) -> Result<Handoff, PlaceError>
where
    F: FnMut(u32, u32) -> Fut,
    Fut: core::future::Future<Output = ()>,
{
    let image = window(h.image_len as usize);
    // The header again through the whole window: the slot may have changed since the menu.
    let h = validate_app_header(image, &[VARIANT_OLED], MAX_IMAGE)?;
    let mut placement = AppPlacement::new(image, h)?;
    // SAFETY: from here to the launch, nothing else the loader runs touches SDRAM app space or
    // the staging window.
    let mut ram = unsafe { PhysRam::new() };
    loop {
        match placement.step(&mut ram, PROGRESS_CHUNK) {
            None => on_progress(placement.done(), placement.total()).await,
            Some(r) => return r,
        }
    }
}

/// Why writing the app slot failed. The slot may be partly written: it then reads invalid, and
/// the menu still works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashWriteError {
    /// Bigger than the slot.
    TooLarge,
    /// Didn't read back as written, at this byte of the image.
    Verify(u32),
}

/// Erase the app slot and program `body` (the image after its header), then `header` last,
/// reading each back. Until the header is in, the slot reads as empty: a write that fails or is
/// cut off part-way never leaves a header over a body that doesn't match it.
/// `on_progress(done, total)` is called between 4 KB chunks. On return neither the L1 nor the
/// PL310 holds anything stale for the slot.
///
/// # Safety
/// Erases and programs the flash app slot; no code may run from flash during the call (true for
/// the app loader, which executes from SRAM).
pub async unsafe fn program_slot<F, Fut>(
    header: &[u8; deluge_image::app::APP_HEADER_LEN],
    body: &[u8],
    mut on_progress: F,
) -> Result<(), FlashWriteError>
where
    F: FnMut(u32, u32) -> Fut,
    Fut: core::future::Future<Output = ()>,
{
    let total = header.len() + body.len();
    // The `spibsc` guards silently drop writes past the slot: refuse before erasing.
    if total as u32 > flash::SLOT_LEN {
        return Err(FlashWriteError::TooLarge);
    }
    on_progress(0, total as u32).await;

    // SAFETY: inside the app slot, which is all `erase_range`/`program` will touch.
    unsafe { flash::MAP.erase_range(flash::SLOT_OFFSET, total as u32) };

    // Program in chunks so the OLED can show progress. `FlashMap::program` splits each call into
    // ≤256-byte page writes and restores memory-mapped read mode (flushing the read cache).
    const CHUNK: usize = 0x1000;
    let base = flash::SLOT_OFFSET + header.len() as u32;
    let mut off = 0usize;
    while off < body.len() {
        let n = CHUNK.min(body.len() - off);
        unsafe { flash::MAP.program(base + off as u32, &body[off..off + n]) };
        off += n;
        on_progress(off as u32, total as u32).await;
    }
    let result = verify(header.len(), body).and_then(|()| {
        unsafe { flash::MAP.program(flash::SLOT_OFFSET, header) };
        verify(0, header)
    });

    // `probe` and `place_with_progress` read the slot through the cached window: drop any lines
    // an earlier read left in the PL310 and then in the L1 (outer first, so no L1 refill can
    // bring a stale L2 line back), so they see what was just written.
    // SAFETY: cache maintenance over the slot's mapped window; nothing in it is dirty (it's
    // only ever read through this mapping), and the L2 clean writes back nothing that matters.
    unsafe {
        super::launcher::l2_clean_inv_all();
        rza1_hal::cache::dma_clean_inv_range(
            flash::SLOT_ADDR as usize,
            (flash::SLOT_ADDR + total as u32) as usize,
        );
    };
    on_progress(total as u32, total as u32).await;
    result
}

/// Read `want` back from the slot at `at`, through the **uncached** mirror (`+0x4000_0000`): the
/// SPIBSC layer recovers from a rejected erase/program (stuck WIP → Clear-Status) without
/// surfacing an error, and L1/L2 may hold stale lines for the cached window.
fn verify(at: usize, want: &[u8]) -> Result<(), FlashWriteError> {
    const UNCACHED_MIRROR: u32 = 0x4000_0000;
    for (i, &w) in want.iter().enumerate() {
        let addr = flash::SLOT_ADDR + UNCACHED_MIRROR + (at + i) as u32;
        // SAFETY: inside the slot's uncached mirror, always mapped.
        if unsafe { core::ptr::read_volatile(addr as *const u8) } != w {
            return Err(FlashWriteError::Verify((at + i) as u32));
        }
    }
    Ok(())
}
