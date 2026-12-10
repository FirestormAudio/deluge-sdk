//! The loader's side of the probe-launch mailbox ([`deluge_image::probe`]).
//!
//! The probe reads and writes the mailbox through the uncached mirror, so the loader does too:
//! the HAL's MMU table maps the SRAM mirror at `0x6000_0000` as normal non-cacheable, which
//! bypasses the L1 and the PL310 L2 alike. A `HELD` we write is then at once what the probe reads,
//! a `PLCH` it writes is at once what we poll, and no cache line of ours can be evicted over a
//! request. The probe writes segments through the mirror as well. When the hold starts, the whole
//! data cache is cleaned and invalidated, so no line of ours can be written back over them. At
//! launch their ranges are invalidated before the trampoline's clean.

use deluge_image::elf::UNCACHED_MIRROR_OFFSET;
use deluge_image::probe::{
    HELD, MAILBOX_ADDR, MAILBOX_LEN, MailboxState, ProbeError, mailbox_state, parse_launch,
};
use deluge_loader::place::Handoff;
use log::{error, info};
use rza1_hal::cache;

use super::{launcher, quiesce_for_handoff};

const POLL: embassy_time::Duration = embassy_time::Duration::from_millis(20);

/// The mailbox through the uncached mirror: the address every access below goes through.
const MIRROR: usize = (MAILBOX_ADDR + UNCACHED_MIRROR_OFFSET) as usize;

fn read_word(offset: usize) -> u32 {
    // SAFETY: data-retention RAM at the mailbox is reserved for it (deluge_image::probe), mapped
    // non-cacheable; `offset` is word-aligned and inside the mailbox.
    unsafe { ((MIRROR + offset) as *const u32).read_volatile() }
}

fn state() -> MailboxState {
    mailbox_state(read_word(0))
}

fn set_state(word: u32) {
    // SAFETY: as `read_word`; the state word is ours to write at the hold's start and end.
    unsafe {
        (MIRROR as *mut u32).write_volatile(word);
        core::arch::asm!("dsb", options(nostack));
    }
}

/// The whole mailbox, copied out word by word so the probe cannot change it under the parse.
fn snapshot() -> [u8; MAILBOX_LEN] {
    let mut out = [0u8; MAILBOX_LEN];
    for (i, chunk) in out.chunks_exact_mut(4).enumerate() {
        chunk.copy_from_slice(&read_word(i * 4).to_le_bytes());
    }
    out
}

/// Whether a probe asked this boot to hold in the menu.
pub fn take_probe_hold() -> bool {
    state() == MailboxState::HoldRequest
}

/// End the hold: the menu took over, so the probe must not write the staging window. Only a
/// [`HELD`] mailbox is ended: a request the probe has just written is not ours to erase.
pub fn release_probe_hold() {
    if state() == MailboxState::Held {
        set_state(0);
    }
}

/// The number a refused request shows (`CODE nn`): 31 CRC, 32 count, 33 a descriptor, 34 entry,
/// 35 truncated, 36 a descriptor the hand-off could not route.
fn probe_code(e: ProbeError) -> u32 {
    match e {
        ProbeError::Crc => 31,
        ProbeError::Count => 32,
        ProbeError::Move(_) => 33,
        ProbeError::Entry => 34,
        ProbeError::Truncated => 35,
    }
}

/// Hold for the probe: say so, then launch its image when it asks. Never returns.
pub async fn hold_for_probe() -> ! {
    // SAFETY: clean and invalidate everything, caches left on: no dirty line of ours survives to
    // be written back over what the probe writes.
    unsafe {
        cache::l1_d_clean_inv_all();
        launcher::l2_clean_inv_all();
    }
    set_state(HELD);
    info!("Probe: holding, mailbox at {:#010x}", MAILBOX_ADDR);
    loop {
        embassy_time::Timer::after(POLL).await;
        if state() != MailboxState::LaunchRequest {
            continue;
        }
        // SAFETY: a barrier only; the probe's descriptors are read after the state that says
        // they are written.
        unsafe { core::arch::asm!("dmb", options(nostack)) };
        let request = parse_launch(&snapshot());
        set_state(0);
        let req = match request {
            Ok(r) => r,
            Err(e) => {
                error!("Probe: launch request refused: {:?}", e);
                crate::ui::show_message(b"PROBE BAD", &super::error_line(probe_code(e))).await;
                set_state(HELD);
                continue;
            }
        };
        let handoff = match Handoff::from_probe(&req) {
            Ok(h) => h,
            Err(e) => {
                error!("Probe: no hand-off: {:?}", e);
                crate::ui::show_message(b"PROBE BAD", &super::error_line(36)).await;
                set_state(HELD);
                continue;
            }
        };
        info!(
            "Probe: launching {:#010x}, {} move(s)",
            handoff.entry(),
            handoff.moves().len()
        );
        for d in req.descs() {
            let start = d.src as usize;
            // SAFETY: drop any line over what the probe wrote; none is dirty (cleaned above).
            unsafe { cache::dma_inv_range(start, start + d.filesz as usize) };
        }
        // The droplet whole on the panel before the machine is quiesced, as every launch does.
        crate::splash::finish_now().await;
        cortex_ar::interrupt::disable();
        unsafe { quiesce_for_handoff() };
        unsafe { launcher::launch_handoff(&handoff) }
    }
}
