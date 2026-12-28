//! The timeline: span pairing, track naming, task polls and samples, from events built by hand.

use std::collections::BTreeMap;

use deluge_events::site::TaskEvent;
use deluge_events::site_record::{KIND_COUNTER, KIND_SPAN, KIND_STAT};
use deluge_events_decode::stream::{DeviceSite, Event};
use deluge_events_tool::output::Context;
use deluge_events_tool::timeline::{Item, Sample, Timeline, Track, TrackKind};

const SPAN: u64 = 16;
const COUNTER: u64 = 17;
const STAT: u64 = 18;

fn site(kind: u8, channel: &str, format: &str, arg_types: Vec<u8>) -> DeviceSite {
    DeviceSite {
        at: 0,
        kind,
        level: 1,
        arg_types,
        channel: channel.into(),
        format: format.into(),
        location: None,
    }
}

/// A span site (`audio render`), a counter of one u32 (`refill queue`), and a stat (`audio block`).
fn ctx() -> Context {
    let u32_code = deluge_events::ArgType::U32 as u8;
    let mut sites = BTreeMap::new();
    sites.insert(SPAN, site(KIND_SPAN, "audio", "render", vec![]));
    sites.insert(
        COUNTER,
        site(KIND_COUNTER, "refill", "queue", vec![u32_code]),
    );
    sites.insert(STAT, site(KIND_STAT, "audio", "block", vec![]));
    Context {
        sites,
        ..Context::default()
    }
}

/// A span frame's payload: its context, and the end bit for an end.
fn span(ticks: u64, context: u8, end: bool) -> Event {
    Event::Log {
        ticks,
        id: SPAN,
        args: vec![context | if end { 0x80 } else { 0 }],
    }
}

fn push(t: &mut Timeline, c: &Context, e: Event) -> Vec<Item> {
    t.push(c, |ticks| ticks * 1000, &e)
}

fn new_track(item: &Item) -> &Track {
    let Item::NewTrack(track) = item else {
        panic!("{item:?} is not a new track")
    };
    track
}

fn names(t: &Timeline) -> Vec<String> {
    t.tracks().map(|t| t.name.clone()).collect()
}

#[test]
fn a_span_opens_and_closes_on_its_contexts_track() {
    let (c, mut t) = (ctx(), Timeline::new());
    let begin = push(&mut t, &c, span(1, 2, false));
    let track = new_track(&begin[0]).clone();
    assert_eq!(
        (track.kind, track.name.as_str(), track.parent),
        (TrackKind::Tier, "audio", None)
    );
    assert_eq!(
        begin[1],
        Item::Begin {
            track: track.id,
            ts_ns: 1000,
            name: "render".into(),
            site: Some(SPAN)
        }
    );
    assert_eq!(
        push(&mut t, &c, span(3, 2, true)),
        vec![Item::End {
            track: track.id,
            ts_ns: 3000
        }]
    );
}

#[test]
fn each_context_has_its_own_named_track() {
    let (c, mut t) = (ctx(), Timeline::new());
    for context in [0, 1, 2, 23] {
        push(&mut t, &c, span(0, context, false));
    }
    assert_eq!(names(&t), ["interaction", "storage", "audio", "context 23"]);
}

#[test]
fn an_irq_slot_names_its_context_from_its_next_span_on() {
    let (c, mut t) = (ctx(), Timeline::new());
    push(
        &mut t,
        &c,
        Event::IrqSlot {
            ticks: 0,
            slot: 16,
            irq: 73,
        },
    );
    let items = push(&mut t, &c, span(1, 16, false));
    assert_eq!(
        (
            new_track(&items[0]).kind,
            new_track(&items[0]).name.as_str()
        ),
        (TrackKind::Irq, "irq 73")
    );
    push(&mut t, &c, span(1, 17, false));
    assert_eq!(names(&t), ["irq 73", "context 17"]);
}

#[test]
fn a_span_open_when_its_context_is_named_ends_on_the_track_it_began_on() {
    let (c, mut t) = (ctx(), Timeline::new());
    push(&mut t, &c, span(1, 17, false));
    push(
        &mut t,
        &c,
        Event::IrqSlot {
            ticks: 1,
            slot: 17,
            irq: 73,
        },
    );
    assert_eq!(
        push(&mut t, &c, span(2, 17, true)),
        vec![Item::End {
            track: 0,
            ts_ns: 2000
        }]
    );
    let begin = push(&mut t, &c, span(3, 17, false));
    assert_eq!(new_track(&begin[0]).name, "irq 73");
    let after = new_track(&begin[0]).id;
    assert_eq!(
        push(&mut t, &c, Event::Drop { ticks: 4, count: 1 }),
        vec![Item::End {
            track: after,
            ts_ns: 4000
        }]
    );
}

#[test]
fn a_tier_or_interrupt_track_names_its_context_and_a_task_track_none() {
    let c = ctx();
    c.data_names.borrow_mut().insert(0x100, "AUDIO_EXEC".into());
    c.data_names.borrow_mut().insert(0x200, "blink".into());
    let mut t = Timeline::new();
    push(&mut t, &c, span(0, 1, false));
    push(
        &mut t,
        &c,
        Event::IrqSlot {
            ticks: 0,
            slot: 16,
            irq: 73,
        },
    );
    push(&mut t, &c, span(1, 16, false));
    push(
        &mut t,
        &c,
        Event::Task {
            ticks: 2,
            executor: 0x100,
            task: 0x200,
            what: TaskEvent::Begin,
        },
    );
    let context = |name: &str| t.tracks().find(|k| k.name == name).unwrap().context;
    assert_eq!(context("storage"), Some(1));
    assert_eq!(context("irq 73"), Some(16));
    assert_eq!(context("AUDIO_EXEC"), None);
    assert_eq!(context("task blink"), None);
}

#[test]
fn an_end_whose_begin_was_lost_closes_nothing() {
    let (c, mut t) = (ctx(), Timeline::new());
    push(&mut t, &c, span(1, 2, false));
    assert_eq!(push(&mut t, &c, span(2, 2, true)).len(), 1);
    assert!(push(&mut t, &c, span(3, 2, true)).is_empty());
}

#[test]
fn a_drop_ends_every_open_span_and_later_ends_close_nothing() {
    let (c, mut t) = (ctx(), Timeline::new());
    push(&mut t, &c, span(1, 2, false));
    push(&mut t, &c, span(2, 2, false));
    push(&mut t, &c, span(3, 0, false));
    let ends = push(&mut t, &c, Event::Drop { ticks: 5, count: 3 });
    assert_eq!(ends.len(), 3);
    assert!(
        ends.iter()
            .all(|i| matches!(i, Item::End { ts_ns: 5000, .. }))
    );
    assert!(push(&mut t, &c, span(6, 2, true)).is_empty());
    // A resync loses frames the same way.
    push(&mut t, &c, span(7, 2, false));
    assert_eq!(
        push(&mut t, &c, Event::Resync { ticks: 8, bytes: 9 }).len(),
        1
    );
}

#[test]
fn a_tasks_polls_are_spans_on_its_track_under_its_executor_and_its_wait_a_sample() {
    let c = ctx();
    c.data_names.borrow_mut().insert(0x100, "AUDIO_EXEC".into());
    c.data_names
        .borrow_mut()
        .insert(0x200, "heartbeat_task".into());
    c.data_names.borrow_mut().insert(0x300, "pic_pump".into());
    let mut t = Timeline::new();
    let task = |ticks, task, what| Event::Task {
        ticks,
        executor: 0x100,
        task,
        what,
    };
    assert!(push(&mut t, &c, task(100, 0x200, TaskEvent::Ready)).is_empty());
    let begin = push(&mut t, &c, task(130, 0x200, TaskEvent::Begin));
    let (exec, poll) = (new_track(&begin[0]).clone(), new_track(&begin[1]).clone());
    assert_eq!(
        (exec.kind, exec.name.as_str()),
        (TrackKind::Executor, "AUDIO_EXEC")
    );
    assert_eq!(
        (poll.kind, poll.name.as_str(), poll.parent),
        (TrackKind::Task, "task heartbeat_task", Some(exec.id))
    );
    assert_eq!(
        begin[2],
        Item::Begin {
            track: poll.id,
            ts_ns: 130_000,
            name: "heartbeat_task".into(),
            site: None
        }
    );
    let wait = new_track(&begin[3]).clone();
    assert_eq!(
        (wait.kind, wait.name.as_str()),
        (TrackKind::Counter, "heartbeat_task wait us")
    );
    assert_eq!(
        begin[4],
        Item::Sample {
            track: wait.id,
            ts_ns: 130_000,
            value: Sample::Double(30.0)
        }
    );
    assert_eq!(
        push(&mut t, &c, task(180, 0x200, TaskEvent::End)),
        vec![Item::End {
            track: poll.id,
            ts_ns: 180_000
        }]
    );
    // An end with no begin (lost before the capture) is not a span's end.
    assert!(push(&mut t, &c, task(190, 0x300, TaskEvent::End)).is_empty());
}

#[test]
fn a_drop_ends_the_tasks_running_and_forgets_their_wakes() {
    let c = ctx();
    c.data_names.borrow_mut().insert(0x100, "EXECUTOR".into());
    c.data_names
        .borrow_mut()
        .insert(0x200, "render_task".into());
    c.data_names.borrow_mut().insert(0x300, "pic_pump".into());
    let mut t = Timeline::new();
    let task = |ticks, task, what| Event::Task {
        ticks,
        executor: 0x100,
        task,
        what,
    };
    let begin = push(&mut t, &c, task(100, 0x200, TaskEvent::Begin));
    let poll = new_track(&begin[1]).id;
    push(&mut t, &c, task(110, 0x300, TaskEvent::Ready));
    // Frames were lost: render_task's end, and maybe pic_pump's poll, among them.
    assert_eq!(
        push(
            &mut t,
            &c,
            Event::Drop {
                ticks: 150,
                count: 9
            }
        ),
        vec![Item::End {
            track: poll,
            ts_ns: 150_000
        }]
    );
    // An end after the drop closes no span begun before it.
    assert!(push(&mut t, &c, task(160, 0x200, TaskEvent::End)).is_empty());
    // A poll after the drop measures no wait from a wake before it.
    let begin = push(&mut t, &c, task(170, 0x300, TaskEvent::Begin));
    assert!(
        !begin.iter().any(|i| matches!(i, Item::Sample { .. })),
        "{begin:?}"
    );
}

#[test]
fn a_counter_sample_lands_on_its_own_counter_track() {
    let (c, mut t) = (ctx(), Timeline::new());
    push(&mut t, &c, span(0, 2, false));
    let items = push(
        &mut t,
        &c,
        Event::Log {
            ticks: 5,
            id: COUNTER,
            args: 7u32.to_le_bytes().to_vec(),
        },
    );
    let track = new_track(&items[0]).clone();
    assert_eq!(
        (track.kind, track.name.as_str()),
        (TrackKind::Counter, "refill queue")
    );
    assert_eq!(
        items[1],
        Item::Sample {
            track: track.id,
            ts_ns: 5000,
            value: Sample::Int(7)
        }
    );
}

#[test]
fn a_stat_is_a_mean_and_a_max_sample() {
    let (c, mut t) = (ctx(), Timeline::new());
    let mut args = Vec::new();
    for word in [4u32, 1, 9] {
        args.extend(word.to_le_bytes());
    }
    args.extend(20u64.to_le_bytes());
    let items = push(
        &mut t,
        &c,
        Event::Log {
            ticks: 1,
            id: STAT,
            args,
        },
    );
    assert_eq!(names(&t), ["audio block mean", "audio block max"]);
    assert_eq!(
        items[1],
        Item::Sample {
            track: 0,
            ts_ns: 1000,
            value: Sample::Double(5.0)
        }
    );
    assert_eq!(
        items[3],
        Item::Sample {
            track: 1,
            ts_ns: 1000,
            value: Sample::Int(9)
        }
    );
}

#[test]
fn a_counter_named_like_a_context_has_its_own_track() {
    let mut c = ctx();
    c.sites.insert(
        COUNTER,
        site(
            KIND_COUNTER,
            "audio",
            "",
            vec![deluge_events::ArgType::U32 as u8],
        ),
    );
    c.sites.get_mut(&COUNTER).unwrap().format = String::new();
    let mut t = Timeline::new();
    push(&mut t, &c, span(0, 2, false));
    push(
        &mut t,
        &c,
        Event::Log {
            ticks: 1,
            id: COUNTER,
            args: 1u32.to_le_bytes().to_vec(),
        },
    );
    let kinds: Vec<_> = t.tracks().map(|t| t.kind).collect();
    assert_eq!(kinds, [TrackKind::Tier, TrackKind::Counter]);
}

#[test]
fn log_lines_text_and_panics_are_instants_on_the_log_track() {
    let (c, mut t) = (ctx(), Timeline::new());
    let items = push(
        &mut t,
        &c,
        Event::Text {
            ticks: 1,
            line: "hello".into(),
        },
    );
    assert_eq!(
        (
            new_track(&items[0]).kind,
            new_track(&items[0]).name.as_str()
        ),
        (TrackKind::Log, "log")
    );
    assert_eq!(
        items[1],
        Item::Instant {
            track: 0,
            ts_ns: 1000,
            name: "hello".into(),
            site: None
        }
    );
    let items = push(
        &mut t,
        &c,
        Event::Panic {
            ticks: 2,
            message: "boom".into(),
        },
    );
    assert_eq!(
        items,
        vec![Item::Instant {
            track: 0,
            ts_ns: 2000,
            name: "PANIC: boom".into(),
            site: None
        }]
    );
}
