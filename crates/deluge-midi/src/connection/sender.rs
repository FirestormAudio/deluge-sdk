//! The sending half: a link's only encoder and its one ordered output queue.
//!
//! The rules are DelugeFirmware's timed output (`src/platform/device/src/timed_output/core.rs`), moved here: a batch
//! is encoded at once into the queue, whole or not at all; a message written while its SysEx is open waits until that
//! SysEx ends; real-time messages never wait; a quarter of the holding queue is kept for note-offs.

use super::codec::{Encode, Link, STAMP_NOW};
use super::queue::{EntryQueue, FrameQueue, PacketQueue, Ring};
use crate::wire::{Sysex7Status, Ump, kind, sysex7, sysex7_bytes};

/// The caller's clock, for [`Sender::pump`]. Stamps are opaque wrapping `u32`s in the caller's time base;
/// [`STAMP_NOW`] is due at once and never late, without asking.
pub trait When {
    /// The wait before `stamp` is due, in the caller's units; 0 once it is due (any tolerance applied).
    fn until(&self, stamp: u32) -> u64;
    /// Whether a frame stamped `stamp` going out now is late.
    fn late(&self, stamp: u32) -> bool;
}

/// What a pump left for later.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Next {
    /// Nothing is queued.
    Idle,
    /// The front frame is due after this wait, in the [`When`]'s units.
    In(u64),
    /// Something due could not go out (the link had no room, or a pump's share was reached): pump again soon, or when
    /// the link has room. Carries the wait before the next stamp otherwise, if any.
    Room(Option<u64>),
}

/// Why a batch was not queued.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SendError {
    /// No room in the queue or the holding queue now.
    Full,
    /// The link has no connection.
    NoConnection,
    /// The batch is neither one message nor one SysEx, or holds a packet this link does not carry.
    Unsupported,
}

/// A sender's counters.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct SenderStats {
    /// Messages that went out after their stamp, as [`When::late`] judges.
    pub late: u32,
    /// Messages refused: no room, or no wire can carry them. A refused SysEx batch is not counted: it is meant to be
    /// written again.
    pub dropped: u32,
}

/// Whether `ump` is a system real-time message (`F8`–`FF`), which may go inside a SysEx.
fn is_realtime(ump: &Ump) -> bool {
    ump.kind() == kind::SYSTEM && (ump.words[0] >> 16) & 0xFF >= 0xF8
}

/// Whether `ump` is a note-off: `8n`, or `9n` with velocity 0.
fn is_note_off(ump: &Ump) -> bool {
    let w0 = ump.words[0];
    let status = (w0 >> 16) & 0xF0;
    ump.kind() == kind::MIDI1_VOICE && (status == 0x80 || (status == 0x90 && w0 & 0x7F == 0))
}

/// The link's only encoder and its one ordered queue `Q`, with `HELD` slots for messages waiting behind an open SysEx.
///
/// Every operation returns at once. Each first checks the link's identity: a change drops everything queued and held
/// for the old connection and starts a fresh encoder, so nothing encoded for one connection reaches the next.
pub struct Sender<L: Link, Q: FrameQueue<L::Frame>, const HELD: usize> {
    link: L,
    /// `None` until the first operation finds a connection.
    encoder: Option<L::Encoder>,
    identity: Option<u32>,
    queue: Q,
    /// Messages written while their scope's SysEx was open, with their stamps, in order.
    held: Ring<(u32, Ump), HELD>,
    /// How many of `held` are each scope's.
    held_by_scope: [u16; 16],
    stats: SenderStats,
}

/// A DIN sender with the Deluge's sizes: 256 entries over 1,024 bytes, 64 held.
pub type DinSender<L> = Sender<L, EntryQueue, 64>;
/// A USB sender with the Deluge's sizes: 1,024 frames, 32 a pump, 256 held.
pub type UsbSender<L> = Sender<L, PacketQueue<<L as Link>::Frame>, 256>;

impl<L: Link, Q: FrameQueue<L::Frame> + Default, const HELD: usize> Sender<L, Q, HELD> {
    pub fn new(link: L) -> Self {
        Self::with_queue(link, Q::default())
    }
}

impl<L: Link, Q: FrameQueue<L::Frame>, const HELD: usize> Sender<L, Q, HELD> {
    /// Holding slots only a note-off may take: a long SysEx on a busy link refuses new notes before it refuses the
    /// note-offs that end the ones already held.
    const NOTE_OFF_RESERVE: usize = HELD / 4;

    /// A sender over `link` with `queue` (empty); `const`, so it can be a `static`'s initialiser.
    pub const fn with_queue(link: L, queue: Q) -> Self {
        Self {
            link,
            encoder: None,
            identity: None,
            queue,
            held: Ring::new(),
            held_by_scope: [0; 16],
            stats: SenderStats {
                late: 0,
                dropped: 0,
            },
        }
    }

    /// The link this half writes.
    pub fn link(&self) -> &L {
        &self.link
    }

    pub fn stats(&self) -> SenderStats {
        self.stats
    }

    /// The current encoder, after starting afresh if the link's identity changed; `None` with no connection.
    fn connected(&mut self) -> bool {
        let identity = self.link.identity();
        if identity != self.identity || (identity.is_some() && self.encoder.is_none()) {
            self.identity = identity;
            self.encoder = identity.map(|_| self.link.encoder());
            self.queue.clear();
            self.held.clear();
            self.held_by_scope = [0; 16];
        }
        identity.is_some()
    }

    /// MIDI 1.0 bytes the queue takes now: free bytes on a byte wire (none when its entries are full), free frames
    /// times three on a packet wire; 0 with no connection.
    pub fn room(&self) -> usize {
        match self.link.identity() {
            None => 0,
            Some(id) if Some(id) != self.identity => self.queue.capacity_room(),
            Some(_) => self.queue.room(),
        }
    }

    /// [`Sender::try_send_at`] at [`STAMP_NOW`].
    pub fn try_send(&mut self, packets: &[Ump]) -> Result<(), SendError> {
        self.try_send_at(STAMP_NOW, packets)
    }

    /// Encodes `packets` for the link at once and queues them for `stamp`: one whole SysEx batch (type 0x3 packets),
    /// or one message.
    ///
    /// - A SysEx batch is queued whole or not at all; refused, it leaves the encoder as it was, so the same batch can
    ///   be written again (smaller, or when there is room), and it is not counted as dropped.
    /// - A message written while its SysEx is open (on a byte wire: any; on a packet wire: its group's) is held, in
    ///   order with its stamp, and queued once that SysEx ends; real-time messages are never held.
    /// - A refused message is counted as dropped: no room in the queue or the holding queue, or one no wire carries.
    pub fn try_send_at(&mut self, stamp: u32, packets: &[Ump]) -> Result<(), SendError> {
        let result = self.enqueue(stamp, packets);
        self.count(result, packets)
    }

    /// Whether a SysEx is open in `group`'s scope on the current connection: one started, its End not yet written.
    /// Messages for that scope are held until it ends.
    pub fn sysex_open(&self, group: u8) -> bool {
        self.identity.is_some()
            && self.link.identity() == self.identity
            && self.encoder.as_ref().is_some_and(|e| e.sysex_open(group))
    }

    /// Ends the SysEx open in `group`'s scope with an empty End, releasing what it held: for a caller passing input
    /// through whose source broke a SysEx off (a cable pulled mid-dump, a status byte inside it), which would
    /// otherwise hold that scope's messages for good. [`SendError::Unsupported`] with none open.
    pub fn end_sysex(&mut self, group: u8) -> Result<(), SendError> {
        if !self.connected() {
            return Err(SendError::NoConnection);
        }
        if !self.sysex_open(group) {
            return Err(SendError::Unsupported);
        }
        self.enqueue(STAMP_NOW, &[sysex7(group, Sysex7Status::End, &[])])
    }

    /// Whether frames are queued for the link: room comes back as they go out. Messages held behind an open SysEx are
    /// not counted: they wait for its end, which only the caller writes.
    pub fn pending(&self) -> bool {
        !self.queue.is_empty()
    }

    /// [`Sender::try_send`] for a caller that waits and retries when refused for want of room while another task pumps:
    /// a [`SendError::Full`] refusal is not counted while frames are [`pending`](Sender::pending), since room comes
    /// back as they go out. With nothing pending a refusal is final, and counted as `try_send` counts it.
    pub fn try_send_retrying(&mut self, packets: &[Ump]) -> Result<(), SendError> {
        let result = self.enqueue(STAMP_NOW, packets);
        if result == Err(SendError::Full) && self.pending() {
            return result;
        }
        self.count(result, packets)
    }

    /// Counts a refused message as dropped. An empty batch and a refused SysEx batch are not counted.
    fn count(&mut self, result: Result<(), SendError>, packets: &[Ump]) -> Result<(), SendError> {
        let message = packets.first().is_some_and(|p| sysex7_bytes(p).is_none());
        if matches!(result, Err(SendError::Full | SendError::Unsupported)) && message {
            self.stats.dropped += 1;
        }
        result
    }

    fn enqueue(&mut self, stamp: u32, packets: &[Ump]) -> Result<(), SendError> {
        if !self.connected() {
            return Err(SendError::NoConnection);
        }
        let Some(first) = packets.first() else {
            return Err(SendError::Unsupported);
        };
        if sysex7_bytes(first).is_some() {
            if packets.iter().any(|p| sysex7_bytes(p).is_none()) {
                return Err(SendError::Unsupported);
            }
            // A new SysEx in a scope whose last one has ended but whose held messages are still waiting for room goes
            // behind them, not ahead.
            let group = first.group();
            let scope = L::Encoder::scope(group);
            if self.held_by_scope[scope] > 0 && !self.sysex_open(group) {
                self.release_held();
                if self.held_by_scope[scope] > 0 {
                    return Err(SendError::Full);
                }
            }
            self.encode_batch(stamp, packets)?;
            self.release_held();
            return Ok(());
        }
        if packets.len() != 1 {
            return Err(SendError::Unsupported);
        }
        self.push_message(first, stamp)
    }

    /// Encodes `packets` into the queue as one batch, or nothing (the encoder as it was).
    fn encode_batch(&mut self, stamp: u32, packets: &[Ump]) -> Result<(), SendError> {
        let Some(encoder) = self.encoder.as_ref() else {
            return Err(SendError::NoConnection);
        };
        if !self.queue.begin(stamp) {
            return Err(SendError::Full);
        }
        let mut trial = encoder.clone();
        let mut full = false;
        let queue = &mut self.queue;
        let encoded = packets.iter().all(|p| {
            trial.encode(p, &mut |frame| {
                let pushed = queue.push(frame);
                full |= !pushed;
                pushed
            })
        });
        if !encoded {
            queue.rollback();
            return Err(if full {
                SendError::Full
            } else {
                SendError::Unsupported
            });
        }
        if !queue.commit() {
            return Err(SendError::Unsupported); // nothing to send: a Continue or End with no SysEx open
        }
        self.encoder = Some(trial);
        Ok(())
    }

    /// A message no wire can carry is refused here, before it could be held: held, it would never encode, and
    /// everything behind it would wait for good.
    fn push_message(&mut self, ump: &Ump, stamp: u32) -> Result<(), SendError> {
        if !ump.is_conforming() {
            return Err(SendError::Unsupported);
        }
        let Some(encoder) = self.encoder.as_ref() else {
            return Err(SendError::NoConnection);
        };
        let scope = L::Encoder::scope(ump.group());
        let waits = encoder.sysex_open(ump.group()) || self.held_by_scope[scope] > 0;
        if waits && !is_realtime(ump) {
            if !is_note_off(ump) && self.held.len() >= HELD - Self::NOTE_OFF_RESERVE {
                return Err(SendError::Full);
            }
            if !self.held.push_back((stamp, *ump)) {
                return Err(SendError::Full);
            }
            self.held_by_scope[scope] += 1;
            return Ok(());
        }
        self.encode_batch(stamp, core::slice::from_ref(ump))
    }

    /// Queues the held messages whose SysEx has ended, in order, as room allows.
    fn release_held(&mut self) {
        let Some(encoder) = self.encoder.as_ref() else {
            return;
        };
        // Nothing to release while every scope holding messages still has its SysEx open: the holding queue is left
        // alone, so a long hold costs a pump nothing.
        let ready = (0..16u8).any(|group| {
            let scope = L::Encoder::scope(group);
            self.held_by_scope[scope] > 0 && !encoder.sysex_open(group)
        });
        if !ready {
            return;
        }
        // A scope whose SysEx is open, or whose earlier message is still held, keeps the rest of its messages held
        // behind it; once the queue is full, every scope does.
        let mut blocked: u16 = 0;
        for _ in 0..self.held.len() {
            let Some((stamp, ump)) = self.held.pop_front() else {
                break;
            };
            let scope = L::Encoder::scope(ump.group());
            let bit = 1u16 << scope;
            let open = self
                .encoder
                .as_ref()
                .is_some_and(|e| e.sysex_open(ump.group()));
            let waits = blocked & bit != 0 || open;
            if !waits
                && self
                    .encode_batch(stamp, core::slice::from_ref(&ump))
                    .is_ok()
            {
                self.held_by_scope[scope] -= 1;
                continue;
            }
            blocked = if waits { blocked | bit } else { u16::MAX };
            self.held.push_back((stamp, ump)); // it was just taken out
        }
    }

    /// Hands the link everything due, as its room allows, and queues held messages whose SysEx has ended. Returns what
    /// is left for later.
    pub fn pump(&mut self, when: &impl When) -> Next {
        if !self.connected() {
            return Next::Idle;
        }
        let drained = self.queue.drain(
            &mut self.link,
            when,
            L::Encoder::starts_message,
            &mut self.stats.late,
        );
        let held_before = self.held.len();
        self.release_held();
        // Room came back: held messages whose SysEx ended were queued, and go on the next pump.
        let released = self.held.len() != held_before;
        match drained.next {
            _ if drained.blocked || released => Next::Room(drained.next),
            Some(wait) => Next::In(wait),
            None => Next::Idle,
        }
    }

    /// Queues `packets` at [`STAMP_NOW`], waiting while the link's room is what holds them up: refused for want of
    /// room, it pumps, and waits on [`Link::wait_free`] while the queue's front is due but the link cannot take it.
    /// Any other refusal returns at once, counted as [`Sender::try_send_at`] counts it.
    pub async fn send(&mut self, packets: &[Ump], when: &impl When) -> Result<(), SendError> {
        loop {
            let result = self.enqueue(STAMP_NOW, packets);
            if result != Err(SendError::Full) {
                return self.count(result, packets);
            }
            if !matches!(self.pump(when), Next::Room(_)) {
                // Room comes back only with time, or the batch can never fit: not a wait on the link.
                let result = self.enqueue(STAMP_NOW, packets);
                return self.count(result, packets);
            }
            let result = self.enqueue(STAMP_NOW, packets);
            if result != Err(SendError::Full) {
                return self.count(result, packets);
            }
            self.link.wait_free().await;
        }
    }
}
