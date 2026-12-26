//! The C ABI C and C++ sites call; the app's own header declares them. Device only: a host build of such an app
//! defines the same functions in its own log sink. Each says where it may be called from: `[task]` an executor task,
//! `[audio]` the audio context, `[isr]` an interrupt handler.

use deluge_events::DelugeStat;

/// Writes one event frame, @p body being `[site LEB128][payload]`. `[task]` `[audio]` `[isr]`
/// # Safety
/// @p body is null or points at @p length readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn deluge_trace_emit(body: *const u8, length: usize) {
    if body.is_null() {
        return;
    }
    // SAFETY: the caller passes `length` readable bytes.
    crate::emit(unsafe { core::slice::from_raw_parts(body, length) });
}

/// Appends the caller's context id to a span frame's body and writes the frame. `[task]` `[audio]` `[isr]`
/// # Safety
/// @p body is null or points at @p length readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn deluge_trace_emit_span(body: *const u8, length: usize, end: bool) {
    if body.is_null() {
        return;
    }
    // SAFETY: the caller passes `length` readable bytes.
    crate::emit_span(unsafe { core::slice::from_raw_parts(body, length) }, end);
}

/// Copies a stat into @p out and resets it, interrupts masked; false when it has never been added to. `[task]`
/// `[audio]`
/// # Safety
/// @p stat and @p out are null or point at valid stats; @p stat is not written by another context meanwhile
/// except through its atomic adds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn deluge_stat_take(stat: *mut DelugeStat, out: *mut DelugeStat) -> bool {
    if stat.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: the caller passes two valid stats; `take` masks interrupts around the stat's copy and reset.
    match unsafe { crate::stats::take(stat) } {
        Some(taken) => {
            // SAFETY: as above.
            unsafe { out.write(taken) };
            true
        }
        None => false,
    }
}

/// Reports and resets every stat whose channel is at trace. `[task]`
#[unsafe(no_mangle)]
pub extern "C" fn deluge_stats_report_now() {
    crate::stats::report_now();
}

/// Whether the heartbeat reports the stats. `[task]`
#[unsafe(no_mangle)]
pub extern "C" fn deluge_stats_set_reporting(on: bool) {
    crate::stats::set_reporting(on);
}

/// The event stream's clock: embassy-time's monotonic tick count, which runs while the core sleeps. `[task]`
/// `[audio]` `[isr]`
#[unsafe(no_mangle)]
pub extern "C" fn deluge_trace_now() -> u64 {
    crate::now()
}

/// Sets the runtime level of every channel record with @p hash, and answers with a CHANNEL-LEVEL event. `[task]`
#[unsafe(no_mangle)]
pub extern "C" fn deluge_trace_set_level(hash: u32, level: u8) {
    crate::channels::apply(hash, level);
}

/// Moves whole frames from the event ring into @p out, at most @p capacity bytes; the bytes moved. `[task]`
/// # Safety
/// @p out is null or points at @p capacity writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn deluge_trace_drain(out: *mut u8, capacity: usize) -> usize {
    if out.is_null() {
        return 0;
    }
    // SAFETY: the caller hands @p capacity writable bytes at @p out.
    crate::drain(unsafe { core::slice::from_raw_parts_mut(out, capacity) })
}
