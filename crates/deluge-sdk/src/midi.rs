//! MIDI connections: what the DIN ports (and, with `usb-midi`, USB) receive as stamped UMP packets, and UMP packets
//! out.
//!
//! [`Deluge::midi`](crate::Deluge::midi) gives a port's two halves. [`MidiIn`] decodes what arrives, each packet
//! stamped with the low 32 bits of the Embassy tick it arrived at ([`now`]). [`MidiOut`] encodes each batch at once
//! into the port's one ordered queue, and a task the SDK runs hands the bytes to the wire as their stamps fall due:
//! a message written while a SysEx is still going out waits for its end, and real-time messages never wait.
//!
//! ```ignore
//! let (mut midi_in, midi_out) = dlg.midi();
//! loop {
//!     let msg = midi_in.recv().await;
//!     midi_out.send(&[msg.ump]).await.ok(); // a MIDI thru
//! }
//! ```

use core::cell::RefCell;
use core::future::poll_fn;
use core::task::{Context, Poll};

use deluge_midi::connection::{EntryQueue, FrameQueue, Link, Next, Receiver, Sender, When};
use embassy_futures::select::{select, select3};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_sync::waitqueue::WakerRegistration;
use embassy_time::{Duration, Instant, Timer};

#[cfg(feature = "usb-midi-host")]
pub use crate::usb_midi_host::{DeviceEvent, DeviceId, MidiDeviceInfo, MidiHost};
pub use deluge_midi::connection::SendError;

/// Building and reading packets: [`message_to_ump`] makes a MIDI 1.0 message's packet, [`sysex7`] a SysEx's; the
/// [`kind`]s name a packet's message type.
pub use deluge_midi::{Stamped, Sysex7Status, Ump, kind, message_to_ump, sysex7};

/// The stamp for this moment: the low 32 bits of the Embassy tick (1 MHz), wrapping about every 71 minutes. Received
/// packets carry the stamp they arrived at; [`MidiOut::try_send_at`] takes one to send at.
pub fn now() -> u32 {
    Instant::now().as_ticks() as u32
}

/// How far past its stamp a message may go out and not count as late.
const LATE: u32 = Duration::from_millis(1).as_ticks() as u32;

/// [`When`] over Embassy ticks.
struct Ticks;

impl When for Ticks {
    fn until(&self, stamp: u32) -> u64 {
        u64::try_from(stamp.wrapping_sub(now()) as i32).unwrap_or(0)
    }

    fn late(&self, stamp: u32) -> bool {
        now().wrapping_sub(stamp) as i32 > LATE as i32
    }
}

/// One port's sender, shared by its [`MidiOut`] and the task that pumps it.
pub(crate) struct Port<L: Link, Q: FrameQueue<L::Frame>, const HELD: usize> {
    state: Mutex<CriticalSectionRawMutex, RefCell<PortState<L, Q, HELD>>>,
    /// Something was queued: the pump looks again.
    queued: Signal<CriticalSectionRawMutex, ()>,
}

struct PortState<L: Link, Q: FrameQueue<L::Frame>, const HELD: usize> {
    sender: Sender<L, Q, HELD>,
    /// A [`MidiOut::send`] waiting for room, woken after every pump.
    room: WakerRegistration,
}

impl<L: Link, Q: FrameQueue<L::Frame>, const HELD: usize> Port<L, Q, HELD> {
    pub(crate) const fn new(link: L, queue: Q) -> Self {
        Self {
            state: Mutex::new(RefCell::new(PortState {
                sender: Sender::with_queue(link, queue),
                room: WakerRegistration::new(),
            })),
            queued: Signal::new(),
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut PortState<L, Q, HELD>) -> R) -> R {
        self.state.lock(|s| f(&mut s.borrow_mut()))
    }

    /// Hands the wire what is due, as its room allows, until the task is dropped: waits for the next stamp, for room on
    /// the wire, or for something newly queued.
    pub(crate) async fn run(&self) -> ! {
        let mut link = self.with(|s| s.sender.link().clone());
        loop {
            let next = self.with(|s| {
                let next = s.sender.pump(&Ticks);
                s.room.wake();
                next
            });
            match next {
                Next::Idle => self.queued.wait().await,
                Next::In(wait) => {
                    select(Timer::after_ticks(wait), self.queued.wait()).await;
                }
                Next::Room(Some(wait)) => {
                    select3(
                        link.wait_free(),
                        Timer::after_ticks(wait),
                        self.queued.wait(),
                    )
                    .await;
                }
                Next::Room(None) => {
                    select(link.wait_free(), self.queued.wait()).await;
                }
            }
        }
    }
}

/// Whether a [`MidiOut`] holding `lease` may use a port's link: a port lent to one connection after another (a hosted
/// device's) refuses the handles of the connections before. A port that is never lent holds every lease.
pub(crate) trait Leased {
    fn holds(&self, _lease: u32) -> bool {
        true
    }
}

impl Leased for crate::plat::MidiLink {}
#[cfg(all(feature = "usb-midi", any(target_os = "none", feature = "sim")))]
impl Leased for crate::plat::UsbMidiLink {}

/// A port's sending side, as [`MidiOut`] reaches it, for the handle holding `lease`.
pub(crate) trait Out {
    fn try_send_at(&self, lease: u32, stamp: u32, packets: &[Ump]) -> Result<(), SendError>;
    fn room(&self, lease: u32) -> usize;
    fn poll_send(
        &self,
        lease: u32,
        cx: &mut Context<'_>,
        packets: &[Ump],
    ) -> Poll<Result<(), SendError>>;
}

impl<L: Link + Leased + Send, Q: FrameQueue<L::Frame> + Send, const HELD: usize> Out
    for Port<L, Q, HELD>
where
    L::Encoder: Send,
    L::Frame: Send,
{
    fn try_send_at(&self, lease: u32, stamp: u32, packets: &[Ump]) -> Result<(), SendError> {
        let result = self.with(|s| {
            if !s.sender.link().holds(lease) {
                return Err(SendError::NoConnection);
            }
            s.sender.try_send_at(stamp, packets)
        });
        if result.is_ok() {
            self.queued.signal(());
        }
        result
    }

    fn room(&self, lease: u32) -> usize {
        self.with(|s| {
            if s.sender.link().holds(lease) {
                s.sender.room()
            } else {
                0
            }
        })
    }

    fn poll_send(
        &self,
        lease: u32,
        cx: &mut Context<'_>,
        packets: &[Ump],
    ) -> Poll<Result<(), SendError>> {
        let result = self.with(|s| {
            if !s.sender.link().holds(lease) {
                return Some(Err(SendError::NoConnection));
            }
            let result = s.sender.try_send_retrying(packets);
            if result == Err(SendError::Full) && s.sender.pending() {
                s.room.register(cx.waker());
                return None;
            }
            Some(result)
        });
        match result {
            // The pump drains what is queued and wakes this when it has.
            None => {
                self.queued.signal(());
                Poll::Pending
            }
            Some(result) => {
                if result.is_ok() {
                    self.queued.signal(());
                }
                Poll::Ready(result)
            }
        }
    }
}

/// The DIN ports' sender: 256 messages over 1,024 bytes, 64 held behind an open SysEx.
pub(crate) static DIN: Port<crate::plat::MidiLink, EntryQueue, 64> =
    Port::new(crate::plat::MIDI_LINK, EntryQueue::new());

#[embassy_executor::task]
async fn din_pump() {
    DIN.run().await
}

/// The USB-MIDI port's sender (`usb-midi`).
#[cfg(all(feature = "usb-midi", any(target_os = "none", feature = "sim")))]
pub(crate) static USB: crate::plat::UsbMidiPort = crate::plat::usb_midi_port();

#[cfg(all(feature = "usb-midi", any(target_os = "none", feature = "sim")))]
#[embassy_executor::task]
async fn usb_pump() {
    USB.run().await
}

/// What a [`MidiIn`] reads.
enum InPort {
    Din(Receiver<crate::plat::MidiLink>),
    #[cfg(all(feature = "usb-midi", any(target_os = "none", feature = "sim")))]
    Usb(Receiver<crate::plat::UsbMidiLink>),
    #[cfg(all(feature = "usb-midi-host", target_os = "none"))]
    Host(Receiver<deluge_bsp::usb::host::HostLink>),
}

/// A port's receiving half, from [`Deluge::midi`](crate::Deluge::midi): its messages as stamped UMP packets.
///
/// Decoding goes on as packets are read; what arrives while nothing reads waits in the port's receive buffer (the
/// UART's ring on the device), and is lost once that is full.
pub struct MidiIn {
    port: InPort,
    _not_send: crate::NotSend,
}

impl MidiIn {
    pub(crate) fn din() -> Self {
        Self {
            port: InPort::Din(Receiver::new(crate::plat::MIDI_LINK)),
            _not_send: crate::NOT_SEND,
        }
    }

    #[cfg(all(feature = "usb-midi", any(target_os = "none", feature = "sim")))]
    pub(crate) fn usb() -> Self {
        Self {
            port: InPort::Usb(Receiver::new(crate::plat::USB_MIDI_LINK)),
            _not_send: crate::NOT_SEND,
        }
    }

    #[cfg(all(feature = "usb-midi-host", target_os = "none"))]
    pub(crate) fn host(link: deluge_bsp::usb::host::HostLink) -> Self {
        Self {
            port: InPort::Host(Receiver::new(link)),
            _not_send: crate::NOT_SEND,
        }
    }

    /// The next message, waiting for one.
    pub async fn recv(&mut self) -> Stamped {
        match &mut self.port {
            InPort::Din(rx) => rx.recv().await,
            #[cfg(all(feature = "usb-midi", any(target_os = "none", feature = "sim")))]
            InPort::Usb(rx) => rx.recv().await,
            #[cfg(all(feature = "usb-midi-host", target_os = "none"))]
            InPort::Host(rx) => rx.recv().await,
        }
    }

    /// The next message, if one is complete, without waiting.
    pub fn try_recv(&mut self) -> Option<Stamped> {
        match &mut self.port {
            InPort::Din(rx) => rx.try_recv(),
            #[cfg(all(feature = "usb-midi", any(target_os = "none", feature = "sim")))]
            InPort::Usb(rx) => rx.try_recv(),
            #[cfg(all(feature = "usb-midi-host", target_os = "none"))]
            InPort::Host(rx) => rx.try_recv(),
        }
    }
}

/// A port's sending half, from [`Deluge::midi`](crate::Deluge::midi).
///
/// A batch is one message (one packet) or one SysEx (its type 3 packets, in order). It is encoded at once and queued
/// whole or not at all; a task the SDK runs sends it when its stamp falls due.
pub struct MidiOut {
    port: &'static dyn Out,
    /// The connection this handle was made for, on a port lent to one connection after another.
    lease: u32,
    _not_send: crate::NotSend,
}

impl MidiOut {
    pub(crate) fn din() -> Self {
        Self {
            port: &DIN,
            lease: 0,
            _not_send: crate::NOT_SEND,
        }
    }

    #[cfg(all(feature = "usb-midi", any(target_os = "none", feature = "sim")))]
    pub(crate) fn usb() -> Self {
        Self {
            port: &USB,
            lease: 0,
            _not_send: crate::NOT_SEND,
        }
    }

    #[cfg(all(feature = "usb-midi-host", target_os = "none"))]
    pub(crate) fn leased(port: &'static dyn Out, lease: u32) -> Self {
        Self {
            port,
            lease,
            _not_send: crate::NOT_SEND,
        }
    }

    /// Queues `packets` to go out at once, waiting while the queue is full of what is still going out. A batch that
    /// can never fit, or that is neither one message nor one SysEx, is refused at once.
    pub async fn send(&self, packets: &[Ump]) -> Result<(), SendError> {
        poll_fn(|cx| self.port.poll_send(self.lease, cx, packets)).await
    }

    /// Queues `packets` to go out at once, without waiting: [`SendError::Full`] when there is no room now.
    pub fn try_send(&self, packets: &[Ump]) -> Result<(), SendError> {
        self.port
            .try_send_at(self.lease, deluge_midi::connection::STAMP_NOW, packets)
    }

    /// Queues `packets` to go out at `stamp` ([`now`]'s time base), without waiting. Batches go out in the order they
    /// were queued: one stamped later holds back those queued after it.
    pub fn try_send_at(&self, stamp: u32, packets: &[Ump]) -> Result<(), SendError> {
        self.port.try_send_at(self.lease, stamp, packets)
    }

    /// MIDI 1.0 bytes the queue takes now.
    pub fn room(&self) -> usize {
        self.port.room(self.lease)
    }
}

/// Start the USB-MIDI port's pump, once, after its transport is up.
#[cfg(all(feature = "usb-midi", any(target_os = "none", feature = "sim")))]
pub(crate) fn take_usb(spawner: embassy_executor::Spawner) -> (MidiIn, MidiOut) {
    spawner.spawn(usb_pump().expect("the USB-MIDI pump runs once"));
    (MidiIn::usb(), MidiOut::usb())
}

/// Bring the DIN ports up and start their pump, once.
pub(crate) fn take_din(spawner: embassy_executor::Spawner) -> (MidiIn, MidiOut) {
    crate::plat::midi_init();
    spawner.spawn(din_pump().expect("the DIN MIDI pump runs once"));
    (MidiIn::din(), MidiOut::din())
}

#[cfg(all(test, feature = "sim", not(target_os = "none")))]
mod sim_tests {
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::vec::Vec;

    use deluge_midi::{DinDecoder, message_to_ump};
    use embassy_futures::block_on;
    use embassy_futures::select::{Either, select};
    use embassy_time::{Duration, Timer, with_timeout};

    use super::*;

    /// The panel is process-wide and the DIN port a `static`: one test at a time, each starting clean.
    pub(super) fn setup() -> MutexGuard<'static, ()> {
        static SERIAL: Mutex<()> = Mutex::new(());
        let guard = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        crate::plat::sim_panel::install(
            deluge_simulator::link::SharedPanel::new(),
            deluge_simulator::link::audio::new_bridge().0,
        );
        let panel = crate::host::panel();
        while panel.pop_midi_in().is_some() {}
        panel.drain_midi_out();
        guard
    }

    /// `body` with the DIN port's pump running beside it.
    fn with_pump<T>(body: impl Future<Output = T>) -> T {
        match block_on(select(body, DIN.run())) {
            Either::First(t) => t,
            Either::Second(never) => never,
        }
    }

    fn decode(bytes: &[u8]) -> Vec<Ump> {
        let mut d = DinDecoder::new();
        bytes
            .iter()
            .filter_map(|&b| d.push(b, 0))
            .map(|s| s.ump)
            .collect()
    }

    #[test]
    fn sim_midi_in_decodes_panel_bytes() {
        let _s = setup();
        crate::host::panel().push_midi_in(&[0x90, 0x3C, 0x40]);
        let mut rx = MidiIn::din();
        let got = block_on(with_timeout(Duration::from_secs(1), rx.recv())).expect("a message");
        assert_eq!(got.ump, message_to_ump(0x90, 0x3C, 0x40, 0).unwrap());
        assert_eq!(rx.try_recv(), None);
    }

    #[test]
    fn sim_midi_out_sends_encoded_bytes_through_the_pump() {
        let _s = setup();
        let out = MidiOut::din();
        out.try_send(&[message_to_ump(0x90, 0x3C, 0x40, 0).unwrap()])
            .unwrap();
        let bytes = with_pump(async {
            loop {
                let bytes = crate::host::panel().drain_midi_out();
                if !bytes.is_empty() {
                    return bytes;
                }
                Timer::after_millis(1).await;
            }
        });
        assert_eq!(bytes, [0x90, 0x3C, 0x40]);
    }

    #[test]
    fn a_send_wakes_when_room_returns_not_only_at_the_next_stamp() {
        let _s = setup();
        let panel = crate::host::panel();
        panel.push_midi_out(&[0xF8; crate::plat::MIDI_OUT_ROOM]); // the link takes nothing
        let out = MidiOut::din();
        let note = message_to_ump(0x90, 0x3C, 0x40, 0).unwrap();
        while out.try_send(&[note]).is_ok() {}
        let sent = with_pump(async {
            let batch = [note];
            let send = with_timeout(Duration::from_secs(2), out.send(&batch));
            let free = async {
                Timer::after_millis(5).await;
                panel.drain_midi_out(); // room returns; no stamp is due later
                core::future::pending::<core::convert::Infallible>().await
            };
            match select(send, free).await {
                Either::First(r) => r,
                Either::Second(never) => match never {},
            }
        });
        assert_eq!(
            sent,
            Ok(Ok(())),
            "the waiting send completed once room returned"
        );
        with_pump(async {
            while out.room() < 1024 {
                Timer::after_millis(1).await;
                panel.drain_midi_out();
            }
        });
    }

    #[test]
    fn concurrent_send_and_pump_lose_nothing() {
        let _s = setup();
        let panel = crate::host::panel();
        let out = MidiOut::din();
        let notes: Vec<Ump> = (0..1000u32)
            .map(|i| {
                message_to_ump(
                    0x90 | (i % 16) as u8,
                    (i % 128) as u8,
                    (i / 8 % 127 + 1) as u8,
                    0,
                )
                .unwrap()
            })
            .collect();
        let mut wire = Vec::new();
        with_pump(async {
            let send = async {
                for n in &notes {
                    out.send(core::slice::from_ref(n)).await.unwrap();
                }
            };
            let drain = async {
                loop {
                    Timer::after_micros(300).await;
                    wire.extend(panel.drain_midi_out());
                }
            };
            let _ = select(send, drain).await;
            while out.room() < 1024 {
                Timer::after_millis(1).await;
                wire.extend(panel.drain_midi_out());
            }
            wire.extend(panel.drain_midi_out());
        });
        assert_eq!(decode(&wire), notes);
    }
}

#[cfg(all(test, feature = "usb-midi", feature = "sim", not(target_os = "none")))]
mod sim_usb_tests {
    use deluge_midi::message_to_ump;
    use embassy_futures::block_on;
    use embassy_futures::select::{Either, select};
    use embassy_time::{Duration, Timer, with_timeout};

    use super::*;

    #[test]
    fn sim_usb_midi_is_a_second_port() {
        let _s = super::sim_tests::setup();
        let panel = crate::host::panel();
        while panel.pop_usb_midi_in().is_some() {}
        panel.drain_usb_midi_out();
        let (mut din_in, din_out) = (MidiIn::din(), MidiOut::din());
        let (mut usb_in, usb_out) = (MidiIn::usb(), MidiOut::usb());

        panel.push_usb_midi_in(&[0x90, 0x3C, 0x40]);
        let got = block_on(with_timeout(Duration::from_secs(1), usb_in.recv())).expect("a message");
        assert_eq!(got.ump, message_to_ump(0x90, 0x3C, 0x40, 0).unwrap());
        assert_eq!(
            din_in.try_recv(),
            None,
            "USB input never reaches the DIN port"
        );
        panel.push_midi_in(&[0x80, 0x3C, 0x00]);
        let got = block_on(with_timeout(Duration::from_secs(1), din_in.recv())).expect("a message");
        assert_eq!(got.ump, message_to_ump(0x80, 0x3C, 0x00, 0).unwrap());
        assert_eq!(
            usb_in.try_recv(),
            None,
            "DIN input never reaches the USB port"
        );

        usb_out
            .try_send(&[message_to_ump(0xB0, 1, 2, 0).unwrap()])
            .unwrap();
        din_out
            .try_send(&[message_to_ump(0xB0, 3, 4, 0).unwrap()])
            .unwrap();
        let pumps = select(DIN.run(), USB.run());
        let (usb, din) = match block_on(select(
            async {
                let (mut usb, mut din) = (std::vec::Vec::new(), std::vec::Vec::new());
                while usb.len() < 3 || din.len() < 3 {
                    Timer::after_millis(1).await;
                    usb.extend(panel.drain_usb_midi_out());
                    din.extend(panel.drain_midi_out());
                }
                (usb, din)
            },
            pumps,
        )) {
            Either::First(sent) => sent,
            Either::Second(Either::First(never) | Either::Second(never)) => never,
        };
        assert_eq!(usb, [0xB0, 1, 2]);
        assert_eq!(din, [0xB0, 3, 4]);
    }
}
