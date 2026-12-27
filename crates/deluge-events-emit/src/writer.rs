//! The writer: the stream's time and drop count. It frames each body with the time since the last frame written and
//! hands the frame to a sink that takes it whole or not at all; frames not taken are counted and reported in a drop
//! frame before the next one written. Pure, so it is tested on the host; `ring` owns the buffer and the interrupt
//! mask.

use deluge_events::frame::{MAX_FRAME, frame};
use deluge_events::site;

/// The stream's state: the time of the last frame written, and the frames dropped.
pub struct Writer {
    written_at: u64,
    pending_drops: u32,
    /// A text frame is among the pending drops: the reader's line in progress lost a piece.
    pending_text: bool,
    total_drops: u32,
    ready: bool,
}

impl Writer {
    pub const fn new() -> Self {
        Self {
            written_at: 0,
            pending_drops: 0,
            pending_text: false,
            total_drops: 0,
            ready: false,
        }
    }

    /// From now on frames are written; until then each is dropped and counted.
    pub fn set_ready(&mut self) {
        self.ready = true;
    }

    /// Frames dropped since boot.
    pub fn total_drops(&self) -> u32 {
        self.total_drops
    }

    /// Writes @p body's frame through @p sink, which takes a whole frame or none and says which. Frames dropped
    /// before it are reported first, in a drop frame: `[count u32][text u8]`, text 1 when a text frame was among them.
    /// A frame that is not taken is counted. Δt runs from the last frame written, so the reader's time stays right
    /// across drops. @p now, the stream's clock, is read only once frames are written. Whether @p body's frame was
    /// written.
    pub fn emit(
        &mut self,
        now: impl FnOnce() -> u64,
        body: &[u8],
        sink: &mut dyn FnMut(&[u8]) -> bool,
    ) -> bool {
        if !self.ready {
            self.drop_one(body);
            return false;
        }
        // The clock is monotonic; the max keeps Δt from underflowing should it ever read behind the last frame.
        let now = now().max(self.written_at);
        let mut buf = [0u8; MAX_FRAME];
        if self.pending_drops > 0 {
            let drop_body = site::drop_body(self.pending_drops, self.pending_text);
            match frame(&drop_body, now - self.written_at, &mut buf) {
                Some(n) if sink(&buf[..n]) => {
                    self.written_at = now;
                    self.pending_drops = 0;
                    self.pending_text = false;
                }
                _ => {
                    self.drop_one(body);
                    return false;
                }
            }
        }
        match frame(body, now - self.written_at, &mut buf) {
            Some(n) if sink(&buf[..n]) => {
                self.written_at = now;
                true
            }
            _ => {
                self.drop_one(body);
                false
            }
        }
    }

    /// Counts @p body's frame as dropped.
    fn drop_one(&mut self, body: &[u8]) {
        self.pending_text |= body.first() == Some(&site::TEXT);
        self.pending_drops = self.pending_drops.saturating_add(1);
        self.total_drops = self.total_drops.saturating_add(1);
    }
}

impl Default for Writer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(w: &mut Writer, now: u64, body: &[u8], take: bool) -> Vec<Vec<u8>> {
        let mut seen = Vec::new();
        w.emit(|| now, body, &mut |f| {
            seen.push(f.to_vec());
            take
        });
        seen
    }

    #[test]
    fn the_clock_is_not_read_before_frames_are_written() {
        let mut w = Writer::new();
        w.emit(|| panic!("read before ready"), &[20, 1], &mut |_| true);
        assert_eq!(w.total_drops(), 1);
    }

    #[test]
    fn frames_before_ready_are_dropped_and_reported_after() {
        let mut w = Writer::new();
        assert!(collect(&mut w, 10, &[20, 1], true).is_empty());
        w.set_ready();
        let seen = collect(&mut w, 110, &[20, 2], true);
        assert_eq!(
            seen,
            vec![vec![7, site::DROP, 110, 1, 0, 0, 0, 0], vec![3, 20, 0, 2]]
        );
        assert_eq!(w.total_drops(), 1);
    }

    #[test]
    fn a_drop_frame_says_whether_text_was_among_the_dropped() {
        let mut w = Writer::new();
        w.set_ready();
        collect(&mut w, 1, &[site::TEXT, 1, b'x'], false);
        collect(&mut w, 2, &[20, 1], false);
        let frames = collect(&mut w, 3, &[20, 2], true);
        assert_eq!(frames[0], vec![7, site::DROP, 3, 2, 0, 0, 0, 1]);
        // Reported, so the next drop starts clear.
        collect(&mut w, 4, &[20, 3], false);
        let frames = collect(&mut w, 5, &[20, 4], true);
        assert_eq!(frames[0], vec![7, site::DROP, 2, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn a_refused_frame_is_counted_and_time_runs_from_the_last_written() {
        let mut w = Writer::new();
        w.set_ready();
        assert_eq!(collect(&mut w, 100, &[20], true), vec![vec![2, 20, 100]]);
        collect(&mut w, 150, &[20], false);
        let seen = collect(&mut w, 170, &[20], true);
        assert_eq!(
            seen,
            vec![vec![7, site::DROP, 70, 1, 0, 0, 0, 0], vec![2, 20, 0]]
        );
    }
}
