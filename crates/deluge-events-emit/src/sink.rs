//! Where `dlog` sites write: into the emitter, as C and C++ sites do. Their channels and stats are found in their
//! sections, so dlog's registrations are no-ops here.

use core::sync::atomic::AtomicU8;

fn register_channel(_: &'static str, _: &'static AtomicU8) {}

fn register_stat(_: &'static dlog::StatRecord) {}

static SINK: dlog::Sink = dlog::Sink {
    emit: crate::emit,
    emit_span: crate::emit_span,
    register_channel,
    register_stat,
};

/// Points dlog at the emitter. Once at boot, before the app's first site; a site before it is dropped.
pub fn install() {
    dlog::set_sink(&SINK);
}
