//! A sender's output queues: frames in order with their stamps, filled a batch at a time (all or none) and drained
//! into the link as the stamps fall due.

use core::mem::MaybeUninit;

use super::codec::{Link, STAMP_NOW};
use super::sender::When;

/// A fixed-capacity ring of `N` copyable values, constructible in a `const` context (so a sender can sit in a
/// `static` without being built on the stack first).
pub(crate) struct Ring<T: Copy, const N: usize> {
    slots: [MaybeUninit<T>; N],
    head: usize,
    len: usize,
}

impl<T: Copy, const N: usize> Ring<T, N> {
    pub(crate) const fn new() -> Self {
        Self {
            slots: [const { MaybeUninit::uninit() }; N],
            head: 0,
            len: 0,
        }
    }

    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    pub(crate) const fn free(&self) -> usize {
        N - self.len
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    fn index(&self, i: usize) -> usize {
        (self.head + i) % N
    }

    pub(crate) fn push_back(&mut self, value: T) -> bool {
        if self.len == N {
            return false;
        }
        let at = self.index(self.len);
        self.slots[at] = MaybeUninit::new(value);
        self.len += 1;
        true
    }

    pub(crate) fn get(&self, i: usize) -> Option<T> {
        if i >= self.len {
            return None;
        }
        // SAFETY: slots `head..head + len` (mod N) were written by `push_back` and not taken since.
        Some(unsafe { self.slots[self.index(i)].assume_init() })
    }

    pub(crate) fn front(&self) -> Option<T> {
        self.get(0)
    }

    /// Replaces the front value, if any.
    pub(crate) fn set_front(&mut self, value: T) {
        if self.len > 0 {
            self.slots[self.head] = MaybeUninit::new(value);
        }
    }

    pub(crate) fn pop_front(&mut self) -> Option<T> {
        let value = self.front()?;
        self.head = (self.head + 1) % N;
        self.len -= 1;
        Some(value)
    }

    /// Drops the last `n` values.
    pub(crate) fn truncate_back(&mut self, n: usize) {
        self.len -= n.min(self.len);
    }
}

/// What a drain left behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Drained {
    /// The wait before the front frame is due, in the [`When`]'s units; `None` if nothing waits on time.
    pub next: Option<u64>,
    /// Something due could not go out: the link had no room, or the drain reached its per-pump share.
    pub blocked: bool,
}

/// Wait before `stamp` is due: none for [`STAMP_NOW`].
pub(crate) fn until(when: &impl When, stamp: u32) -> u64 {
    if stamp == STAMP_NOW {
        0
    } else {
        when.until(stamp)
    }
}

/// Whether a frame stamped `stamp` and sent now is late; [`STAMP_NOW`] never is.
pub(crate) fn late(when: &impl When, stamp: u32) -> bool {
    stamp != STAMP_NOW && when.late(stamp)
}

/// A sender's ordered output queue of frames `F`. A batch is opened at a stamp, filled frame by frame and then
/// committed or rolled back whole.
pub trait FrameQueue<F: Copy> {
    /// MIDI 1.0 bytes the queue takes now: [`Sender::room`](super::Sender::room).
    fn room(&self) -> usize;
    /// [`FrameQueue::room`] when the queue is empty.
    fn capacity_room(&self) -> usize;
    fn is_empty(&self) -> bool;
    fn clear(&mut self);
    /// Opens a batch at `stamp`; false, changing nothing, when the queue can take no batch now.
    fn begin(&mut self, stamp: u32) -> bool;
    /// Appends a frame to the open batch; false when it does not fit.
    fn push(&mut self, frame: F) -> bool;
    /// Closes the open batch; false when it is empty (it encoded to nothing), which no queue keeps.
    fn commit(&mut self) -> bool;
    /// Undoes the open batch.
    fn rollback(&mut self);
    /// Hands the due frames at the front to `link` as its room allows; `starts` says which frames start a message,
    /// whose lateness is counted in `late`.
    fn drain<L: Link<Frame = F>>(
        &mut self,
        link: &mut L,
        when: &impl When,
        starts: fn(&F) -> bool,
        late: &mut u32,
    ) -> Drained;
}

#[derive(Clone, Copy)]
struct Entry {
    stamp: u32,
    len: u16,
    /// Bytes of it already handed to the link.
    sent: u16,
}

/// A byte wire's queue (DIN): entries of one message or one SysEx batch each, their bytes in a ring. An entry is due
/// by its stamp; once its first byte is out the rest follow as the link takes them, over as many pumps as that takes,
/// and its lateness is judged by its start. The defaults are the Deluge's: 256 entries over 1,024 bytes.
pub struct EntryQueue<const ENTRIES: usize = 256, const BYTES: usize = 1024> {
    entries: Ring<Entry, ENTRIES>,
    bytes: Ring<u8, BYTES>,
    /// The open batch: its stamp and the byte count before it.
    open: Option<(u32, usize)>,
}

impl<const ENTRIES: usize, const BYTES: usize> EntryQueue<ENTRIES, BYTES> {
    pub const fn new() -> Self {
        // An entry's length is a u16.
        const {
            assert!(
                BYTES <= u16::MAX as usize,
                "EntryQueue: BYTES must fit an entry's u16 length"
            )
        };
        Self {
            entries: Ring::new(),
            bytes: Ring::new(),
            open: None,
        }
    }
}

impl<const ENTRIES: usize, const BYTES: usize> Default for EntryQueue<ENTRIES, BYTES> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const ENTRIES: usize, const BYTES: usize> FrameQueue<u8> for EntryQueue<ENTRIES, BYTES> {
    fn room(&self) -> usize {
        if self.entries.free() == 0 {
            0
        } else {
            self.bytes.free()
        }
    }

    fn capacity_room(&self) -> usize {
        BYTES
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes.clear();
        self.open = None;
    }

    fn begin(&mut self, stamp: u32) -> bool {
        if self.entries.free() == 0 {
            return false;
        }
        self.open = Some((stamp, self.bytes.len()));
        true
    }

    fn push(&mut self, byte: u8) -> bool {
        self.open.is_some() && self.bytes.push_back(byte)
    }

    fn commit(&mut self) -> bool {
        let Some((stamp, before)) = self.open.take() else {
            return false;
        };
        let len = self.bytes.len() - before;
        if len == 0 {
            return false;
        }
        // An entry is free: `begin` checked.
        self.entries.push_back(Entry {
            stamp,
            len: len as u16,
            sent: 0,
        })
    }

    fn rollback(&mut self) {
        if let Some((_, before)) = self.open.take() {
            self.bytes.truncate_back(self.bytes.len() - before);
        }
    }

    fn drain<L: Link<Frame = u8>>(
        &mut self,
        link: &mut L,
        when: &impl When,
        _starts: fn(&u8) -> bool,
        late_count: &mut u32,
    ) -> Drained {
        let mut next = None;
        let mut blocked = false;
        while let Some(entry) = self.entries.front() {
            let (len, sent) = (usize::from(entry.len), usize::from(entry.sent));
            let wait = until(when, entry.stamp);
            if sent == 0 && wait > 0 {
                next = Some(wait);
                break;
            }
            let remaining = len - sent;
            let room = link.free().min(remaining);
            let mut written = 0;
            while written < room {
                let Some(byte) = self.bytes.front() else {
                    break;
                };
                if !link.send(byte) {
                    break;
                }
                self.bytes.pop_front();
                written += 1;
            }
            if sent == 0 && written > 0 && late(when, entry.stamp) {
                *late_count += 1;
            }
            if written < remaining {
                self.entries.set_front(Entry {
                    sent: (sent + written) as u16,
                    ..entry
                });
                blocked = true;
                break;
            }
            self.entries.pop_front();
        }
        Drained { next, blocked }
    }
}

/// A packet wire's queue (USB): each frame with its stamp. At most `PER_PUMP` frames go per pump, so one pump's work
/// stays short and a long SysEx goes out over several. The defaults are the Deluge's: 1,024 frames, 32 a pump.
pub struct PacketQueue<F: Copy, const N: usize = 1024, const PER_PUMP: usize = 32> {
    frames: Ring<(u32, F), N>,
    /// The open batch: its stamp and the frame count before it.
    open: Option<(u32, usize)>,
}

impl<F: Copy, const N: usize, const PER_PUMP: usize> PacketQueue<F, N, PER_PUMP> {
    pub const fn new() -> Self {
        Self {
            frames: Ring::new(),
            open: None,
        }
    }
}

impl<F: Copy, const N: usize, const PER_PUMP: usize> Default for PacketQueue<F, N, PER_PUMP> {
    fn default() -> Self {
        Self::new()
    }
}

impl<F: Copy, const N: usize, const PER_PUMP: usize> FrameQueue<F> for PacketQueue<F, N, PER_PUMP> {
    fn room(&self) -> usize {
        self.frames.free() * 3
    }

    fn capacity_room(&self) -> usize {
        N * 3
    }

    fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    fn clear(&mut self) {
        self.frames.clear();
        self.open = None;
    }

    fn begin(&mut self, stamp: u32) -> bool {
        self.open = Some((stamp, self.frames.len()));
        true
    }

    fn push(&mut self, frame: F) -> bool {
        match self.open {
            Some((stamp, _)) => self.frames.push_back((stamp, frame)),
            None => false,
        }
    }

    fn commit(&mut self) -> bool {
        // A batch that encoded to nothing (an End with no SysEx open) is not kept, as on a byte wire.
        self.open
            .take()
            .is_some_and(|(_, before)| self.frames.len() > before)
    }

    fn rollback(&mut self) {
        if let Some((_, before)) = self.open.take() {
            self.frames.truncate_back(self.frames.len() - before);
        }
    }

    fn drain<L: Link<Frame = F>>(
        &mut self,
        link: &mut L,
        when: &impl When,
        starts: fn(&F) -> bool,
        late_count: &mut u32,
    ) -> Drained {
        let mut next = None;
        let mut blocked = false;
        let mut sent = 0;
        while let Some((stamp, frame)) = self.frames.front() {
            let wait = until(when, stamp);
            if wait > 0 {
                next = Some(wait);
                break;
            }
            if sent == PER_PUMP {
                blocked = true;
                break;
            }
            sent += 1;
            if link.free() == 0 || !link.send(frame) {
                blocked = true;
                break;
            }
            if starts(&frame) && late(when, stamp) {
                *late_count += 1;
            }
            self.frames.pop_front();
        }
        Drained { next, blocked }
    }
}
