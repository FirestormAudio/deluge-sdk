//! The reserved sites: frames no call-site record describes, each with the payload given here. Records start at
//! [`FIRST_RECORD`].

use crate::frame::TEXT_CHUNK;

/// The stream's clock and identity: `[version u8][id len u8][id][tick_hz u32][ticks u64][drops u32]`. It re-anchors
/// the reader's clock to `ticks`.
pub const HEARTBEAT: u8 = 0;
/// Frames the writer dropped: `[count u32][text u8]`, text 1 when a text frame was among them.
pub const DROP: u8 = 1;
/// A `log` record: `[level u8][target len u8][target][file u32][file len u16][line u32][message len u8][message]`,
/// `file` the address of the call's static file name (the reader takes it from the ELF), 0 when it has none.
pub const RUST_LOG: u8 = 2;
/// A panic: `[message len u8][message]`.
pub const PANIC: u8 = 3;
/// A piece of text: `[len u8][≤ TEXT_CHUNK bytes]`; lines may span pieces.
pub const TEXT: u8 = 4;
/// A backtrace, after a contract violation, a panic or a fault: `[flags u8][count u8][pc u32 × count]`, flags from
/// `BACKTRACE_*`.
pub const BACKTRACE: u8 = 5;
/// An inline site record, for a stream read with no ELF (a simulator's): `[id LEB128][kind u8][level u8]
/// [arg_count u8][arg types…][channel_len u8][channel…][format_len u16 LE][format…]`. Once a stream has carried one,
/// a frame's site id is valid when a record declared it.
pub const RECORD: u8 = 6;
/// An interrupt context's name: `[slot u8][irq u16 LE]`, the context id spans inside that GIC interrupt's handler
/// carry. Written for each slot when the stream starts and on each registration after.
pub const IRQ_SLOT: u8 = 7;
/// What an Embassy executor did with a task: `[what u8][executor u32 LE][task u32 LE]`, both the addresses the
/// executor names them by (task 0 for an executor's idle); `what` is a [`TaskEvent`].
pub const TASK: u8 = 8;
/// The last reserved site with a meaning: a frame naming a later one below FIRST_RECORD is out of step.
pub const LAST_RESERVED: u8 = TASK;
/// The first record's offset in `.deluge.sites`, and so the lowest record site id.
pub const FIRST_RECORD: usize = 16;

/// The heartbeat payload's version.
pub const HEARTBEAT_VERSION: u8 = 1;
/// The longest build id a heartbeat carries.
pub const HEARTBEAT_ID_MAX: usize = 32;
/// A backtrace's flags: its PCs are a stack scan's guesses, not an unwind's frames.
pub const BACKTRACE_SCANNED: u8 = 1;
/// A backtrace's flags: the stack held more frames than the frame carries.
pub const BACKTRACE_TRUNCATED: u8 = 2;

/// What a `TASK` frame says happened, as its first byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TaskEvent {
    /// The task was spawned.
    New = 0,
    /// It was woken: it waits to be polled.
    Ready = 1,
    /// A poll of it begins.
    Begin = 2,
    /// That poll has returned.
    End = 3,
    /// It finished and was freed.
    Gone = 4,
    /// The executor has run every task it had ready.
    Idle = 5,
}

impl TaskEvent {
    /// The event a `TASK` frame's first byte names.
    #[must_use]
    pub fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::New,
            1 => Self::Ready,
            2 => Self::Begin,
            3 => Self::End,
            4 => Self::Gone,
            5 => Self::Idle,
            _ => return None,
        })
    }

    /// Its name in text and JSON.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Ready => "ready",
            Self::Begin => "begin",
            Self::End => "end",
            Self::Gone => "gone",
            Self::Idle => "idle",
        }
    }
}

/// The heartbeat's body, `[HEARTBEAT][version][id len][id][tick_hz u32][ticks u64][drops u32]`, the id cut to
/// HEARTBEAT_ID_MAX; its length.
pub fn heartbeat_body(
    out: &mut [u8; 64],
    build_id: &[u8],
    tick_hz: u32,
    ticks: u64,
    drops: u32,
) -> usize {
    let id = &build_id[..build_id.len().min(HEARTBEAT_ID_MAX)];
    out[0] = HEARTBEAT;
    out[1] = HEARTBEAT_VERSION;
    out[2] = id.len() as u8;
    let mut at = 3 + id.len();
    out[3..at].copy_from_slice(id);
    for bytes in [
        &tick_hz.to_le_bytes()[..],
        &ticks.to_le_bytes()[..],
        &drops.to_le_bytes()[..],
    ] {
        out[at..at + bytes.len()].copy_from_slice(bytes);
        at += bytes.len();
    }
    at
}

/// A text frame's body, `[TEXT][len][≤ TEXT_CHUNK bytes]`, for @p chunk (cut to TEXT_CHUNK); its length.
pub fn text_body(out: &mut [u8; 2 + TEXT_CHUNK], chunk: &[u8]) -> usize {
    let chunk = &chunk[..chunk.len().min(TEXT_CHUNK)];
    out[0] = TEXT;
    out[1] = chunk.len() as u8;
    out[2..2 + chunk.len()].copy_from_slice(chunk);
    2 + chunk.len()
}

/// A drop frame's body, `[DROP][count u32][text u8]`.
pub fn drop_body(count: u32, text: bool) -> [u8; 6] {
    let mut b = [0u8; 6];
    b[0] = DROP;
    b[1..5].copy_from_slice(&count.to_le_bytes());
    b[5] = u8::from(text);
    b
}

/// A task frame's body, `[TASK][what][executor u32 LE][task u32 LE]`.
pub fn task_body(what: TaskEvent, executor: u32, task: u32) -> [u8; 10] {
    let mut b = [0u8; 10];
    b[0] = TASK;
    b[1] = what as u8;
    b[2..6].copy_from_slice(&executor.to_le_bytes());
    b[6..10].copy_from_slice(&task.to_le_bytes());
    b
}

/// An interrupt slot's body, `[IRQ_SLOT][slot u8][irq u16 LE]`.
pub fn irq_slot_body(slot: u8, irq: u16) -> [u8; 4] {
    let [lo, hi] = irq.to_le_bytes();
    [IRQ_SLOT, slot, lo, hi]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_sites_sit_below_the_first_record() {
        for s in [
            HEARTBEAT, DROP, RUST_LOG, PANIC, TEXT, BACKTRACE, RECORD, IRQ_SLOT, TASK,
        ] {
            assert!(s <= LAST_RESERVED && usize::from(s) < FIRST_RECORD);
        }
    }

    #[test]
    fn the_heartbeat_body_holds_id_rate_ticks_and_drops() {
        let mut out = [0u8; 64];
        let n = heartbeat_body(&mut out, &[0xab, 0xcd], 1000, 1 << 33, 7);
        assert_eq!(
            &out[..n],
            &[
                0, 1, 2, 0xab, 0xcd, 0xe8, 3, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 7, 0, 0, 0
            ]
        );
        assert_eq!(
            heartbeat_body(&mut out, &[1; 40], 0, 0, 0),
            3 + HEARTBEAT_ID_MAX + 16
        );
    }

    #[test]
    fn text_bodies_carry_at_most_a_chunk() {
        let mut out = [0u8; 2 + TEXT_CHUNK];
        let n = text_body(&mut out, b"hi\n");
        assert_eq!(&out[..n], &[TEXT, 3, b'h', b'i', b'\n']);
        assert_eq!(text_body(&mut out, &[b'x'; 300]), 2 + TEXT_CHUNK);
    }

    #[test]
    fn small_bodies_hold_their_fields_little_endian() {
        assert_eq!(drop_body(0x0102_0304, true), [DROP, 4, 3, 2, 1, 1]);
        assert_eq!(
            task_body(TaskEvent::Begin, 0x10, 0x2000),
            [TASK, 2, 0x10, 0, 0, 0, 0, 0x20, 0, 0]
        );
        assert_eq!(irq_slot_body(16, 0x0149), [IRQ_SLOT, 16, 0x49, 0x01]);
    }

    #[test]
    fn a_task_event_reads_back_from_its_code() {
        for e in [
            TaskEvent::New,
            TaskEvent::Ready,
            TaskEvent::Begin,
            TaskEvent::End,
            TaskEvent::Gone,
            TaskEvent::Idle,
        ] {
            assert_eq!(TaskEvent::from_code(e as u8), Some(e));
        }
        assert_eq!(TaskEvent::from_code(6), None);
    }
}
