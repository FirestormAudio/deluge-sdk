//! The bytes on their way out a USB bulk endpoint: frames (`[len u8][len bytes]`) in, packets out, and what a failed
//! write did not send kept for the next.

/// Room for a packet's worth of frames and the next drain's.
pub(crate) const CAPACITY: usize = 1024;

pub(crate) struct Outbox {
    buf: [u8; CAPACITY],
    len: usize,
    /// The bytes still to send of the frame a packet ended inside; 0 at a frame's start.
    frame_left: usize,
}

impl Outbox {
    pub(crate) const fn new() -> Self {
        Self {
            buf: [0; CAPACITY],
            len: 0,
            frame_left: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// The room after the bytes waiting, for a drain to fill; [`Outbox::filled`] says how much it did.
    pub(crate) fn room(&mut self) -> &mut [u8] {
        &mut self.buf[self.len..]
    }

    pub(crate) fn filled(&mut self, n: usize) {
        self.len = (self.len + n).min(CAPACITY);
    }

    /// Adds what of @p bytes fits; the bytes added.
    #[cfg(test)]
    pub(crate) fn push(&mut self, bytes: &[u8]) -> usize {
        let n = bytes.len().min(CAPACITY - self.len);
        self.room()[..n].copy_from_slice(&bytes[..n]);
        self.filled(n);
        n
    }

    /// The next packet: the oldest bytes waiting, at most @p max of them.
    pub(crate) fn next_packet(&self, max: usize) -> &[u8] {
        &self.buf[..self.len.min(max)]
    }

    /// The first @p n bytes went out.
    pub(crate) fn sent(&mut self, n: usize) {
        let n = n.min(self.len);
        let mut at = 0;
        while at < n {
            if self.frame_left == 0 {
                self.frame_left = 1 + usize::from(self.buf[at]);
            }
            let step = (n - at).min(self.frame_left);
            at += step;
            self.frame_left -= step;
        }
        self.drop_front(n);
    }

    /// The host went away: the rest of a frame it took part of is dropped, so the next host's stream starts at a
    /// frame. Whole frames still wait.
    pub(crate) fn host_gone(&mut self) {
        self.drop_front(self.frame_left.min(self.len));
        self.frame_left = 0;
    }

    fn drop_front(&mut self, n: usize) {
        self.buf.copy_within(n..self.len, 0);
        self.len -= n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_go_out_in_packets_and_what_is_not_sent_stays() {
        let mut out = Outbox::new();
        out.push(&[3, 1, 2, 3, 2, 4, 5]);
        assert_eq!(out.next_packet(64), &[3, 1, 2, 3, 2, 4, 5]);
        assert_eq!(out.next_packet(4), &[3, 1, 2, 3]);
        out.sent(4);
        assert_eq!(out.next_packet(64), &[2, 4, 5]);
        out.sent(3);
        assert_eq!(out.len(), 0);
    }

    #[test]
    fn a_host_gone_mid_frame_leaves_the_next_one_whole_frames() {
        let mut out = Outbox::new();
        out.push(&[3, 1, 2, 3, 2, 4, 5]);
        out.sent(2);
        out.host_gone();
        assert_eq!(out.next_packet(64), &[2, 4, 5]);
        out.host_gone();
        assert_eq!(
            out.next_packet(64),
            &[2, 4, 5],
            "at a frame's start, nothing goes"
        );
        out.sent(3);
        out.push(&[1, 9]);
        out.host_gone();
        assert_eq!(out.next_packet(64), &[1, 9]);
    }

    #[test]
    fn a_drain_fills_the_room_after_what_waits() {
        let mut out = Outbox::new();
        out.push(&[1, 2]);
        let room = out.room();
        assert_eq!(room.len(), CAPACITY - 2);
        room[..3].copy_from_slice(&[7, 8, 9]);
        out.filled(3);
        assert_eq!(out.next_packet(64), &[1, 2, 7, 8, 9]);
        assert_eq!(
            out.push(&[0; CAPACITY]),
            CAPACITY - 5,
            "a full box takes no more"
        );
    }
}
