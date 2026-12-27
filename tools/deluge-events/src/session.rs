//! A stream being decoded: the decoder, and the ELF its records come from, found by the build id its heartbeats name
//! (or given), or built from the records a host stream carries inline. Log events that arrive before the ELF is known
//! wait for it, and what follows them waits too, to keep the order.

use std::fmt;
use std::path::PathBuf;

use deluge_events_decode::stream::{Decoder, Event};

use crate::elf::Elf;
use crate::output::{Context, hex};
use crate::{find_by_build_id, load};

/// Something about the stream's ELF worth telling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Note {
    /// The stream's build id is not the given ELF's (`elf` is `None` when that has no build id).
    ElfMismatch {
        stream: Vec<u8>,
        elf: Option<Vec<u8>>,
    },
    /// No ELF in the search directories has the stream's build id.
    ElfMissing(Vec<u8>),
    /// The stream names an image it did not name before: the first, or one flashed while the stream ran.
    NewImage(Vec<u8>),
}

impl fmt::Display for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Note::ElfMismatch { stream, elf } => write!(
                f,
                "the stream's build id {} is not the ELF's {}",
                hex(stream),
                elf.as_deref().map_or("(none)".into(), hex)
            ),
            Note::ElfMissing(id) => write!(f, "no ELF with build id {} found", hex(id)),
            Note::NewImage(id) => write!(f, "the stream names image {}", hex(id)),
        }
    }
}

/// The stream's tick rate, as its last heartbeat gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    pub tick_hz: u32,
}

impl Clock {
    /// @p ticks in device nanoseconds.
    pub fn ns(self, ticks: u64) -> u64 {
        (u128::from(ticks) * 1_000_000_000 / u128::from(self.tick_hz.max(1))) as u64
    }

    /// @p ticks in seconds.
    pub fn seconds(self, ticks: u64) -> f64 {
        ticks as f64 / f64::from(self.tick_hz)
    }
}

/// What a session hands on: an event ready to show, with the context it decodes against, or a note.
pub enum Step<'a> {
    Event(&'a Context, Clock, Event),
    Note(Note),
}

pub struct Session {
    decoder: Decoder,
    ctx: Option<Context>,
    no_elf: Context,
    elf_given: bool,
    dirs: Vec<PathBuf>,
    /// The build id the stream last named: a heartbeat naming another means another image is running.
    stream_id: Option<Vec<u8>>,
    waiting: Vec<Event>,
}

impl Session {
    /// A session against @p ctx, the given ELF's, or finding its ELF by build id among @p dirs and
    /// `$DELUGE_ELF_ARCHIVE`.
    pub fn new(ctx: Option<Context>, mut dirs: Vec<PathBuf>) -> Self {
        if let Some(archive) = std::env::var_os("DELUGE_ELF_ARCHIVE") {
            dirs.push(archive.into());
        }
        let mut decoder = Decoder::new();
        if let Some(c) = &ctx {
            decoder.set_records(c.sites.keys().copied());
        }
        Self {
            decoder,
            elf_given: ctx.is_some(),
            ctx,
            no_elf: Context::default(),
            dirs,
            stream_id: None,
            waiting: Vec::new(),
        }
    }

    /// Decodes @p bytes, handing @p on each event that is ready (in stream order, with the context in effect when it
    /// was decoded) and each note. A chunk's events share the clock as the whole chunk leaves it.
    pub fn feed(&mut self, bytes: &[u8], mut on: impl FnMut(Step<'_>)) {
        let events = self.decoder.feed(bytes);
        let clock = self.clock();
        for event in events {
            self.learn(&event, &mut on);
            let ready = self.ctx.is_some()
                || (self.waiting.is_empty() && !matches!(event, Event::Log { .. }));
            if !ready {
                self.waiting.push(event);
                continue;
            }
            let c = self.ctx.as_ref().unwrap_or(&self.no_elf);
            for e in std::mem::take(&mut self.waiting) {
                on(Step::Event(c, clock, e));
            }
            on(Step::Event(c, clock, event));
        }
    }

    /// The stream starts again, its connection lost and back: what the decoder held of the old one is dropped.
    pub fn restart(&mut self) {
        self.decoder.restart();
    }

    /// Hands on what still waits for an ELF, now the stream has ended: it decodes without records.
    pub fn finish(&mut self, mut on: impl FnMut(Step<'_>)) {
        let clock = self.clock();
        for e in std::mem::take(&mut self.waiting) {
            on(Step::Event(&self.no_elf, clock, e));
        }
    }

    /// The context events decode against now: the ELF's, the stream's inline records, or none.
    pub fn context(&self) -> &Context {
        self.ctx.as_ref().unwrap_or(&self.no_elf)
    }

    pub fn clock(&self) -> Clock {
        Clock {
            tick_hz: self.decoder.tick_hz,
        }
    }

    /// The build id the stream last named; empty for a host stream, `None` before its first heartbeat.
    pub fn build_id(&self) -> Option<&[u8]> {
        self.stream_id.as_deref()
    }

    /// What @p event tells about the ELF: a heartbeat naming an image, or a record carried inline.
    fn learn(&mut self, event: &Event, on: &mut impl FnMut(Step<'_>)) {
        if let Event::Heartbeat { build_id, .. } = event {
            // A stream that carries its records (the simulator's) needs no ELF: a heartbeat with no build id names
            // none, and each record joins the context before the frames that name it.
            if build_id.is_empty() && !self.elf_given {
                self.ctx.get_or_insert_with(Context::default);
            } else if self.stream_id.as_deref() != Some(build_id) {
                self.stream_id = Some(build_id.clone());
                if !build_id.is_empty() {
                    on(Step::Note(Note::NewImage(build_id.clone())));
                }
                if self.elf_given && !build_id.is_empty() {
                    let elf_id = self
                        .ctx
                        .as_ref()
                        .and_then(|c| c.elf.as_ref())
                        .and_then(Elf::build_id);
                    if elf_id.as_deref() != Some(build_id) {
                        on(Step::Note(Note::ElfMismatch {
                            stream: build_id.clone(),
                            elf: elf_id,
                        }));
                    }
                } else if !self.elf_given {
                    // The first image, or one flashed while the stream ran: its ELF from the archive.
                    self.ctx = Some(
                        match find_by_build_id(&self.dirs, build_id).map(|p| load(&p)) {
                            Some(Ok(c)) => {
                                self.decoder.set_records(c.sites.keys().copied());
                                c
                            }
                            _ => {
                                on(Step::Note(Note::ElfMissing(build_id.clone())));
                                Context::default()
                            }
                        },
                    );
                }
            }
        }
        if let Event::Record { id, site, .. } = event {
            self.ctx
                .get_or_insert_with(Context::default)
                .sites
                .insert(*id, site.clone());
        }
    }
}
