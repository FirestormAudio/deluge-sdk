//! USB MIDI device class: MIDI 1.0 (alt 0) and MIDI 2.0 (alt 1).
//!
//! Exposes a MIDI Streaming interface with two alternate settings:
//!
//! | Alt | `bcdMSC` | Endpoint MPS | Wire format |
//! |---|---|---|---|
//! | 0 | `0x0100` | 512 bytes at high speed, 64 at full speed ([`BusSpeed`]) | USB MIDI 1.0 — 4-byte event packets (CIN + 3 bytes) |
//! | 1 | `0x0200` | 512 bytes at high speed, 64 at full speed ([`BusSpeed`]) | USB MIDI 2.0 — raw UMP 32-bit words |
//!
//! The host selects an alt setting via `SET_INTERFACE`.  A [`MidiClassHandler`]
//! implements [`embassy_usb::Handler`] to track the active mode (queried with
//! [`midi2_active`]) and to respond to class-specific
//! `GET_DESCRIPTOR (0x26)` requests with the Group Terminal Block descriptors
//! required by the MIDI 2.0 spec.
//!
//! ## Quick start
//!
//! ```rust,no_run
//! // USB setup:
//! let (mut midi_handler, midi_eps) = midi::build(&mut builder, midi::BusSpeed::High);
//! builder.handler(&mut midi_handler);
//!
//! // Spawn four background tasks:
//! spawner.spawn(midi_rx_midi1_task(midi_eps.ep_out_midi1));
//! spawner.spawn(midi_tx_midi1_task(midi_eps.ep_in_midi1));
//! spawner.spawn(midi_rx_midi2_task(midi_eps.ep_out_midi2));
//! spawner.spawn(midi_tx_midi2_task(midi_eps.ep_in_midi2));
//!
//! // Non-async API (called from midi_task):
//! if midi::midi2_active() {
//!     if let Some(words) = midi::try_recv_ump_from_host() { /* … */ }
//!     midi::try_send_ump_to_host([0x1000_00F8, 0, 0, 0]);  // clock
//! } else {
//!     if let Some(msg) = midi::try_recv_from_host() { /* … */ }
//!     midi::try_send_to_host_byte(0xF8);
//! }
//! ```
//!
//! ## Packet mode
//!
//! A consumer that speaks USB-MIDI 1.0 event packets calls [`use_packets`]
//! before spawning the alt-0 tasks, then uses [`try_recv_packet_from_host`] /
//! [`try_send_packet_to_host`] instead of the byte API. Packets pass through
//! unchanged in both directions — SysEx and cable numbers included — which the
//! byte API cannot carry. See [`crate::midi_packets`].
//!
//! ## More than one device
//!
//! The free functions, [`build`] and the `run_*` tasks work on [`DEFAULT_STATE`], the single
//! USB-MIDI device most firmware has. A firmware with more than one (a USB controller per port,
//! say) gives each its own [`MidiState`] and [`PacketQueues`], as `static`s, and uses
//! [`build_with`], the `run_*_with` tasks and the state's methods:
//!
//! ```rust,ignore
//! static PACKETS_1: PacketQueues = PacketQueues::new();
//! static MIDI_1: MidiState = MidiState::new(&PACKETS_1);
//! static PORTS_1: [midi::MidiPort; 1] = [midi::MidiPort::named("Synth A")];
//! let (handler, eps) = midi::build_with(&mut builder, midi::BusSpeed::High, &MIDI_1, &PORTS_1);
//! // run_rx_midi1_with::<D>(&MIDI_1, eps.ep_out_midi1), …
//! if MIDI_1.connected() { MIDI_1.packets().try_send_packet_to_host(packet); }
//! ```
//!
//! When a device's endpoint tasks are dropped without the bus resetting (its controller is torn
//! down), call [`MidiState::end_session`] so it reads as disconnected and its queues start empty.

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_usb::control::{InResponse, Recipient, Request, RequestType};
use embassy_usb::driver::{Driver, Endpoint, EndpointError, EndpointIn, EndpointOut};
use embassy_usb::types::{InterfaceNumber, StringIndex};
use embassy_usb::{Builder, Handler};

use crate::midi_packets::{self, RxRoute};
pub use crate::midi_packets::{
    Packet, PacketQueues, StampedPacket, packets_enabled, try_recv_packet_from_host,
    try_recv_stamped_packet_from_host, try_send_packet_to_host, tx_packet_free, tx_packet_pending,
    use_packets,
};

// ============================================================================
// USB class / descriptor constants
// ============================================================================

const USB_CLASS_AUDIO: u8 = 0x01;
const USB_SUBCLASS_AUDIO_CONTROL: u8 = 0x01;
const USB_SUBCLASS_MIDI_STREAMING: u8 = 0x03;

const CS_INTERFACE: u8 = 0x24;
const CS_ENDPOINT: u8 = 0x25;

// CS_INTERFACE subtypes
const MS_HEADER: u8 = 0x01;
const MIDI_IN_JACK: u8 = 0x02;
const MIDI_OUT_JACK: u8 = 0x03;

// Jack type code: every jack is embedded (a port the host sees); no external jacks are declared.
const JACK_EMBEDDED: u8 = 0x01;

// CS_ENDPOINT subtypes
const MS_GENERAL: u8 = 0x01; // MIDI 1.0
const MS_GENERAL_2_0: u8 = 0x02; // MIDI 2.0

// Group Terminal Block descriptor type and subtypes (USB MIDI 2.0 spec §5.5)
const CS_GR_TRM_BLOCK: u8 = 0x26;
/// The MIDI Streaming interface's MIDI 2.0 (UMP) alternate setting.
const MIDI2_ALT: u8 = 1;
const GR_TRM_BLOCK_HEADER: u8 = 0x01;
const GR_TRM_BLOCK: u8 = 0x02;
/// bMIDIProtocol: MIDI 2.0 (Linux's `USB_MS_MIDI_PROTO_2_0`); 0x02 is MIDI 1.0 in 64-bit UMP
/// with jitter-reduction timestamps.
const GTB_MIDI2_PROTOCOL: u8 = 0x11;

/// The MIDI 1.0 IN pump's batches: 16 event packets, a whole packet at full speed and a short one at high speed.
const MIDI1_TX_BATCH: usize = 64;
/// The largest bulk packet at either speed: the MIDI 1.0 OUT pump's buffer.
const BULK_MPS_MAX: usize = 512;

/// The speed the device controller runs the bus at, which sets both alternates' bulk packet size: USB 2.0 fixes bulk
/// endpoints at 512 bytes at high speed and caps them at 64 at full speed. The descriptors are built once, so a device
/// built for [`High`](BusSpeed::High) is high speed only: enumerated at full speed (behind a full-speed hub) its
/// endpoints are too large.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusSpeed {
    /// Full speed (12 Mbit/s): 64-byte bulk packets.
    Full,
    /// High speed (480 Mbit/s): 512-byte bulk packets.
    High,
}

impl BusSpeed {
    const fn bulk_max_packet(self) -> u16 {
        match self {
            BusSpeed::Full => 64,
            BusSpeed::High => 512,
        }
    }
}

// bcdMSC values (little-endian bytes)
const BCD_MSC_1_0: [u8; 2] = [0x00, 0x01]; // 0x0100
const BCD_MSC_2_0: [u8; 2] = [0x00, 0x02]; // 0x0200

/// One MIDI port the host sees. In MIDI 1.0 it is an embedded IN and OUT jack pair on cable n (n its place in the
/// list); in MIDI 2.0 a bidirectional Group Terminal Block on group n. Hosts name the port by `name` (the jacks'
/// `iJack`, the block's `iBlockItem`), or by their own scheme when it is `None`.
///
/// A function with more than one port needs the packet API ([`use_packets`], or UMP on the MIDI 2.0 alternate) to use
/// them all: the byte API serves port 0 only, dropping input on the other cables and sending on cable 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MidiPort {
    /// The port's name, at most 126 UTF-16 units (a string descriptor's limit) and no more than the control buffer
    /// serves, where embassy-usb builds the descriptor: (length − 3) / 2 units, 30 in the usual 64-byte buffer. A
    /// longer name is refused when the function is built.
    pub name: Option<&'static str>,
}

impl MidiPort {
    /// A port the host names `name`.
    pub const fn named(name: &'static str) -> Self {
        Self { name: Some(name) }
    }

    /// A port the host names by its own scheme (`Port n`, `<device> MIDI n`).
    pub const fn unnamed() -> Self {
        Self { name: None }
    }
}

/// The most ports a function declares: one per USB-MIDI 1.0 cable number.
pub const MAX_PORTS: usize = 16;

// MIDI 1.0 jack descriptor lengths, which the MS header's wTotalLength counts.
const MS_HEADER_LEN: u16 = 7;
const IN_JACK_LEN: u16 = 6;
const OUT_JACK_LEN: u16 = 9;

/// Port `n`'s embedded MIDI IN jack (host → device), numbered as upstream Deluge firmware numbered its jacks.
const fn in_jack_id(port: usize) -> u8 {
    (2 * port + 1) as u8
}

/// Port `n`'s embedded MIDI OUT jack (device → host).
const fn out_jack_id(port: usize) -> u8 {
    (2 * port + 2) as u8
}
// MIDI 2.0 wTotalLength: header(7) only — GTBs served via GET_DESCRIPTOR
const MIDI2_MS_TOTAL: u16 = 7;
// AC header wTotalLength (includes the header descriptor itself)
const AC_TOTAL_LEN: u8 = 9;

// Group Terminal Block descriptors: a 5-byte header, then 13 bytes a block. Returned by the Handler in answer to the
// standard GET_DESCRIPTOR for CS_GR_TRM_BLOCK (0x26).
const GTB_HEADER_LEN: usize = 5;
const GTB_BLOCK_LEN: usize = 13;
/// The most UTF-16 units a string descriptor holds: bLength (one byte) counts its two header bytes too.
const MAX_NAME_UNITS: usize = 126;

// ============================================================================
// Per-device state
// ============================================================================

/// One USB-MIDI device's state: its message queues, its mode, whether a host has it configured,
/// and its packet queues. A firmware with more than one USB-MIDI device keeps one per device (a
/// `static`, with its own [`PacketQueues`]), passes it to [`build_with`] and the `run_*_with`
/// endpoint tasks, and reads and writes through its methods. The free functions in this module
/// work on [`DEFAULT_STATE`].
pub struct MidiState {
    /// MIDI 1.0 messages received from the host (alt 0, OUT endpoint).
    rx: Channel<CriticalSectionRawMutex, [u8; 3], 16>,
    /// Raw MIDI 1.0 bytes queued for transmission to the host (alt 0, IN endpoint).
    tx: Channel<CriticalSectionRawMutex, u8, 64>,
    /// UMP messages received from the host (alt 1, OUT endpoint), each zero-padded to `[u32; 4]`
    /// ([`ump_word_count`] gives the valid words).
    rx2: Channel<CriticalSectionRawMutex, [u32; 4], 16>,
    /// UMP messages queued for transmission to the host (alt 1, IN endpoint).
    tx2: Channel<CriticalSectionRawMutex, [u32; 4], 16>,
    /// `true` when the host has selected alt setting 1 (MIDI 2.0 UMP transport).
    midi2: AtomicBool,
    /// `true` while the host has the device configured (SET_CONFIGURATION): a USB-MIDI peer is
    /// present. Cleared on bus reset or deconfigure, and by [`MidiState::end_session`].
    configured: AtomicBool,
    /// The packet-mode queues.
    packets: &'static PacketQueues,
}

/// The state the module's free functions use: the single USB-MIDI device's, with
/// [`midi_packets::DEFAULT`] as its packet queues.
pub static DEFAULT_STATE: MidiState = MidiState::new(&midi_packets::DEFAULT);

impl MidiState {
    /// A device not configured, MIDI 1.0, empty queues, using `packets` for packet mode.
    ///
    /// `packets` must belong to this device alone: two states sharing one [`PacketQueues`] share
    /// their packet traffic, and each one's [`end_session`](Self::end_session) empties both.
    pub const fn new(packets: &'static PacketQueues) -> Self {
        Self {
            rx: Channel::new(),
            tx: Channel::new(),
            rx2: Channel::new(),
            tx2: Channel::new(),
            midi2: AtomicBool::new(false),
            configured: AtomicBool::new(false),
            packets,
        }
    }

    /// The packet-mode queues ([`crate::midi_packets`]).
    pub fn packets(&self) -> &'static PacketQueues {
        self.packets
    }

    /// As [`midi2_active`].
    #[inline]
    pub fn midi2_active(&self) -> bool {
        self.midi2.load(Ordering::Acquire)
    }

    /// As [`connected`].
    #[inline]
    pub fn connected(&self) -> bool {
        self.configured.load(Ordering::Acquire)
    }

    /// As [`tx_free`].
    #[inline]
    pub fn tx_free(&self) -> usize {
        self.tx.free_capacity()
    }

    /// As [`tx_pending`].
    #[inline]
    pub fn tx_pending(&self) -> usize {
        self.tx.len()
    }

    /// As [`try_recv_from_host`].
    #[inline]
    pub fn try_recv_from_host(&self) -> Option<[u8; 3]> {
        self.rx.try_receive().ok()
    }

    /// As [`try_send_to_host_byte`].
    #[inline]
    pub fn try_send_to_host_byte(&self, byte: u8) -> bool {
        self.tx.try_send(byte).is_ok()
    }

    /// As [`try_recv_ump_from_host`].
    #[inline]
    pub fn try_recv_ump_from_host(&self) -> Option<[u32; 4]> {
        self.rx2.try_receive().ok()
    }

    /// As [`try_send_ump_to_host`].
    #[inline]
    pub fn try_send_ump_to_host(&self, words: [u32; 4]) -> bool {
        self.tx2.try_send(words).is_ok()
    }

    /// A session ended without the bus telling the class: its endpoint tasks were dropped (the
    /// port went away, or changed role). Not connected, MIDI 1.0, every queue empty, so nothing
    /// queued for one host reaches the next. Packet mode is kept.
    pub fn end_session(&self) {
        self.configured.store(false, Ordering::Release);
        self.midi2.store(false, Ordering::Release);
        self.rx.clear();
        self.tx.clear();
        self.rx2.clear();
        self.tx2.clear();
        self.packets.clear();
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

/// Returns `true` while the device is configured by a USB host (i.e. a USB-MIDI
/// peer is present). Use to report port connectivity.
#[inline]
pub fn connected() -> bool {
    DEFAULT_STATE.connected()
}

/// Free space (in bytes) in the MIDI 1.0 host-bound TX queue.
#[inline]
pub fn tx_free() -> usize {
    DEFAULT_STATE.tx_free()
}

/// Bytes queued for transmission to the host but not yet packetised on the wire.
#[inline]
pub fn tx_pending() -> usize {
    DEFAULT_STATE.tx_pending()
}

/// Try to receive the next 3-byte MIDI 1.0 message from the host.
/// Input on any cable but 0 is dropped: with more than one port, the byte API serves port 0.
/// Only meaningful when `!midi2_active()`.
#[inline]
pub fn try_recv_from_host() -> Option<[u8; 3]> {
    DEFAULT_STATE.try_recv_from_host()
}

/// Queue one raw MIDI 1.0 byte for transmission to the host, on cable 0 (port 0).
/// Returns `true` if queued, `false` if the buffer is full.
/// Only meaningful when `!midi2_active()`.
#[inline]
pub fn try_send_to_host_byte(byte: u8) -> bool {
    DEFAULT_STATE.try_send_to_host_byte(byte)
}

/// Try to receive the next UMP message from the host.
/// Only meaningful when `midi2_active()`.
#[inline]
pub fn try_recv_ump_from_host() -> Option<[u32; 4]> {
    DEFAULT_STATE.try_recv_ump_from_host()
}

/// Queue a UMP message for transmission to the host.
/// Returns `true` if queued, `false` if the buffer is full.
/// Only meaningful when `midi2_active()`.
#[inline]
pub fn try_send_ump_to_host(words: [u32; 4]) -> bool {
    DEFAULT_STATE.try_send_ump_to_host(words)
}

// ============================================================================
// Handler — SET_INTERFACE tracking and GTB GET_DESCRIPTOR response
// ============================================================================

/// USB event handler for the MIDI Streaming interface.
///
/// Must be registered with `builder.handler(&mut handler)` after calling
/// [`build`] and before `builder.build()`.
pub struct MidiClassHandler {
    ms_iface: InterfaceNumber,
    state: &'static MidiState,
    /// The function declares the MIDI 2.0 alternate.
    midi2: bool,
    ports: &'static [MidiPort],
    /// Each named port's string descriptor index.
    names: [Option<StringIndex>; MAX_PORTS],
}

impl MidiClassHandler {
    fn new(
        ms_iface: InterfaceNumber,
        state: &'static MidiState,
        midi2: bool,
        ports: &'static [MidiPort],
        names: [Option<StringIndex>; MAX_PORTS],
    ) -> Self {
        Self {
            ms_iface,
            state,
            midi2,
            ports,
            names,
        }
    }

    /// Writes the Group Terminal Block descriptors, a block a port, to the front of `buf`; `None` when `buf` is too
    /// small for them (a MIDI 2.0 function with n ports needs a control buffer of 5 + 13·n bytes).
    fn write_gtb(&self, buf: &mut [u8]) -> Option<usize> {
        let total = GTB_HEADER_LEN + GTB_BLOCK_LEN * self.ports.len();
        let out = buf.get_mut(..total)?;
        // Group Terminal Block Header (USB MIDI 2.0 spec, Table 5-8).
        out[..GTB_HEADER_LEN].copy_from_slice(&[
            GTB_HEADER_LEN as u8,
            CS_GR_TRM_BLOCK,
            GR_TRM_BLOCK_HEADER,
            (total & 0xFF) as u8,
            (total >> 8) as u8,
        ]);
        for (port, block) in out[GTB_HEADER_LEN..]
            .as_chunks_mut::<GTB_BLOCK_LEN>()
            .0
            .iter_mut()
            .enumerate()
        {
            // Group Terminal Block (Table 5-9): bidirectional, one group, MIDI 2.0, default bandwidths.
            *block = [
                GTB_BLOCK_LEN as u8,
                CS_GR_TRM_BLOCK,
                GR_TRM_BLOCK,
                port as u8 + 1,                       // bGrpTrmBlkID
                0x00,                                 // bGrpTrmBlkType: bidirectional
                port as u8,                           // nGroupTrm: the port's group, 0-indexed
                1,                                    // nNumGroupTrm
                self.names[port].map_or(0, u8::from), // iBlockItem
                GTB_MIDI2_PROTOCOL,
                0,
                0, // wMaxInputBandwidth
                0,
                0, // wMaxOutputBandwidth
            ];
        }
        Some(total)
    }
}

impl Handler for MidiClassHandler {
    fn configured(&mut self, configured: bool) {
        self.state.configured.store(configured, Ordering::Release);
    }

    fn reset(&mut self) {
        self.state.configured.store(false, Ordering::Release);
        self.state.midi2.store(false, Ordering::Release);
    }

    fn set_alternate_setting(&mut self, iface: InterfaceNumber, alternate_setting: u8) {
        if iface == self.ms_iface {
            self.state
                .midi2
                .store(alternate_setting == 1, Ordering::Release);
            log::info!(
                "usb-midi: alt={} ({})",
                alternate_setting,
                if alternate_setting == 1 {
                    "MIDI 2.0"
                } else {
                    "MIDI 1.0"
                }
            );
        }
    }

    /// Answer the host's request for the MIDI 2.0 alternate's Group Terminal Block descriptors:
    /// a standard `GET_DESCRIPTOR` to the MIDI Streaming interface (USB MIDI 2.0 §6.2):
    /// `bmRequestType = 0x81`, `bRequest = 6`, `wValue = CS_GR_TRM_BLOCK (0x26) << 8 | alternate
    /// setting`, `wIndex = <MS interface number>`. Linux asks for it before using the alternate
    /// (`sound/usb/midi2.c`) and gives the MIDI 2.0 port up without it.
    fn control_in<'a>(&'a mut self, req: Request, buf: &'a mut [u8]) -> Option<InResponse<'a>> {
        if req.request_type == RequestType::Standard
            && req.recipient == Recipient::Interface
            && req.request == Request::GET_DESCRIPTOR
            && req.value == (CS_GR_TRM_BLOCK as u16) << 8 | MIDI2_ALT as u16
            && req.index == u8::from(self.ms_iface) as u16
            && self.midi2
        {
            return Some(match self.write_gtb(buf) {
                Some(len) => InResponse::Accepted(&buf[..len]),
                None => {
                    log::warn!(
                        "usb-midi: the control buffer is too small for the group terminal blocks"
                    );
                    InResponse::Rejected
                }
            });
        }
        None
    }

    /// A named port's name, for its jacks and its Group Terminal Block.
    fn get_string(&mut self, index: StringIndex, _lang_id: u16) -> Option<&str> {
        self.names
            .iter()
            .zip(self.ports)
            .find(|(name, _)| **name == Some(index))
            .and_then(|(_, port)| port.name)
    }
}

// ============================================================================
// Descriptor builder
// ============================================================================

/// Endpoint handles returned by [`build`].
pub struct MidiEndpoints<'d, D: Driver<'d>> {
    /// Alt 0 bulk OUT — MIDI 1.0 event packets (host → device).
    pub ep_out_midi1: D::EndpointOut,
    /// Alt 0 bulk IN  — MIDI 1.0 event packets (device → host).
    pub ep_in_midi1: D::EndpointIn,
    /// Alt 1 bulk OUT — UMP words (host → device).
    pub ep_out_midi2: D::EndpointOut,
    /// Alt 1 bulk IN  — UMP words (device → host).
    pub ep_in_midi2: D::EndpointIn,
}

/// Register the dual-alt MIDI function with the USB descriptor builder, with one host-visible port for each of
/// `ports` (1 to [`MAX_PORTS`]; panics otherwise): a jack pair on cable n in MIDI 1.0, a Group Terminal Block on group
/// n in MIDI 2.0, both named by the port's name.
///
/// Returns `(handler, endpoints)`.  Register the handler with
/// `builder.handler(&mut handler)` before calling `builder.build()`: it serves the ports' names.
pub fn build<'d, D: Driver<'d>>(
    builder: &mut Builder<'d, D>,
    speed: BusSpeed,
    ports: &'static [MidiPort],
) -> (MidiClassHandler, MidiEndpoints<'d, D>) {
    build_with(builder, speed, &DEFAULT_STATE, ports)
}

/// As [`build`], for the device whose state is `state`.
pub fn build_with<'d, D: Driver<'d>>(
    builder: &mut Builder<'d, D>,
    speed: BusSpeed,
    state: &'static MidiState,
    ports: &'static [MidiPort],
) -> (MidiClassHandler, MidiEndpoints<'d, D>) {
    let (handler, ep_out_midi1, ep_in_midi1, midi2) =
        build_function(builder, speed, state, ports, true);
    let (ep_out_midi2, ep_in_midi2) = midi2.expect("the MIDI 2.0 alternate");
    (
        handler,
        MidiEndpoints {
            ep_out_midi1,
            ep_in_midi1,
            ep_out_midi2,
            ep_in_midi2,
        },
    )
}

/// Endpoint handles returned by [`build_midi1`].
pub struct Midi1Endpoints<'d, D: Driver<'d>> {
    /// Bulk OUT — MIDI 1.0 event packets (host → device).
    pub ep_out_midi1: D::EndpointOut,
    /// Bulk IN — MIDI 1.0 event packets (device → host).
    pub ep_in_midi1: D::EndpointIn,
}

/// As [`build`], with the MIDI 1.0 alternate only: a host that would pick MIDI 2.0 uses MIDI 1.0, for a firmware that
/// serves only the MIDI 1.0 endpoints.
pub fn build_midi1<'d, D: Driver<'d>>(
    builder: &mut Builder<'d, D>,
    speed: BusSpeed,
    ports: &'static [MidiPort],
) -> (MidiClassHandler, Midi1Endpoints<'d, D>) {
    build_midi1_with(builder, speed, &DEFAULT_STATE, ports)
}

/// As [`build_midi1`], for the device whose state is `state`.
pub fn build_midi1_with<'d, D: Driver<'d>>(
    builder: &mut Builder<'d, D>,
    speed: BusSpeed,
    state: &'static MidiState,
    ports: &'static [MidiPort],
) -> (MidiClassHandler, Midi1Endpoints<'d, D>) {
    let (handler, ep_out_midi1, ep_in_midi1, _) =
        build_function(builder, speed, state, ports, false);
    (
        handler,
        Midi1Endpoints {
            ep_out_midi1,
            ep_in_midi1,
        },
    )
}

/// The function's descriptors and endpoints, with the MIDI 2.0 alternate if `midi2`.
#[allow(clippy::type_complexity)]
fn build_function<'d, D: Driver<'d>>(
    builder: &mut Builder<'d, D>,
    speed: BusSpeed,
    state: &'static MidiState,
    ports: &'static [MidiPort],
    midi2: bool,
) -> (
    MidiClassHandler,
    D::EndpointOut,
    D::EndpointIn,
    Option<(D::EndpointOut, D::EndpointIn)>,
) {
    assert!(
        (1..=MAX_PORTS).contains(&ports.len()),
        "a USB-MIDI function declares 1 to 16 ports"
    );
    // embassy-usb writes a string descriptor into the control buffer, asserting room for each unit as it goes.
    let control_units = builder.control_buf_len().saturating_sub(3) / 2;
    for port in ports {
        let units = port.name.map_or(0, |name| name.encode_utf16().count());
        assert!(
            units <= MAX_NAME_UNITS,
            "a USB-MIDI port's name is at most 126 UTF-16 units"
        );
        assert!(
            units <= control_units,
            "a USB-MIDI port's name must fit the control buffer: at most {control_units} UTF-16 units"
        );
    }
    let n = ports.len();
    let mut names = [None; MAX_PORTS];
    for (slot, port) in names.iter_mut().zip(ports) {
        if port.name.is_some() {
            *slot = Some(builder.string());
        }
    }
    let name_of = |port: usize| names[port].map_or(0, u8::from);

    let mut func = builder.function(USB_CLASS_AUDIO, 0x00, 0x00);

    // ── AudioControl interface (mandatory stub for USB Audio Class) ─────────
    let mut ac_ib = func.interface();
    let ac_if = ac_ib.interface_number();
    // The MS interface immediately follows the AC interface.
    let ms_if_num = u8::from(ac_if) + 1;
    let mut ac_alt = ac_ib.alt_setting(USB_CLASS_AUDIO, USB_SUBCLASS_AUDIO_CONTROL, 0x00, None);
    // CS AC Interface Header: bcdADC=1.00, wTotalLength=9, bInCollection=1, MS iface#
    ac_alt.descriptor(
        CS_INTERFACE,
        &[MS_HEADER, 0x00, 0x01, AC_TOTAL_LEN, 0x00, 0x01, ms_if_num],
    );

    // ── MIDI Streaming interface ────────────────────────────────────────────
    let mut ms_ib = func.interface();
    let ms_iface = ms_ib.interface_number();

    // Alt 0: MIDI 1.0 — bulk sized for the bus speed, jack-based class descriptors ─
    let mut alt0 = ms_ib.alt_setting(USB_CLASS_AUDIO, USB_SUBCLASS_MIDI_STREAMING, 0x00, None);

    // CS MS Interface Header: bcdMSC=1.00, wTotalLength = the header and every jack.
    let ms_total = MS_HEADER_LEN + (IN_JACK_LEN + OUT_JACK_LEN) * n as u16;
    alt0.descriptor(
        CS_INTERFACE,
        &[
            MS_HEADER,
            BCD_MSC_1_0[0],
            BCD_MSC_1_0[1],
            (ms_total & 0xFF) as u8,
            (ms_total >> 8) as u8,
        ],
    );
    // Each port: an embedded MIDI IN jack and an embedded MIDI OUT jack, both named by the port.
    for port in 0..n {
        alt0.descriptor(
            CS_INTERFACE,
            &[MIDI_IN_JACK, JACK_EMBEDDED, in_jack_id(port), name_of(port)],
        );
        alt0.descriptor(
            CS_INTERFACE,
            &[
                MIDI_OUT_JACK,
                JACK_EMBEDDED,
                out_jack_id(port),
                1,                // bNrInputPins
                in_jack_id(port), // baSourceID
                1,                // baSourcePin
                name_of(port),    // iJack
            ],
        );
    }
    // The bulk endpoints' class-specific descriptors list their embedded jacks (USB MIDI 1.0 §6.2.2): the OUT
    // endpoint (host → device) feeds the IN jacks, the IN endpoint (device → host) is fed by the OUT jacks.
    let mut assoc = [0u8; 2 + MAX_PORTS];
    assoc[..2].copy_from_slice(&[MS_GENERAL, n as u8]);
    let ep_out_midi1 = alt0.endpoint_bulk_out(None, speed.bulk_max_packet());
    for port in 0..n {
        assoc[2 + port] = in_jack_id(port);
    }
    alt0.descriptor(CS_ENDPOINT, &assoc[..2 + n]);
    let ep_in_midi1 = alt0.endpoint_bulk_in(None, speed.bulk_max_packet());
    for port in 0..n {
        assoc[2 + port] = out_jack_id(port);
    }
    alt0.descriptor(CS_ENDPOINT, &assoc[..2 + n]);

    let handler = MidiClassHandler::new(ms_iface, state, midi2, ports, names);
    if !midi2 {
        return (handler, ep_out_midi1, ep_in_midi1, None);
    }

    // Alt 1: MIDI 2.0 — bulk sized for the bus speed, GTBs via GET_DESCRIPTOR (0x26) ─
    let mut alt1 = ms_ib.alt_setting(USB_CLASS_AUDIO, USB_SUBCLASS_MIDI_STREAMING, 0x00, None);

    // CS MS Interface Header: bcdMSC=2.00, wTotalLength=7 (no jack descriptors)
    alt1.descriptor(
        CS_INTERFACE,
        &[
            MS_HEADER,
            BCD_MSC_2_0[0],
            BCD_MSC_2_0[1],
            (MIDI2_MS_TOTAL & 0xFF) as u8,
            (MIDI2_MS_TOTAL >> 8) as u8,
        ],
    );
    // Both bulk endpoints carry every port's Group Terminal Block (IDs 1..=n).
    let mut blocks = [0u8; 2 + MAX_PORTS];
    blocks[..2].copy_from_slice(&[MS_GENERAL_2_0, n as u8]);
    for port in 0..n {
        blocks[2 + port] = port as u8 + 1;
    }
    // Bulk OUT (host → device)
    let ep_out_midi2 = alt1.endpoint_bulk_out(None, speed.bulk_max_packet());
    alt1.descriptor(CS_ENDPOINT, &blocks[..2 + n]);
    // Bulk IN (device → host)
    let ep_in_midi2 = alt1.endpoint_bulk_in(None, speed.bulk_max_packet());
    alt1.descriptor(CS_ENDPOINT, &blocks[..2 + n]);

    (
        handler,
        ep_out_midi1,
        ep_in_midi1,
        Some((ep_out_midi2, ep_in_midi2)),
    )
}

// ============================================================================
// UMP helpers
// ============================================================================

pub use crate::midi_packets::ump_word_count;

// ============================================================================
// USB MIDI 1.0 packet helpers
// ============================================================================

/// Build a 4-byte USB MIDI 1.0 event packet from a 3-byte MIDI message.
fn build_usb_midi_packet(msg: &[u8; 3]) -> [u8; 4] {
    let cin: u8 = match msg[0] {
        0x80..=0x8F => 0x08,
        0x90..=0x9F => 0x09,
        0xA0..=0xAF => 0x0A,
        0xB0..=0xBF => 0x0B,
        0xC0..=0xCF => 0x0C,
        0xD0..=0xDF => 0x0D,
        0xE0..=0xEF => 0x0E,
        0xF8..=0xFF => 0x0F,
        0xF2 => 0x03,
        0xF3 => 0x02,
        _ => 0x0F,
    };
    [cin, msg[0], msg[1], msg[2]]
}

// ============================================================================
// Background tasks — Alt 0 (MIDI 1.0)
// ============================================================================

/// Drive the alt-0 bulk OUT endpoint (host → device, MIDI 1.0).
///
/// Reads 4-byte USB MIDI 1.0 event packets. In packet mode ([`use_packets`])
/// every packet is queued unchanged for [`try_recv_packet_from_host`], waiting
/// for room so the host is held off rather than a packet lost; otherwise the
/// decoded 3-byte messages are queued for [`try_recv_from_host`].
pub async fn run_rx_midi1<'d, D: Driver<'d>>(ep_out: D::EndpointOut)
where
    D::EndpointOut: EndpointOut,
{
    run_rx_midi1_with::<D>(&DEFAULT_STATE, ep_out).await
}

/// As [`run_rx_midi1`], for the device whose state is `state`.
pub async fn run_rx_midi1_with<'d, D: Driver<'d>>(
    state: &'static MidiState,
    mut ep_out: D::EndpointOut,
) where
    D::EndpointOut: EndpointOut,
{
    let mut buf = [0u8; BULK_MPS_MAX];
    let buf = &mut buf[..(ep_out.info().max_packet_size as usize).min(BULK_MPS_MAX)];
    loop {
        ep_out.wait_enabled().await;
        loop {
            match ep_out.read(buf).await {
                Ok(n) => {
                    // One tick for the whole transfer: when its read completed, the closest this
                    // task gets to the wire.
                    let ticks = embassy_time::Instant::now().as_ticks() as u32;
                    let packet_mode = state.packets.packets_enabled();
                    for packet in midi_packets::packets_in(&buf[..n]) {
                        match midi_packets::route_rx_packet(packet, packet_mode) {
                            RxRoute::Packet(p) => {
                                state.packets.deliver_packet_from_host(p, ticks).await
                            }
                            RxRoute::Message(msg) => {
                                // A high-speed packet holds up to 128 events, more than the queue: wait for room,
                                // which holds the host off, rather than drop the rest.
                                state.rx.send(msg).await;
                            }
                            RxRoute::Drop => {}
                        }
                    }
                }
                Err(EndpointError::Disabled) => break,
                Err(EndpointError::BufferOverflow) => {
                    log::warn!("usb-midi1: RX overflow");
                }
            }
        }
    }
}

/// Drive the alt-0 bulk IN endpoint (device → host, MIDI 1.0).
///
/// In packet mode ([`use_packets`]) writes the packets queued by
/// [`try_send_packet_to_host`] unchanged, batching up to one 64-byte transfer.
/// Otherwise reads raw MIDI 1.0 bytes queued by [`try_send_to_host_byte`],
/// assembles them into 3-byte messages (with running-status and realtime
/// handling), and writes 4-byte USB MIDI event packets to the host.
pub async fn run_tx_midi1<'d, D: Driver<'d>>(ep_in: D::EndpointIn)
where
    D::EndpointIn: EndpointIn,
{
    run_tx_midi1_with::<D>(&DEFAULT_STATE, ep_in).await
}

/// As [`run_tx_midi1`], for the device whose state is `state`.
pub async fn run_tx_midi1_with<'d, D: Driver<'d>>(
    state: &'static MidiState,
    mut ep_in: D::EndpointIn,
) where
    D::EndpointIn: EndpointIn,
{
    let mut pending = [0u8; 3];
    let mut pos: usize = 0;
    let mut expected: usize = 0;
    let mut transfer = [0u8; MIDI1_TX_BATCH];

    loop {
        ep_in.wait_enabled().await;
        if state.packets.packets_enabled() {
            loop {
                let first = state.packets.next_packet_to_host().await;
                transfer[..4].copy_from_slice(&first);
                let n = 4 + state.packets.drain_packets_to_host(&mut transfer[4..]);
                if ep_in.write(&transfer[..n]).await.is_err() {
                    break;
                }
            }
            continue;
        }
        loop {
            let byte = state.tx.receive().await;

            if byte >= 0xF8 {
                // Single-byte realtime — send immediately.
                let pkt = build_usb_midi_packet(&[byte, 0, 0]);
                if ep_in.write(&pkt).await.is_err() {
                    break;
                }
                continue;
            }

            if byte & 0x80 != 0 {
                pending[0] = byte;
                pos = 1;
                expected = match byte {
                    0xC0..=0xDF | 0xF3 => 2,
                    _ => 3,
                };
            } else if pos > 0 {
                if pos < 3 {
                    pending[pos] = byte;
                }
                pos += 1;
                if pos >= expected {
                    let msg = [
                        pending[0],
                        pending[1],
                        if expected >= 3 { pending[2] } else { 0 },
                    ];
                    let pkt = build_usb_midi_packet(&msg);
                    if ep_in.write(&pkt).await.is_err() {
                        break;
                    }
                    pos = 1; // retain status for running-status
                }
            }
        }
        pos = 0;
    }
}

// ============================================================================
// Background tasks — Alt 1 (MIDI 2.0 / UMP)
// ============================================================================

/// Drive the alt-1 bulk OUT endpoint (host → device, MIDI 2.0 UMP).
///
/// Reads raw 32-bit UMP words from the host and queues complete messages
/// (zero-padded to `[u32; 4]`) for [`try_recv_ump_from_host`].
pub async fn run_rx_midi2<'d, D: Driver<'d>>(ep_out: D::EndpointOut)
where
    D::EndpointOut: EndpointOut,
{
    run_rx_midi2_with::<D>(&DEFAULT_STATE, ep_out).await
}

/// As [`run_rx_midi2`], for the device whose state is `state`.
pub async fn run_rx_midi2_with<'d, D: Driver<'d>>(
    state: &'static MidiState,
    mut ep_out: D::EndpointOut,
) where
    D::EndpointOut: EndpointOut,
{
    let mut buf = [0u8; 512];
    loop {
        ep_out.wait_enabled().await;
        loop {
            match ep_out.read(&mut buf).await {
                Ok(n) => {
                    let mut i = 0;
                    while i + 4 <= n {
                        let w0 = u32::from_le_bytes(buf[i..i + 4].try_into().unwrap_or([0; 4]));
                        let wc = ump_word_count(w0);
                        let end = i + wc * 4;
                        if end > n {
                            break; // incomplete UMP message, discard remainder
                        }
                        let mut words = [0u32; 4];
                        for (k, word) in words.iter_mut().enumerate().take(wc) {
                            let off = i + k * 4;
                            *word =
                                u32::from_le_bytes(buf[off..off + 4].try_into().unwrap_or([0; 4]));
                        }
                        let _ = state.rx2.try_send(words);
                        i = end;
                    }
                }
                Err(EndpointError::Disabled) => break,
                Err(EndpointError::BufferOverflow) => {
                    log::warn!("usb-midi2: RX overflow");
                }
            }
        }
    }
}

/// Drive the alt-1 bulk IN endpoint (device → host, MIDI 2.0 UMP).
///
/// Pops UMP messages queued by [`try_send_ump_to_host`] and writes the
/// appropriate number of 32-bit words (1, 2, or 4) as little-endian bytes.
pub async fn run_tx_midi2<'d, D: Driver<'d>>(ep_in: D::EndpointIn)
where
    D::EndpointIn: EndpointIn,
{
    run_tx_midi2_with::<D>(&DEFAULT_STATE, ep_in).await
}

/// As [`run_tx_midi2`], for the device whose state is `state`.
pub async fn run_tx_midi2_with<'d, D: Driver<'d>>(
    state: &'static MidiState,
    mut ep_in: D::EndpointIn,
) where
    D::EndpointIn: EndpointIn,
{
    let mut buf = [0u8; 16]; // max 4 words × 4 bytes
    loop {
        ep_in.wait_enabled().await;
        loop {
            let words = state.tx2.receive().await;
            let wc = ump_word_count(words[0]);
            for k in 0..wc {
                buf[k * 4..k * 4 + 4].copy_from_slice(&words[k].to_le_bytes());
            }
            if ep_in.write(&buf[..wc * 4]).await.is_err() {
                break;
            }
        }
    }
}

// ============================================================================
// Aliases
// ============================================================================

/// Alias for [`run_rx_midi1`] — for callers that only use MIDI 1.0.
pub use run_rx_midi1 as run_rx;
/// Alias for [`run_tx_midi1`] — for callers that only use MIDI 1.0.
pub use run_tx_midi1 as run_tx;

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    extern crate std;
    use super::*;

    fn handler(state: &'static MidiState) -> MidiClassHandler {
        MidiClassHandler::new(
            InterfaceNumber(1),
            state,
            true,
            ONE_UNNAMED,
            [None; MAX_PORTS],
        )
    }

    #[test]
    fn two_states_track_configuration_apart() {
        static PA: PacketQueues = PacketQueues::new();
        static PB: PacketQueues = PacketQueues::new();
        static A: MidiState = MidiState::new(&PA);
        static B: MidiState = MidiState::new(&PB);
        let mut ha = handler(&A);
        ha.configured(true);
        assert!(A.connected());
        assert!(!B.connected());
        ha.set_alternate_setting(InterfaceNumber(1), 1);
        assert!(A.midi2_active());
        assert!(!B.midi2_active());
        assert!(A.try_send_to_host_byte(0x90));
        assert_eq!(B.tx_pending(), 0);
    }

    /// The Group Terminal Block request as the USB MIDI 2.0 spec defines it and Linux sends it
    /// (`sound/usb/midi2.c`, `get_group_terminal_block_descs`): a standard GET_DESCRIPTOR to the
    /// MIDI Streaming interface, `wValue` = CS_GR_TRM_BLOCK (0x26) << 8 | the alternate setting.
    fn gtb_request(alt: u8, iface: u16, length: u16) -> Request {
        Request {
            direction: embassy_usb::driver::Direction::In,
            request_type: RequestType::Standard,
            recipient: Recipient::Interface,
            request: Request::GET_DESCRIPTOR,
            value: 0x26 << 8 | alt as u16,
            index: iface,
            length,
        }
    }

    #[test]
    fn the_group_terminal_blocks_answer_the_standard_request() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        let mut h = handler(&S);
        let mut buf = [0u8; 64];
        let Some(InResponse::Accepted(gtb)) = h.control_in(gtb_request(1, 1, 18), &mut buf) else {
            panic!("the MIDI 2.0 alternate's Group Terminal Blocks are answered");
        };
        // Header: bLength 5, CS_GR_TRM_BLOCK, header subtype, wTotalLength 18.
        assert_eq!(gtb[..5], [5, 0x26, 0x01, 18, 0]);
        // One bidirectional block, ID 1, group 0, one group, protocol MIDI 2.0 (0x11).
        assert_eq!(gtb[5..14], [13, 0x26, 0x02, 1, 0x00, 0, 1, 0, 0x11]);
        assert_eq!(gtb.len(), 18);
    }

    #[test]
    fn other_interfaces_and_descriptors_are_not_answered() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        let mut h = handler(&S);
        let mut buf = [0u8; 64];
        assert!(
            h.control_in(gtb_request(1, 0, 18), &mut buf).is_none(),
            "another interface"
        );
        let mut other = gtb_request(1, 1, 18);
        other.value = 0x2201; // a report descriptor, not ours
        assert!(h.control_in(other, &mut buf).is_none());
    }

    /// Every bulk endpoint of a high-speed device is 512 bytes (USB 2.0 §5.8.3), or Linux refuses the interface.
    #[test]
    fn both_alternates_bulk_endpoints_follow_the_bus_speed() {
        use crate::test_usb::{config_descriptor, endpoints};
        for (speed, want) in [(BusSpeed::High, 512), (BusSpeed::Full, 64)] {
            let desc = config_descriptor(|b| {
                let _ = build(b, speed, ONE_UNNAMED);
            });
            let sizes: std::vec::Vec<(u8, u16)> = endpoints(&desc)
                .into_iter()
                .filter(|e| e.attributes & 0x03 == 0x02)
                .map(|e| (e.alt, e.max_packet))
                .collect();
            assert_eq!(
                sizes,
                [(0, want), (0, want), (1, want), (1, want)],
                "{speed:?}"
            );
        }
    }

    /// A high-speed host may fill a whole 512-byte packet with MIDI 1.0 events; none of them is lost.
    #[test]
    fn a_packet_longer_than_64_bytes_is_delivered_whole() {
        use crate::test_usb::{FakeDriver, FakeEp};
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        S.packets().use_packets();
        let events: std::vec::Vec<[u8; 4]> = (0..20u8).map(|i| [0x09, 0x90, i, 0x64]).collect();
        let transfer: std::vec::Vec<u8> = events.iter().flatten().copied().collect();
        let task = run_rx_midi1_with::<FakeDriver>(&S, FakeEp::reading_packets(&transfer, 512));
        let mut task = core::pin::pin!(task);
        assert!(embassy_futures::poll_once(task.as_mut()).is_pending());
        for e in &events {
            assert_eq!(S.packets().try_recv_packet_from_host(), Some(*e));
        }
    }

    /// In message mode a high-speed packet can carry more events than the message queue holds: the task waits for
    /// room instead of dropping the rest.
    #[test]
    fn message_mode_keeps_every_event_of_a_long_packet() {
        use crate::test_usb::{FakeDriver, FakeEp};
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        let events: std::vec::Vec<[u8; 4]> = (0..40u8).map(|i| [0x09, 0x90, i, 0x64]).collect();
        let transfer: std::vec::Vec<u8> = events.iter().flatten().copied().collect();
        let task = run_rx_midi1_with::<FakeDriver>(&S, FakeEp::reading_packets(&transfer, 512));
        let mut task = core::pin::pin!(task);
        let mut got = std::vec::Vec::new();
        for _ in 0..10 {
            assert!(embassy_futures::poll_once(task.as_mut()).is_pending());
            while let Some(msg) = S.try_recv_from_host() {
                got.push(msg[1]);
            }
        }
        assert_eq!(got, (0..40u8).collect::<std::vec::Vec<_>>());
    }

    /// The MIDI 1.0-only function declares one alternate setting, so a MIDI 2.0 host uses MIDI 1.0.
    #[test]
    fn the_midi1_only_function_has_no_midi2_alternate() {
        use crate::test_usb::{config_descriptor, endpoints};
        let desc = config_descriptor(|b| {
            let _ = build_midi1(b, BusSpeed::High, ONE_UNNAMED);
        });
        let bulk: std::vec::Vec<(u8, u16)> = endpoints(&desc)
            .into_iter()
            .filter(|e| e.attributes & 0x03 == 0x02)
            .map(|e| (e.alt, e.max_packet))
            .collect();
        assert_eq!(bulk, [(0, 512), (0, 512)]);
        // No interface descriptor of the MIDI Streaming interface has an alternate setting other than 0.
        let mut i = 0;
        while i + 1 < desc.len() && desc[i] >= 2 {
            if desc[i + 1] == 4 && desc[i + 6] == 0x03 {
                assert_eq!(desc[i + 3], 0, "a second MIDI Streaming alternate");
            }
            i += desc[i] as usize;
        }
    }

    /// Nor does it answer for the Group Terminal Blocks of an alternate it doesn't have.
    #[test]
    fn the_midi1_only_function_does_not_answer_for_group_terminal_blocks() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        let mut h = None;
        let _ = crate::test_usb::config_descriptor(|b| {
            h = Some(build_midi1_with(b, BusSpeed::High, &S, ONE_UNNAMED).0)
        });
        let mut h = h.unwrap();
        let mut buf = [0u8; 64];
        assert!(h.control_in(gtb_request(1, 1, 18), &mut buf).is_none());
    }

    #[test]
    fn the_rx_task_delivers_into_its_own_state() {
        use crate::test_usb::{FakeDriver, FakeEp};
        static PA: PacketQueues = PacketQueues::new();
        static PB: PacketQueues = PacketQueues::new();
        static A: MidiState = MidiState::new(&PA);
        static B: MidiState = MidiState::new(&PB);
        A.packets().use_packets();
        B.packets().use_packets();
        let note_on = [0x09, 0x90, 0x3C, 0x64];
        let task = run_rx_midi1_with::<FakeDriver>(&A, FakeEp::reading(&note_on));
        let mut task = core::pin::pin!(task);
        // One poll reads the transfer, delivers it, and waits on the next read.
        assert!(embassy_futures::poll_once(task.as_mut()).is_pending());
        assert_eq!(A.packets().try_recv_packet_from_host(), Some(note_on));
        assert_eq!(B.packets().try_recv_packet_from_host(), None);
    }

    #[test]
    fn a_reset_leaves_the_other_state_alone() {
        static PA: PacketQueues = PacketQueues::new();
        static PB: PacketQueues = PacketQueues::new();
        static A: MidiState = MidiState::new(&PA);
        static B: MidiState = MidiState::new(&PB);
        let (mut ha, mut hb) = (handler(&A), handler(&B));
        ha.configured(true);
        hb.configured(true);
        ha.reset();
        assert!(!A.connected());
        assert!(B.connected());
    }

    #[test]
    fn end_session_disconnects_and_empties() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        let mut h = handler(&S);
        h.configured(true);
        h.set_alternate_setting(InterfaceNumber(1), 1);
        S.packets().use_packets();
        assert!(S.try_send_to_host_byte(0xF8));
        assert!(S.try_send_ump_to_host([0x1000_00F8, 0, 0, 0]));
        assert!(
            S.packets()
                .try_send_packet_to_host([0x09, 0x90, 0x3C, 0x64])
        );
        assert!(S.rx.try_send([0x90, 0x3C, 0x64]).is_ok());
        assert!(S.rx2.try_send([1, 0, 0, 0]).is_ok());
        embassy_futures::block_on(
            S.packets()
                .deliver_packet_from_host([0x08, 0x80, 0x3C, 0], 0),
        );
        S.end_session();
        assert!(!S.connected());
        assert!(!S.midi2_active());
        assert_eq!(S.tx_pending(), 0);
        assert_eq!(S.try_recv_from_host(), None);
        assert_eq!(S.try_recv_ump_from_host(), None);
        assert_eq!(S.tx2.len(), 0);
        assert_eq!(S.packets().tx_packet_pending(), 0);
        assert_eq!(S.packets().try_recv_packet_from_host(), None);
        assert!(S.packets().packets_enabled(), "packet mode is kept");
    }

    #[test]
    fn the_default_state_is_the_free_functions() {
        assert!(core::ptr::eq(
            DEFAULT_STATE.packets(),
            &midi_packets::DEFAULT
        ));
        assert!(try_send_to_host_byte(0x90));
        assert_eq!(DEFAULT_STATE.tx_pending(), 1);
        assert_eq!(DEFAULT_STATE.tx.try_receive(), Ok(0x90));
        let mut h = handler(&DEFAULT_STATE);
        h.configured(true);
        assert!(connected());
        h.reset();
        assert!(!connected());
    }

    const TWO: &[MidiPort] = &[
        MidiPort::named("Deluge MIDI"),
        MidiPort::named("Deluge MPE"),
    ];
    const ONE_UNNAMED: &[MidiPort] = &[MidiPort::unnamed()];

    /// The class-specific descriptors of type `ty` (0x24 interface, 0x25 endpoint), in order, each with the
    /// alternate setting it sits in.
    fn class_descriptors(desc: &[u8], ty: u8) -> std::vec::Vec<(u8, std::vec::Vec<u8>)> {
        let mut alt = 0;
        let mut out = std::vec::Vec::new();
        let mut i = 0;
        while i + 1 < desc.len() && desc[i] >= 2 {
            let d = &desc[i..i + desc[i] as usize];
            if d[1] == 4 {
                alt = d[3];
            } else if d[1] == ty {
                out.push((alt, d.to_vec()));
            }
            i += desc[i] as usize;
        }
        out
    }

    /// Alt 0's jacks of `subtype` (0x02 IN, 0x03 OUT).
    fn jacks(desc: &[u8], subtype: u8) -> std::vec::Vec<std::vec::Vec<u8>> {
        class_descriptors(desc, CS_INTERFACE)
            .into_iter()
            .filter(|(alt, d)| *alt == 0 && d[2] == subtype && d.len() > 4)
            .map(|(_, d)| d)
            .collect()
    }

    #[test]
    fn each_port_declares_an_embedded_jack_pair() {
        use crate::test_usb::config_descriptor;
        for speed in [BusSpeed::High, BusSpeed::Full] {
            let desc = config_descriptor(|b| {
                let _ = build_midi1(b, speed, TWO);
            });
            // (bJackType, bJackID) of the IN jacks; (bJackType, bJackID, baSourceID) of the OUT jacks.
            let ins: std::vec::Vec<(u8, u8)> = jacks(&desc, MIDI_IN_JACK)
                .iter()
                .map(|d| (d[3], d[4]))
                .collect();
            let outs: std::vec::Vec<(u8, u8, u8)> = jacks(&desc, MIDI_OUT_JACK)
                .iter()
                .map(|d| (d[3], d[4], d[6]))
                .collect();
            assert_eq!(ins, [(JACK_EMBEDDED, 1), (JACK_EMBEDDED, 3)], "{speed:?}");
            assert_eq!(
                outs,
                [(JACK_EMBEDDED, 2, 1), (JACK_EMBEDDED, 4, 3)],
                "{speed:?}"
            );
        }
    }

    #[test]
    fn each_bulk_endpoint_lists_every_port_s_jack() {
        let desc = crate::test_usb::config_descriptor(|b| {
            let _ = build_midi1(b, BusSpeed::High, TWO);
        });
        let general: std::vec::Vec<std::vec::Vec<u8>> = class_descriptors(&desc, CS_ENDPOINT)
            .into_iter()
            .map(|(_, d)| d)
            .collect();
        assert_eq!(
            general,
            [
                std::vec![0x06, CS_ENDPOINT, MS_GENERAL, 2, 1, 3],
                std::vec![0x06, CS_ENDPOINT, MS_GENERAL, 2, 2, 4],
            ]
        );
    }

    #[test]
    fn the_ms_header_total_counts_the_jacks() {
        for (ports, want) in [(ONE_UNNAMED, 7 + 15), (TWO, 7 + 30)] {
            let desc = crate::test_usb::config_descriptor(|b| {
                let _ = build_midi1(b, BusSpeed::High, ports);
            });
            // The MIDI Streaming header is the 7-byte CS interface header (the AudioControl one is 9).
            let header = class_descriptors(&desc, CS_INTERFACE)
                .into_iter()
                .map(|(_, d)| d)
                .find(|d| d.len() == 7 && d[2] == MS_HEADER)
                .expect("the MS header");
            assert_eq!(u16::from_le_bytes([header[5], header[6]]), want);
        }
    }

    #[test]
    fn a_named_port_s_jacks_carry_its_name() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        let mut h = None;
        let desc = crate::test_usb::config_descriptor(|b| {
            h = Some(build_midi1_with(b, BusSpeed::High, &S, TWO).0)
        });
        let mut h = h.unwrap();
        // iJack is the IN jack's last byte and the OUT jack's last byte.
        let in_names: std::vec::Vec<u8> = jacks(&desc, MIDI_IN_JACK).iter().map(|d| d[5]).collect();
        let out_names: std::vec::Vec<u8> = jacks(&desc, MIDI_OUT_JACK)
            .iter()
            .map(|d| d[d.len() - 1])
            .collect();
        assert_eq!(in_names, out_names);
        assert_ne!(in_names[0], 0);
        assert_ne!(in_names[0], in_names[1]);
        let names: std::vec::Vec<std::string::String> = in_names
            .iter()
            .map(|&i| std::string::String::from(h.get_string(StringIndex(i), 0x0409).unwrap()))
            .collect();
        assert_eq!(names, ["Deluge MIDI", "Deluge MPE"]);

        let desc = crate::test_usb::config_descriptor(|b| {
            let _ = build_midi1(b, BusSpeed::High, ONE_UNNAMED);
        });
        assert_eq!(
            jacks(&desc, MIDI_IN_JACK)[0][5],
            0,
            "an unnamed port's jack has no string"
        );
    }

    #[test]
    fn each_port_is_a_group_terminal_block() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        let mut h = None;
        let desc = crate::test_usb::config_descriptor(|b| {
            h = Some(build_with(b, BusSpeed::High, &S, TWO).0)
        });
        let mut h = h.unwrap();
        let names: std::vec::Vec<u8> = jacks(&desc, MIDI_IN_JACK).iter().map(|d| d[5]).collect();
        let mut buf = [0u8; 64];
        let Some(InResponse::Accepted(gtb)) = h.control_in(gtb_request(1, 1, 255), &mut buf) else {
            panic!("the Group Terminal Blocks are answered");
        };
        assert_eq!(gtb[..5], [5, 0x26, 0x01, 31, 0]);
        assert_eq!(gtb[5..14], [13, 0x26, 0x02, 1, 0x00, 0, 1, names[0], 0x11]);
        assert_eq!(gtb[18..27], [13, 0x26, 0x02, 2, 0x00, 1, 1, names[1], 0x11]);
        assert_eq!(gtb.len(), 31);
    }

    #[test]
    fn the_midi2_endpoints_list_every_block() {
        let desc = crate::test_usb::config_descriptor(|b| {
            let _ = build(b, BusSpeed::High, TWO);
        });
        let general: std::vec::Vec<std::vec::Vec<u8>> = class_descriptors(&desc, CS_ENDPOINT)
            .into_iter()
            .filter(|(alt, _)| *alt == 1)
            .map(|(_, d)| d)
            .collect();
        assert_eq!(
            general,
            [
                std::vec![0x06, CS_ENDPOINT, MS_GENERAL_2_0, 2, 1, 2],
                std::vec![0x06, CS_ENDPOINT, MS_GENERAL_2_0, 2, 1, 2],
            ]
        );
    }

    /// A string descriptor holds at most 126 UTF-16 units (bLength is one byte); a longer name is refused when the
    /// function is built, not when a host first reads it.
    #[test]
    #[should_panic(expected = "126 UTF-16 units")]
    fn a_name_longer_than_a_string_descriptor_holds_is_refused_at_build() {
        const LONG: &[MidiPort] = &[MidiPort::named(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )];
        let _ = crate::test_usb::config_descriptor(|b| {
            let _ = build_midi1(b, BusSpeed::High, LONG);
        });
    }

    /// embassy-usb writes a string descriptor into the control buffer and panics on one that doesn't fit: a 64-byte
    /// buffer serves 30 UTF-16 units.
    #[test]
    fn a_name_that_fills_the_control_buffer_builds() {
        const FITS: &[MidiPort] = &[MidiPort::named("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")];
        let _ = crate::test_usb::config_descriptor_with_control(64, |b| {
            let _ = build_midi1(b, BusSpeed::High, FITS);
        });
    }

    /// The longest name the build lets through is one embassy-usb serves whole, at either buffer size: the build's
    /// limit is embassy's, not a copy that could drift from it on an upgrade.
    #[test]
    fn the_longest_name_the_build_allows_is_served_whole() {
        for (control_len, units) in [(64, 30), (65, 31)] {
            let name: &'static str = std::boxed::Box::leak("a".repeat(units).into_boxed_str());
            let ports: &'static [MidiPort] =
                std::boxed::Box::leak(std::boxed::Box::new([MidiPort::named(name)]));
            // A port's string is the first the function asks for: embassy numbers them from 4.
            let served = crate::test_usb::string_descriptor(control_len, 4, |b| {
                build_midi1(b, BusSpeed::High, ports).0
            });
            let mut expected = std::vec![(2 + 2 * units) as u8, 0x03];
            for _ in 0..units {
                expected.extend_from_slice(&[b'a', 0]);
            }
            assert_eq!(
                served, expected,
                "{units} units through a {control_len}-byte buffer"
            );
        }
    }

    #[test]
    #[should_panic(expected = "control buffer")]
    fn a_name_one_unit_past_the_control_buffer_is_refused_at_build() {
        const LONG: &[MidiPort] = &[MidiPort::named("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")];
        let _ = crate::test_usb::config_descriptor_with_control(64, |b| {
            let _ = build_midi1(b, BusSpeed::High, LONG);
        });
    }

    /// The blocks are written into the control buffer on request, not kept in the handler: a buffer too small for
    /// them is refused, not answered short.
    #[test]
    fn the_group_terminal_blocks_go_out_through_the_control_buffer() {
        static P: PacketQueues = PacketQueues::new();
        static S: MidiState = MidiState::new(&P);
        let mut h = None;
        let _ = crate::test_usb::config_descriptor(|b| {
            h = Some(build_with(b, BusSpeed::High, &S, TWO).0)
        });
        let mut h = h.unwrap();
        let mut fits = [0u8; 31];
        assert!(matches!(
            h.control_in(gtb_request(1, 1, 255), &mut fits),
            Some(InResponse::Accepted(gtb)) if gtb.len() == 31
        ));
        let mut short = [0u8; 30];
        assert!(matches!(
            h.control_in(gtb_request(1, 1, 255), &mut short),
            Some(InResponse::Rejected)
        ));
        assert!(
            core::mem::size_of::<MidiClassHandler>() <= 64,
            "the handler keeps no descriptor copy"
        );
    }
}
