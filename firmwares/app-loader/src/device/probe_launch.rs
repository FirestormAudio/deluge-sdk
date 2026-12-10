//! The loader's side of the probe-launch mailbox ([`deluge_image::probe`]), on the hardware: the
//! transitions themselves are [`deluge_loader::probe`]'s.
//!
//! The probe reads and writes the mailbox through the uncached mirror, so the loader does too:
//! the HAL's MMU table maps the SRAM mirror at `0x6000_0000` as normal non-cacheable, which
//! bypasses the L1 and the PL310 L2 alike. A `HELD` we write is then at once what the probe reads,
//! a `PLCH` it writes is at once what we poll, and no cache line of ours can be evicted over a
//! request. The probe writes segments through the mirror as well. When the hold starts, the whole
//! data cache is cleaned and invalidated, so no line of ours can be written back over them. At
//! launch their ranges are invalidated before the trampoline's clean.
//!
//! The hold races the menu ([`hold_for_probe`] against `ui::run_selector`), so it never draws
//! without taking the screen first, and it never launches: it returns the accepted request, and
//! [`launch_probe`] runs once the menu's future is gone.

use deluge_image::elf::UNCACHED_MIRROR_OFFSET;
use deluge_image::probe::{HOLD_REQUEST, MAILBOX_ADDR};
use deluge_loader::probe::{self, Launch, Mailbox};
use log::{error, info};
use rza1_hal::cache;

use super::{launcher, quiesce_for_handoff};
use crate::ui::{self, ScreenTaken};

const POLL: embassy_time::Duration = embassy_time::Duration::from_millis(20);

/// How long a refusal stays up, as the loader's other refusal screens do.
const REFUSAL_SHOWN: embassy_time::Duration = embassy_time::Duration::from_secs(2);

/// The mailbox through the uncached mirror: every access below goes through it.
struct Mirror;

impl Mirror {
    const BASE: usize = (MAILBOX_ADDR + UNCACHED_MIRROR_OFFSET) as usize;
}

impl Mailbox for Mirror {
    fn read(&mut self, offset: usize) -> u32 {
        // SAFETY: data-retention RAM at the mailbox is reserved for it (deluge_image::probe),
        // mapped non-cacheable; `offset` is word-aligned and inside the mailbox. The barrier
        // keeps the reads in order: the descriptors are read after the state that says they are
        // written.
        unsafe {
            let word = ((Self::BASE + offset) as *const u32).read_volatile();
            core::arch::asm!("dmb", options(nostack));
            word
        }
    }

    fn write(&mut self, offset: usize, word: u32) {
        // SAFETY: as `read`; each write is complete before the next access, so the probe sees
        // them in order.
        unsafe {
            ((Self::BASE + offset) as *mut u32).write_volatile(word);
            core::arch::asm!("dsb", options(nostack));
        }
    }
}

/// Whether a probe asked this boot to hold in the menu.
pub fn take_probe_hold() -> bool {
    Mirror.read(0) == HOLD_REQUEST
}

/// End the hold: the menu took over (see [`probe::release`]).
pub fn release_probe_hold() {
    probe::release(&mut Mirror);
}

/// Hold for the probe: say so, answer each request, and return the first one accepted, with the
/// screen taken from the menu for good. A refusal shows `PROBE BAD` / `CODE nn` (the code also in
/// the mailbox) for [`REFUSAL_SHOWN`], then the menu comes back and the hold goes on.
pub async fn hold_for_probe() -> Launch {
    // SAFETY: clean and invalidate everything, caches left on: no dirty line of ours survives to
    // be written back over what the probe writes.
    unsafe {
        cache::l1_d_clean_inv_all();
        launcher::l2_clean_inv_all();
    }
    probe::hold(&mut Mirror);
    info!("Probe: holding, mailbox at {:#010x}", MAILBOX_ADDR);
    loop {
        embassy_time::Timer::after(POLL).await;
        match probe::take_request(&mut Mirror) {
            None => {}
            Some(Ok(launch)) => {
                // Never given back: the selector neither draws nor wins again, so none of its
                // frames is cut off when its future is dropped.
                core::mem::forget(ScreenTaken::take().await);
                return launch;
            }
            Some(Err(refusal)) => {
                // The mailbox already says HELD, with the code: a menu that wins from here on
                // ends the hold.
                error!("Probe: launch request refused: {:?}", refusal);
                let _screen = ScreenTaken::take().await;
                ui::show_message(b"PROBE BAD", &super::error_line(refusal.code())).await;
                embassy_time::Timer::after(REFUSAL_SHOWN).await;
            }
        }
    }
}

/// Launch what the probe wrote. Called once the menu's future is dropped. Never returns.
pub async fn launch_probe(launch: Launch) -> ! {
    info!(
        "Probe: launching {:#010x}, {} move(s)",
        launch.handoff.entry(),
        launch.handoff.moves().len()
    );
    for d in launch.request.descs() {
        let start = d.src as usize;
        // SAFETY: drop any line over what the probe wrote; none is dirty (cleaned at the hold).
        unsafe { cache::dma_inv_range(start, start + d.filesz as usize) };
    }
    // The droplet whole on the panel before the machine is quiesced, as every launch does.
    crate::splash::finish_now().await;
    cortex_ar::interrupt::disable();
    unsafe { quiesce_for_handoff() };
    unsafe { launcher::launch_handoff(&launch.handoff) }
}
