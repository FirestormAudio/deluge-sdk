//! The capture as tracks and what happens on them: span sites paired into begins and ends on their context's track,
//! task polls on their task's track under its executor, counters and stats as samples, everything else an instant on
//! the `log` track. The Perfetto writer and the view draw the same items.

use std::collections::HashMap;

use deluge_events::site::TaskEvent;
use deluge_events::site_record::{KIND_COUNTER, KIND_SPAN, KIND_STAT};
use deluge_events_decode::render::{span_parts, stat_parts};
use deluge_events_decode::stream::Event;
use deluge_events_decode::{Value, decode_args, render_text};

use crate::output::Context;

/// A counter sample: an integer or a double.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(untagged)]
pub enum Sample {
    Int(i64),
    Double(f64),
}

/// What a track shows: a tier's or an interrupt's spans, an executor (its tasks' parent), a task's polls, a counter,
/// or the instants of the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackKind {
    Tier,
    Irq,
    Executor,
    Task,
    Counter,
    Log,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// Tracks are numbered from 0 in the order they first appear.
    pub id: u32,
    pub kind: TrackKind,
    pub name: String,
    pub parent: Option<u32>,
    /// The stream context whose spans the track holds (the tiers 0–2, an interrupt's slot); none for an executor's,
    /// a task's, a counter's or the log's.
    pub context: Option<u8>,
}

/// One thing on the timeline, at device time `ts_ns`. A track is announced (`NewTrack`) before anything is on it.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    NewTrack(Track),
    Begin {
        track: u32,
        ts_ns: u64,
        name: String,
        site: Option<u64>,
    },
    End {
        track: u32,
        ts_ns: u64,
    },
    Sample {
        track: u32,
        ts_ns: u64,
        value: Sample,
    },
    Instant {
        track: u32,
        ts_ns: u64,
        name: String,
        site: Option<u64>,
    },
}

/// The tracks so far and the state that pairs begins with ends.
#[derive(Default)]
pub struct Timeline {
    tracks: Vec<Track>,
    /// Each track by whether it is a counter and its name: a counter never shares a span's track.
    by_name: HashMap<(bool, String), u32>,
    /// Each context's open spans, innermost last, by the track each began on: one ends there even if its context
    /// was named since.
    open: HashMap<u8, Vec<u32>>,
    /// The contexts the stream named (an interrupt's slot).
    context_names: HashMap<u8, String>,
    /// Each task's poll in progress, and when it was last woken and not yet polled.
    task_open: HashMap<String, bool>,
    task_woken: HashMap<String, u64>,
}

impl Timeline {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tracks(&self) -> impl Iterator<Item = &Track> {
        self.tracks.iter()
    }

    /// The name of context @p context's track: the tiers by name, a context the stream named by that, any other id
    /// by number.
    fn context_name(&self, context: u8) -> String {
        match context {
            0 => "interaction".into(),
            1 => "storage".into(),
            2 => "audio".into(),
            n => self
                .context_names
                .get(&n)
                .cloned()
                .unwrap_or_else(|| format!("context {n}")),
        }
    }

    fn context_kind(&self, context: u8) -> TrackKind {
        if self.context_names.contains_key(&context) {
            TrackKind::Irq
        } else {
            TrackKind::Tier
        }
    }

    /// The id of the track named @p name, announced in @p out the first time; @p context is the stream context whose
    /// spans it holds, if any.
    fn track(
        &mut self,
        out: &mut Vec<Item>,
        kind: TrackKind,
        name: &str,
        parent: Option<u32>,
        context: Option<u8>,
    ) -> u32 {
        let key = (kind == TrackKind::Counter, name.to_owned());
        if let Some(&id) = self.by_name.get(&key) {
            return id;
        }
        let id = self.tracks.len() as u32;
        let track = Track {
            id,
            kind,
            name: name.to_owned(),
            parent,
            context,
        };
        self.by_name.insert(key, id);
        self.tracks.push(track.clone());
        out.push(Item::NewTrack(track));
        id
    }

    /// What @p e puts on the timeline, its ticks turned to device time by @p ns.
    pub fn push(&mut self, ctx: &Context, ns: impl Fn(u64) -> u64, e: &Event) -> Vec<Item> {
        let mut out = Vec::new();
        match e {
            Event::Log { ticks, id, args } => {
                let Some(s) = ctx.sites.get(id) else {
                    return out;
                };
                let site = s.site();
                let ts_ns = ns(*ticks);
                match s.kind {
                    KIND_SPAN => match span_parts(args) {
                        Some((_, context, true)) => {
                            if let Some(track) = self.open.get_mut(&context).and_then(Vec::pop) {
                                out.push(Item::End { track, ts_ns });
                            }
                        }
                        Some((_, context, false)) => {
                            let (kind, name) =
                                (self.context_kind(context), self.context_name(context));
                            let track = self.track(&mut out, kind, &name, None, Some(context));
                            self.open.entry(context).or_default().push(track);
                            out.push(Item::Begin {
                                track,
                                ts_ns,
                                name: render_text(&site, args),
                                site: Some(*id),
                            });
                        }
                        None => {}
                    },
                    KIND_COUNTER => {
                        let value = match decode_args(&s.arg_types, args).as_deref() {
                            Some([Value::U(n)]) => {
                                i64::try_from(*n).map_or(Sample::Double(*n as f64), Sample::Int)
                            }
                            Some([Value::I(n)]) => Sample::Int(*n),
                            Some([Value::F(f)]) => Sample::Double(*f),
                            Some([Value::Bool(b)]) => Sample::Int(i64::from(*b)),
                            _ => return out,
                        };
                        let name = format!("{} {}", s.channel, s.format);
                        let track = self.track(&mut out, TrackKind::Counter, &name, None, None);
                        out.push(Item::Sample {
                            track,
                            ts_ns,
                            value,
                        });
                    }
                    KIND_STAT => {
                        if let Some((count, _, max, sum)) = stat_parts(args) {
                            let mean = if count == 0 {
                                0.0
                            } else {
                                sum as f64 / f64::from(count)
                            };
                            let name = format!("{} {}", s.channel, s.format);
                            let t = self.track(
                                &mut out,
                                TrackKind::Counter,
                                &format!("{name} mean"),
                                None,
                                None,
                            );
                            out.push(Item::Sample {
                                track: t,
                                ts_ns,
                                value: Sample::Double(mean),
                            });
                            let t = self.track(
                                &mut out,
                                TrackKind::Counter,
                                &format!("{name} max"),
                                None,
                                None,
                            );
                            out.push(Item::Sample {
                                track: t,
                                ts_ns,
                                value: Sample::Int(i64::from(max)),
                            });
                        }
                    }
                    _ => self.instant(&mut out, ts_ns, render_text(&site, args), Some(*id)),
                }
            }
            Event::Text { ticks, line } => self.instant(&mut out, ns(*ticks), line.clone(), None),
            Event::RustLog { ticks, message, .. } => {
                self.instant(&mut out, ns(*ticks), message.clone(), None)
            }
            Event::Panic { ticks, message } => {
                self.instant(&mut out, ns(*ticks), format!("PANIC: {message}"), None)
            }
            // Frames were lost here: a span open now may have ended among them, and an end after this point must not
            // close a span begun before.
            Event::Drop { ticks, .. } | Event::Resync { ticks, .. } => {
                let ts_ns = ns(*ticks);
                let mut open: Vec<(u8, Vec<u32>)> = self.open.drain().collect();
                open.sort_unstable_by_key(|&(context, _)| context);
                for (_, tracks) in open {
                    out.extend(
                        tracks
                            .into_iter()
                            .rev()
                            .map(|track| Item::End { track, ts_ns }),
                    );
                }
                // A task running now may have ended among them too, and a wake before this point says nothing of
                // how long a poll after it waited.
                let mut running: Vec<String> = self
                    .task_open
                    .drain()
                    .filter_map(|(name, open)| open.then_some(name))
                    .collect();
                running.sort_unstable();
                out.extend(running.into_iter().map(|name| Item::End {
                    track: self.by_name[&(false, format!("task {name}"))],
                    ts_ns,
                }));
                self.task_woken.clear();
            }
            Event::IrqSlot { slot, irq, .. } => {
                self.context_names.insert(*slot, format!("irq {irq}"));
            }
            Event::Task {
                ticks,
                executor,
                task,
                what,
            } => self.task(&mut out, ctx, ns(*ticks), *executor, *task, *what),
            _ => {}
        }
        out
    }

    fn instant(&mut self, out: &mut Vec<Item>, ts_ns: u64, name: String, site: Option<u64>) {
        let track = self.track(out, TrackKind::Log, "log", None, None);
        out.push(Item::Instant {
            track,
            ts_ns,
            name,
            site,
        });
    }

    /// A task's poll as a span on its track `task <name>` under its executor's, and its wait since it was woken as a
    /// sample of the counter `<name> wait us`. An end whose begin was lost closes nothing.
    fn task(
        &mut self,
        out: &mut Vec<Item>,
        ctx: &Context,
        ts_ns: u64,
        executor: u32,
        task: u32,
        what: TaskEvent,
    ) {
        let name = ctx.data_name(task);
        match what {
            TaskEvent::Ready => {
                self.task_woken.entry(name).or_insert(ts_ns);
            }
            TaskEvent::Begin => {
                let parent = self.track(
                    out,
                    TrackKind::Executor,
                    &ctx.data_name(executor),
                    None,
                    None,
                );
                let track = self.track(
                    out,
                    TrackKind::Task,
                    &format!("task {name}"),
                    Some(parent),
                    None,
                );
                self.task_open.insert(name.clone(), true);
                out.push(Item::Begin {
                    track,
                    ts_ns,
                    name: name.clone(),
                    site: None,
                });
                if let Some(woken) = self.task_woken.remove(&name) {
                    let wait = ts_ns.saturating_sub(woken) as f64 / 1_000.0;
                    let t = self.track(
                        out,
                        TrackKind::Counter,
                        &format!("{name} wait us"),
                        None,
                        None,
                    );
                    out.push(Item::Sample {
                        track: t,
                        ts_ns,
                        value: Sample::Double(wait),
                    });
                }
            }
            TaskEvent::End | TaskEvent::Gone => {
                if self.task_open.insert(name.clone(), false) == Some(true) {
                    let track = self.by_name[&(false, format!("task {name}"))];
                    out.push(Item::End { track, ts_ns });
                }
            }
            // An idle carries no task (its id is 0).
            TaskEvent::New | TaskEvent::Idle => {}
        }
    }
}
