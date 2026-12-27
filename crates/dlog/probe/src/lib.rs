//! Four sites and a channel, built for the device target: their records in `.deluge.sites`, `.deluge.channels`,
//! `.deluge.channel_names` and `.deluge.stats` are what `tests/device_records.rs` reads back.
#![no_std]

mod dlog_channels {
    dlog::channel!(probe);
}

/// The sites: argument types in two orders, a string, and a placeholder name; a span and a stat.
pub fn probe(a: u32, b: i16, s: &str) -> u32 {
    dlog::info!("probe", "a={} b={}", a, b);
    dlog::warn!("probe", "b={} a={count} s={}", b, a, s);
    let sum = dlog::span!("probe", "sum {}", b, || a + 1);
    dlog::stat!("probe", "sum", sum);
    sum
}
