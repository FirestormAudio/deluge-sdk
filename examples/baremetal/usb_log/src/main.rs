//! Deluge SDK example: the event stream over USB CDC serial — no probe.
//!
//! The `usb-log` feature (on by default in this crate) sends the app's `log` calls as event frames over a USB
//! serial port. Upload it, then `cargo deluge log` (or `cargo deluge view --usb`) decodes them against this ELF.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![feature(impl_trait_in_assoc_type)]

use deluge::prelude::*;
use embassy_time::Timer;

#[deluge::app]
async fn main(_dlg: Deluge) {
    info!("usb_log example started");

    let mut tick: u32 = 0;
    loop {
        info!("tick {}", tick);
        if tick.is_multiple_of(5) {
            warn!("every fifth tick is a warning ({})", tick);
        }
        tick = tick.wrapping_add(1);
        Timer::after_millis(500).await;
    }
}
