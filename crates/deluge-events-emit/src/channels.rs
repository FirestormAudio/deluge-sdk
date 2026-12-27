//! Channel records and the level commands that reach them. Every channel's record (C and C++ sites', `dlog::channel!`'s)
//! lies in `.deluge.channels`, between the linker's start and end symbols; a host names a channel by the FNV-1a hash
//! of its name and sets its level there, with a level line (`L <hash> <level>`) on RTT down 0 or through the C ABI.

use core::sync::atomic::Ordering;

use deluge_events::channel::{ChannelRecord, OFF, parse_level_line};

/// Sets the level of every record in @p records with @p hash to @p level (at most OFF); the number set.
pub fn set_level(records: &[ChannelRecord], hash: u32, level: u8) -> usize {
    let level = level.min(OFF);
    let mut set = 0;
    for r in records.iter().filter(|r| r.hash == hash) {
        // SAFETY: a record's level points at an atomic byte that outlives the records.
        unsafe { (*r.level).store(level, Ordering::Relaxed) };
        set += 1;
    }
    set
}

/// Every channel record in the image; none in a host build.
pub fn records() -> &'static [ChannelRecord] {
    #[cfg(target_os = "none")]
    {
        unsafe extern "C" {
            static __deluge_channels_start: ChannelRecord;
            static __deluge_channels_end: ChannelRecord;
        }
        // SAFETY: the linker script places only records, each one pointer-aligned, between the two symbols.
        unsafe {
            let start = &raw const __deluge_channels_start;
            let end = &raw const __deluge_channels_end;
            core::slice::from_raw_parts(start, end.offset_from(start) as usize)
        }
    }
    #[cfg(not(target_os = "none"))]
    {
        &[]
    }
}

/// Sets every channel named by @p hash to @p level; the number of records set.
pub fn set(hash: u32, level: u8) -> usize {
    set_level(records(), hash, level)
}

/// Sets the level and says so in a CHANNEL-LEVEL event, which a host waits for to know its command arrived. The
/// event is an info record on the `rust` channel, written whatever that channel's level (this command may be the one
/// that silenced it): an answer is not log output. An answer a full ring refuses (the flood the command silences still
/// fills it) is sent again with each report until it is written.
pub fn apply(hash: u32, level: u8) {
    let answer = Answer {
        hash,
        level,
        records: set(hash, level).min(usize::from(u16::MAX)) as u16,
    };
    if !answer.send() {
        critical_section::with(|cs| UNANSWERED.borrow_ref_mut(cs).remember(answer));
    }
}

/// Sends again the answers a full ring refused; those it refuses again wait for the next report.
pub fn answer_unanswered() {
    let waiting = critical_section::with(|cs| UNANSWERED.borrow_ref_mut(cs).take());
    for answer in waiting.into_iter().flatten() {
        if !answer.send() {
            critical_section::with(|cs| UNANSWERED.borrow_ref_mut(cs).keep(answer));
        }
    }
}

/// A level command's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Answer {
    hash: u32,
    level: u8,
    records: u16,
}

impl Answer {
    /// Writes the answer; whether it was written.
    fn send(self) -> bool {
        const INFO: u8 = 2;
        let mut body = [0u8; crate::log_backend::BODY_MAX];
        let n = crate::log_backend::rust_log_body(
            &mut body,
            INFO,
            "deluge::log",
            None,
            0,
            &format_args!(
                "CHANNEL-LEVEL hash={:08x} level={} records={}",
                self.hash, self.level, self.records
            ),
        );
        crate::emit_written(&body[..n])
    }
}

/// How many unwritten answers wait; past it the oldest is lost.
const UNANSWERED_MAX: usize = 8;

/// The answers waiting to be written, oldest first, one per channel.
struct Unanswered([Option<Answer>; UNANSWERED_MAX]);

impl Unanswered {
    const fn new() -> Self {
        Self([None; UNANSWERED_MAX])
    }

    /// A new answer: it replaces the channel's waiting one, which a later command overtook.
    fn remember(&mut self, answer: Answer) {
        self.0
            .iter_mut()
            .filter(|a| a.is_some_and(|a| a.hash == answer.hash))
            .for_each(|a| *a = None);
        self.push(answer);
    }

    /// An answer sent again and refused again: kept unless a newer one for its channel came meanwhile.
    fn keep(&mut self, answer: Answer) {
        if !self.0.iter().flatten().any(|a| a.hash == answer.hash) {
            self.push(answer);
        }
    }

    /// Appends @p answer after the waiting ones, in their order; when all slots wait, the oldest is lost.
    fn push(&mut self, answer: Answer) {
        let mut kept = [None; UNANSWERED_MAX];
        let mut n = 0;
        for a in self.0.iter().flatten() {
            kept[n] = Some(*a);
            n += 1;
        }
        if n == UNANSWERED_MAX {
            kept.rotate_left(1);
            n -= 1;
        }
        kept[n] = Some(answer);
        self.0 = kept;
    }

    fn take(&mut self) -> [Option<Answer>; UNANSWERED_MAX] {
        core::mem::replace(&mut self.0, [None; UNANSWERED_MAX])
    }
}

static UNANSWERED: critical_section::Mutex<core::cell::RefCell<Unanswered>> =
    critical_section::Mutex::new(core::cell::RefCell::new(Unanswered::new()));

/// The longest level line kept: `L`, a space, eight hex digits, a space, a digit, as the host tools write it. A
/// longer line is dropped whole.
pub const MAX_LINE: usize = 16;

/// A level line in progress, kept across reads: input arrives in whatever pieces the host wrote.
pub struct LineReader {
    line: [u8; MAX_LINE],
    len: usize,
    too_long: bool,
}

impl LineReader {
    pub const fn new() -> Self {
        Self {
            line: [0; MAX_LINE],
            len: 0,
            too_long: false,
        }
    }

    /// Takes @p bytes, calling @p apply with each whole level line's hash and level; other lines are ignored.
    pub fn feed(&mut self, bytes: &[u8], apply: &mut dyn FnMut(u32, u8)) {
        for &b in bytes {
            if b == b'\n' {
                if !self.too_long
                    && let Some((hash, level)) = core::str::from_utf8(&self.line[..self.len])
                        .ok()
                        .and_then(parse_level_line)
                {
                    apply(hash, level);
                }
                self.len = 0;
                self.too_long = false;
            } else if !b.is_ascii() || self.len == MAX_LINE {
                self.too_long = true;
            } else {
                self.line[self.len] = b;
                self.len += 1;
            }
        }
    }
}

impl Default for LineReader {
    fn default() -> Self {
        Self::new()
    }
}

/// Polls RTT down 0 every 50 ms (RTT has no interrupt for host writes) and applies each level line. For an image
/// whose down 0 carries only level lines; one that reads more there feeds a [`LineReader`] itself.
pub async fn poll_levels() -> ! {
    let mut reader = LineReader::new();
    loop {
        embassy_time::Timer::after_millis(50).await;
        let mut buf = [0u8; 32];
        let n = crate::rtt::read_input(&mut buf);
        reader.feed(&buf[..n], &mut apply);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicU8;

    #[test]
    fn setting_a_hash_sets_every_record_with_it_and_no_other() {
        let (a, b, c) = (AtomicU8::new(1), AtomicU8::new(1), AtomicU8::new(1));
        let records = [
            ChannelRecord { hash: 7, level: &a },
            ChannelRecord { hash: 9, level: &b },
            ChannelRecord { hash: 7, level: &c },
        ];
        assert_eq!(set_level(&records, 7, 3), 2);
        let levels = [&a, &b, &c].map(|l| l.load(Ordering::Relaxed));
        assert_eq!(levels, [3, 1, 3]);
        assert_eq!(set_level(&records, 8, 3), 0);
    }

    fn answer(hash: u32, level: u8) -> Answer {
        Answer {
            hash,
            level,
            records: 1,
        }
    }

    #[test]
    fn a_channels_newer_answer_replaces_its_waiting_one_and_the_oldest_goes_past_the_limit() {
        let mut u = Unanswered::new();
        u.remember(answer(1, 0));
        u.remember(answer(2, 0));
        u.remember(answer(1, 1));
        assert_eq!(
            u.take().into_iter().flatten().collect::<Vec<_>>(),
            [answer(2, 0), answer(1, 1)]
        );
        for h in 0..=UNANSWERED_MAX as u32 {
            u.remember(answer(h, 0));
        }
        let kept: Vec<_> = u.take().into_iter().flatten().map(|a| a.hash).collect();
        assert_eq!(kept, (1..=UNANSWERED_MAX as u32).collect::<Vec<_>>());
    }

    #[test]
    fn an_answer_refused_again_is_kept_unless_a_newer_one_came() {
        let mut u = Unanswered::new();
        u.keep(answer(1, 0));
        u.remember(answer(2, 3));
        u.keep(answer(2, 0));
        assert_eq!(
            u.take().into_iter().flatten().collect::<Vec<_>>(),
            [answer(1, 0), answer(2, 3)]
        );
    }

    #[test]
    fn a_level_past_off_is_off() {
        let a = AtomicU8::new(1);
        set_level(&[ChannelRecord { hash: 1, level: &a }], 1, 200);
        assert_eq!(a.load(Ordering::Relaxed), OFF);
    }

    #[test]
    fn whole_level_lines_are_applied_across_reads_and_a_long_one_is_dropped() {
        let mut applied = vec![];
        let mut r = LineReader::new();
        let mut apply = |hash, level| applied.push((hash, level));
        r.feed(b"L 1d3fbde7 3\nL 1d3f", &mut apply);
        r.feed(
            b"bde7 4 and far too long\nL 1d3fbde7 0\nnot a level\n",
            &mut apply,
        );
        r.feed(b"L 1d3fbde7 2\r\n", &mut apply);
        assert_eq!(
            applied,
            [(0x1d3f_bde7, 3), (0x1d3f_bde7, 0), (0x1d3f_bde7, 2)]
        );
    }

    /// The `rust` channel's level is one static: tests that read or set it take turns.
    static RUST_LEVEL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn an_answer_is_sent_with_rust_silenced() {
        let _turn = RUST_LEVEL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let rust = &crate::dlog_channels::rust.level;
        let was = rust.swap(4, Ordering::Relaxed);
        let answer = Answer {
            hash: 0x1d3f_bde7,
            level: 4,
            records: 1,
        };
        // On the host no ring takes it: an answer tried and refused waits, where one not tried would not.
        let tried = !answer.send();
        rust.store(was, Ordering::Relaxed);
        assert!(tried, "the answer was not tried with `rust` at error");
    }

    #[test]
    fn the_rust_channel_starts_at_debug() {
        let _turn = RUST_LEVEL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(crate::dlog_channels::rust.level.load(Ordering::Relaxed), 1);
        assert_eq!(
            crate::dlog_channels::rust.hash(),
            deluge_events::channel_hash(b"rust")
        );
    }
}
