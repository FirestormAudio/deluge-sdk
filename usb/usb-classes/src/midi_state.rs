//! One USB-MIDI device function's state, apart from the USB stack: its host session, its alternate, and its queues.
//! The class's handler and endpoint tasks ([`crate::midi`], on the device) drive it; it builds wherever
//! `device-midi` is on, so code over it tests off-target.

use core::future::poll_fn;
use core::num::NonZeroU32;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::task::Poll;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;

use crate::midi_packets::{self, PacketQueues};

/// A host's session with a USB-MIDI device: from its configuration to its end (a deconfigure, a bus reset, a loss of
/// power, or [`MidiState::end_session`]). Each session's number differs from the last one's, wrapping and never 0.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Session(NonZeroU32);

impl Session {
    /// The session's number.
    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

/// One USB-MIDI device's state: its host session, its alternate, its UMP queues and its packet queues. A firmware
/// with more than one USB-MIDI device keeps one per device (a `static`, with its own [`PacketQueues`]), passes it to
/// [`build_with`] and the `run_*_with` endpoint tasks, and reads and writes through its methods. The free functions in
/// this module work on [`DEFAULT_STATE`].
pub struct MidiState {
    /// UMP messages received from the host (alt 1, OUT endpoint), each zero-padded to `[u32; 4]`
    /// ([`midi_packets::ump_word_count`] gives the valid words), with the low 32 bits of the Embassy tick their transfer's read
    /// completed at.
    pub(crate) rx2: Channel<CriticalSectionRawMutex, ([u32; 4], u32), 16>,
    /// UMP messages queued for transmission to the host (alt 1, IN endpoint).
    pub(crate) tx2: Channel<CriticalSectionRawMutex, [u32; 4], 16>,
    /// `true` when the host has selected alt setting 1 (MIDI 2.0 UMP transport).
    pub(crate) midi2: AtomicBool,
    /// The current session's number; 0 for none.
    session: AtomicU32,
    /// The last session's number; the next one's is one more, skipping 0.
    last_session: AtomicU32,
    /// The MIDI 1.0 alternate's packet queues.
    pub(crate) packets: &'static PacketQueues,
}

/// The state the module's free functions use: the single USB-MIDI device's, with
/// [`midi_packets::DEFAULT`] as its packet queues.
pub static DEFAULT_STATE: MidiState = MidiState::new(&midi_packets::DEFAULT);

impl MidiState {
    /// A device with no session, MIDI 1.0, empty queues, using `packets` for the MIDI 1.0 alternate.
    ///
    /// `packets` must belong to this device alone: two states sharing one [`PacketQueues`] share
    /// their packet traffic, and each one's session end empties both.
    pub const fn new(packets: &'static PacketQueues) -> Self {
        Self::starting_at(packets, 1)
    }

    /// A device whose first session is numbered `next` (0 reads as 1).
    #[doc(hidden)]
    pub const fn starting_at(packets: &'static PacketQueues, next: u32) -> Self {
        Self {
            rx2: Channel::new(),
            tx2: Channel::new(),
            midi2: AtomicBool::new(false),
            session: AtomicU32::new(0),
            last_session: AtomicU32::new(next.wrapping_sub(1)),
            packets,
        }
    }

    /// The MIDI 1.0 alternate's packet queues ([`crate::midi_packets`]).
    pub fn packets(&self) -> &'static PacketQueues {
        self.packets
    }

    /// As [`midi2_active`].
    #[inline]
    pub fn midi2_active(&self) -> bool {
        self.midi2.load(Ordering::Acquire)
    }

    /// As [`session`].
    #[inline]
    pub fn session(&self) -> Option<Session> {
        NonZeroU32::new(self.session.load(Ordering::Acquire)).map(Session)
    }

    /// The class handler's SET_CONFIGURATION: with a configuration, a new session unless one is current; without one,
    /// the session's end.
    #[doc(hidden)]
    pub fn on_configured(&self, configured: bool) {
        if configured {
            self.start_session();
        } else {
            self.bus_ended();
        }
    }

    /// The class handler's bus reset: the session's end, and MIDI 1.0.
    #[doc(hidden)]
    pub fn on_reset(&self) {
        self.midi2.store(false, Ordering::Release);
        self.bus_ended();
    }

    /// The class handler's power change: losing it (a pulled cable) ends the session.
    #[doc(hidden)]
    pub fn on_enabled(&self, enabled: bool) {
        if !enabled {
            self.bus_ended();
        }
    }

    /// The class handler's SET_INTERFACE on the MIDI Streaming interface: alternate 1 is MIDI 2.0.
    #[doc(hidden)]
    pub fn on_alternate(&self, alternate: u8) {
        self.midi2.store(alternate == 1, Ordering::Release);
    }

    /// A host configured the device: a new session, unless one is current.
    fn start_session(&self) {
        if self.session.load(Ordering::Acquire) != 0 {
            return;
        }
        let mut next = self.last_session.load(Ordering::Relaxed).wrapping_add(1);
        if next == 0 {
            next = 1;
        }
        self.last_session.store(next, Ordering::Relaxed);
        self.session.store(next, Ordering::Release);
    }

    /// The session ended on the bus: no session, every queue empty. The alternate is the bus's to say.
    fn bus_ended(&self) {
        self.session.store(0, Ordering::Release);
        self.rx2.clear();
        self.tx2.clear();
        self.packets.clear();
    }

    /// As [`try_recv_ump_from_host`].
    #[inline]
    pub fn try_recv_ump_from_host(&self) -> Option<([u32; 4], u32)> {
        self.rx2.try_receive().ok()
    }

    /// As [`try_send_ump_to_host`].
    #[inline]
    pub fn try_send_ump_to_host(&self, words: [u32; 4]) -> bool {
        self.tx2.try_send(words).is_ok()
    }

    /// The next UMP queued for the host, without waiting: the transport side, for an IN endpoint task of one's own.
    pub fn try_take_ump_to_host(&self) -> Option<[u32; 4]> {
        self.tx2.try_receive().ok()
    }

    /// As [`tx_ump_free`].
    #[inline]
    pub fn tx_ump_free(&self) -> usize {
        self.tx2.free_capacity()
    }

    /// Wait until something from the host may be waiting: a packet or a UMP (spurious wakes allowed).
    pub async fn wait_rx(&self) {
        poll_fn(|cx| {
            let packet = self.packets.poll_rx_ready(cx).is_ready();
            let ump = self.rx2.poll_ready_to_receive(cx).is_ready();
            if packet || ump {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await
    }

    /// Wait until the current alternate's transmit queue has room (spurious wakes allowed).
    pub async fn wait_tx_free(&self) {
        poll_fn(|cx| {
            let ready = if self.midi2_active() {
                self.tx2.poll_ready_to_send(cx)
            } else {
                self.packets.poll_tx_ready(cx)
            };
            ready
        })
        .await
    }

    /// A session ended without the bus telling the class: its endpoint tasks were dropped (the
    /// port went away, or changed role). No session, MIDI 1.0, every queue empty, so nothing
    /// queued for one host reaches the next.
    pub fn end_session(&self) {
        self.midi2.store(false, Ordering::Release);
        self.bus_ended();
    }
}

// ============================================================================
// Public non-async API
// ============================================================================

/// Returns `true` if the host has negotiated MIDI 2.0 (alt setting 1).
#[inline]
pub fn midi2_active() -> bool {
    DEFAULT_STATE.midi2_active()
}

/// The current host session, `None` while no host has the device configured.
#[inline]
pub fn session() -> Option<Session> {
    DEFAULT_STATE.session()
}

/// The next UMP message from the host, with the low 32 bits of the Embassy tick its transfer's read completed at.
/// Only meaningful when `midi2_active()`.
#[inline]
pub fn try_recv_ump_from_host() -> Option<([u32; 4], u32)> {
    DEFAULT_STATE.try_recv_ump_from_host()
}

/// Queue a UMP message for transmission to the host.
/// Returns `true` if queued, `false` if the buffer is full.
/// Only meaningful when `midi2_active()`.
#[inline]
pub fn try_send_ump_to_host(words: [u32; 4]) -> bool {
    DEFAULT_STATE.try_send_ump_to_host(words)
}

/// Free space, in UMP messages, in the host-bound MIDI 2.0 queue.
#[inline]
pub fn tx_ump_free() -> usize {
    DEFAULT_STATE.tx_ump_free()
}
