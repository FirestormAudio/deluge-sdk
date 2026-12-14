//! The Deluge's USB **host** role: the bus supervisor and the hosted-MIDI device registry.
//!
//! The class drivers it runs (USB-MIDI, UAC) are board-agnostic and live in
//! `usb_classes::host`. This module wires them to the RUSB1 host driver in
//! [`rza1_hal::usb`] and to the Deluge's pipe budget and engine sample rate.

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;

/// Maximum concurrently hosted MIDI devices.
///
/// Bounded by the RUSB1 host pipe budget. RX pipes are dedicated per device
/// (USB is host-polled, so a receive must be armed to catch unsolicited MIDI).
/// All bulk OUT endpoints share one send pipe, re-pointed per transfer, so
/// the budget is four receive pipes plus one shared send pipe among bulk
/// pipes 1-5 — **4 bidirectional devices**. A USB audio (UAC) device on the
/// same port takes pipes 1-2 for its isochronous streams out of that budget,
/// leaving room for 2 MIDI devices beside it.
///
/// The C firmware reaches 6 by also servicing MIDI devices that use
/// *interrupt* endpoints on RX pipes 7-8 (`USB_CFG_HMIDI_INT_RECV_MIN/MAX`).
/// `midi::find_midi_interface` only claims bulk endpoints, so those two are
/// not available here. TODO: support interrupt-endpoint MIDI.
pub const MAX_MIDI_DEVICES: usize = 4;

/// Depth of each device's receive queue, in event packets.
const MIDI_RX_DEPTH: usize = 128;

/// Depth of each per-device TX channel, in event packets.
const MIDI_TX_DEPTH: usize = 16;

/// Number of device slots: one per address the host assigns, 1..=5 (`HCD_MAX_DEV` is 6, address 0 is never a
/// device's). Address n is at index n - 1 ([`index`]).
const MIDI_SLOTS: usize = 5;

/// The registry and queue index of USB address `address`; `None` for 0 or an address past the HAL's.
const fn index(address: u8) -> Option<usize> {
    match address {
        1..=5 => Some(address as usize - 1),
        _ => None,
    }
}

pub use usb_classes::midi_packets::StampedPacket;

/// Identifies one hosted device for as long as it stays attached.
///
/// A device that leaves and comes back, or another device in its place, gets a new id: an id kept
/// after its device left never reaches another device. Compare ids to tell devices apart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DeviceId {
    slot: u8,
    generation: u16,
}

impl DeviceId {
    pub(crate) const fn new(slot: u8, generation: u16) -> Self {
        Self { slot, generation }
    }

    /// The device's USB address.
    pub(crate) const fn slot(&self) -> u8 {
        self.slot
    }

    /// The device's registry and queue index ([`index`]).
    const fn index(&self) -> Option<usize> {
        index(self.slot)
    }

    /// Bumped each time an address is reused.
    pub(crate) const fn generation(&self) -> u16 {
        self.generation
    }
}

/// Per-device receive queues, indexed by [`DeviceId::index`]: each packet with the low 32 bits of
/// the Embassy tick its transfer's read completed at.
static MIDI_RX: [Channel<CriticalSectionRawMutex, StampedPacket, MIDI_RX_DEPTH>; MIDI_SLOTS] =
    [const { Channel::new() }; MIDI_SLOTS];

/// Per-device TX queues, indexed by [`DeviceId::index`].
///
/// `MidiHost` is owned by its device task and cannot be shared, so this channel
/// is the only route to a device's OUT endpoint.
static MIDI_TX: [Channel<CriticalSectionRawMutex, [u8; 4], MIDI_TX_DEPTH>; MIDI_SLOTS] =
    [const { Channel::new() }; MIDI_SLOTS];

/// The device a [`MidiDevice`] addresses has left: nothing more goes to it or comes from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gone;

/// Why [`MidiDevice::try_send`] queued nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    /// The device has left.
    Gone,
    /// The device's send queue is full; the packet is handed back.
    Full([u8; 4]),
}

/// One attached MIDI device, from [`device`].
///
/// Cheap and `Copy`. Every operation first checks that the device is still attached and reports
/// [`Gone`] once it has left, even when another device has since taken its USB address.
#[derive(Clone, Copy, Debug)]
pub struct MidiDevice {
    id: DeviceId,
}

impl MidiDevice {
    /// The device this handle addresses.
    pub const fn id(&self) -> DeviceId {
        self.id
    }

    /// Queue a USB-MIDI event packet for the device, without waiting: a full queue hands it back.
    pub fn try_send(&self, packet: [u8; 4]) -> Result<(), SendError> {
        while_registered(self.id, |slot| {
            MIDI_TX[slot]
                .try_send(packet)
                .map_err(|embassy_sync::channel::TrySendError::Full(p)| SendError::Full(p))
        })
        .unwrap_or(Err(SendError::Gone))
    }

    /// Packets the device's send queue takes now: a sender that must send several or none checks
    /// this first.
    pub fn free(&self) -> Result<usize, Gone> {
        while_registered(self.id, |slot| MIDI_TX[slot].free_capacity()).ok_or(Gone)
    }

    /// The device's next received packet, if any, with the low 32 bits of the Embassy tick at
    /// which its transfer's read completed (every packet of one transfer has the same stamp).
    ///
    /// The queue holds 128 packets; packets that arrive while it is full are dropped.
    pub fn try_recv(&self) -> Result<Option<StampedPacket>, Gone> {
        while_registered(self.id, |slot| MIDI_RX[slot].try_receive().ok()).ok_or(Gone)
    }
}

/// A handle for the attached device `id`; `None` once it has left.
pub fn device(id: DeviceId) -> Option<MidiDevice> {
    registered(id).then_some(MidiDevice { id })
}

/// A hosted device as a [`Link`](deluge_midi::connection::Link): USB-MIDI 1.0 event packets through its queues. Its
/// identity is its [`DeviceId`] while it stays attached, `None` once it has left: a device that comes back, even at
/// the same address, is a new identity, so nothing encoded for it before reaches it after.
#[derive(Clone, Copy, Debug)]
pub struct HostLink {
    id: DeviceId,
}

impl HostLink {
    pub const fn new(id: DeviceId) -> Self {
        Self { id }
    }

    /// The device this link addresses.
    pub const fn id(&self) -> DeviceId {
        self.id
    }
}

impl deluge_midi::connection::Link for HostLink {
    type Frame = [u8; 4];
    type Decoder = deluge_midi::UsbDecoder;
    type Encoder = deluge_midi::UsbEncoder;

    fn identity(&self) -> Option<u32> {
        registered(self.id).then(|| u32::from(self.id.slot) << 16 | u32::from(self.id.generation))
    }

    fn decoder(&self) -> deluge_midi::UsbDecoder {
        deluge_midi::UsbDecoder::new()
    }

    fn encoder(&self) -> deluge_midi::UsbEncoder {
        deluge_midi::UsbEncoder::new()
    }

    fn try_recv(&mut self) -> Option<([u8; 4], u32)> {
        MidiDevice { id: self.id }.try_recv().ok().flatten()
    }

    fn free(&self) -> usize {
        MidiDevice { id: self.id }.free().unwrap_or(0)
    }

    fn send(&mut self, frame: [u8; 4]) -> bool {
        MidiDevice { id: self.id }.try_send(frame).is_ok()
    }

    /// Never resolves once the device has left: it will receive nothing more.
    async fn wait_recv(&mut self) {
        let Some(slot) = self.id.index() else {
            return core::future::pending().await;
        };
        let id = self.id;
        core::future::poll_fn(|cx| {
            if !registered(id) {
                return core::task::Poll::Pending;
            }
            MIDI_RX[slot].poll_ready_to_receive(cx)
        })
        .await;
    }

    /// Resolves at once once the device has left, so a sender waiting for room learns it has no connection.
    async fn wait_free(&mut self) {
        let Some(slot) = self.id.index() else {
            return;
        };
        let id = self.id;
        core::future::poll_fn(|cx| {
            if !registered(id) {
                return core::task::Poll::Ready(());
            }
            MIDI_TX[slot].poll_ready_to_send(cx)
        })
        .await;
    }
}

/// The attached device `id`'s connection: its two halves, decoding and encoding with the `deluge_midi` codecs. Make
/// them once per device: the sender is its only encoder. `None` once it has left.
pub fn connection(
    id: DeviceId,
) -> Option<(
    deluge_midi::connection::Receiver<HostLink>,
    deluge_midi::connection::UsbSender<HostLink>,
)> {
    registered(id).then(|| {
        let link = HostLink::new(id);
        (
            deluge_midi::connection::Receiver::new(link),
            deluge_midi::connection::Sender::new(link),
        )
    })
}

/// Queue the packets of one transfer read from device `id`, stamped `stamp`; nothing for a device
/// that is no longer registered, and the packets that don't fit are dropped.
pub(crate) fn deliver_received(id: DeviceId, packets: &[[u8; 4]], stamp: u32) {
    while_registered(id, |slot| {
        for &p in packets {
            if MIDI_RX[slot].try_send((p, stamp)).is_err() {
                break;
            }
        }
    });
}

/// Bytes of an attached device's name.
pub const NAME_LEN: usize = 32;
/// Bytes of a cable's name.
pub const CABLE_NAME_LEN: usize = 16;

/// An attached MIDI device, as its task found it.
#[derive(Clone, Debug)]
pub struct MidiDeviceInfo {
    pub id: DeviceId,
    pub vendor_id: u16,
    pub product_id: u16,
    /// The product string, else the manufacturer string, else empty; cut at a character boundary.
    pub name: heapless::String<NAME_LEN>,
    pub cables: usb_classes::host::midi::MidiCables,
    /// Per cable, its jack's string, else empty.
    pub cable_names: [heapless::String<CABLE_NAME_LEN>; usb_classes::host::midi::MAX_CABLES],
}

/// A device's name: its `product` string, else its `manufacturer` string (empty: the device has
/// none), cut at the last whole character that fits.
pub(crate) fn device_name(product: &str, manufacturer: &str) -> heapless::String<NAME_LEN> {
    let mut name = heapless::String::new();
    let chosen = if product.is_empty() {
        manufacturer
    } else {
        product
    };
    for c in chosen.chars() {
        if name.push(c).is_err() {
            break;
        }
    }
    name
}

/// The attached MIDI devices, by slot.
static REGISTRY: embassy_sync::blocking_mutex::Mutex<
    CriticalSectionRawMutex,
    core::cell::RefCell<[Option<MidiDeviceInfo>; MIDI_SLOTS]>,
> = embassy_sync::blocking_mutex::Mutex::new(core::cell::RefCell::new(
    [const { None }; MIDI_SLOTS],
));

/// The attached MIDI devices, by ascending USB address.
pub fn attached() -> heapless::Vec<DeviceId, MIDI_SLOTS> {
    REGISTRY.lock(|r| r.borrow().iter().flatten().map(|d| d.id).collect())
}

/// The details of the attached device `id`; `None` once it has left.
pub fn info(id: DeviceId) -> Option<MidiDeviceInfo> {
    REGISTRY.lock(|r| {
        r.borrow()
            .get(id.index()?)
            .and_then(|d| d.as_ref().filter(|d| d.id == id).cloned())
    })
}

/// The id of the device registered at `slot`, if any.
fn registered_at(slot: u8) -> Option<DeviceId> {
    REGISTRY.lock(|r| {
        r.borrow()
            .get(index(slot)?)
            .and_then(|d| d.as_ref().map(|d| d.id))
    })
}

/// Whether `id` is the device registered now.
pub(crate) fn registered(id: DeviceId) -> bool {
    registered_at(id.slot()) == Some(id)
}

/// `f` on `id`'s slot, if `id` is the device registered there, under the registry's lock: the device cannot be
/// replaced, nor its queues cleared for another, between the check and `f`.
fn while_registered<R>(id: DeviceId, f: impl FnOnce(usize) -> R) -> Option<R> {
    let slot = id.index()?;
    REGISTRY.lock(|r| {
        r.borrow()
            .get(slot)
            .is_some_and(|d| d.as_ref().is_some_and(|d| d.id == id))
            .then(|| f(slot))
    })
}

/// A hosted MIDI device came or went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceEvent {
    /// The device is attached: [`device`] and [`info`] answer for it.
    Attached(DeviceId),
    /// The device has left: its id answers nothing from now on.
    Detached(DeviceId),
    /// Events were dropped because the queue was full; [`attached`] gives the devices there are
    /// now. Comes after the events that fit, once per run of dropped events.
    Lost,
}

/// Depth of the device-event queue.
pub const DEVICE_EVENT_DEPTH: usize = 16;

static DEVICE_EVENTS: Channel<CriticalSectionRawMutex, DeviceEvent, DEVICE_EVENT_DEPTH> =
    Channel::new();

/// Events were dropped since the reader last saw [`DeviceEvent::Lost`].
static DEVICE_EVENTS_LOST: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Queue `event`; a full queue drops it and marks the loss.
fn post_device_event(event: DeviceEvent) {
    if DEVICE_EVENTS.try_send(event).is_err() {
        DEVICE_EVENTS_LOST.store(true, core::sync::atomic::Ordering::Release);
    }
}

/// The next device event, oldest first, posted once the registry already shows it: an
/// [`DeviceEvent::Attached`] id answers [`device`] (unless it has left since), a
/// [`DeviceEvent::Detached`] one no longer does.
pub fn try_next_device_event() -> Option<DeviceEvent> {
    DEVICE_EVENTS.try_receive().ok().or_else(|| {
        DEVICE_EVENTS_LOST
            .swap(false, core::sync::atomic::Ordering::Acquire)
            .then_some(DeviceEvent::Lost)
    })
}

/// The next device event, as [`try_next_device_event`], waiting for one.
pub async fn next_device_event() -> DeviceEvent {
    loop {
        if let Some(event) = try_next_device_event() {
            return event;
        }
        // A loss is marked only while the queue is full, so an event is queued whenever one is to come.
        core::future::poll_fn(|cx| DEVICE_EVENTS.poll_ready_to_receive(cx)).await;
    }
}

/// Record `info`'s device as attached in its slot. Its queues start empty: what was queued for or
/// received from the address's last device never reaches this one or its reader.
///
/// A device the slot still held has left: it is detached first and its task told to end, so the task stops taking
/// what is queued for the new device. The queues are cleared, the entry stored and the events posted under the
/// registry's lock, so no reader or writer sees one without the others.
pub(crate) fn registry_set(info: MidiDeviceInfo) {
    let id = info.id;
    let Some(slot) = id.index() else {
        return;
    };
    REGISTRY.lock(|r| {
        let mut r = r.borrow_mut();
        let Some(entry) = r.get_mut(slot) else {
            return;
        };
        MIDI_TX[slot].clear();
        MIDI_RX[slot].clear();
        if let Some(was) = entry.replace(info).map(|d| d.id).filter(|&was| was != id) {
            post_device_event(DeviceEvent::Detached(was));
            GONE[slot].signal(was.generation());
        }
        post_device_event(DeviceEvent::Attached(id));
    });
}

/// Record device `id` as gone, and empty its queues (which wakes a task waiting to send to it); a slot now holding
/// another device is left alone.
pub(crate) fn registry_clear(id: DeviceId) {
    let Some(slot) = id.index() else {
        return;
    };
    REGISTRY.lock(|r| {
        if let Some(entry) = r
            .borrow_mut()
            .get_mut(slot)
            .filter(|entry| entry.as_ref().is_some_and(|d| d.id == id))
        {
            *entry = None;
            MIDI_TX[slot].clear();
            MIDI_RX[slot].clear();
            post_device_event(DeviceEvent::Detached(id));
        }
    });
}

/// Something the host saw that an app may tell its user about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostNotice {
    /// A device appeared on the root port or a hub port, before it enumerates.
    Connected,
    /// A hub registered.
    HubAttached,
    /// A device enumerated but nothing bound it.
    NotRecognised,
    /// A MIDI device found no free device task.
    TooMany,
}

/// Each slot's device the bus reported gone, by generation: its task, which may be waiting on
/// nothing that fails (a sink-only device only waits for packets to send), ends on it.
pub(crate) static GONE: [embassy_sync::signal::Signal<CriticalSectionRawMutex, u16>; MIDI_SLOTS] =
    [const { embassy_sync::signal::Signal::new() }; MIDI_SLOTS];

/// The bus reported the device at address `slot` gone: it leaves the registry at once, and its
/// task is told to end. Nothing happens for a slot with no device.
pub(crate) fn device_gone(slot: u8) {
    let Some(id) = registered_at(slot) else {
        return;
    };
    registry_clear(id);
    if let Some(i) = index(slot) {
        GONE[i].signal(id.generation());
    }
}

/// How a request to stop [`usb_host_supervisor`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopOutcome {
    /// The supervisor stopped the controller and returned, dropping the driver: the port is
    /// free for another role.
    Stopped,
    /// A device connected first: the port stays a host, and the request is ignored.
    HostKept,
}

/// Controls one run of [`usb_host_supervisor`]: the Auto window's stop ([`Self::request`]), which
/// gives the port up only before the first connection, and a shutdown ([`Self::shut_down`]),
/// which gives it up whatever is connected.
///
/// Per run the supervisor reports the window's outcome once: [`StopOutcome::HostKept`] at its
/// first connection, requested or not, or [`StopOutcome::Stopped`] when a request finds it still
/// waiting. Either way, once it has returned and dropped its driver, [`Self::ended`] resolves; the
/// supervisor may then be spawned again with the same `SupervisorStop`.
pub struct SupervisorStop {
    request: embassy_sync::signal::Signal<CriticalSectionRawMutex, ()>,
    requested: core::sync::atomic::AtomicBool,
    outcome: embassy_sync::signal::Signal<CriticalSectionRawMutex, StopOutcome>,
    shutdown: embassy_sync::signal::Signal<CriticalSectionRawMutex, ()>,
    ended: embassy_sync::signal::Signal<CriticalSectionRawMutex, ()>,
}

impl Default for SupervisorStop {
    fn default() -> Self {
        Self::new()
    }
}

impl SupervisorStop {
    pub const fn new() -> Self {
        Self {
            request: embassy_sync::signal::Signal::new(),
            requested: core::sync::atomic::AtomicBool::new(false),
            outcome: embassy_sync::signal::Signal::new(),
            shutdown: embassy_sync::signal::Signal::new(),
            ended: embassy_sync::signal::Signal::new(),
        }
    }

    /// Ask the supervisor to shut down now: every device's task ends, as if each were unplugged,
    /// and the controller stops. Await [`Self::ended`] before the port serves another role.
    pub fn shut_down(&self) {
        self.shutdown.signal(());
    }

    /// Resolves once the supervisor has returned and dropped its driver.
    pub async fn ended(&self) {
        self.ended.wait().await
    }

    /// A run starts: the last run's window outcome is forgotten. A shutdown asked for already, before this run's first
    /// poll, stands: the run honours it at once.
    pub(crate) fn arm(&self) {
        self.outcome.reset();
    }

    /// Resolves when a shutdown is asked for.
    #[cfg_attr(not(target_os = "none"), allow(dead_code))]
    pub(crate) async fn shut_down_wait(&self) {
        self.shutdown.wait().await
    }

    /// The run is over: its stop and shutdown requests are spent, and the supervisor has returned.
    pub(crate) fn finish(&self) {
        self.requested
            .store(false, core::sync::atomic::Ordering::Release);
        self.request.reset();
        self.shutdown.reset();
        self.ended.signal(());
    }

    /// Ask the supervisor to stop.
    pub fn request(&self) {
        self.requested
            .store(true, core::sync::atomic::Ordering::Release);
        self.request.signal(());
    }

    /// Whether a stop was asked for.
    pub fn requested(&self) -> bool {
        self.requested.load(core::sync::atomic::Ordering::Acquire)
    }

    /// How it went: resolves once the supervisor has reported.
    pub async fn outcome(&self) -> StopOutcome {
        self.outcome.wait().await
    }

    /// Resolves when a stop is asked for.
    #[cfg_attr(not(target_os = "none"), allow(dead_code))]
    pub(crate) async fn requested_wait(&self) {
        self.request.wait().await
    }

    /// The supervisor's report.
    pub(crate) fn report(&self, outcome: StopOutcome) {
        self.outcome.signal(outcome);
    }
}

#[cfg(any(target_os = "none", test))]
/// The device tasks still running (each device's MIDI and audio tasks, and the hub's): counted from their spawn, so a
/// task queued but not yet polled is waited for too.
pub(crate) struct LiveTasks {
    count: core::sync::atomic::AtomicU8,
    exited: embassy_sync::signal::Signal<CriticalSectionRawMutex, ()>,
}

#[cfg(any(target_os = "none", test))]
impl LiveTasks {
    pub(crate) const fn new() -> Self {
        Self {
            count: core::sync::atomic::AtomicU8::new(0),
            exited: embassy_sync::signal::Signal::new(),
        }
    }

    /// A task about to be spawned: live until the returned guard, handed to the task, drops.
    pub(crate) fn enter(&'static self) -> LiveTask {
        self.count
            .fetch_add(1, core::sync::atomic::Ordering::AcqRel);
        LiveTask(self)
    }

    /// How many are live.
    pub(crate) fn count(&self) -> u8 {
        self.count.load(core::sync::atomic::Ordering::Acquire)
    }

    /// Resolves once a task has ended since the last wait.
    pub(crate) async fn exited(&self) {
        self.exited.wait().await
    }
}

#[cfg(any(target_os = "none", test))]
/// One live device task: held by the task for its lifetime.
pub(crate) struct LiveTask(&'static LiveTasks);

#[cfg(any(target_os = "none", test))]
impl Drop for LiveTask {
    fn drop(&mut self) {
        self.0
            .count
            .fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
        self.0.exited.signal(());
    }
}

#[cfg(any(target_os = "none", test))]
/// Waits until every task in `live` has ended, calling `sweep` (tell every device it is gone) before each look, so a
/// task that registered its device after the last sweep is told too. Waits on a task ending or `pause`, whichever is
/// first, and calls `still_waiting` with the count every 50 pauses. It has no deadline: what the tasks hold (pipes, the
/// lent iso buffers) must be free before the caller goes on.
pub(crate) async fn drain<P: core::future::Future<Output = ()>>(
    live: &LiveTasks,
    mut sweep: impl FnMut(),
    mut pause: impl FnMut() -> P,
    mut still_waiting: impl FnMut(u8),
) {
    let mut waits = 0u32;
    loop {
        sweep();
        let left = live.count();
        if left == 0 {
            return;
        }
        let _ = embassy_futures::select::select(live.exited(), pause()).await;
        waits += 1;
        if waits % 50 == 0 {
            still_waiting(left);
        }
    }
}

/// Depth of the notice queue.
const NOTICE_DEPTH: usize = 8;

/// The notices not yet read.
static NOTICES: Channel<CriticalSectionRawMutex, HostNotice, NOTICE_DEPTH> = Channel::new();

/// Queue `notice`; dropped when the queue is full.
pub(crate) fn notify(notice: HostNotice) {
    let _ = NOTICES.try_send(notice);
}

/// The next notice, oldest first. Lossy: a full queue drops the newest.
pub fn try_next_notice() -> Option<HostNotice> {
    NOTICES.try_receive().ok()
}

/// The sample rate the UAC host asks hosted audio devices for: the codec's 44.1 kHz unless
/// [`set_uac_sample_rate`] chose another. A device that cannot take it runs at its own rate
/// and the class driver's resampler converts.
#[cfg(feature = "usb-host-uac")]
static UAC_SAMPLE_RATE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(44_100);

/// Choose the rate the UAC host streams at, for devices bound from now on. Set it to the
/// device's rate (48 kHz, say) when the SCUX converts to the codec's rate downstream, so the
/// class driver only trims clock drift.
#[cfg(feature = "usb-host-uac")]
pub fn set_uac_sample_rate(hz: u32) {
    UAC_SAMPLE_RATE.store(hz, core::sync::atomic::Ordering::Relaxed);
}

/// The rate the UAC host streams at (see [`set_uac_sample_rate`]).
#[cfg(feature = "usb-host-uac")]
pub fn uac_sample_rate() -> u32 {
    UAC_SAMPLE_RATE.load(core::sync::atomic::Ordering::Relaxed)
}

/// Whether the configuration descriptor `config` (the whole chain, as read from the device)
/// declares a hub interface (class 0x09).
pub fn has_hub_interface(config: &[u8]) -> bool {
    const INTERFACE: u8 = 4;
    const HUB_CLASS: u8 = 9;
    let mut rest = config;
    // Each descriptor starts with bLength and bDescriptorType; stop at a zero or overrunning
    // length rather than looping on it or reading past the end.
    while let [len, kind, ..] = *rest {
        let len = len as usize;
        if len < 2 || len > rest.len() {
            return false;
        }
        if kind == INTERFACE && len >= 6 && rest[5] == HUB_CLASS {
            return true;
        }
        rest = &rest[len..];
    }
    false
}

/// Samples in the Overbridge receive ring: 512 frames at 42 channels (a Digitakt II), more
/// at fewer (2730 at a Digitakt's 12). 84 KB.
#[cfg(feature = "usb-host-overbridge")]
pub const OVERBRIDGE_RX_SAMPLES: usize = 42 * 512;
/// Samples in the Overbridge send ring: 512 frames at 8 channels. 16 KB.
#[cfg(feature = "usb-host-overbridge")]
pub const OVERBRIDGE_TX_SAMPLES: usize = 8 * 512;

/// The app's view of a hosted Overbridge device.
#[cfg(feature = "usb-host-overbridge")]
pub type OverbridgeStems =
    usb_classes::overbridge::stems::OverbridgeHandle<OVERBRIDGE_RX_SAMPLES, OVERBRIDGE_TX_SAMPLES>;

#[cfg(feature = "usb-host-overbridge")]
static OVERBRIDGE: OverbridgeStems = OverbridgeStems::new();

/// The hosted Overbridge device's stems: [`info`](OverbridgeStems::info) is `None` until one
/// is connected.
#[cfg(feature = "usb-host-overbridge")]
pub fn overbridge() -> &'static OverbridgeStems {
    &OVERBRIDGE
}

/// Which audio class driver binds a root-port device. Change it any time; with a
/// device attached the supervisor re-binds it.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostAudioMode {
    /// Overbridge when the device matches it, UAC otherwise.
    #[default]
    Auto = 0,
    /// Only UAC.
    Uac = 1,
    /// Only Overbridge.
    Overbridge = 2,
    /// No audio driver; MIDI still binds.
    Off = 3,
}

/// An audio class driver the supervisor can bind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioDriver {
    Uac,
    Overbridge,
}

static HOST_AUDIO_MODE: core::sync::atomic::AtomicU8 =
    core::sync::atomic::AtomicU8::new(HostAudioMode::Auto as u8);

/// Set the host audio mode. With a device attached, it is re-bound under the new mode.
pub fn set_host_audio_mode(mode: HostAudioMode) {
    if HOST_AUDIO_MODE.swap(mode as u8, core::sync::atomic::Ordering::AcqRel) != mode as u8 {
        #[cfg(target_os = "none")]
        runtime::MODE_CHANGED.signal(());
    }
}

/// The current host audio mode.
pub fn host_audio_mode() -> HostAudioMode {
    match HOST_AUDIO_MODE.load(core::sync::atomic::Ordering::Acquire) {
        1 => HostAudioMode::Uac,
        2 => HostAudioMode::Overbridge,
        3 => HostAudioMode::Off,
        _ => HostAudioMode::Auto,
    }
}

/// Elektron's USB vendor ID, which Auto offers to Overbridge first. Spelled out here because
/// the policy is compiled without the Overbridge class too; a test checks it matches
/// `usb_classes::overbridge::proto::VID_ELEKTRON`.
pub const ELEKTRON_VID: u16 = 0x1935;

/// The audio drivers to try for a device with vendor ID `vid` under `mode`, in order, before
/// the build's features filter them ([`compiled`]).
pub fn audio_drivers(mode: HostAudioMode, vid: u16) -> &'static [AudioDriver] {
    match mode {
        HostAudioMode::Auto if vid == ELEKTRON_VID => &[AudioDriver::Overbridge, AudioDriver::Uac],
        HostAudioMode::Auto | HostAudioMode::Uac => &[AudioDriver::Uac],
        HostAudioMode::Overbridge => &[AudioDriver::Overbridge],
        HostAudioMode::Off => &[],
    }
}

/// Whether this build includes `d`.
pub fn compiled(d: AudioDriver) -> bool {
    match d {
        AudioDriver::Uac => cfg!(feature = "usb-host-uac"),
        AudioDriver::Overbridge => cfg!(feature = "usb-host-overbridge"),
    }
}

/// Counts audio binds, so an app can tell the device or driver changed between two reads.
static HOST_AUDIO_CONNECTION: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The bound audio driver's input, for an app built once to follow a mode change live.
#[cfg(target_os = "none")]
pub enum HostAudio {
    None,
    #[cfg(feature = "usb-host-uac")]
    Uac(UacInput),
    #[cfg(feature = "usb-host-overbridge")]
    Overbridge(&'static OverbridgeStems),
}

/// A bound UAC device: interleaved `f32` at the engine rate (its resamplers convert).
#[cfg(all(target_os = "none", feature = "usb-host-uac"))]
pub struct UacInput;

#[cfg(all(target_os = "none", feature = "usb-host-uac"))]
impl UacInput {
    pub fn channels(&self) -> u8 {
        usb_classes::host::uac::shared::capture_channels()
    }
    pub fn read(&self, out: &mut [f32]) -> usize {
        usb_classes::host::uac::shared::capture_read(out)
    }
    pub fn playback_channels(&self) -> u8 {
        usb_classes::host::uac::shared::playback_channels()
    }
    pub fn write(&self, samples: &[f32]) -> usize {
        usb_classes::host::uac::shared::playback_write(samples)
    }
}

/// Whichever audio driver is bound now.
#[cfg(target_os = "none")]
pub fn host_audio() -> HostAudio {
    #[cfg(feature = "usb-host-overbridge")]
    if overbridge().info().is_some() {
        return HostAudio::Overbridge(overbridge());
    }
    #[cfg(feature = "usb-host-uac")]
    if usb_classes::host::uac::shared::capture_channels() > 0
        || usb_classes::host::uac::shared::playback_channels() > 0
    {
        return HostAudio::Uac(UacInput);
    }
    HostAudio::None
}

/// Bumped on every audio bind.
pub fn host_audio_connection() -> u32 {
    HOST_AUDIO_CONNECTION.load(core::sync::atomic::Ordering::Acquire)
}

#[cfg(target_os = "none")]
mod runtime {
    use core::sync::atomic::{AtomicU16, Ordering};

    use embassy_executor::Spawner;
    use embassy_futures::select::{Either, select};
    use embassy_usb_driver::host::DeviceEvent;
    use embassy_usb_host::class::hub::{HubEvent, HubHandler};
    use embassy_usb_host::descriptor::ConfigurationDescriptor;
    use embassy_usb_host::handler::{BusRoute, HandlerEvent};
    use embassy_usb_host::{BusHandle, BusState, bus};
    use log::{error, info, warn};
    use rza1_hal::usb::{Rusb1Allocator, Rusb1HostDriver};

    use super::{
        DeviceId, HostNotice, MAX_MIDI_DEVICES, MIDI_TX, MidiDeviceInfo, deliver_received,
        device_name, notify, registered, registry_clear, registry_set,
    };
    use usb_classes::host::midi::{MidiHost, find_midi_interface};
    use usb_classes::host::strings::DeviceStrings;

    /// Raised by [`super::set_host_audio_mode`]; the supervisor re-binds an attached device.
    pub(super) static MODE_CHANGED: embassy_sync::signal::Signal<
        embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
        (),
    > = embassy_sync::signal::Signal::new();

    type StopSignal = embassy_sync::signal::Signal<
        embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
        (),
    >;
    /// Stops the root-port device's MIDI task, so the device can be re-bound.
    static ROOT_MIDI_STOP: StopSignal = StopSignal::new();
    /// Stops the root-port device's audio task.
    #[cfg(any(feature = "usb-host-uac", feature = "usb-host-overbridge"))]
    static ROOT_AUDIO_STOP: StopSignal = StopSignal::new();

    /// Stops the hub task, when the supervisor shuts down.
    static HUB_STOP: StopSignal = StopSignal::new();

    /// Every device task still running (each device's MIDI and audio tasks, a hub's own task and its devices'),
    /// counted from its spawn: each is handed a [`super::LiveTask`] guard. The supervisor waits for them to exit (and
    /// drop their pipes) before it resets the port to re-bind, or shuts down.
    static DEVICE_TASKS: super::LiveTasks = super::LiveTasks::new();

    /// Resolves once `stop` is signalled; never, for a task nothing stops (a hub's device).
    async fn stopped(stop: Option<&'static StopSignal>) {
        match stop {
            Some(s) => s.wait().await,
            None => core::future::pending().await,
        }
    }

    /// Resolves once the bus reports device `id` gone ([`super::device_gone`]). A report for an
    /// earlier device in the slot is passed over.
    async fn gone(id: DeviceId) {
        let Some(i) = id.index() else {
            return;
        };
        while super::GONE[i].wait().await != id.generation() {}
    }

    /// Resolves once device `id`'s task must end: `stop` is signalled, or the device is gone.
    async fn ended(stop: Option<&'static StopSignal>, id: DeviceId) {
        let _ = select(stopped(stop), gone(id)).await;
    }

    /// Log, once, that the host audio mode names a driver this build leaves out.
    fn warn_once_missing(mode: super::HostAudioMode) {
        static WARNED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            warn!(
                "usb_host: host audio mode {:?} needs a driver this build doesn't include",
                mode
            );
        }
    }

    /// The allocator the class drivers are actually parameterised by.
    ///
    /// `BusHandle` implements `UsbHostAllocator` by forwarding to the inner
    /// `Rusb1Allocator`, and it is what `bus()` hands back — so this, not
    /// `Rusb1Allocator`, is the type that flows into the class drivers.
    type HostAlloc = BusHandle<'static, Rusb1Allocator>;

    /// Pause before retrying a device whose enumeration failed.
    const ENUMERATION_RETRY_MS: u64 = 500;

    /// Maximum hub ports serviced.
    ///
    /// The RUSB1 `DEVADDn.HUBPORT` field is 3 bits (TRM §28.3), so a device can
    /// only be addressed on hub ports 1-7.
    const MAX_HUB_PORTS: usize = 7;

    /// Monotonic [`DeviceId`] generation counter.
    ///
    /// Shared between the supervisor and every hub task: both key ids by USB
    /// address, and an address freed by one can be reissued to the other, so a
    /// per-task counter could mint colliding ids for different devices.
    static GENERATION: AtomicU16 = AtomicU16::new(0);

    /// Next generation for a freshly bound device; never 0, so an app can keep 0 for "none".
    fn next_generation() -> u16 {
        loop {
            let g = GENERATION.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            if g != 0 {
                return g;
            }
        }
    }

    /// Why [`bind_midi`] claimed nothing.
    enum Refused {
        /// No usable MIDI interface, or its pipes could not be had.
        Unsupported,
        /// Every MIDI device task is taken.
        TooMany,
    }

    /// An enumerated MIDI device's details: its IDs, its name and its cables' names, read over its
    /// control pipe (a string the device lacks, or whose request fails, reads empty).
    async fn identify(
        handle: &HostAlloc,
        dev_info: &embassy_usb_host::handler::EnumerationInfo,
        id: DeviceId,
        cables: usb_classes::host::midi::MidiCables,
    ) -> MidiDeviceInfo {
        let d = &dev_info.device_desc;
        let mut info = MidiDeviceInfo {
            id,
            vendor_id: d.vendor_id,
            product_id: d.product_id,
            name: heapless::String::new(),
            cables,
            cable_names: Default::default(),
        };
        let max_packet0 = u16::from(d.max_packet_size0).min(dev_info.speed().max_packet_size());
        let Some(mut strings) = DeviceStrings::open(
            handle,
            dev_info.device_address,
            max_packet0,
            dev_info.split(),
        )
        .await
        else {
            warn!("usb_host: no control pipe to read device {:?}'s names", id);
            return info;
        };
        let product: heapless::String<{ super::NAME_LEN }> = strings.read(d.product).await;
        let manufacturer: heapless::String<{ super::NAME_LEN }> =
            strings.read(d.manufacturer).await;
        info.name = device_name(&product, &manufacturer);
        for cable in 0..cables.name_index.len() {
            let index = cables.name_index[cable];
            // Cables sharing a string read it once.
            info.cable_names[cable] =
                match cables.name_index[..cable].iter().position(|&i| i == index) {
                    Some(earlier) => info.cable_names[earlier].clone(),
                    None => strings.read(index).await,
                };
        }
        info
    }

    /// Bind an enumerated device's MIDI interface and spawn its task.
    ///
    /// On `Err` the caller owns freeing the address; [`Refused::TooMany`] has already been
    /// noticed.
    async fn bind_midi(
        handle: &HostAlloc,
        spawner: Spawner,
        dev_info: &embassy_usb_host::handler::EnumerationInfo,
        cfg: &ConfigurationDescriptor<'_>,
        stop: Option<&'static StopSignal>,
    ) -> Result<(), Refused> {
        let addr = dev_info.device_address;
        let id = DeviceId::new(addr, next_generation());
        let Some(iface) = find_midi_interface(cfg) else {
            return Err(Refused::Unsupported);
        };
        // Read before the MIDI pipes are claimed, so the control pipe is the device's only one. A
        // device that then finds the task pool full ([`Refused::TooMany`]) was read for nothing:
        // the pool can't be asked first, and the reads are bounded (`DeviceStrings`).
        let info = identify(handle, dev_info, id, iface.cables).await;

        match MidiHost::try_register(handle, addr, dev_info.split(), cfg) {
            Ok(host) => {
                info!(
                    "usb_host: MIDI device VID={:04x} PID={:04x} addr={}",
                    dev_info.device_desc.vendor_id, dev_info.device_desc.product_id, addr
                );
                // In embassy-executor 0.10 the task fn returns the token as a
                // Result (pool exhaustion), while `Spawner::spawn` returns ().
                // Reaching the Err arm means more devices than MAX_MIDI_DEVICES.
                match midi_device_task(DEVICE_TASKS.enter(), host, info, stop) {
                    Ok(token) => {
                        spawner.spawn(token);
                        Ok(())
                    }
                    Err(_) => {
                        error!("usb_host: no free device task slot");
                        notify(HostNotice::TooMany);
                        Err(Refused::TooMany)
                    }
                }
            }
            Err(e) => {
                // The caller frees the address, so an unsupported device does
                // not consume one of the scarce device slots.
                warn!("usb_host: unsupported device: {:?}", e);
                Err(Refused::Unsupported)
            }
        }
    }

    /// Bind an enumerated device's UAC2 capture interface and spawn its task.
    ///
    /// Returns `true` if the device was claimed. On `false` the caller owns
    /// freeing the address. Mirrors [`bind_midi`]: registration is synchronous
    /// (via `block_on`) because `try_register`'s control transfers are short
    /// and the supervisor is already the enumeration owner.
    #[cfg(feature = "usb-host-uac")]
    fn bind_uac(
        handle: &HostAlloc,
        spawner: Spawner,
        dev_info: &embassy_usb_host::handler::EnumerationInfo,
        cfg: &ConfigurationDescriptor<'_>,
    ) -> bool {
        use usb_classes::host::uac::Uac;

        let addr = dev_info.device_address;
        match embassy_futures::block_on(Uac::try_register(
            handle,
            addr,
            dev_info.split(),
            cfg,
            super::uac_sample_rate(),
        )) {
            Ok(host) => {
                info!(
                    "usb_host: UAC capture device VID={:04x} PID={:04x} addr={} channels={}",
                    dev_info.device_desc.vendor_id,
                    dev_info.device_desc.product_id,
                    addr,
                    host.channels()
                );
                // Capture the channel count before `host` moves into the
                // task, and only call `shared::begin` once the spawn actually
                // succeeds. If a second concurrent UAC device hits a full task
                // pool, `begin` must not run: it resets the shared ring and
                // overwrites `channels`, corrupting the state of the first
                // device, which is still streaming.
                let ch = host.channels();
                let play_ch = host.playback_channels();
                match uac_capture_task(DEVICE_TASKS.enter(), host) {
                    Ok(token) => {
                        spawner.spawn(token);
                        usb_classes::host::uac::shared::begin(ch);
                        super::HOST_AUDIO_CONNECTION
                            .fetch_add(1, core::sync::atomic::Ordering::Release);
                        if play_ch > 0 {
                            usb_classes::host::uac::shared::playback_begin(play_ch);
                        }
                        true
                    }
                    Err(_) => {
                        error!("usb_host: could not spawn UAC capture task");
                        false
                    }
                }
            }
            Err(e) => {
                warn!("usb_host: unsupported UAC device: {:?}", e);
                false
            }
        }
    }

    /// Services one hosted UAC2 capture device until it errors or detaches.
    ///
    /// Owns the pipes, so they drop — and the hardware pipes free — the moment
    /// this exits. Publishes decoded frames into [`usb_classes::host::uac::shared`], the
    /// cross-task bridge the engine drains via `capture_read`.
    #[cfg(feature = "usb-host-uac")]
    #[embassy_executor::task]
    async fn uac_capture_task(
        _live: super::LiveTask,
        mut host: usb_classes::host::uac::Uac<'static, HostAlloc>,
    ) {
        // BadResponse is the HAL's detach signal AND a transient iso-fault signal.
        // Absorb transient faults; treat only sustained failure as a real detach.
        // 24 consecutive microframe failures ~= 3 ms of no data, far beyond any
        // single-packet glitch but a prompt exit on a real unplug.
        const DETACH_THRESHOLD: u32 = 24;
        let mut consecutive_errs: u32 = 0;
        loop {
            let Either::First(result) =
                select(host.pump_once_shared(), ROOT_AUDIO_STOP.wait()).await
            else {
                break;
            };
            match result {
                Ok(()) => consecutive_errs = 0,
                Err(_) => {
                    consecutive_errs += 1;
                    if consecutive_errs >= DETACH_THRESHOLD {
                        break;
                    }
                }
            }
        }
        usb_classes::host::uac::shared::end();
        usb_classes::host::uac::shared::playback_end();
        // `host` drops here → pipes drop → address reclaimed.
    }

    /// Bind an Elektron device's Overbridge interfaces and spawn its stream task. `false` when
    /// it doesn't match (an Elektron box in Audio/MIDI mode) or setup fails twice.
    #[cfg(feature = "usb-host-overbridge")]
    async fn bind_overbridge(
        handle: &HostAlloc,
        spawner: Spawner,
        dev_info: &embassy_usb_host::handler::EnumerationInfo,
        cfg: &ConfigurationDescriptor<'_>,
    ) -> bool {
        use usb_classes::host::overbridge::{OverbridgeError, OverbridgeHost};
        let d = &dev_info.device_desc;
        let register = || {
            OverbridgeHost::try_register(
                handle,
                dev_info.device_address,
                dev_info.split(),
                d.vendor_id,
                d.product_id,
                cfg,
            )
        };
        // A failed SET_INTERFACE is retried once after 100 ms. Awaited, not
        // `block_on`, so the rest of the firmware keeps running meanwhile.
        let host = match register().await {
            Err(OverbridgeError::SetupFailed(e)) => {
                warn!("usb_host: overbridge setup failed ({:?}); retrying", e);
                embassy_time::Timer::after_millis(100).await;
                register().await
            }
            r => r,
        };
        let mut host = match host {
            Ok(h) => h,
            Err(OverbridgeError::NotOverbridge) => return false,
            Err(e) => {
                warn!("usb_host: overbridge device not bound: {:?}", e);
                return false;
            }
        };
        if let Err(e) = host.limit_out_packet(OVERBRIDGE_OUT_PACKET) {
            warn!("usb_host: overbridge device not bound: {:?}", e);
            return false;
        }
        let m = *host.matched();
        if super::overbridge()
            .begin(m.info(), m.ch_from, m.ch_to)
            .is_err()
        {
            warn!(
                "usb_host: overbridge {} has more channels than the handle holds",
                m.name
            );
            return false;
        }
        match overbridge_task(DEVICE_TASKS.enter(), host) {
            Ok(token) => {
                spawner.spawn(token);
                super::HOST_AUDIO_CONNECTION.fetch_add(1, core::sync::atomic::Ordering::Release);
                true
            }
            Err(_) => {
                super::overbridge().end();
                error!("usb_host: could not spawn the overbridge task");
                false
            }
        }
    }

    /// Streams one Overbridge device until it detaches or keeps failing: a transport error
    /// restarts the stream, and the third within 10 s ends it.
    #[cfg(feature = "usb-host-overbridge")]
    #[embassy_executor::task]
    async fn overbridge_task(
        _live: super::LiveTask,
        mut host: usb_classes::host::overbridge::OverbridgeHost<'static, HostAlloc>,
    ) {
        use embassy_time::{Duration, Instant, Timer};
        const WINDOW: Duration = Duration::from_secs(10);
        let mut failures: heapless::Deque<Instant, 3> = heapless::Deque::new();
        use usb_classes::host::overbridge::OverbridgeError;
        let stems = super::overbridge();
        // Prime the OUT stream here, not in the supervisor: a device that holds off OUT until
        // it streams IN would otherwise stall enumeration.
        match select(host.start(), ROOT_AUDIO_STOP.wait()).await {
            Either::First(Ok(())) => {}
            Either::First(Err(e)) => {
                warn!("usb_host: overbridge stream did not start: {:?}", e);
                stems.end();
                return;
            }
            // Stopped for a re-bind before the stream started.
            Either::Second(()) => {
                stems.end();
                return;
            }
        }
        loop {
            let e = match select(stream_overbridge(&mut host, stems), ROOT_AUDIO_STOP.wait()).await
            {
                Either::First(e) => e,
                Either::Second(()) => break,
            };
            let now = Instant::now();
            while failures
                .front()
                .is_some_and(|t| now.duration_since(*t) > WINDOW)
            {
                failures.pop_front();
            }
            if failures.is_full() {
                failures.pop_front();
            }
            let _ = failures.push_back(now);
            warn!(
                "usb_host: overbridge stream error {:?} ({} in 10 s)",
                e,
                failures.len()
            );
            if failures.len() >= 3 {
                break;
            }
            // Re-run setup; a failed SET_INTERFACE is retried once after 100 ms.
            // Raced against a re-bind's stop, so the supervisor never waits on it.
            let restart = async {
                match host.restart().await {
                    Err(OverbridgeError::SetupFailed(_)) => {
                        Timer::after_millis(100).await;
                        host.restart().await
                    }
                    r => r,
                }
            };
            match select(restart, ROOT_AUDIO_STOP.wait()).await {
                Either::First(Ok(())) => {}
                Either::First(Err(_)) | Either::Second(()) => break,
            }
        }
        info!("usb_host: overbridge stream ended");
        stems.end();
    }

    /// The largest OUT packet the RZ/A1L sends whole to an Overbridge device. Its OUT endpoint
    /// is a high-speed interrupt endpoint, which the HAL carries on an interrupt pipe (a bulk
    /// pipe would PING, which the device doesn't answer), and those stop at 64 bytes. A
    /// Digitakt's 88-byte block doesn't fit, and split across two packets it locked the
    /// Digitakt up (it takes every packet as a block of its own), so OUT blocks carry 4 frames
    /// in 64 bytes instead.
    #[cfg(feature = "usb-host-overbridge")]
    const OVERBRIDGE_OUT_PACKET: usize = 64;

    /// Blocks received per block sent. A 64-byte block is one packet a microframe, so OUT keeps
    /// up with the device's block every ~146 µs; it carries 4 of the 7 frames, which the device
    /// takes as host traffic. Audio to the device runs short.
    #[cfg(feature = "usb-host-overbridge")]
    const OVERBRIDGE_OUT_EVERY: u32 = 1;

    /// Receive every block, and send one per [`OVERBRIDGE_OUT_EVERY`] received, until a
    /// transfer fails.
    #[cfg(feature = "usb-host-overbridge")]
    async fn stream_overbridge(
        host: &mut usb_classes::host::overbridge::OverbridgeHost<'static, HostAlloc>,
        stems: &'static super::OverbridgeStems,
    ) -> usb_classes::host::overbridge::OverbridgeError {
        use core::cell::Cell;
        use embassy_sync::blocking_mutex::raw::NoopRawMutex;
        use embassy_sync::signal::Signal;
        use embassy_time::Instant;

        let received = Cell::new(0u32);
        let due = Signal::<NoopRawMutex, ()>::new();
        let (rx, tx) = host.split();
        let receive = async {
            loop {
                if let Err(e) = rx.receive_once(stems, Instant::now().as_micros()).await {
                    return e;
                }
                received.set(received.get() + 1);
                if received.get() >= OVERBRIDGE_OUT_EVERY {
                    due.signal(());
                }
            }
        };
        // A send that falls behind skips blocks rather than queueing them.
        let send = async {
            loop {
                due.wait().await;
                received.set(0);
                if let Err(e) = tx.send_once(stems).await {
                    return e;
                }
            }
        };
        match select(receive, send).await {
            Either::First(e) | Either::Second(e) => e,
        }
    }

    /// Bytes read of a device's whole configuration descriptor. Audio interfaces carry long
    /// ones (alternate settings, clock and terminal units): a USB-C UAC2 interface on hardware
    /// had 554 bytes, past the 512 this used to be, and failed enumeration.
    const CONFIG_DESC_BUF: usize = 2048;

    /// Owns a hub: services port changes and enumerates devices behind it.
    ///
    /// Enumeration lives here rather than in the supervisor because
    /// [`HubHandler::enumerate_port`] needs `&mut HubHandler`. It also performs
    /// the port reset, the USB 2.0 §7.1.7.5 delay, and computes the correct
    /// `BusRoute`/`SplitInfo` (including parent-hub TT handling) — none of that
    /// is hand-rolled here.
    #[embassy_executor::task]
    async fn hub_task(
        _live: super::LiveTask,
        mut hub: HubHandler<'static, Rusb1Allocator, MAX_HUB_PORTS>,
        handle: HostAlloc,
        spawner: Spawner,
    ) {
        let mut config_buf = [0u8; CONFIG_DESC_BUF];

        loop {
            let Either::First(event) = select(hub.wait_for_event(), HUB_STOP.wait()).await else {
                info!("usb_host: hub task stopped");
                return;
            };
            let event = match event {
                Ok(HandlerEvent::HandlerEvent(e)) => e,
                Ok(HandlerEvent::NoChange) => continue,
                Ok(HandlerEvent::HandlerDisconnected) => {
                    info!("usb_host: hub disconnected");
                    return;
                }
                Err(e) => {
                    error!("usb_host: hub error: {:?}", e);
                    return;
                }
            };

            match event {
                HubEvent::DeviceDetected { port, speed } => {
                    info!("usb_host: hub port {} attached ({:?})", port, speed);
                    notify(HostNotice::Connected);
                    let (dev_info, _) = match hub.enumerate_port(&mut config_buf, port, speed).await
                    {
                        Ok(v) => v,
                        Err(e) => {
                            error!("usb_host: hub port {} enumeration failed: {:?}", port, e);
                            continue;
                        }
                    };
                    let addr = dev_info.device_address;

                    let bound = match ConfigurationDescriptor::try_from_slice(&config_buf) {
                        Ok(cfg) => bind_midi(&handle, spawner, &dev_info, &cfg, None).await,
                        Err(e) => {
                            error!("usb_host: hub port {} bad descriptor: {:?}", port, e);
                            Err(Refused::Unsupported)
                        }
                    };
                    match bound {
                        Ok(()) => {}
                        Err(refused) => {
                            if matches!(refused, Refused::Unsupported) {
                                notify(HostNotice::NotRecognised);
                            }
                            handle.free_address(addr);
                        }
                    }
                }
                HubEvent::DeviceRemoved { address, port } => {
                    info!("usb_host: hub port {} detached", port);
                    // The device task exits on its next failed read, dropping
                    // its pipes. Only the address needs reclaiming here.
                    if let Some(a) = address {
                        // A device task waiting on nothing that fails (a sink-only device's) ends
                        // on this, and the device leaves the registry now.
                        super::device_gone(a.get());
                        handle.free_address(a.get());
                    }
                }
            }
        }
    }

    /// Services one hosted MIDI device until it errors or detaches.
    ///
    /// Owns the pipes, so they drop — and the hardware pipes free — the moment
    /// this exits. That is the whole detach cleanup path.
    ///
    /// Reads and writes are serviced together via `select`: the device's TX
    /// channel is the only route to its OUT endpoint, since `MidiHost` lives
    /// here and cannot be shared.
    /// Held by a MIDI device task for its lifetime: the device is in the registry while it runs.
    struct Present(DeviceId);

    impl Present {
        fn enter(info: MidiDeviceInfo) -> Self {
            let id = info.id;
            info!(
                "usb_host: MIDI device {:?} \"{}\": {} cable(s) from it, {} to it",
                id, info.name, info.cables.from_device, info.cables.to_device
            );
            registry_set(info);
            Present(id)
        }
    }

    impl Drop for Present {
        fn drop(&mut self) {
            registry_clear(self.0);
        }
    }

    #[embassy_executor::task(pool_size = MAX_MIDI_DEVICES)]
    async fn midi_device_task(
        _live: super::LiveTask,
        mut host: MidiHost<'static, HostAlloc>,
        info: MidiDeviceInfo,
        stop: Option<&'static StopSignal>,
    ) {
        let id = info.id;
        let _present = Present::enter(info);
        let Some(tx) = id.index().map(|i| &MIDI_TX[i]) else {
            return;
        };
        let mut packets = [[0u8; 4]; 16];

        loop {
            if !host.can_receive() {
                // Sink-only device (a synth): only ever send.
                let Either::First(p) = select(tx.receive(), ended(stop, id)).await else {
                    return;
                };
                if !registered(id) {
                    // Queued for whatever holds the address now: never this device's to send.
                    return;
                }
                match select(host.write(&[p]), ended(stop, id)).await {
                    Either::First(Err(e)) => {
                        warn!("usb_host: device {:?} write error: {:?}", id, e)
                    }
                    Either::First(Ok(())) => {}
                    Either::Second(()) => return,
                }
                continue;
            }

            let event = match select(
                select(host.read(&mut packets), tx.receive()),
                ended(stop, id),
            )
            .await
            {
                Either::First(event) => event,
                Either::Second(()) => {
                    info!("usb_host: device {:?} stopped for a re-bind", id);
                    return;
                }
            };
            match event {
                Either::First(Ok(n)) => {
                    // Stamped as the read completes. Dropped rather than blocking when the
                    // reader falls behind: a stalled consumer must not stall USB.
                    let stamp = embassy_time::Instant::now().as_ticks() as u32;
                    deliver_received(id, &packets[..n], stamp);
                }
                Either::First(Err(e)) => {
                    info!("usb_host: device {:?} read ended: {:?}", id, e);
                    return;
                }
                Either::Second(_) if !registered(id) => {
                    // Queued for whatever holds the address now: never this device's to send.
                    return;
                }
                Either::Second(p) => {
                    let Either::First(written) = select(host.write(&[p]), ended(stop, id)).await
                    else {
                        return;
                    };
                    if let Err(e) = written {
                        // A send error is normal when a device attaches or
                        // detaches from a hub mid-traffic — the C
                        // firmware logs and continues rather than dropping the
                        // device (midi_engine.cpp:128-135). Do the same.
                        warn!("usb_host: device {:?} write error: {:?}", id, e);
                    }
                }
            }
        }
    }

    /// Owns the bus: waits for attach, enumerates, binds a class driver.
    ///
    /// Spawn this instead of a bare enumerate-and-log task when the port is in
    /// host mode. The `driver` must have been initialised via
    /// [`rza1_hal::usb::init_host_mode`], whose binding serves host mode.
    ///
    /// Before its first root-port connection it can be stopped ([`super::SupervisorStop::request`]):
    /// it stops the controller (interrupts masked, SOF off, the port back in function mode) and
    /// returns, dropping the driver, so the port can serve another role (a board falling back to
    /// device mode when nothing attached). From its first connection on that request is ignored,
    /// and it reports so. A shutdown ([`super::SupervisorStop::shut_down`]) is honoured at any
    /// time: every device's task ends as if it were unplugged, then the controller stops and the
    /// supervisor returns. Once [`super::SupervisorStop::ended`] resolves it may be spawned again.
    #[embassy_executor::task]
    pub async fn usb_host_supervisor(
        driver: Rusb1HostDriver<'static>,
        spawner: Spawner,
        stop: &'static super::SupervisorStop,
    ) {
        stop.arm();
        static BUS_STATE: BusState = BusState::new();
        // A run starts with every address free: the last run's devices went with it.
        for addr in 1..=127 {
            BUS_STATE.free_address(addr);
        }
        // The rings isochronous IN pipes (UAC capture) receive into.
        static mut ISO_IN_BUFFERS: rza1_hal::usb::host::IsoInBuffers =
            rza1_hal::usb::host::IsoInBuffers::new();
        // SAFETY: one run at a time (the executor holds one instance of this task), and a run lends
        // them only after the last one returned: its driver, the only holder of the last lend, and
        // every pipe that used them were dropped by then.
        driver.lend_iso_in_buffers(unsafe { &mut *core::ptr::addr_of_mut!(ISO_IN_BUFFERS) });
        let (mut controller, handle) = bus(driver, &BUS_STATE);
        let mut config_buf = [0u8; CONFIG_DESC_BUF];

        let serve = async {
            let mut rebind: Option<embassy_usb_driver::Speed> = None;
            // Until the first connection the supervisor can be stopped.
            let mut first = true;
            // The last enumeration failed: the device found again is the same one, not a new attach.
            let mut retrying = false;
            loop {
                let speed = match rebind.take() {
                    Some(s) => s,
                    None if first => {
                        match select(controller.wait_for_connection(), stop.requested_wait()).await
                        {
                            Either::First(s) => s,
                            Either::Second(()) => {
                                controller.controller_mut().stop().await;
                                info!("usb_host: supervisor stopped");
                                stop.report(super::StopOutcome::Stopped);
                                return;
                            }
                        }
                    }
                    None => controller.wait_for_connection().await,
                };
                if first {
                    first = false;
                    stop.report(super::StopOutcome::HostKept);
                }
                if !core::mem::take(&mut retrying) {
                    notify(HostNotice::Connected);
                }
                info!("usb_host: device connected ({:?})", speed);

                let (dev_info, _) = match handle
                    .enumerate(BusRoute::Direct(speed), &mut config_buf)
                    .await
                {
                    Ok(v) => v,
                    Err(e) => {
                        error!("usb_host: enumeration failed: {:?}", e);
                        retrying = true;
                        // The device stays on the line and is found again at once; pace
                        // the retries so one that cannot enumerate is not reset in a
                        // tight loop.
                        embassy_time::Timer::after_millis(ENUMERATION_RETRY_MS).await;
                        continue;
                    }
                };
                let addr = dev_info.device_address;

                // Only a device declaring a hub interface goes to the hub driver:
                // HubHandler re-reads the configuration into its own fixed buffer
                // before it checks the class, so a device with a long configuration
                // (an audio interface's, 554 bytes on hardware) fails there with
                // InsufficientMemory instead of reaching the class matchers.
                let is_hub = super::has_hub_interface(&config_buf);
                let bound = if is_hub {
                    match HubHandler::<Rusb1Allocator, MAX_HUB_PORTS>::try_register(
                        &handle, &dev_info,
                    )
                    .await
                    {
                        Ok(hub) => {
                            info!("usb_host: hub at addr={}", addr);
                            notify(HostNotice::HubAttached);
                            // `BusHandle` is Clone (allocator + &'static BusState), so
                            // handing the hub task its own clone is cheap.
                            match hub_task(DEVICE_TASKS.enter(), hub, handle.clone(), spawner) {
                                Ok(token) => {
                                    spawner.spawn(token);
                                    true
                                }
                                Err(_) => {
                                    error!("usb_host: could not spawn hub task");
                                    notify(HostNotice::NotRecognised);
                                    false
                                }
                            }
                        }
                        Err(e) => {
                            error!("usb_host: hub register failed: {:?}", e);
                            notify(HostNotice::NotRecognised);
                            false
                        }
                    }
                } else {
                    // A composite device (an audio interface with MIDI, the Digitakt
                    // in AUDIO/MIDI mode) gets both drivers: MIDI claims its bulk
                    // pipes, UAC its isochronous ones, and the address stays claimed
                    // until detach.
                    match ConfigurationDescriptor::try_from_slice(&config_buf) {
                        Ok(cfg) => {
                            // From here a mode change re-binds this device: one made while it binds is
                            // caught by the wait below, not lost.
                            MODE_CHANGED.reset();
                            let midi =
                                bind_midi(&handle, spawner, &dev_info, &cfg, Some(&ROOT_MIDI_STOP))
                                    .await;
                            let mode = super::host_audio_mode();
                            let vid = dev_info.device_desc.vendor_id;
                            let mut audio = false;
                            for d in super::audio_drivers(mode, vid) {
                                if !super::compiled(*d) {
                                    warn_once_missing(mode);
                                    continue;
                                }
                                audio = match d {
                                    #[cfg(feature = "usb-host-overbridge")]
                                    super::AudioDriver::Overbridge => {
                                        bind_overbridge(&handle, spawner, &dev_info, &cfg).await
                                    }
                                    #[cfg(feature = "usb-host-uac")]
                                    super::AudioDriver::Uac => {
                                        bind_uac(&handle, spawner, &dev_info, &cfg)
                                    }
                                    #[allow(unreachable_patterns)]
                                    _ => false,
                                };
                                if audio {
                                    break;
                                }
                            }
                            if !audio && matches!(midi, Err(Refused::Unsupported)) {
                                notify(HostNotice::NotRecognised);
                            }
                            midi.is_ok() || audio
                        }
                        Err(e) => {
                            error!("usb_host: bad config descriptor: {:?}", e);
                            notify(HostNotice::NotRecognised);
                            false
                        }
                    }
                };

                if !bound {
                    handle.free_address(addr);
                    continue;
                }

                // Wait for detach before accepting another root-port device (a hub reaches here
                // too, so unplugging one is noticed), or for a host audio mode change, which
                // re-binds a non-hub device through a port reset.
                loop {
                    match select(controller.wait_for_device_event(), MODE_CHANGED.wait()).await {
                        Either::First(DeviceEvent::Disconnected) => {
                            info!("usb_host: device disconnected");
                            // Everything below the root port went with it, a hub's devices included.
                            for address in 1..=super::MIDI_SLOTS as u8 {
                                super::device_gone(address);
                            }
                            handle.free_address(addr);
                            break;
                        }
                        Either::First(_) => {}
                        Either::Second(()) if is_hub => {
                            info!(
                                "usb_host: host audio mode changed; a hub is attached, nothing to re-bind"
                            );
                        }
                        Either::Second(()) => {
                            info!(
                                "usb_host: host audio mode now {:?}; re-binding",
                                super::host_audio_mode()
                            );
                            ROOT_MIDI_STOP.signal(());
                            #[cfg(any(feature = "usb-host-uac", feature = "usb-host-overbridge"))]
                            ROOT_AUDIO_STOP.signal(());
                            // Wait for the tasks to exit and drop their pipes before the port is
                            // reset and the address reused.
                            let deadline = embassy_time::Instant::now()
                                + embassy_time::Duration::from_millis(500);
                            while DEVICE_TASKS.count() > 0 {
                                let left = deadline
                                    .saturating_duration_since(embassy_time::Instant::now());
                                if left == embassy_time::Duration::from_ticks(0) {
                                    error!(
                                        "usb_host: {} device task(s) didn't stop for the re-bind",
                                        DEVICE_TASKS.count()
                                    );
                                    break;
                                }
                                let _ =
                                    select(DEVICE_TASKS.exited(), embassy_time::Timer::after(left))
                                        .await;
                            }
                            // Stops the exited tasks didn't consume (no MIDI task, say) must not
                            // stop the next device's.
                            ROOT_MIDI_STOP.reset();
                            #[cfg(any(feature = "usb-host-uac", feature = "usb-host-overbridge"))]
                            ROOT_AUDIO_STOP.reset();
                            handle.free_address(addr);
                            rebind = Rusb1HostDriver::bus_reset(controller.controller()).await;
                            break;
                        }
                    }
                }
            }
        };
        if let Either::Second(()) = select(serve, stop.shut_down_wait()).await {
            shut_down(&mut controller, &handle).await;
        }
        stop.finish();
    }

    /// Ends every device's task as an unplug would, frees their addresses and stops the
    /// controller: the supervisor's shutdown, after the run it interrupted was dropped.
    async fn shut_down(
        controller: &mut embassy_usb_host::BusController<'static, Rusb1HostDriver<'static>>,
        handle: &HostAlloc,
    ) {
        ROOT_MIDI_STOP.signal(());
        #[cfg(any(feature = "usb-host-uac", feature = "usb-host-overbridge"))]
        ROOT_AUDIO_STOP.signal(());
        HUB_STOP.signal(());
        // A hub's devices' tasks end when told their device is gone, the registry emptying; the sweep repeats, so a
        // device a task registered after the last one is told too. No deadline: the next run lends the iso buffers
        // again, and the controller stops, only once every task has dropped its pipes.
        super::drain(
            &DEVICE_TASKS,
            || {
                for address in 1..=super::MIDI_SLOTS as u8 {
                    super::device_gone(address);
                }
            },
            || embassy_time::Timer::after_millis(10),
            |left| {
                warn!(
                    "usb_host: shutting down, {} device task(s) still running",
                    left
                )
            },
        )
        .await;
        ROOT_MIDI_STOP.reset();
        #[cfg(any(feature = "usb-host-uac", feature = "usb-host-overbridge"))]
        ROOT_AUDIO_STOP.reset();
        HUB_STOP.reset();
        for addr in 1..=127 {
            handle.free_address(addr);
        }
        controller.controller_mut().stop().await;
        info!("usb_host: supervisor shut down");
    }
}

#[cfg(target_os = "none")]
pub use runtime::usb_host_supervisor;

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;

    /// A configuration descriptor (9 bytes) followed by one interface descriptor per class.
    fn config_with_interfaces(classes: &[u8]) -> std::vec::Vec<u8> {
        let mut v = std::vec![9, 2, 0, 0, classes.len() as u8, 1, 0, 0x80, 50];
        for (i, &class) in classes.iter().enumerate() {
            v.extend_from_slice(&[9, 4, i as u8, 0, 1, class, 0, 0, 0]);
            v.extend_from_slice(&[7, 5, 0x81, 3, 8, 0, 12]); // an endpoint between interfaces
        }
        let total = v.len() as u16;
        v[2..4].copy_from_slice(&total.to_le_bytes());
        v
    }

    #[cfg(feature = "usb-host-uac")]
    #[test]
    fn the_uac_rate_defaults_to_the_codec_rate_and_can_be_chosen() {
        assert_eq!(uac_sample_rate(), 44_100);
        set_uac_sample_rate(48_000);
        assert_eq!(uac_sample_rate(), 48_000);
        set_uac_sample_rate(44_100);
    }

    #[test]
    fn an_audio_interface_configuration_has_no_hub_interface() {
        // Audio control, audio streaming, MIDI: the classes an audio interface carries.
        assert!(!has_hub_interface(&config_with_interfaces(&[1, 1, 1])));
    }

    #[test]
    fn a_hub_configuration_has_a_hub_interface() {
        assert!(has_hub_interface(&config_with_interfaces(&[9])));
    }

    #[test]
    fn a_malformed_configuration_has_no_hub_interface() {
        let mut zero_len = config_with_interfaces(&[1]);
        zero_len[9] = 0; // a zero bLength would otherwise never advance
        assert!(!has_hub_interface(&zero_len));
        let mut overrun = config_with_interfaces(&[9]);
        overrun[9] = 200; // the interface descriptor claims to run past the end
        assert!(!has_hub_interface(&overrun));
        assert!(!has_hub_interface(&[]));
    }

    #[test]
    fn device_ids_in_the_same_slot_differ_across_generations() {
        // A USB address is freed and reused on hot-plug. If DeviceId were just
        // the address, a stale id would silently alias a different controller.
        let a = DeviceId::new(2, 7);
        let b = DeviceId::new(2, 8);
        assert_ne!(a, b, "same slot, later generation must not compare equal");
    }

    #[test]
    fn device_ids_are_equal_within_a_generation() {
        assert_eq!(DeviceId::new(3, 1), DeviceId::new(3, 1));
    }

    /// The registry and the queues are process-wide: tests that touch them run one at a time.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// No device registered, every queue empty.
    fn reset() {
        REGISTRY.lock(|r| *r.borrow_mut() = [const { None }; MIDI_SLOTS]);
        for q in &MIDI_TX {
            q.clear();
        }
        for q in &MIDI_RX {
            q.clear();
        }
        while try_next_device_event().is_some() {}
    }

    #[test]
    fn attach_and_detach_post_events_after_the_registry_changes() {
        let _s = serial();
        reset();
        let id = DeviceId::new(2, 1);
        registry_set(sample(id, "A"));
        assert_eq!(try_next_device_event(), Some(DeviceEvent::Attached(id)));
        assert!(info(id).is_some(), "an Attached id answers info()");
        assert!(device(id).is_some(), "an Attached id answers device()");
        registry_clear(id);
        assert_eq!(try_next_device_event(), Some(DeviceEvent::Detached(id)));
        assert_eq!(try_next_device_event(), None);
    }

    #[test]
    fn an_overflow_is_reported_once_as_lost() {
        let _s = serial();
        reset();
        for g in 0..(DEVICE_EVENT_DEPTH as u16 + 5) {
            let id = DeviceId::new(1, g + 1);
            registry_set(sample(id, "A"));
            registry_clear(id);
        }
        let mut seen = std::vec::Vec::new();
        while let Some(e) = try_next_device_event() {
            seen.push(e);
        }
        assert_eq!(
            seen.len(),
            DEVICE_EVENT_DEPTH + 1,
            "the queue's events, then one Lost"
        );
        assert_eq!(seen.last(), Some(&DeviceEvent::Lost));
        assert_eq!(seen.iter().filter(|e| **e == DeviceEvent::Lost).count(), 1);
        assert_eq!(
            seen[0],
            DeviceEvent::Attached(DeviceId::new(1, 1)),
            "the oldest events are kept"
        );
    }

    #[test]
    fn after_a_lost_the_attached_list_is_the_devices_there_are() {
        let _s = serial();
        reset();
        let stays = DeviceId::new(2, 1);
        registry_set(sample(stays, "STAYS"));
        for g in 0..(DEVICE_EVENT_DEPTH as u16 + 5) {
            let id = DeviceId::new(1, g + 1);
            registry_set(sample(id, "A"));
            registry_clear(id);
        }
        let last = DeviceId::new(1, DEVICE_EVENT_DEPTH as u16 + 6);
        registry_set(sample(last, "LAST"));
        let mut lost = false;
        while let Some(e) = try_next_device_event() {
            lost |= e == DeviceEvent::Lost;
        }
        assert!(lost);
        assert_eq!(attached().as_slice(), &[last, stays]);
    }

    #[test]
    fn events_after_a_lost_are_reported_again() {
        let _s = serial();
        reset();
        for g in 0..(DEVICE_EVENT_DEPTH as u16 + 1) {
            registry_set(sample(DeviceId::new(3, g + 1), "A"));
        }
        while try_next_device_event().is_some() {}
        let id = DeviceId::new(4, 1);
        registry_set(sample(id, "B"));
        assert_eq!(try_next_device_event(), Some(DeviceEvent::Attached(id)));
        assert_eq!(try_next_device_event(), None);
    }

    #[test]
    fn a_device_recorded_over_another_detaches_the_other_first() {
        let _s = serial();
        reset();
        let (old, new) = (DeviceId::new(2, 1), DeviceId::new(2, 2));
        registry_set(sample(old, "A"));
        registry_set(sample(new, "B"));
        assert_eq!(try_next_device_event(), Some(DeviceEvent::Attached(old)));
        assert_eq!(try_next_device_event(), Some(DeviceEvent::Detached(old)));
        assert_eq!(try_next_device_event(), Some(DeviceEvent::Attached(new)));
    }

    #[test]
    fn a_device_recorded_over_another_tells_the_other_task_it_is_gone() {
        let _s = serial();
        reset();
        let _ = GONE[2].try_take();
        registry_set(sample(DeviceId::new(3, 5), "A"));
        registry_set(sample(DeviceId::new(3, 6), "B"));
        assert_eq!(
            GONE[2].try_take(),
            Some(5),
            "the old task stops draining the new device's queue"
        );
    }

    #[test]
    fn clearing_an_id_that_is_not_registered_posts_nothing() {
        let _s = serial();
        reset();
        registry_clear(DeviceId::new(4, 9));
        assert_eq!(try_next_device_event(), None);
    }

    #[test]
    fn a_gone_device_posts_detached() {
        let _s = serial();
        reset();
        let id = DeviceId::new(5, 2);
        registry_set(sample(id, "A"));
        let _ = try_next_device_event();
        device_gone(5);
        assert_eq!(try_next_device_event(), Some(DeviceEvent::Detached(id)));
        let _ = GONE[4].try_take();
    }

    #[test]
    fn the_queues_keep_a_place_for_each_address_the_host_assigns_and_none_for_0() {
        let _s = serial();
        reset();
        assert_eq!((MIDI_RX.len(), MIDI_TX.len(), GONE.len()), (5, 5, 5));
        let (first, last) = (DeviceId::new(1, 1), DeviceId::new(5, 1));
        registry_set(sample(first, "A"));
        registry_set(sample(last, "B"));
        assert_eq!(attached().as_slice(), &[first, last]);
        registry_set(sample(DeviceId::new(0, 1), "C"));
        assert_eq!(
            attached().as_slice(),
            &[first, last],
            "address 0 is never a device's"
        );
    }

    #[test]
    fn next_device_event_waits_for_an_event_and_reports_a_loss() {
        let _s = serial();
        reset();
        let id = DeviceId::new(2, 1);
        let mut wait = core::pin::pin!(next_device_event());
        let waker = core::task::Waker::noop();
        let mut cx = core::task::Context::from_waker(waker);
        assert!(wait.as_mut().poll(&mut cx).is_pending(), "no event yet");
        registry_set(sample(id, "A"));
        assert_eq!(
            wait.as_mut().poll(&mut cx),
            core::task::Poll::Ready(DeviceEvent::Attached(id))
        );
        registry_clear(id);
        DEVICE_EVENTS_LOST.store(true, core::sync::atomic::Ordering::Release);
        assert_eq!(
            embassy_futures::block_on(next_device_event()),
            DeviceEvent::Detached(id)
        );
        assert_eq!(
            embassy_futures::block_on(next_device_event()),
            DeviceEvent::Lost
        );
    }

    #[test]
    fn a_gone_devices_receiver_waits_instead_of_spinning() {
        use deluge_midi::connection::Link;
        let _s = serial();
        reset();
        let id = DeviceId::new(2, 1);
        registry_set(sample(id, "A"));
        let (mut rx, _tx) = connection(id).expect("attached");
        deliver_received(id, &[[0x09, 0x90, 0x3C, 0x40], [0x08, 0x80, 0x3C, 0]], 9);
        assert!(rx.try_recv().is_some());
        registry_clear(id); // unplugged with a packet unread
        let mut recv = core::pin::pin!(rx.recv());
        assert!(embassy_futures::poll_once(recv.as_mut()).is_pending());
        assert!(embassy_futures::poll_once(HostLink::new(id).wait_recv()).is_pending());
        assert_eq!(MIDI_RX[1].len(), 0, "a gone device's queues are emptied");
    }

    #[test]
    fn a_gone_devices_sender_wakes_and_learns_it_has_gone() {
        use deluge_midi::connection::Link;
        let _s = serial();
        reset();
        let id = DeviceId::new(2, 1);
        registry_set(sample(id, "A"));
        while MIDI_TX[1].try_send([0x09, 0x90, 0x3C, 0x40]).is_ok() {}
        let mut link = HostLink::new(id);
        let mut wait = core::pin::pin!(link.wait_free());
        assert!(
            embassy_futures::poll_once(wait.as_mut()).is_pending(),
            "its queue is full"
        );
        registry_clear(id);
        assert!(embassy_futures::poll_once(wait.as_mut()).is_ready());
        assert_eq!(MIDI_TX[1].len(), 0);
    }

    #[test]
    fn host_connection_is_none_for_a_gone_device() {
        let _s = serial();
        reset();
        let id = DeviceId::new(2, 1);
        assert!(connection(id).is_none());
        registry_set(sample(id, "A"));
        assert!(connection(id).is_some());
        registry_clear(id);
        assert!(connection(id).is_none());
    }

    #[test]
    fn host_link_identity_ends_when_the_device_detaches() {
        use deluge_midi::connection::{Link, SendError as ConnError};
        let _s = serial();
        reset();
        let id = DeviceId::new(2, 1);
        registry_set(sample(id, "A"));
        let (mut rx, mut tx) = connection(id).expect("attached");
        assert!(rx.link().identity().is_some());
        deliver_received(id, &[[0x09, 0x90, 0x3C, 0x40]], 9);
        let got = rx.try_recv().expect("the note");
        assert_eq!((got.stamp, got.ump.words[0]), (9, 0x2090_3C40));
        registry_clear(id);
        assert_eq!(tx.link().identity(), None);
        let note = deluge_midi::message_to_ump(0x90, 0x3C, 0x40, 0).unwrap();
        assert_eq!(tx.try_send(&[note]), Err(ConnError::NoConnection));
        assert_eq!(rx.try_recv(), None);
    }

    #[test]
    fn a_replug_at_the_same_address_is_a_new_identity() {
        use deluge_midi::connection::{Link, Next, When};
        struct Now;
        impl When for Now {
            fn until(&self, _: u32) -> u64 {
                0
            }
            fn late(&self, _: u32) -> bool {
                false
            }
        }
        let _s = serial();
        reset();
        let old = DeviceId::new(3, 1);
        registry_set(sample(old, "A"));
        let (_rx, mut tx) = connection(old).expect("attached");
        let before = tx.link().identity();
        let start = deluge_midi::sysex7(0, deluge_midi::Sysex7Status::Start, &[1, 2, 3, 4, 5, 6]);
        tx.try_send(&[start]).unwrap();
        registry_clear(old);
        let new = DeviceId::new(3, 2);
        registry_set(sample(new, "B"));
        let link = HostLink::new(new);
        assert_ne!(link.identity(), before);
        // The old connection's sender reaches nothing of the new device's.
        assert_eq!(tx.pump(&Now), Next::Idle);
        assert_eq!(device(new).expect("attached").free(), Ok(MIDI_TX_DEPTH));
    }

    #[test]
    fn a_device_is_reachable_only_while_registered() {
        let _s = serial();
        reset();
        let id = DeviceId::new(2, 1);
        assert!(device(id).is_none());
        registry_set(sample(id, "A"));
        assert_eq!(attached().as_slice(), &[id]);
        assert_eq!(info(id).map(|i| i.id), Some(id));
        let d = device(id).expect("attached");
        assert_eq!(d.id(), id);
        registry_clear(id);
        assert_eq!(d.try_send([0x09, 0x90, 60, 100]), Err(SendError::Gone));
        assert_eq!(d.free(), Err(Gone));
        assert_eq!(d.try_recv(), Err(Gone));
        assert!(attached().is_empty());
        assert!(info(id).is_none());
    }

    #[test]
    fn a_stale_id_never_reaches_the_next_device_at_its_address() {
        let _s = serial();
        reset();
        let old = DeviceId::new(3, 1);
        let new = DeviceId::new(3, 2);
        registry_set(sample(old, "A"));
        let stale = device(old).expect("attached");
        registry_clear(old);
        registry_set(sample(new, "B"));
        assert_eq!(stale.try_send([0x09, 0x90, 60, 100]), Err(SendError::Gone));
        assert_eq!(stale.try_recv(), Err(Gone));
        assert_eq!(
            device(new).expect("attached").free(),
            Ok(MIDI_TX_DEPTH),
            "nothing queued for the new device"
        );
        assert!(info(old).is_none());
        assert!(device(old).is_none());
    }

    #[test]
    fn try_send_routes_to_the_devices_own_queue() {
        let _s = serial();
        reset();
        let id = DeviceId::new(2, 1);
        registry_set(sample(id, "A"));
        let d = device(id).expect("attached");
        d.try_send([0x09, 0x90, 60, 100]).expect("queue has space");
        assert_eq!(MIDI_TX[1].try_receive().ok(), Some([0x09, 0x90, 60, 100]));
        assert!(
            MIDI_TX[2].try_receive().is_err(),
            "no other device's queue is touched"
        );
    }

    #[test]
    fn try_send_reports_a_full_queue_instead_of_blocking() {
        let _s = serial();
        reset();
        let id = DeviceId::new(4, 1);
        registry_set(sample(id, "A"));
        let d = device(id).expect("attached");
        for _ in 0..MIDI_TX_DEPTH {
            d.try_send([0x0F, 0xF8, 0, 0]).expect("fills to capacity");
        }
        // The audio path must never block on USB backpressure.
        assert_eq!(
            d.try_send([0x0F, 0xF8, 0, 0]),
            Err(SendError::Full([0x0F, 0xF8, 0, 0]))
        );
        assert_eq!(d.free(), Ok(0));
    }

    #[test]
    fn received_packets_queue_per_device_with_their_transfer_stamp() {
        let _s = serial();
        reset();
        let a = DeviceId::new(1, 1);
        let b = DeviceId::new(2, 1);
        registry_set(sample(a, "A"));
        registry_set(sample(b, "B"));
        deliver_received(a, &[[0x09, 0x90, 60, 1], [0x09, 0x90, 61, 1]], 1234);
        let (da, db) = (device(a).expect("attached"), device(b).expect("attached"));
        assert_eq!(db.try_recv(), Ok(None), "b's queue is untouched");
        assert_eq!(da.try_recv(), Ok(Some(([0x09, 0x90, 60, 1], 1234))));
        assert_eq!(da.try_recv(), Ok(Some(([0x09, 0x90, 61, 1], 1234))));
        assert_eq!(da.try_recv(), Ok(None));
    }

    #[test]
    fn a_full_receive_queue_drops_the_newest() {
        let _s = serial();
        reset();
        let id = DeviceId::new(5, 1);
        registry_set(sample(id, "A"));
        for n in 0..=MIDI_RX_DEPTH {
            deliver_received(id, &[[0x09, 0x90, (n % 128) as u8, 1]], n as u32);
        }
        let d = device(id).expect("attached");
        for n in 0..MIDI_RX_DEPTH {
            assert_eq!(
                d.try_recv(),
                Ok(Some(([0x09, 0x90, (n % 128) as u8, 1], n as u32)))
            );
        }
        assert_eq!(
            d.try_recv(),
            Ok(None),
            "the packet past the depth was dropped"
        );
    }

    #[test]
    fn packets_for_a_device_that_left_are_dropped() {
        let _s = serial();
        reset();
        let old = DeviceId::new(1, 1);
        let new = DeviceId::new(1, 2);
        registry_set(sample(new, "B"));
        deliver_received(old, &[[0x09, 0x90, 60, 1]], 7);
        assert_eq!(device(new).expect("attached").try_recv(), Ok(None));
    }

    #[test]
    fn attached_lists_the_registered_devices_by_address() {
        let _s = serial();
        reset();
        let (a, b) = (DeviceId::new(4, 1), DeviceId::new(1, 3));
        registry_set(sample(a, "A"));
        registry_set(sample(b, "B"));
        assert_eq!(attached().as_slice(), &[b, a]);
    }

    #[cfg(feature = "usb-host-overbridge")]
    #[test]
    fn the_overbridge_handle_holds_a_digitakt_ii() {
        use usb_classes::overbridge::stems::MIN_RING_FRAMES;
        assert!(
            OVERBRIDGE_RX_SAMPLES / 42 >= 512,
            "≥ 512 frames (10.7 ms) at 42 channels"
        );
        assert!(OVERBRIDGE_TX_SAMPLES / 8 >= 512);
        assert!(OVERBRIDGE_RX_SAMPLES / 42 >= MIN_RING_FRAMES);
    }

    #[test]
    fn auto_offers_elektron_devices_to_overbridge_first() {
        assert_eq!(
            audio_drivers(HostAudioMode::Auto, 0x1935),
            &[AudioDriver::Overbridge, AudioDriver::Uac]
        );
        assert_eq!(
            audio_drivers(HostAudioMode::Auto, 0x1234),
            &[AudioDriver::Uac]
        );
    }

    #[test]
    fn a_forced_mode_never_tries_the_other_driver() {
        assert_eq!(
            audio_drivers(HostAudioMode::Uac, 0x1935),
            &[AudioDriver::Uac]
        );
        assert_eq!(
            audio_drivers(HostAudioMode::Overbridge, 0x1234),
            &[AudioDriver::Overbridge]
        );
        assert!(audio_drivers(HostAudioMode::Off, 0x1935).is_empty());
    }

    #[cfg(feature = "usb-host-overbridge")]
    #[test]
    fn the_policy_s_elektron_vid_is_the_overbridge_class_s() {
        assert_eq!(ELEKTRON_VID, usb_classes::overbridge::proto::VID_ELEKTRON);
    }

    #[test]
    fn a_mode_the_build_lacks_binds_no_audio() {
        let usable: std::vec::Vec<_> = audio_drivers(HostAudioMode::Overbridge, 0x1935)
            .iter()
            .filter(|d| compiled(**d))
            .collect();
        assert_eq!(usable.is_empty(), !cfg!(feature = "usb-host-overbridge"));
    }

    #[test]
    fn the_mode_round_trips_and_defaults_to_auto() {
        assert_eq!(HostAudioMode::default(), HostAudioMode::Auto);
        for m in [
            HostAudioMode::Off,
            HostAudioMode::Uac,
            HostAudioMode::Overbridge,
            HostAudioMode::Auto,
        ] {
            set_host_audio_mode(m);
            assert_eq!(host_audio_mode(), m);
        }
    }

    /// An attached device's details for `id`, named `name`.
    fn sample(id: DeviceId, name: &str) -> MidiDeviceInfo {
        MidiDeviceInfo {
            id,
            vendor_id: 0x0944,
            product_id: 0x0117,
            name: device_name(name, ""),
            cables: usb_classes::host::midi::MidiCables::default(),
            cable_names: Default::default(),
        }
    }

    #[test]
    fn name_prefers_product() {
        assert_eq!(device_name("SQ-1", "KORG").as_str(), "SQ-1");
        assert_eq!(device_name("", "KORG").as_str(), "KORG");
        assert_eq!(device_name("", "").as_str(), "");
    }

    #[test]
    fn name_cuts_at_char_boundary() {
        // Bytes 31-33 are one 3-byte character: it doesn't fit in 32, so the name stops before it.
        let product = std::format!("{}\u{20AC}{}", "a".repeat(30), "b".repeat(7));
        assert_eq!(product.len(), 40);
        let name = device_name(&product, "");
        assert_eq!(name.len(), 30);
        assert_eq!(name.as_str(), "a".repeat(30));
    }

    #[test]
    fn registry_reuse_has_new_generation() {
        let _s = serial();
        reset();
        let old = DeviceId::new(2, 7);
        let new = DeviceId::new(2, 8);
        registry_set(sample(old, "MO-A"));
        registry_clear(old);
        assert!(attached().is_empty());
        registry_set(sample(new, "MO-B"));
        assert_eq!(attached().as_slice(), &[new]);
        // A clear for the device that went leaves the one now in the slot.
        registry_clear(old);
        let now = info(new).expect("the new device stays");
        assert_eq!((now.id, now.name.as_str()), (new, "MO-B"));
    }

    #[test]
    fn a_device_recorded_at_an_address_finds_its_queues_empty() {
        let _s = serial();
        reset();
        // What was queued for the address's last device never reaches the next one.
        let _ = MIDI_TX[0].try_send([0x09, 0x90, 60, 100]);
        let _ = MIDI_RX[0].try_send(([0x09, 0x90, 60, 100], 1));
        registry_set(sample(DeviceId::new(1, 4), "MO-NEXT"));
        assert!(MIDI_TX[0].try_receive().is_err());
        assert!(MIDI_RX[0].try_receive().is_err());
    }

    #[test]
    fn a_gone_device_leaves_the_registry_and_its_task_is_told() {
        let _s = serial();
        reset();
        registry_set(sample(DeviceId::new(4, 9), "MO-GONE"));
        device_gone(4);
        assert!(attached().is_empty());
        assert_eq!(GONE[3].try_take(), Some(9));
    }

    #[test]
    fn nothing_is_told_for_an_empty_slot() {
        let _s = serial();
        reset();
        device_gone(5);
        assert_eq!(GONE[4].try_take(), None);
    }

    #[test]
    fn the_stop_outcome_is_what_the_supervisor_reported() {
        let stop = SupervisorStop::new();
        assert!(!stop.requested());
        stop.request();
        assert!(stop.requested());
        stop.report(StopOutcome::HostKept);
        assert_eq!(
            embassy_futures::block_on(stop.outcome()),
            StopOutcome::HostKept
        );
    }

    #[test]
    fn shut_down_is_honoured_after_host_kept() {
        let stop = SupervisorStop::new();
        stop.arm();
        stop.report(StopOutcome::HostKept);
        stop.shut_down();
        embassy_futures::block_on(stop.shut_down_wait());
        stop.finish();
        embassy_futures::block_on(stop.ended());
    }

    #[test]
    fn a_shut_down_sent_before_the_run_starts_is_kept() {
        let stop = SupervisorStop::new();
        stop.shut_down();
        stop.arm();
        assert!(embassy_futures::poll_once(stop.shut_down_wait()).is_ready());
    }

    #[test]
    fn the_end_of_a_run_clears_its_requests() {
        let stop = SupervisorStop::new();
        stop.arm();
        stop.request();
        stop.shut_down();
        stop.finish();
        assert!(!stop.requested());
        assert!(embassy_futures::poll_once(stop.shut_down_wait()).is_pending());
        embassy_futures::block_on(stop.ended());
    }

    #[test]
    fn a_task_counts_as_live_from_its_spawn_until_it_ends() {
        static LIVE: LiveTasks = LiveTasks::new();
        let task = LIVE.enter();
        assert_eq!(LIVE.count(), 1);
        drop(task);
        assert_eq!(LIVE.count(), 0);
    }

    #[test]
    fn the_drain_sweeps_again_until_a_task_that_started_late_has_ended() {
        static LIVE: LiveTasks = LiveTasks::new();
        // A task that registers after the first sweep, so only a later one ends it.
        let late = core::cell::RefCell::new(Some(LIVE.enter()));
        let sweeps = core::cell::Cell::new(0u32);
        embassy_futures::block_on(drain(
            &LIVE,
            || {
                sweeps.set(sweeps.get() + 1);
                if sweeps.get() == 3 {
                    late.borrow_mut().take();
                }
            },
            || async {},
            |_| {},
        ));
        assert_eq!(sweeps.get(), 3);
        assert_eq!(LIVE.count(), 0);
    }

    #[test]
    fn notices_are_lossy() {
        let sent = [
            HostNotice::Connected,
            HostNotice::HubAttached,
            HostNotice::NotRecognised,
            HostNotice::TooMany,
            HostNotice::Connected,
            HostNotice::HubAttached,
            HostNotice::NotRecognised,
            HostNotice::TooMany,
        ];
        for n in sent {
            notify(n);
        }
        notify(HostNotice::Connected); // the ninth: dropped
        let mut got = std::vec::Vec::new();
        while let Some(n) = try_next_notice() {
            got.push(n);
        }
        assert_eq!(got, sent);
    }
}
