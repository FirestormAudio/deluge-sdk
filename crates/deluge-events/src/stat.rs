//! Stats: count, min, max and sum accumulators that sites add samples to in place, each a [`DelugeStat`] record in
//! `.deluge.stats`; a report copies one into a stat frame and resets it.

use core::sync::atomic::{AtomicU8, Ordering};

/// A stat's record (`DelugeStat` in the C header). A writer adds a sample by bumping `count`, folding the value into
/// `min`, `max` and `sum`, and setting `site` on the first add.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelugeStat {
    /// Its site id, set by its first add; 0 until then.
    pub site: usize,
    /// Its channel's runtime level, an atomic byte.
    pub level: *mut core::ffi::c_void,
    pub count: u32,
    pub min: u32,
    pub max: u32,
    pub reserved: u32,
    pub sum: u64,
}

/// The trace level: a stat is reported only when its channel is at it.
const TRACE: u8 = 0;
/// A stat frame's body: the site id (LEB128, at most 10 bytes), then count, min, max and sum.
pub const BODY_MAX: usize = 10 + 4 * 3 + 8;

impl DelugeStat {
    /// An empty record on the channel level @p level: no samples, `min` at its top so the first sample sets it.
    pub const fn new(level: *mut core::ffi::c_void) -> Self {
        Self {
            site: 0,
            level,
            count: 0,
            min: u32::MAX,
            max: 0,
            reserved: 0,
            sum: 0,
        }
    }

    /// Copies the stat and resets it; None, unchanged, when it has never been added to.
    pub fn take(&mut self) -> Option<DelugeStat> {
        if self.site == 0 {
            return None;
        }
        let taken = *self;
        self.count = 0;
        self.min = u32::MAX;
        self.max = 0;
        self.sum = 0;
        Some(taken)
    }

    /// Copies the stat and resets it when it has samples since its last report and its channel is at trace.
    pub fn take_due(&mut self) -> Option<DelugeStat> {
        if self.site == 0 || self.count == 0 || !self.traced() {
            return None;
        }
        self.take()
    }

    /// Whether its channel is at trace.
    fn traced(&self) -> bool {
        // SAFETY: a stat's level points at its channel's atomic byte, which outlives it.
        !self.level.is_null()
            && unsafe { (*self.level.cast::<AtomicU8>()).load(Ordering::Relaxed) } == TRACE
    }
}

/// The body of @p stat's stat frame: its site id as LEB128, then count, min, max (u32 LE) and sum (u64 LE). Its length.
pub fn stat_body(out: &mut [u8; BODY_MAX], stat: &DelugeStat) -> usize {
    let mut n = crate::frame::put_leb(out, 0, stat.site as u64).unwrap_or(0);
    for word in [stat.count, stat.min, stat.max] {
        out[n..n + 4].copy_from_slice(&word.to_le_bytes());
        n += 4;
    }
    out[n..n + 8].copy_from_slice(&stat.sum.to_le_bytes());
    n + 8
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;

    fn stat(site: usize, level: &AtomicU8, values: &[u32]) -> DelugeStat {
        let mut s = DelugeStat::new((level as *const AtomicU8).cast_mut().cast());
        s.site = site;
        for &v in values {
            s.count += 1;
            s.min = s.min.min(v);
            s.max = s.max.max(v);
            s.sum += u64::from(v);
        }
        s
    }

    #[test]
    fn a_body_holds_the_site_then_count_min_max_and_sum() {
        let trace = AtomicU8::new(0);
        let mut out = [0u8; BODY_MAX];
        // A site id of three LEB128 bytes.
        let n = stat_body(&mut out, &stat(0x4040, &trace, &[10, 30]));
        let mut want = vec![0xc0, 0x80, 0x01];
        for v in [2u32, 10, 30] {
            want.extend_from_slice(&v.to_le_bytes());
        }
        want.extend_from_slice(&40u64.to_le_bytes());
        assert_eq!(&out[..n], &want[..]);
    }

    #[test]
    fn only_a_traced_stat_with_new_samples_is_due_and_taking_it_resets_it() {
        let (debug, trace) = (AtomicU8::new(1), AtomicU8::new(0));
        assert_eq!(stat(0x40, &debug, &[5]).take_due(), None);
        assert_eq!(stat(0, &trace, &[5]).take_due(), None);
        assert_eq!(stat(0x44, &trace, &[]).take_due(), None);
        let mut s = stat(0x48, &trace, &[7, 9]);
        let taken = s.take_due().unwrap();
        assert_eq!(
            (taken.count, taken.min, taken.max, taken.sum),
            (2, 7, 9, 16)
        );
        assert_eq!(
            (s.count, s.min, s.max, s.sum, s.site),
            (0, u32::MAX, 0, 0, 0x48)
        );
    }

    #[test]
    fn the_record_has_the_c_layout() {
        let ptr = core::mem::size_of::<usize>();
        assert_eq!(core::mem::offset_of!(DelugeStat, count), 2 * ptr);
        assert_eq!(core::mem::offset_of!(DelugeStat, sum), 2 * ptr + 16);
        assert_eq!(core::mem::size_of::<DelugeStat>(), 2 * ptr + 24);
    }
}
