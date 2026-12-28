//! Timeline items and decoded events gathered into the protocol's batches: spans paired into rows (an open one sent
//! open, again in each batch until it closes), samples, log lines with their rendered text and fields, and drops.

use deluge_events::ArgType;
use deluge_events::site_record::{KIND_COUNTER, KIND_SPAN, KIND_STAT, LEVEL_NAMES};
use deluge_events_decode::stream::Event;
use deluge_events_decode::{Piece, event_name, parse, render_json, render_text};
use deluge_events_tool::output::{Context, kind_name};
use deluge_events_tool::timeline::{Item, Sample};
use serde_json::{Value, json};

use super::protocol::{Batch, EventRow, FieldInfo, SiteInfo};

/// A span begun and not yet ended: its track, begin, site and text.
type Open = (u32, u64, Option<u64>, String);

#[derive(Default)]
pub(crate) struct Batcher {
    batch: Batch,
    open: Vec<Open>,
    /// Whether anything was added since the last batch was taken.
    fresh: bool,
}

impl Batcher {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Adds one decoded event, at device time @p t_ns, and the timeline items it produced.
    pub(crate) fn add(&mut self, ctx: &Context, t_ns: u64, e: &Event, items: &[Item]) {
        for item in items {
            match item {
                Item::Begin {
                    track,
                    ts_ns,
                    name,
                    site,
                } => {
                    self.open.push((*track, *ts_ns, *site, name.clone()));
                    self.fresh = true;
                }
                Item::End { track, ts_ns } => {
                    if let Some(i) = self.open.iter().rposition(|o| o.0 == *track) {
                        let (track, begin, site, text) = self.open.remove(i);
                        self.batch
                            .spans
                            .push((track, begin, Some(*ts_ns), site, text));
                    }
                }
                Item::Sample {
                    track,
                    ts_ns,
                    value,
                } => {
                    let v = match value {
                        Sample::Int(i) => *i as f64,
                        Sample::Double(d) => *d,
                    };
                    self.batch.samples.push((*track, *ts_ns, v));
                }
                // Instants are sent as events, from the event itself; tracks as they appear, by the engine.
                Item::Instant { .. } | Item::NewTrack(_) => {}
            }
        }
        if let Some(row) = event_row(ctx, t_ns, e) {
            self.batch.events.push(row);
        }
        if let Event::Drop { count, .. } = e {
            self.batch.drops.push((t_ns, *count));
        }
        self.fresh |= !self.batch.is_empty();
    }

    /// A line of the view's own at @p t_ns, on no site: a mark, or something about the stream.
    /// A mark at device time @p t_ns: a mark, and a line of its label.
    pub(crate) fn mark(&mut self, t_ns: u64, label: String) {
        self.batch.marks.push((t_ns, label.clone()));
        self.note(t_ns, label);
    }

    pub(crate) fn note(&mut self, t_ns: u64, text: String) {
        self.batch.events.push((t_ns, None, text, json!({})));
        self.fresh = true;
    }

    /// The batch so far, every span still open in it as `[track, t_begin, null, …]`; empties it. `None` when nothing
    /// was added since the last.
    pub(crate) fn take(&mut self) -> Option<Batch> {
        if !std::mem::take(&mut self.fresh) {
            return None;
        }
        let mut batch = std::mem::take(&mut self.batch);
        batch.spans.extend(
            self.open
                .iter()
                .map(|(track, begin, site, text)| (*track, *begin, None, *site, text.clone())),
        );
        Some(batch)
    }
}

/// @p e as an event row: a log or contract site's frame, text, a Rust log line or a panic; `None` for what is drawn
/// on tracks (spans, counters, stats) or is about the stream.
fn event_row(ctx: &Context, t_ns: u64, e: &Event) -> Option<EventRow> {
    Some(match e {
        Event::Log { id, args, .. } => match ctx.sites.get(id) {
            Some(s) if matches!(s.kind, KIND_SPAN | KIND_COUNTER | KIND_STAT) => return None,
            Some(s) => {
                let site = s.site();
                let json: Value =
                    serde_json::from_str(&render_json(&site, args)).unwrap_or(Value::Null);
                let fields = json.get("fields").cloned().unwrap_or_else(|| json!({}));
                (t_ns, Some(*id), render_text(&site, args), fields)
            }
            None => (
                t_ns,
                Some(*id),
                format!("<no record for site {id:#x}>"),
                json!({}),
            ),
        },
        Event::Text { line, .. } => (t_ns, None, line.clone(), json!({})),
        Event::RustLog {
            level,
            target,
            message,
            ..
        } => (
            t_ns,
            None,
            message.clone(),
            json!({ "target": target, "level": LEVEL_NAMES.get(usize::from(*level)).copied().unwrap_or("?") }),
        ),
        Event::Panic { message, .. } => (t_ns, None, format!("PANIC: {message}"), json!({})),
        Event::Resync { bytes, .. } => (
            t_ns,
            None,
            format!("{bytes} bytes passed over to find the next whole frame"),
            json!({}),
        ),
        _ => return None,
    })
}

/// Merges @p next into @p into: what a subscriber that has fallen behind gets instead of a queue. A span sent open
/// and since closed is sent once, closed.
pub(crate) fn coalesce(into: &mut Batch, next: Batch) {
    into.events.extend(next.events);
    into.samples.extend(next.samples);
    into.drops.extend(next.drops);
    for span in next.spans {
        match into
            .spans
            .iter_mut()
            .find(|s| s.0 == span.0 && s.1 == span.1 && s.2.is_none())
        {
            Some(open) => *open = span,
            None => into.spans.push(span),
        }
    }
    into.range = next.range.or(into.range);
    into.marks.extend(next.marks);
}

/// The name of an argument type, as the page shows a field's.
fn type_name(code: u8) -> &'static str {
    match ArgType::from_code(code) {
        Some(ArgType::U8) => "u8",
        Some(ArgType::U16) => "u16",
        Some(ArgType::U32) => "u32",
        Some(ArgType::U64) => "u64",
        Some(ArgType::I8) => "i8",
        Some(ArgType::I16) => "i16",
        Some(ArgType::I32) => "i32",
        Some(ArgType::I64) => "i64",
        Some(ArgType::Bool) => "bool",
        Some(ArgType::F32) => "f32",
        Some(ArgType::F64) => "f64",
        Some(ArgType::Str) => "str",
        None => "?",
    }
}

/// Every site of @p ctx as the `sites` message lists them: its fields by name (or index) and type, its location.
pub(crate) fn site_infos(ctx: &Context) -> Vec<SiteInfo> {
    ctx.sites
        .iter()
        .map(|(&id, s)| {
            let names: Vec<Option<String>> = parse(&s.format)
                .map(|pieces| {
                    pieces
                        .into_iter()
                        .filter_map(|p| match p {
                            Piece::Arg { name, .. } => Some(name.map(str::to_owned)),
                            Piece::Text(_) => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let fields = s
                .arg_types
                .iter()
                .enumerate()
                .map(|(i, &code)| FieldInfo {
                    name: names
                        .get(i)
                        .cloned()
                        .flatten()
                        .unwrap_or_else(|| i.to_string()),
                    ty: type_name(code).to_owned(),
                })
                .collect();
            let location = ctx.location_of(s);
            SiteInfo {
                id,
                kind: kind_name(s.kind),
                channel: s.channel.clone(),
                level: LEVEL_NAMES
                    .get(usize::from(s.level))
                    .copied()
                    .unwrap_or("?"),
                name: event_name(&s.format).map(str::to_owned),
                format: s.format.clone(),
                fields,
                file: location.map(|(f, _)| f.to_owned()),
                line: location.map(|(_, l)| l),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use deluge_events::site_record::KIND_LOG;
    use deluge_events_decode::stream::DeviceSite;
    use deluge_events_tool::timeline::Timeline;
    use std::collections::BTreeMap;

    fn site(kind: u8, channel: &str, format: &str, arg_types: Vec<u8>) -> DeviceSite {
        DeviceSite {
            at: 0,
            kind,
            level: 2,
            arg_types,
            channel: channel.into(),
            format: format.into(),
            location: Some(("src/a.rs".into(), 12)),
        }
    }

    /// A span site (16, `audio render`) and a log site (18, `OPEN path={path}`, one string).
    fn ctx() -> Context {
        let mut sites = BTreeMap::new();
        sites.insert(16, site(KIND_SPAN, "audio", "render", vec![]));
        sites.insert(
            18,
            site(
                KIND_LOG,
                "storage",
                "OPEN path={path}",
                vec![ArgType::Str as u8],
            ),
        );
        Context {
            sites,
            ..Context::default()
        }
    }

    fn span(ticks: u64, context: u8, end: bool) -> Event {
        Event::Log {
            ticks,
            id: 16,
            args: vec![context | if end { 0x80 } else { 0 }],
        }
    }

    fn add(b: &mut Batcher, t: &mut Timeline, c: &Context, e: Event) {
        let ticks = match &e {
            Event::Log { ticks, .. } | Event::Drop { ticks, .. } => *ticks,
            _ => 0,
        };
        let items = t.push(c, |x| x * 1000, &e);
        b.add(c, ticks * 1000, &e, &items);
    }

    #[test]
    fn a_span_open_across_batches_is_sent_open_then_closed() {
        let (c, mut t, mut b) = (ctx(), Timeline::new(), Batcher::new());
        add(&mut b, &mut t, &c, span(1, 2, false));
        assert_eq!(
            b.take().unwrap().spans,
            [(0, 1000, None, Some(16), "render".into())]
        );
        assert_eq!(b.take(), None, "nothing new, nothing sent");
        add(&mut b, &mut t, &c, span(4, 2, true));
        assert_eq!(
            b.take().unwrap().spans,
            [(0, 1000, Some(4000), Some(16), "render".into())]
        );
    }

    #[test]
    fn a_drop_closes_the_open_spans_at_the_drop_and_is_reported() {
        let (c, mut t, mut b) = (ctx(), Timeline::new(), Batcher::new());
        add(&mut b, &mut t, &c, span(1, 2, false));
        add(&mut b, &mut t, &c, Event::Drop { ticks: 3, count: 7 });
        let got = b.take().unwrap();
        assert_eq!(
            got.spans,
            [(0, 1000, Some(3000), Some(16), "render".into())]
        );
        assert_eq!(got.drops, [(3000, 7)]);
    }

    #[test]
    fn log_lines_are_events_with_their_rendered_text_and_fields() {
        let (c, mut t, mut b) = (ctx(), Timeline::new(), Batcher::new());
        let mut args = vec![5];
        args.extend(b"a.wav");
        add(
            &mut b,
            &mut t,
            &c,
            Event::Log {
                ticks: 5,
                id: 18,
                args,
            },
        );
        let got = b.take().unwrap();
        assert_eq!(got.events.len(), 1);
        let (t_ns, site, text, fields) = &got.events[0];
        assert_eq!(
            (*t_ns, *site, text.as_str()),
            (5000, Some(18), "OPEN path=a.wav")
        );
        assert_eq!(fields["path"], "a.wav");
    }

    #[test]
    fn coalescing_keeps_everything_in_order_and_one_copy_of_each_span() {
        let mut a = Batch {
            spans: vec![(0, 1, None, None, "s".into())],
            drops: vec![(1, 1)],
            ..Batch::default()
        };
        let b = Batch {
            spans: vec![(0, 1, Some(5), None, "s".into())],
            drops: vec![(6, 2)],
            ..Batch::default()
        };
        coalesce(&mut a, b);
        assert_eq!(a.spans, [(0, 1, Some(5), None, "s".into())]);
        assert_eq!(a.drops, [(1, 1), (6, 2)]);
    }

    #[test]
    fn sites_are_listed_with_their_fields_names_and_locations() {
        let infos = site_infos(&ctx());
        let open = infos.iter().find(|s| s.id == 18).unwrap();
        assert_eq!(
            (open.kind, open.channel.as_str(), open.level),
            ("log", "storage", "info")
        );
        assert_eq!(open.name.as_deref(), Some("OPEN"));
        assert_eq!(
            open.fields,
            [FieldInfo {
                name: "path".into(),
                ty: "str".into()
            }]
        );
        assert_eq!(
            (open.file.as_deref(), open.line),
            (Some("src/a.rs"), Some(12))
        );
    }
}
