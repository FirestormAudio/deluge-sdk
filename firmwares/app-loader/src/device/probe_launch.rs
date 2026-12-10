//! The loader's side of the probe-launch mailbox ([`deluge_image::probe`]).
//!
//! The mailbox is read and written through the cached map, and each access cleans and
//! invalidates its lines. A probe's write, whether through the core or the AHB-AP, is then never
//! lost to a stale or dirty line. The probe writes segments through the uncached mirror. When the
//! hold starts, the whole data cache is cleaned and invalidated, so no line of ours can be written
//! back over them. At launch their ranges are invalidated before the trampoline's clean.

use deluge_image::probe::{
    HELD, MAILBOX_ADDR, MAILBOX_LEN, MailboxState, ProbeError, mailbox_state, parse_launch,
};
use deluge_loader::place::Handoff;
use log::{error, info};
use rza1_hal::cache;

use super::{launcher, quiesce_for_handoff};

const POLL: embassy_time::Duration = embassy_time::Duration::from_millis(20);

fn mailbox() -> &'static mut [u8; MAILBOX_LEN] {
    // SAFETY: data-retention RAM at MAILBOX_ADDR is reserved for the mailbox (deluge_image::probe);
    // the loader is single-threaded here and holds no other reference.
    unsafe { &mut *(MAILBOX_ADDR as usize as *mut [u8; MAILBOX_LEN]) }
}

fn sync_mailbox() {
    let start = MAILBOX_ADDR as usize;
    // SAFETY: a cache-maintenance operation on the mailbox's own lines.
    unsafe { cache::dma_clean_inv_range(start, start + MAILBOX_LEN) };
}

fn state() -> MailboxState {
    sync_mailbox();
    let m = mailbox();
    mailbox_state(u32::from_le_bytes([m[0], m[1], m[2], m[3]]))
}

fn set_state(word: u32) {
    mailbox()[..4].copy_from_slice(&word.to_le_bytes());
    sync_mailbox();
}

/// Whether a probe asked this boot to hold in the menu.
pub fn take_probe_hold() -> bool {
    state() == MailboxState::HoldRequest
}

fn probe_code(e: ProbeError) -> u32 {
    match e {
        ProbeError::Crc => 31,
        ProbeError::Count => 32,
        ProbeError::Move(_) => 33,
        ProbeError::Entry => 34,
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
        let request = parse_launch(&mailbox()[..]);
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
        cortex_ar::interrupt::disable();
        unsafe { quiesce_for_handoff() };
        unsafe { launcher::launch_handoff(&handoff) }
    }
}
