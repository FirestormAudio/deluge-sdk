//! The event stream for an SDK app (`deluge-events-emit`): the RTT block, the app's one execution context, and with
//! `events` its `log` calls and `dlog` sites as frames, a heartbeat each second and the host's level commands.

/// An SDK app runs its tasks on one executor: one context, 0. Interrupt handlers get their own tracks at the trace
/// floor.
struct App;

impl deluge_events_emit::Contexts for App {
    fn current() -> u8 {
        0
    }
}

deluge_events_emit::set_contexts!(App);

/// Declares and binds the RTT block, sized for deluge-bsp's RTT region: frames, the HAL's fault text, the host's level
/// commands. First thing at boot; it only writes memory.
#[cfg(target_os = "none")]
pub(crate) fn init() {
    deluge_events_emit::rtt_init!(events: 16384, text: 1024, input: 64);
}

/// The RTT block lives in the device's RTT region; elsewhere there is none.
#[cfg(not(target_os = "none"))]
pub(crate) fn init() {}

/// The MMU is on and the clock runs: `log` calls and `dlog` sites write frames from now on, starting with a heartbeat.
/// The `log` backend only when `usb-log` is not the one.
#[cfg(feature = "events")]
pub(crate) fn ready() {
    #[cfg(not(feature = "usb-log"))]
    deluge_events_emit::log_backend::install();
    deluge_events_emit::sink::install();
    deluge_events_emit::ready();
}

/// Once a second: the heartbeat, the interrupt slots' names and the traced stats.
#[cfg(all(target_os = "none", feature = "events"))]
#[embassy_executor::task]
async fn report() {
    loop {
        embassy_time::Timer::after_secs(1).await;
        deluge_events_emit::report();
    }
}

/// The host's level commands on RTT down 0.
#[cfg(all(target_os = "none", feature = "events"))]
#[embassy_executor::task]
async fn levels() {
    deluge_events_emit::channels::poll_levels().await
}

/// Starts the stream's two tasks.
#[cfg(all(target_os = "none", feature = "events"))]
pub(crate) fn spawn(spawner: embassy_executor::Spawner) {
    spawner.spawn(report().unwrap());
    spawner.spawn(levels().unwrap());
}
