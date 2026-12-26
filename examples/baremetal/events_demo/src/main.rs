//! The event stream from an SDK app.
//!
//! With the `events` feature the app's `log` calls and `dlog` sites are frames in RTT up 0: the device writes only
//! the arguments, and a reader formats them from the ELF's site records. A heartbeat each second carries the build id
//! and the clock; a level command from the host turns a channel up or down (`L <hash> <level>` on RTT down 0).

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
// Required by `#[embassy_executor::task]`, which the `#[deluge::app]` expansion
// uses to wrap `main`.
#![feature(impl_trait_in_assoc_type)]

use deluge::prelude::*;
use embassy_time::{Instant, Timer};

/// The app's channels: each `dlog` site names one, and the host sets its level by name.
mod dlog_channels {
    dlog::channel!(demo);
}

/// A little work to time: sums the first @p n squares.
fn work(n: u32) -> u32 {
    (0..n).fold(0u32, |sum, i| sum.wrapping_add(i * i))
}

#[deluge::app]
async fn main(dlg: Deluge) {
    let mut led = dlg.sync_led();
    log::info!("events_demo: up");
    let mut tick = 0u32;
    loop {
        led.toggle();
        dlog::info!("demo", "tick {n}", tick);
        let start = Instant::now();
        let sum = dlog::span!("demo", "work", || work(1000));
        let took = (Instant::now() - start).as_micros() as u32;
        dlog::stat!("demo", "work_us", took);
        dlog::debug!("demo", "sum {}", sum);
        tick = tick.wrapping_add(1);
        Timer::after_secs(1).await;
    }
}
