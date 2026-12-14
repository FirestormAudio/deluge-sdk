//! The receiving half: a link's frames decoded to stamped UMP.

use super::codec::{Decode, Link};
use crate::wire::{FixedVec, Stamped};

/// Decodes a link's frames into [`Stamped`] packets, resetting its decoder when the link's identity changes.
pub struct Receiver<L: Link> {
    link: L,
    decoder: L::Decoder,
    identity: Option<u32>,
    /// The packets the last frame gave that have not been returned yet.
    pending: FixedVec<Stamped, 2>,
    /// How many of `pending` were returned.
    taken: usize,
}

impl<L: Link> Receiver<L> {
    pub fn new(link: L) -> Self {
        Self {
            decoder: link.decoder(),
            identity: link.identity(),
            link,
            pending: FixedVec::new(),
            taken: 0,
        }
    }

    /// The link this half reads.
    pub fn link(&self) -> &L {
        &self.link
    }

    /// Whether there is a connection, after resetting the decoder if it changed.
    fn connected(&mut self) -> bool {
        let identity = self.link.identity();
        if identity != self.identity {
            self.identity = identity;
            self.decoder = self.link.decoder();
            self.pending = FixedVec::new();
            self.taken = 0;
        }
        identity.is_some()
    }

    fn take_pending(&mut self) -> Option<Stamped> {
        let packet = self.pending.as_slice().get(self.taken).copied()?;
        self.taken += 1;
        Some(packet)
    }

    /// The next packet, decoding as many frames as it takes; `None` when the frames run out first, or with no
    /// connection (frames are then left unread).
    pub fn try_recv(&mut self) -> Option<Stamped> {
        if !self.connected() {
            return None;
        }
        if let Some(packet) = self.take_pending() {
            return Some(packet);
        }
        while let Some((frame, stamp)) = self.link.try_recv() {
            self.pending = self.decoder.push(frame, stamp);
            self.taken = 0;
            if let Some(packet) = self.take_pending() {
                return Some(packet);
            }
        }
        None
    }

    /// Decodes up to `max_frames` frames, handing each packet to `put`, and returns how many frames it read. A packet
    /// `put` refuses (returns false) is kept for the next call, and reading stops.
    pub fn read(&mut self, max_frames: usize, mut put: impl FnMut(Stamped) -> bool) -> usize {
        if !self.connected() {
            return 0;
        }
        let mut frames = 0;
        loop {
            while let Some(packet) = self.pending.as_slice().get(self.taken).copied() {
                if !put(packet) {
                    return frames;
                }
                self.taken += 1;
            }
            if frames == max_frames {
                return frames;
            }
            let Some((frame, stamp)) = self.link.try_recv() else {
                return frames;
            };
            frames += 1;
            self.pending = self.decoder.push(frame, stamp);
            self.taken = 0;
        }
    }

    /// The next packet, waiting for the link to receive one. A link whose wait is ready with nothing to read (it has
    /// no connection, say, with frames still queued) makes this yield to the executor before it looks again, so it
    /// never spins without letting other tasks run.
    pub async fn recv(&mut self) -> Stamped {
        loop {
            if let Some(packet) = self.try_recv() {
                return packet;
            }
            self.link.wait_recv().await;
            if let Some(packet) = self.try_recv() {
                return packet;
            }
            yield_now().await;
        }
    }
}

/// Pending once, waking itself: lets the executor run other tasks.
async fn yield_now() {
    let mut yielded = false;
    core::future::poll_fn(|cx| {
        if yielded {
            core::task::Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            core::task::Poll::Pending
        }
    })
    .await
}
