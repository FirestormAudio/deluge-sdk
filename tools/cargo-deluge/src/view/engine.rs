//! The view's engine: a source's bytes decoded against the image's ELF, recorded to a `.dcap` capture and drawn as
//! the protocol's batches for every page that subscribes; faults, with the ring's unread bytes read after one; and the
//! page's requests (a channel's level, a time range from the capture, recording, marks).

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deluge_events::channel_hash;
use deluge_events::site_record::LEVEL_NAMES;
use deluge_events_decode::stream::Event;
use deluge_events_tool::output::{Context, hex};
use deluge_events_tool::session::{Note, Session, Step};
use deluge_events_tool::timeline::{Item, Timeline, Track};
use sha2::{Digest, Sha256};

use super::batch::{Batcher, coalesce, site_infos};
use super::dcap::{self, Chunk};
use super::fault::{attach_backtrace, fault_of};
use super::protocol::{
    Batch, ChannelLevel, Fault, In, Out, PostmortemRead, Range, RecordAction, TrackInfo,
};
use super::source::{Read, Source, Transport};

/// A page's end of the engine: serialized messages, in a bounded channel.
pub(crate) type Subscriber = SyncSender<String>;

/// How many messages a subscriber's channel holds.
pub(crate) const SUBSCRIBER_DEPTH: usize = 64;

/// How often batches go out, and status.
const BATCH_EVERY: Duration = Duration::from_millis(50);
const STATUS_EVERY: Duration = Duration::from_secs(1);

/// How much stream a capture holds before the first heartbeat names the image (the header needs its build id).
const HELD_MAX: usize = 1 << 20;

/// The ring's rest after a fault, read from the halted device: J-Link only. The engine halts the core, feeds what the
/// source already holds (the bytes read from the ring before the halt), then reads the rest.
pub(crate) trait Postmortem: Send {
    /// Stops the core, so the ring holds still.
    fn halt(&mut self) -> io::Result<()>;
    /// The ring's unread bytes, oldest first, marked read so the probe does not send them too.
    fn read_rest(&mut self) -> io::Result<Vec<u8>>;
}

pub(crate) struct Options {
    /// The ELF to decode against; else the one whose build id the stream names, among `elf_dirs`.
    pub elf: Option<PathBuf>,
    pub elf_dirs: Vec<PathBuf>,
    /// Where captures are written.
    pub capture_dir: PathBuf,
    /// The capture being played back: nothing is recorded, and time ranges are read from it.
    pub replay_of: Option<PathBuf>,
    pub postmortem: Option<Box<dyn Postmortem>>,
}

/// The time of a batch's first row, of any kind.
fn first_time(b: &Batch) -> Option<u64> {
    let times = b.events.iter().map(|e| e.0);
    let times = times.chain(b.spans.iter().map(|s| s.1));
    let times = times.chain(b.samples.iter().map(|s| s.1));
    times.chain(b.drops.iter().map(|d| d.0)).min()
}

fn json(out: &Out) -> String {
    serde_json::to_string(out).expect("a message always serializes")
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// @p ms since the epoch as `yyyymmdd-hhmmss`, UTC.
fn utc_stamp(ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // Days to a civil date (proleptic Gregorian), eras of 400 years from 0000-03-01.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// The device's answer to a level command, `CHANNEL-LEVEL hash=<8 hex> level=<n> records=<n>`: the hash and level.
fn confirmation(message: &str) -> Option<(u32, u8)> {
    let mut words = message.strip_prefix("CHANNEL-LEVEL ")?.split(' ');
    let hash = u32::from_str_radix(words.next()?.strip_prefix("hash=")?, 16).ok()?;
    let level = words.next()?.strip_prefix("level=")?.parse().ok()?;
    Some((hash, level))
}

/// A page subscribed to the engine. Control messages queue (they are few, and each matters); batches do not: one
/// that finds the channel full waits as the subscriber's one pending batch, and the next coalesces into it.
struct Sub {
    tx: Subscriber,
    control: VecDeque<String>,
    pending: Option<Batch>,
    gone: bool,
}

impl Sub {
    fn send(&mut self, msg: String) -> Result<(), String> {
        match self.tx.try_send(msg) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(m)) => Err(m),
            Err(TrySendError::Disconnected(_)) => {
                self.gone = true;
                Ok(())
            }
        }
    }

    /// Sends what waits, control first, as far as the channel takes it.
    fn flush(&mut self) {
        while let Some(m) = self.control.pop_front() {
            if let Err(m) = self.send(m) {
                self.control.push_front(m);
                return;
            }
        }
        if let Some(b) = self.pending.take() {
            let out = Out::Batch(b);
            if self.send(json(&out)).is_err() {
                let Out::Batch(b) = out else { unreachable!() };
                self.pending = Some(b);
            }
        }
    }

    fn control(&mut self, msg: String) {
        self.control.push_back(msg);
        self.flush();
    }

    fn batch(&mut self, b: Batch) {
        match &mut self.pending {
            Some(p) => coalesce(p, b),
            None => self.pending = Some(b),
        }
        self.flush();
    }

    /// A status goes only when nothing waits; the next replaces a dropped one.
    fn status(&mut self, msg: String) {
        if self.control.is_empty() && self.pending.is_none() {
            let _ = self.send(msg);
        }
    }
}

struct Capture {
    writer: dcap::Writer<BufWriter<File>>,
    path: PathBuf,
    started: Instant,
    wall_start_ms: u64,
}

/// Counts for the status line, since the last.
#[derive(Default)]
struct Stats {
    bytes: u64,
    events: u64,
    drops: u64,
    capture_bytes: u64,
}

/// Everything but the source and the session, so a session's steps can be handed here while it decodes.
struct State {
    transport: Transport,
    capture_dir: PathBuf,
    elf_dirs: Vec<PathBuf>,
    replay_of: Option<PathBuf>,
    recording: bool,
    capture: Option<Capture>,
    /// The capture written last, for a range read once recording stops.
    last_capture: Option<PathBuf>,
    held: Vec<u8>,
    timeline: Timeline,
    live: Batcher,
    after_fault: Batcher,
    /// The build id of the image the timeline is of; empty for a host stream.
    image: Option<Vec<u8>>,
    /// A heartbeat named another image: the pages hear of it, and the capture rolls over.
    new_image: bool,
    tick_hz: u32,
    now_ns: u64,
    new_tracks: Vec<TrackInfo>,
    faults: Vec<Fault>,
    faults_sent: usize,
    /// The last fault waits a tick for the backtrace that follows it.
    awaiting_backtrace: bool,
    fault_age: u8,
    new_fault: bool,
    /// Levels as the device last confirmed them, by channel hash.
    levels: Vec<(u32, u8)>,
    /// A confirmation arrived: the pages are sent the channels again.
    channels_changed: bool,
    subs: Vec<Sub>,
    stats: Stats,
    /// Bytes and frames a second over the last status interval.
    rates: (u64, u64),
    last_bytes: Option<Instant>,
    ended: bool,
    /// The post-mortem read left the core halted, for the developer to look at.
    halted: bool,
    /// What that read found.
    postmortem: Option<PostmortemRead>,
    /// The image's first device time the command saw: nothing before it is in the capture.
    first_ns: Option<u64>,
    /// When the session began, in ms since the epoch: a replay's, when its capture did.
    started_ms: u64,
    /// The last heartbeat's device time, and the widest gap seen between two: how far before a range a read must
    /// start to meet a heartbeat, from which a stream read mid-way knows its time.
    last_heartbeat_ns: Option<u64>,
    heartbeat_gap_ns: u64,
}

fn track_info(t: &Track) -> TrackInfo {
    TrackInfo {
        id: t.id,
        kind: t.kind,
        name: t.name.clone(),
        parent: t.parent,
        order: t.id,
        context: t.context,
    }
}

impl State {
    fn broadcast(&mut self, out: &Out) {
        let msg = json(out);
        for s in &mut self.subs {
            s.control(msg.clone());
        }
    }

    fn on_step(&mut self, step: Step<'_>, postmortem: bool) {
        match step {
            // A heartbeat says as much, and the page draws a new image from its hello.
            Step::Note(Note::NewImage(_)) => {}
            Step::Note(n) => {
                eprintln!("view: {n}");
                self.live.note(self.now_ns, n.to_string());
            }
            Step::Event(ctx, clock, e) => {
                let ns = clock.ns(e.ticks());
                if let Event::Heartbeat { build_id, .. } = &e {
                    self.tick_hz = clock.tick_hz;
                    if let Some(last) = self.last_heartbeat_ns {
                        self.heartbeat_gap_ns = self.heartbeat_gap_ns.max(ns.saturating_sub(last));
                    }
                    self.last_heartbeat_ns = Some(ns);
                    if self.image.as_ref() != Some(build_id) {
                        if self.image.is_some() {
                            // The old image's last rows and faults go before the new one's hello; its levels and
                            // faults are not the new one's.
                            self.send_faults();
                            self.send_batches();
                            self.timeline = Timeline::new();
                            self.live = Batcher::new();
                            self.new_tracks.clear();
                            self.faults.clear();
                            (self.faults_sent, self.awaiting_backtrace, self.fault_age) =
                                (0, false, 0);
                            self.levels.clear();
                            // A new image is a core that runs again.
                            (self.halted, self.postmortem, self.first_ns) = (false, None, None);
                        }
                        self.image = Some(build_id.clone());
                        self.new_image = true;
                    }
                }
                self.now_ns = ns;
                if self.image.is_some() {
                    self.first_ns.get_or_insert(ns);
                }
                if let Event::RustLog { message, .. } = &e
                    && let Some((hash, level)) = confirmation(message)
                {
                    self.levels.retain(|(h, _)| *h != hash);
                    self.levels.push((hash, level));
                    self.channels_changed = true;
                }
                let items = self.timeline.push(ctx, |t| clock.ns(t), &e);
                for item in &items {
                    if let Item::NewTrack(t) = item {
                        self.new_tracks.push(track_info(t));
                    }
                }
                let batcher = if postmortem {
                    &mut self.after_fault
                } else {
                    &mut self.live
                };
                batcher.add(ctx, ns, &e, &items);
                self.stats.events += 1;
                if let Event::Drop { count, .. } = e {
                    self.stats.drops += u64::from(count);
                }
                let id = self.image.clone().unwrap_or_default();
                if let Some(f) = fault_of(ctx, &id, ns, &e) {
                    self.faults.push(f);
                    (self.awaiting_backtrace, self.fault_age) = (true, 0);
                    self.new_fault |= !postmortem;
                } else if self.awaiting_backtrace
                    && let Some(f) = self.faults.last_mut()
                    && attach_backtrace(f, ctx, &e)
                {
                    self.awaiting_backtrace = false;
                }
            }
        }
    }

    /// Writes @p bytes to the capture, opening it at the first heartbeat and rolling it over at a new image.
    fn record(
        &mut self,
        ctx: &Context,
        device_ns: u64,
        bytes: &[u8],
        postmortem: bool,
    ) -> io::Result<()> {
        if !self.recording {
            return Ok(());
        }
        if self.new_image || (self.capture.is_none() && self.image.is_some()) {
            self.open_capture(ctx)?;
        }
        let Some(c) = &mut self.capture else {
            let room = HELD_MAX.saturating_sub(self.held.len());
            self.held.extend_from_slice(&bytes[..bytes.len().min(room)]);
            return Ok(());
        };
        if postmortem {
            c.writer.chunk(&Chunk::Postmortem {
                bytes: bytes.to_vec(),
            })?;
        } else {
            let host_us = c.started.elapsed().as_micros() as u64;
            c.writer.frames(host_us, device_ns, bytes)?;
        }
        self.stats.capture_bytes += bytes.len() as u64;
        Ok(())
    }

    fn open_capture(&mut self, ctx: &Context) -> io::Result<()> {
        self.close_capture()?;
        let Some(id) = self.image.clone() else {
            return Ok(());
        };
        let elf_sha256: [u8; 32] = match &ctx.elf_path {
            Some(p) => Sha256::digest(std::fs::read(p)?).into(),
            None => [0; 32],
        };
        let wall_start_ms = wall_ms();
        std::fs::create_dir_all(&self.capture_dir)?;
        let name = if id.is_empty() {
            "host".to_owned()
        } else {
            hex(&id[..id.len().min(4)])
        };
        let stem = format!("{}-{name}", utc_stamp(wall_start_ms));
        let mut path = self.capture_dir.join(format!("{stem}.dcap"));
        for n in 2.. {
            if !path.exists() {
                break;
            }
            path = self.capture_dir.join(format!("{stem}-{n}.dcap"));
        }
        let header = dcap::Header {
            build_id: id,
            elf_path: ctx
                .elf_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            elf_sha256,
            transport: self.transport.name().to_owned(),
            wall_start_ms,
            tick_hz: self.tick_hz,
        };
        let mut writer = dcap::Writer::create(BufWriter::new(File::create(&path)?), &header)?;
        let started = Instant::now();
        let held = std::mem::take(&mut self.held);
        if !held.is_empty() {
            writer.frames(0, 0, &held)?;
        }
        self.stats.capture_bytes = held.len() as u64;
        self.capture = Some(Capture {
            writer,
            path,
            started,
            wall_start_ms,
        });
        Ok(())
    }

    fn close_capture(&mut self) -> io::Result<()> {
        if let Some(mut c) = self.capture.take() {
            let flushed = c.writer.flush();
            // What reached the file still reads, up to its last whole chunk.
            self.last_capture = Some(c.path);
            flushed?;
        }
        Ok(())
    }

    fn hello(&self, ctx: &Context) -> Out {
        Out::Hello {
            build_id: self.image.as_deref().map(hex).unwrap_or_default(),
            elf: ctx
                .elf_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            elf_matches: self.image.is_some()
                && ctx.elf.as_ref().and_then(|e| e.build_id()).as_deref() == self.image.as_deref(),
            transport: self.transport,
            live: self.transport != Transport::Replay,
            tick_hz: self.tick_hz,
            capture_start_ms: self
                .capture
                .as_ref()
                .map_or(self.started_ms, |c| c.wall_start_ms),
        }
    }

    /// Each channel the image logs on and its level: as the device last confirmed it, else as the image starts it.
    fn channels(&self, ctx: &Context) -> Vec<ChannelLevel> {
        let records = ctx
            .elf
            .as_ref()
            .and_then(|e| e.section(".deluge.channels"))
            .unwrap_or(&[]);
        let initial = |hash: u32| {
            let r = records
                .as_chunks::<8>()
                .0
                .iter()
                .find(|r| u32::from_le_bytes([r[0], r[1], r[2], r[3]]) == hash)?;
            let at = u32::from_le_bytes([r[4], r[5], r[6], r[7]]);
            Some(*ctx.elf.as_ref()?.read(at, 1)?.first()?)
        };
        deluge_events_tool::channels(ctx)
            .into_iter()
            .map(|(hash, channel)| {
                let set = self
                    .levels
                    .iter()
                    .find(|(h, _)| *h == hash)
                    .map(|(_, l)| *l);
                let level = set.or_else(|| initial(hash));
                ChannelLevel {
                    channel,
                    hash: format!("{hash:08x}"),
                    level: level
                        .and_then(|l| LEVEL_NAMES.get(usize::from(l)))
                        .copied()
                        .unwrap_or("unknown")
                        .to_owned(),
                }
            })
            .collect()
    }

    /// What a page is told when it subscribes, or when another image starts: the session, the sites, the tracks, the
    /// channels, the faults so far and the status.
    fn introduction(&self, ctx: &Context) -> Vec<String> {
        let mut msgs = vec![
            json(&self.hello(ctx)),
            json(&Out::Sites {
                sites: site_infos(ctx),
            }),
            json(&Out::Tracks {
                tracks: self.timeline.tracks().map(track_info).collect(),
            }),
            json(&Out::Channels {
                channels: self.channels(ctx),
            }),
        ];
        msgs.extend(
            self.faults[..self.faults_sent]
                .iter()
                .map(|f| json(&Out::Fault(f.clone()))),
        );
        // Last, so a page that joins after the stream went quiet still learns how far it reached.
        msgs.push(json(&self.status_now()));
        msgs
    }

    /// Tells the pages of the faults not yet sent.
    fn send_faults(&mut self) {
        self.awaiting_backtrace = false;
        let sent: Vec<String> = self.faults[self.faults_sent..]
            .iter()
            .map(|f| json(&Out::Fault(f.clone())))
            .collect();
        for msg in sent {
            for s in &mut self.subs {
                s.control(msg.clone());
            }
        }
        self.faults_sent = self.faults.len();
    }

    fn send_batches(&mut self) {
        if let Some(b) = self.live.take() {
            for s in &mut self.subs {
                s.batch(b.clone());
            }
        }
        if let Some(b) = self.after_fault.take() {
            let read = self.postmortem.get_or_insert_default();
            read.from_ns = read.from_ns.or_else(|| first_time(&b));
            read.events += b.events.len() as u64;
            for s in &mut self.subs {
                s.batch(b.clone());
            }
        }
    }

    fn tick(&mut self) {
        if !self.new_tracks.is_empty() {
            let tracks = std::mem::take(&mut self.new_tracks);
            self.broadcast(&Out::Tracks { tracks });
        }
        // A fault goes once its backtrace has followed, or a tick after.
        if self.faults_sent < self.faults.len() {
            self.fault_age = self.fault_age.saturating_add(1);
            if !self.awaiting_backtrace || self.fault_age > 1 {
                self.send_faults();
            }
        }
        self.send_batches();
        for s in &mut self.subs {
            s.flush();
        }
        self.subs.retain(|s| !s.gone);
        // An interrupted command loses at most a tick of its capture.
        if let Some(c) = &mut self.capture
            && let Err(e) = c.writer.flush()
        {
            eprintln!("view: writing the capture: {e}");
            self.recording = false;
            // What reached the file still reads, up to its last whole chunk.
            self.last_capture = self.capture.take().map(|c| c.path);
        }
    }

    /// The status line: the rates measured over the last @p every, which the next snapshot repeats.
    fn status(&mut self, every: Duration) -> Out {
        let secs = every.as_secs_f64().max(1e-3);
        self.rates = (
            (self.stats.bytes as f64 / secs) as u64,
            (self.stats.events as f64 / secs) as u64,
        );
        (self.stats.bytes, self.stats.events) = (0, 0);
        self.status_now()
    }

    /// The status as it stands: the last rates measured, the link, the newest device time.
    fn status_now(&self) -> Out {
        let link = if self.halted {
            "halted after fault"
        } else if self.ended {
            "ended"
        } else if self
            .last_bytes
            .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            "up"
        } else {
            "waiting"
        };
        Out::Status {
            bytes_per_s: self.rates.0,
            frames_per_s: self.rates.1,
            drops: self.stats.drops,
            capture_bytes: self.stats.capture_bytes,
            link: link.to_owned(),
            // Frames are decoded once a heartbeat names the image; before that there is no device time to give.
            now_ns: self.image.is_some().then_some(self.now_ns),
            postmortem: self.postmortem,
            first_ns: self.first_ns,
        }
    }

    /// The capture a range is read from: the one played back, the one being written, or the last written.
    fn range_source(&mut self) -> io::Result<PathBuf> {
        if let Some(p) = &self.replay_of {
            return Ok(p.clone());
        }
        if let Some(c) = &mut self.capture {
            c.writer.flush()?;
            return Ok(c.path.clone());
        }
        self.last_capture
            .clone()
            .ok_or_else(|| io::Error::other("nothing has been recorded to read a range from"))
    }
}

pub(crate) struct Engine {
    source: Arc<Mutex<Box<dyn Source>>>,
    session: Session,
    postmortem: Option<Box<dyn Postmortem>>,
    st: State,
    last_status: Instant,
}

impl Engine {
    pub(crate) fn new(source: Box<dyn Source>, opts: Options) -> io::Result<Self> {
        let ctx = match &opts.elf {
            Some(p) => Some(deluge_events_tool::load(p).map_err(io::Error::other)?),
            None => None,
        };
        let transport = source.transport();
        let started_ms = match &opts.replay_of {
            Some(p) => dcap::Reader::open(p)?.header().wall_start_ms,
            None => wall_ms(),
        };
        Ok(Self {
            session: Session::new(ctx, opts.elf_dirs.clone()),
            source: Arc::new(Mutex::new(source)),
            postmortem: opts.postmortem,
            st: State {
                transport,
                capture_dir: opts.capture_dir,
                elf_dirs: opts.elf_dirs,
                recording: opts.replay_of.is_none(),
                replay_of: opts.replay_of,
                capture: None,
                last_capture: None,
                held: Vec::new(),
                timeline: Timeline::new(),
                live: Batcher::new(),
                after_fault: Batcher::new(),
                image: None,
                new_image: false,
                tick_hz: 0,
                now_ns: 0,
                new_tracks: Vec::new(),
                faults: Vec::new(),
                faults_sent: 0,
                awaiting_backtrace: false,
                fault_age: 0,
                new_fault: false,
                levels: Vec::new(),
                channels_changed: false,
                subs: Vec::new(),
                stats: Stats::default(),
                rates: (0, 0),
                last_bytes: None,
                ended: false,
                halted: false,
                postmortem: None,
                first_ns: None,
                started_ms,
                last_heartbeat_ns: None,
                heartbeat_gap_ns: 0,
            },
            last_status: Instant::now(),
        })
    }

    /// Decodes @p bytes, records them, and tells the pages of another image when one starts.
    fn ingest(&mut self, bytes: &[u8], postmortem: bool) -> io::Result<()> {
        let device_ns = self.st.now_ns;
        let st = &mut self.st;
        self.session
            .feed(bytes, |step| st.on_step(step, postmortem));
        self.st.stats.bytes += bytes.len() as u64;
        self.st.last_bytes = Some(Instant::now());
        let ctx = self.session.context();
        self.st.record(ctx, device_ns, bytes, postmortem)?;
        if std::mem::take(&mut self.st.new_image) {
            self.st.new_tracks.clear();
            self.st.channels_changed = false;
            let msgs = self.st.introduction(ctx);
            for s in &mut self.st.subs {
                for m in &msgs {
                    s.control(m.clone());
                }
            }
        }
        if std::mem::take(&mut self.st.channels_changed) {
            let channels = Out::Channels {
                channels: self.st.channels(ctx),
            };
            self.st.broadcast(&channels);
        }
        Ok(())
    }

    /// Waits on the source for its next read.
    pub(crate) fn read(&self) -> io::Result<Read> {
        lock(&self.source).read()
    }

    /// Halts the core, feeds the bytes the source already holds, then reads the ring's rest; the read that ended the
    /// feeding, when it was not an idle wait, is handed back to be stepped.
    fn read_after_fault(&mut self) -> io::Result<Option<Read>> {
        let Some(mut ring) = self.postmortem.take() else {
            return Ok(None);
        };
        let mut next = None;
        let rest = match ring.halt() {
            Ok(()) => {
                let fed = self.feed_held();
                let rest = ring.read_rest();
                self.postmortem = Some(ring);
                next = fed?;
                rest
            }
            Err(e) => {
                self.postmortem = Some(ring);
                Err(e)
            }
        };
        match rest {
            Ok(tail) => self.postmortem_read(&tail)?,
            Err(e) => self
                .st
                .live
                .note(self.st.now_ns, format!("the post-mortem read failed: {e}")),
        }
        Ok(next)
    }

    /// Feeds the source's reads as live frames until one waits idle; returns the read that stopped it otherwise.
    fn feed_held(&mut self) -> io::Result<Option<Read>> {
        loop {
            match self.read()? {
                Read::Frames(bytes) => self.ingest(&bytes, false)?,
                Read::Idle => return Ok(None),
                other => return Ok(Some(other)),
            }
        }
    }

    /// The ring's rest, read after a fault from the halted core.
    fn postmortem_read(&mut self, tail: &[u8]) -> io::Result<()> {
        self.st.halted = true;
        self.st.postmortem.get_or_insert_default();
        self.ingest(tail, true)?;
        // Nothing follows a halt: the pages hear of the read at once, in order (tracks, the faults with what backtrace
        // they have, the rows, then a status that is not dropped).
        if !self.st.new_tracks.is_empty() {
            let tracks = std::mem::take(&mut self.st.new_tracks);
            self.st.broadcast(&Out::Tracks { tracks });
        }
        self.st.send_faults();
        self.st.send_batches();
        let status = self.st.status_now();
        self.st.broadcast(&status);
        Ok(())
    }

    /// Handles one read from the source; false once it has ended.
    pub(crate) fn step(&mut self, read: Read) -> io::Result<bool> {
        match read {
            Read::Frames(bytes) => {
                self.ingest(&bytes, false)?;
                if std::mem::take(&mut self.st.new_fault)
                    && let Some(next) = self.read_after_fault()?
                {
                    return self.step(next);
                }
            }
            Read::Postmortem(tail) => self.postmortem_read(&tail)?,
            Read::Reconnected => self.session.restart(),
            Read::Idle => {}
            Read::Ended => {
                let st = &mut self.st;
                self.session.finish(|step| st.on_step(step, false));
                self.st.ended = true;
                if let Some(c) = &mut self.st.capture {
                    c.writer.flush()?;
                }
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Sends what is due: new tracks, faults, the batch.
    pub(crate) fn tick(&mut self) {
        self.st.tick();
        if self.last_status.elapsed() >= STATUS_EVERY {
            let msg = json(&self.st.status(self.last_status.elapsed()));
            self.last_status = Instant::now();
            for s in &mut self.st.subs {
                s.status(msg.clone());
            }
        }
    }

    /// Reads the source until it ends or @p stop is set, the engine unlocked while the source waits.
    pub(crate) fn run(engine: &Arc<Mutex<Self>>, stop: &AtomicBool) -> io::Result<()> {
        let source = lock(engine).source.clone();
        let mut last_tick = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            let read = lock(&source).read()?;
            let mut e = lock(engine);
            let more = e.step(read)?;
            if !more || last_tick.elapsed() >= BATCH_EVERY {
                e.tick();
                last_tick = Instant::now();
            }
            if !more {
                break;
            }
        }
        Ok(())
    }

    /// Adds a page: it is told the session, the image's sites, the tracks so far, the channels and the faults.
    pub(crate) fn subscribe(&mut self, tx: Subscriber) {
        let mut sub = Sub {
            tx,
            control: VecDeque::new(),
            pending: None,
            gone: false,
        };
        if self.st.image.is_some() {
            for m in self.st.introduction(self.session.context()) {
                sub.control.push_back(m);
            }
        }
        sub.flush();
        self.st.subs.push(sub);
    }

    /// Answers a page's request.
    pub(crate) fn handle(&mut self, msg: In) -> io::Result<Option<Out>> {
        match msg {
            In::SetLevel { channel, level } => {
                let code = LEVEL_NAMES
                    .iter()
                    .position(|l| *l == level)
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, format!("no level {level:?}"))
                    })? as u8;
                let hash = channel_hash(channel.as_bytes());
                // An image's ELF names every channel it has; without one, the stream may not have shown them all yet.
                let ctx = self.session.context();
                let named: Vec<String> = deluge_events_tool::channels(ctx)
                    .into_iter()
                    .filter(|(h, _)| *h == hash)
                    .map(|(_, n)| n)
                    .collect();
                if ctx.elf.is_some() && named.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("the image has no channel {channel:?}"),
                    ));
                }
                if named.len() > 1 {
                    // A level command names a hash: it would set them all.
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "channels {} share hash {hash:08x}: rename all but one",
                            named.join(", ")
                        ),
                    ));
                }
                lock(&self.source).set_level(hash, code)?;
                if let Some(c) = &mut self.st.capture {
                    c.writer.chunk(&Chunk::Level {
                        device_ns: self.st.now_ns,
                        channel,
                        level: code,
                    })?;
                }
                // The channels message follows the device's answer, a CHANNEL-LEVEL record on `rust`.
                Ok(None)
            }
            In::Range { t0, t1 } => self.range(t0, t1).map(|b| Some(Out::Batch(b))),
            In::Record { action } => {
                if self.st.replay_of.is_some() {
                    return Err(io::Error::other(
                        "a capture played back is not recorded again",
                    ));
                }
                if matches!(action, RecordAction::Stop | RecordAction::Split) {
                    self.st.close_capture()?;
                    self.st.recording = false;
                }
                if matches!(action, RecordAction::Start | RecordAction::Split) {
                    self.st.recording = true;
                    if self.st.capture.is_none() && self.st.image.is_some() {
                        self.st.open_capture(self.session.context())?;
                    }
                }
                Ok(Some(self.st.status(self.last_status.elapsed())))
            }
            In::Mark { label } => {
                if let Some(c) = &mut self.st.capture {
                    c.writer.chunk(&Chunk::Mark {
                        device_ns: self.st.now_ns,
                        label: label.clone(),
                    })?;
                }
                self.st.live.mark(self.st.now_ns, label);
                Ok(None)
            }
        }
    }

    /// The rows between device times @p t0 and @p t1, read from the capture on the tracks the page has.
    fn range(&mut self, t0: u64, t1: u64) -> io::Result<Batch> {
        let path = self.st.range_source()?;
        let reader = dcap::Reader::open(&path)?;
        let ctx = self.session.context();
        // An image's ELF has every record, so reading can start before t0 by the widest gap between heartbeats, to meet
        // one before t0; a stream that carries its records inline, or has shown no such gap yet, is read from its
        // start.
        let gap = self.st.heartbeat_gap_ns;
        let from = if ctx.elf.is_some() && gap > 0 {
            reader.seek(t0.saturating_sub(gap))
        } else {
            0
        };
        let mut session = Session::new(
            ctx.elf.is_some().then(|| ctx.clone()),
            self.st.elf_dirs.clone(),
        );
        let (mut timeline, mut batcher) = (Timeline::new(), Batcher::new());
        // Mid-stream, time is known from the first heartbeat on.
        let mut anchored = from == 0;
        let mut past = false;
        let mut marks = Vec::new();
        for chunk in reader.chunks_from(from) {
            // The ring's rest after a fault continues the frames before it.
            let bytes = match chunk {
                Chunk::Frames { bytes, .. } | Chunk::Postmortem { bytes } => bytes,
                Chunk::Mark { device_ns, label } => {
                    if (t0..=t1).contains(device_ns) {
                        marks.push((*device_ns, label.clone()));
                    }
                    continue;
                }
                _ => continue,
            };
            session.feed(bytes, |step| {
                let Step::Event(ctx, clock, e) = step else {
                    return;
                };
                anchored |= matches!(e, Event::Heartbeat { .. });
                let ns = clock.ns(e.ticks());
                if !anchored || past {
                    return;
                }
                let items = timeline.push(ctx, |t| clock.ns(t), &e);
                if ns > t1 {
                    past = true;
                } else {
                    batcher.add(ctx, ns, &e, &items);
                }
            });
            if past {
                break;
            }
        }
        let mut b = batcher.take().unwrap_or_default();
        // The tracks as this read numbered them, renumbered as the page has them.
        let live: Vec<&Track> = self.st.timeline.tracks().collect();
        let mut ids: Vec<Option<u32>> = Vec::new();
        for t in timeline.tracks() {
            let parent = t
                .parent
                .and_then(|p| ids.get(p as usize).copied().flatten());
            let found = live
                .iter()
                .find(|l| l.kind == t.kind && l.name == t.name && l.parent == parent);
            ids.push(found.map(|l| l.id));
        }
        let renumber = |track: u32| ids.get(track as usize).copied().flatten();
        b.spans = b
            .spans
            .into_iter()
            .filter(|s| s.2.is_none_or(|end| end >= t0))
            .filter_map(|mut s| {
                s.0 = renumber(s.0)?;
                Some(s)
            })
            .collect();
        b.samples = b
            .samples
            .into_iter()
            .filter(|s| s.1 >= t0)
            .filter_map(|mut s| {
                s.0 = renumber(s.0)?;
                Some(s)
            })
            .collect();
        b.events.retain(|e| e.0 >= t0);
        b.drops.retain(|d| d.0 >= t0);
        // A mark is a line too, as the live stream sends it.
        for (t, label) in &marks {
            let at = b.events.partition_point(|e| e.0 <= *t);
            b.events
                .insert(at, (*t, None, label.clone(), serde_json::json!({})));
        }
        b.marks = marks;
        b.range = Some(Range { t0, t1 });
        Ok(b)
    }

    /// What an export decodes: the capture's stream bytes, the ELF the view decodes against, and where else to look
    /// for one.
    pub(crate) fn export_input(&mut self) -> io::Result<(Vec<u8>, Option<PathBuf>, Vec<PathBuf>)> {
        let reader = dcap::Reader::open(&self.st.range_source()?)?;
        // The ring's rest after a fault follows the frames read before it.
        let frames = reader
            .chunks()
            .filter_map(|c| match c {
                Chunk::Frames { bytes, .. } | Chunk::Postmortem { bytes } => Some(bytes.as_slice()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .concat();
        Ok((
            frames,
            self.session.context().elf_path.clone(),
            self.st.elf_dirs.clone(),
        ))
    }

    /// The capture being written, else the last written (or the one played back).
    pub(crate) fn capture_path(&self) -> Option<&Path> {
        self.st
            .capture
            .as_ref()
            .map(|c| c.path.as_path())
            .or(self.st.last_capture.as_deref())
            .or(self.st.replay_of.as_deref())
    }

    #[cfg(test)]
    fn pending_batches(&self) -> usize {
        self.st.subs.iter().filter(|s| s.pending.is_some()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::{
        Scratch, Script, hb, panic_and_backtrace, rust_log, scratch, span_frames, span_frames_after,
    };
    use serde_json::json;
    use std::sync::mpsc::{Receiver, sync_channel};

    struct Run {
        engine: Engine,
        rx: Receiver<String>,
        levels: Arc<Mutex<Vec<(u32, u8)>>>,
        _dir: Scratch,
    }

    /// Runs an engine on @p reads to their end, a subscriber of depth @p depth (and @p slow one that is never read)
    /// subscribed before any.
    fn run_with(
        reads: Vec<Read>,
        postmortem: Option<Box<dyn Postmortem>>,
        slow: Option<Subscriber>,
    ) -> Run {
        run_on(reads, None, postmortem, slow)
    }

    /// Runs the engine on @p reads to their end, against the ELF at @p elf.
    fn run_on(
        reads: Vec<Read>,
        elf: Option<PathBuf>,
        postmortem: Option<Box<dyn Postmortem>>,
        slow: Option<Subscriber>,
    ) -> Run {
        let dir = scratch();
        let levels = Arc::new(Mutex::new(Vec::new()));
        let source = Script::new(reads, levels.clone());
        let opts = Options {
            elf,
            elf_dirs: vec![],
            capture_dir: dir.0.clone(),
            replay_of: None,
            postmortem,
        };
        let mut engine = Engine::new(Box::new(source), opts).unwrap();
        let (tx, rx) = sync_channel(4096);
        engine.subscribe(tx);
        if let Some(s) = slow {
            engine.subscribe(s);
        }
        loop {
            let read = engine.read().unwrap();
            let more = engine.step(read).unwrap();
            engine.tick();
            if !more {
                break;
            }
        }
        Run {
            engine,
            rx,
            levels,
            _dir: dir,
        }
    }

    fn run_script(reads: Vec<Read>) -> Run {
        run_with(reads, None, None)
    }

    fn messages(rx: &Receiver<String>) -> Vec<serde_json::Value> {
        rx.try_iter()
            .map(|m| serde_json::from_str(&m).unwrap())
            .collect()
    }

    #[test]
    fn a_subscriber_gets_hello_sites_tracks_channels_then_batches() {
        let r = run_script(vec![Read::Frames(
            [hb(1), span_frames(1_000, 1_500)].concat(),
        )]);
        let msgs = messages(&r.rx);
        let types: Vec<&str> = msgs.iter().map(|m| m["type"].as_str().unwrap()).collect();
        assert_eq!(&types[..4], ["hello", "sites", "tracks", "channels"]);
        assert_eq!(msgs[0]["build_id"], hex(&[1; 20]));
        assert_eq!(msgs[0]["tick_hz"], 1_000_000);
        let batch = msgs.iter().find(|m| m["type"] == "batch").unwrap();
        assert_eq!(batch["spans"][0][1], 1_000_000);
        assert_eq!(batch["spans"][0][2], 1_500_000);
        assert!(r.engine.capture_path().unwrap().exists());
    }

    #[test]
    fn hello_says_whether_the_elf_is_the_streams() {
        let dir = scratch();
        let elf = span_elf(&dir);
        let hello = |id: u8| {
            let r = run_on(vec![Read::Frames(hb(id))], Some(elf.clone()), None, None);
            messages(&r.rx)
                .into_iter()
                .find(|m| m["type"] == "hello")
                .unwrap()
        };
        assert_eq!(
            hello(1)["elf_matches"],
            true,
            "the ELF has the stream's build id"
        );
        assert_eq!(hello(2)["elf_matches"], false, "another image runs");
    }

    #[test]
    fn a_spans_track_names_its_context_and_status_the_newest_time() {
        let r = run_script(vec![Read::Frames(
            [hb(1), span_frames(1_000, 1_500)].concat(),
        )]);
        let msgs = messages(&r.rx);
        let tracks = msgs
            .iter()
            .find(|m| {
                m["type"] == "tracks" && m["tracks"].as_array().is_some_and(|t| !t.is_empty())
            })
            .unwrap();
        assert_eq!(tracks["tracks"][0]["name"], "audio");
        assert_eq!(tracks["tracks"][0]["context"], 2);
        let mut e = r.engine;
        let Out::Status { now_ns, .. } = e.st.status(Duration::from_secs(1)) else {
            unreachable!()
        };
        assert_eq!(now_ns, Some(1_500_000));
    }

    #[test]
    fn status_says_where_the_images_stream_begins() {
        let mut r = run_script(vec![Read::Frames(
            [hb(1), span_frames_after(0, 2_000, 2_500)].concat(),
        )]);
        let Out::Status {
            first_ns, now_ns, ..
        } = r.engine.st.status(Duration::from_secs(1))
        else {
            panic!("a status")
        };
        assert_eq!((first_ns, now_ns), (Some(0), Some(2_500_000)));
    }

    #[test]
    fn a_page_joining_after_the_stream_ended_is_told_the_newest_time() {
        let mut r = run_script(vec![Read::Frames(
            [hb(1), span_frames(1_000, 1_500)].concat(),
        )]);
        let (tx, rx) = sync_channel(64);
        r.engine.subscribe(tx);
        let msgs = messages(&rx);
        let types: Vec<&str> = msgs.iter().map(|m| m["type"].as_str().unwrap()).collect();
        assert_eq!(types.last(), Some(&"status"), "{types:?}");
        assert_eq!(msgs.last().unwrap()["now_ns"], 1_500_000);
        assert_eq!(msgs.last().unwrap()["link"], "ended");
    }

    #[test]
    fn a_new_build_id_after_a_reconnect_starts_a_new_capture_and_a_new_hello() {
        let r = run_script(vec![
            Read::Frames(hb(1)),
            Read::Reconnected,
            Read::Frames(hb(2)),
        ]);
        let dir = r.engine.capture_path().unwrap().parent().unwrap();
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 2);
        let hellos: Vec<_> = messages(&r.rx)
            .into_iter()
            .filter(|m| m["type"] == "hello")
            .map(|m| m["build_id"].clone())
            .collect();
        assert_eq!(hellos, [hex(&[1; 20]), hex(&[2; 20])]);
        let capture = dcap::Reader::open(r.engine.capture_path().unwrap()).unwrap();
        assert_eq!(capture.header().build_id, [2; 20]);
    }

    #[test]
    fn a_panic_is_a_fault_with_its_backtrace_and_the_post_mortem_frames_follow() {
        let pm = Ring::new(span_frames_after(10, 20, 30));
        let r = run_with(
            vec![Read::Frames([hb(1), panic_and_backtrace()].concat())],
            Some(Box::new(pm)),
            None,
        );
        let msgs = messages(&r.rx);
        let fault = msgs.iter().find(|m| m["type"] == "fault").unwrap();
        assert_eq!(fault["text"], "boom");
        assert_eq!(fault["backtrace"].as_array().unwrap().len(), 2);
        let at = msgs.iter().position(|m| m["type"] == "fault").unwrap();
        assert!(
            msgs[at..]
                .iter()
                .any(|m| m["type"] == "batch" && m["spans"][0][1] == 20_000),
            "the ring's rest follows the fault"
        );
        let status = msgs.iter().rev().find(|m| m["type"] == "status").unwrap();
        assert_eq!(status["link"], "halted after fault");
        assert_eq!(
            status["postmortem"],
            json!({ "from_ns": 20_000, "events": 0 })
        );
        let capture = dcap::Reader::open(r.engine.capture_path().unwrap()).unwrap();
        assert!(
            capture
                .chunks()
                .any(|c| matches!(c, Chunk::Postmortem { .. }))
        );
    }

    /// A ring that hands its rest over once, and only once halted.
    struct Ring {
        rest: Option<Vec<u8>>,
        halted: bool,
    }

    impl Ring {
        fn new(rest: Vec<u8>) -> Self {
            Self {
                rest: Some(rest),
                halted: false,
            }
        }
    }

    impl Postmortem for Ring {
        fn halt(&mut self) -> io::Result<()> {
            self.halted = true;
            Ok(())
        }

        fn read_rest(&mut self) -> io::Result<Vec<u8>> {
            assert!(self.halted, "the ring is read from a halted core");
            Ok(self.rest.take().unwrap_or_default())
        }
    }

    #[test]
    fn an_empty_ring_is_a_post_mortem_read_of_nothing() {
        let r = run_with(
            vec![Read::Frames([hb(1), panic_and_backtrace()].concat())],
            Some(Box::new(Ring::new(Vec::new()))),
            None,
        );
        let msgs = messages(&r.rx);
        let status = msgs.iter().rev().find(|m| m["type"] == "status").unwrap();
        assert_eq!(
            status["postmortem"],
            json!({ "from_ns": null, "events": 0 })
        );
    }

    #[test]
    fn a_page_joining_after_a_fault_learns_what_the_ring_held_and_can_ask_for_it() {
        let mut r = run_with(
            vec![Read::Frames([hb(1), panic_and_backtrace()].concat())],
            Some(Box::new(Ring::new(rust_log("left in the ring")))),
            None,
        );
        let (tx, rx) = sync_channel(64);
        r.engine.subscribe(tx);
        let joined = messages(&rx);
        let status = joined.last().unwrap();
        assert_eq!(status["type"], "status");
        assert_eq!(status["postmortem"]["events"], 1);
        let from = status["postmortem"]["from_ns"].as_u64().unwrap();
        let Some(Out::Batch(b)) = r
            .engine
            .handle(In::Range {
                t0: 0,
                t1: from + 1_000_000,
            })
            .unwrap()
        else {
            panic!("a range answers with a batch")
        };
        assert!(
            b.events
                .iter()
                .any(|e| e.2.contains("left in the ring") && e.0 == from),
            "the capture's ring rest is in the range: {:?}",
            b.events
        );
    }

    #[test]
    fn a_reconnected_stream_starts_at_a_frame() {
        let half = rust_log("cut off");
        let r = run_with(
            vec![
                Read::Frames([hb(1), half[..half.len() / 2].to_vec()].concat()),
                Read::Reconnected,
                Read::Frames([hb(1), rust_log("whole")].concat()),
            ],
            None,
            None,
        );
        let text = messages(&r.rx)
            .iter()
            .filter(|m| m["type"] == "batch")
            .map(|m| m.to_string())
            .collect::<String>();
        assert!(text.contains("whole"));
        assert!(!text.contains("passed over"), "no resync: {text}");
    }

    #[test]
    fn the_bytes_read_before_the_halt_go_before_the_rings_rest() {
        let held = rust_log("read before the halt");
        let r = run_with(
            vec![
                Read::Frames([hb(1), panic_and_backtrace()].concat()),
                Read::Frames(held.clone()),
                Read::Idle,
                Read::Frames(rust_log("after")),
            ],
            Some(Box::new(Ring::new(rust_log("the ring's rest")))),
            None,
        );
        let capture = dcap::Reader::open(r.engine.capture_path().unwrap()).unwrap();
        let order: Vec<&str> = capture
            .chunks()
            .filter_map(|c| match c {
                Chunk::Frames { bytes, .. } if *bytes == held => Some("held"),
                Chunk::Postmortem { .. } => Some("rest"),
                _ => None,
            })
            .collect();
        assert_eq!(order, ["held", "rest"]);
        let msgs = messages(&r.rx);
        let text = |m: &serde_json::Value| m.to_string();
        let live = msgs
            .iter()
            .position(|m| m["type"] == "batch" && text(m).contains("read before"))
            .expect("the held bytes decode as live rows");
        let rest = msgs
            .iter()
            .position(|m| m["type"] == "batch" && text(m).contains("the ring's rest"))
            .unwrap();
        assert!(live <= rest);
        // the held bytes came over the stream: only the ring's rest counts as read from the halted core
        let status = msgs.iter().rev().find(|m| m["type"] == "status").unwrap();
        assert_eq!(status["postmortem"]["events"], 1);
    }

    #[test]
    fn set_level_reaches_the_source_and_records_a_level_chunk() {
        let mut r = run_script(vec![Read::Frames(hb(1))]);
        let answer = r
            .engine
            .handle(In::SetLevel {
                channel: "storage".into(),
                level: "trace".into(),
            })
            .unwrap();
        assert!(answer.is_none(), "the device answers");
        assert_eq!(*lock(&r.levels), [(channel_hash(b"storage"), 0)]);
        r.engine.st.close_capture().unwrap();
        let capture = dcap::Reader::open(r.engine.capture_path().unwrap()).unwrap();
        assert!(
            capture.chunks().any(
                |c| matches!(c, Chunk::Level { level: 0, channel, .. } if channel == "storage")
            )
        );
        assert!(
            r.engine
                .handle(In::SetLevel {
                    channel: "storage".into(),
                    level: "loud".into()
                })
                .is_err()
        );
    }

    #[test]
    fn a_range_request_answers_from_the_capture_on_the_pages_tracks() {
        let frames = [
            hb(1),
            span_frames(1_000, 1_500),
            span_frames_after(1_500, 3_000_000, 3_000_500),
        ]
        .concat();
        let mut r = run_script(vec![Read::Frames(frames)]);
        let Some(Out::Batch(b)) = r
            .engine
            .handle(In::Range {
                t0: 2_500_000_000,
                t1: 4_000_000_000,
            })
            .unwrap()
        else {
            panic!("a range answers with a batch")
        };
        assert_eq!(
            b.spans,
            [(
                0,
                3_000_000_000,
                Some(3_000_500_000),
                Some(16),
                "render".to_owned()
            )]
        );
        assert_eq!(
            b.range,
            Some(Range {
                t0: 2_500_000_000,
                t1: 4_000_000_000
            })
        );
    }

    #[test]
    fn another_image_starts_without_the_last_ones_levels_and_faults() {
        let first = [
            hb(1),
            rust_log("CHANNEL-LEVEL hash=e0613999 level=4 records=1"),
            panic_and_backtrace(),
        ]
        .concat();
        let r = run_script(vec![Read::Frames(first), Read::Frames(hb(2))]);
        let msgs = messages(&r.rx);
        let hellos: Vec<usize> = (0..msgs.len())
            .filter(|&i| msgs[i]["type"] == "hello")
            .collect();
        assert_eq!(hellos.len(), 2);
        let faults: Vec<usize> = (0..msgs.len())
            .filter(|&i| msgs[i]["type"] == "fault")
            .collect();
        assert_eq!(faults.len(), 1, "the old image's fault is told once");
        assert!(faults[0] < hellos[1], "and before the new image's hello");
        let audio = |i: usize| {
            msgs[i..]
                .iter()
                .find(|m| m["type"] == "channels")
                .and_then(|m| {
                    m["channels"]
                        .as_array()?
                        .iter()
                        .find(|c| c["channel"] == "audio")
                        .cloned()
                })
                .map(|c| c["level"].clone())
        };
        assert_eq!(audio(0).unwrap(), "error", "the first image confirmed it");
        assert_ne!(audio(hellos[1]).unwrap(), "error", "the new image has not");
    }

    /// An ELF in @p dir with hb(1)'s build id and its span site 16 (`audio`, `render`); its path.
    fn span_elf(dir: &Scratch) -> PathBuf {
        use deluge_events::site_record::KIND_SPAN;
        use deluge_events_tool::elf::{build_elf, build_id_note};

        let mut sites = vec![0u8; 16];
        sites.extend(0x100u32.to_le_bytes());
        sites.extend([KIND_SPAN, 2, 0, 5, 6, 0, 0, 0]);
        sites.extend(b"audiorender");
        let note = build_id_note(&[1; 20]);
        let elf = dir.0.join("image.elf");
        std::fs::write(
            &elf,
            build_elf(&[
                (".note.gnu.build-id", 7, 2, 0x2000_0000, &note),
                (".deluge.sites", 1, 0, 0, &sites),
                (".deluge.channel_names", 1, 0, 0, b"\x05audio\x04rust"),
            ]),
        )
        .unwrap();
        elf
    }

    #[test]
    fn a_level_for_a_channel_the_image_lacks_is_refused() {
        let dir = scratch();
        let mut r = run_on(vec![Read::Frames(hb(1))], Some(span_elf(&dir)), None, None);
        let set = |channel: &str| In::SetLevel {
            channel: channel.into(),
            level: "warn".into(),
        };
        let err = r.engine.handle(set("app")).unwrap_err();
        assert!(err.to_string().contains("no channel \"app\""), "{err}");
        assert!(r.engine.handle(set("audio")).unwrap().is_none());
        assert!(r.engine.handle(set("rust")).unwrap().is_none());
        assert_eq!(
            *lock(&r.levels),
            [(channel_hash(b"audio"), 3), (channel_hash(b"rust"), 3)]
        );
    }

    #[test]
    fn without_an_image_a_streams_contract_site_is_not_a_channel() {
        use crate::view::testing::framed;
        use deluge_events::site::RECORD;
        use deluge_events::site_record::KIND_CONTRACT;

        // Site 20, a contract with no arguments: its channel field holds `contract`, not a channel's name.
        let mut record = vec![RECORD, 20, KIND_CONTRACT, 4, 0, 8];
        record.extend(b"contract");
        record.extend(4u16.to_le_bytes());
        record.extend(b"E380");
        let frames = [hb(1), framed(&record, 0)].concat();
        let r = run_script(vec![Read::Frames(frames)]);
        let last = messages(&r.rx)
            .into_iter()
            .rfind(|m| m["type"] == "channels")
            .unwrap();
        let named: Vec<&str> = last["channels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["channel"].as_str().unwrap())
            .collect();
        assert_eq!(named, ["audio"]);
    }

    #[test]
    fn without_an_image_a_hash_two_of_the_streams_channels_share_is_refused() {
        use crate::view::testing::framed;
        use deluge_events::site::RECORD;
        use deluge_events::site_record::KIND_LOG;

        // Sites 20 and 24 log on `costarring` and `liquid`, whose hashes are one.
        let mut frames = hb(1);
        for (site, channel) in [(20u8, &b"costarring"[..]), (24, b"liquid")] {
            let mut record = vec![RECORD, site, KIND_LOG, 2, 0, channel.len() as u8];
            record.extend(channel);
            record.extend(1u16.to_le_bytes());
            record.extend(b"x");
            frames.extend(framed(&record, 0));
        }
        let mut r = run_script(vec![Read::Frames(frames)]);
        let err = r
            .engine
            .handle(In::SetLevel {
                channel: "liquid".into(),
                level: "warn".into(),
            })
            .unwrap_err();
        assert!(err.to_string().contains("costarring"), "{err}");
        assert!(lock(&r.levels).is_empty());
    }

    #[test]
    fn a_level_for_a_hash_two_channels_share_is_refused() {
        use deluge_events_tool::elf::{build_elf, build_id_note};

        assert_eq!(channel_hash(b"costarring"), channel_hash(b"liquid"));
        let dir = scratch();
        let elf = dir.0.join("image.elf");
        let note = build_id_note(&[1; 20]);
        std::fs::write(
            &elf,
            build_elf(&[
                (".note.gnu.build-id", 7, 2, 0x2000_0000, &note),
                (
                    ".deluge.channel_names",
                    1,
                    0,
                    0,
                    b"\x0acostarring\x06liquid",
                ),
            ]),
        )
        .unwrap();
        let mut r = run_on(vec![Read::Frames(hb(1))], Some(elf), None, None);
        let err = r
            .engine
            .handle(In::SetLevel {
                channel: "liquid".into(),
                level: "warn".into(),
            })
            .unwrap_err();
        assert!(err.to_string().contains("costarring"), "{err}");
        assert!(lock(&r.levels).is_empty());
    }

    #[test]
    fn a_range_after_an_index_past_the_last_heartbeat_still_finds_its_time() {
        use crate::view::testing::framed;
        use deluge_events::site::heartbeat_body;

        let elf_dir = scratch();
        let elf = span_elf(&elf_dir);
        // Heartbeats at 0 and 1 s, each followed by more than an index's worth of spans, then the span asked for: the
        // capture's last index point before the range lies after the last heartbeat.
        let spans = |from: u64, at: &mut u64| {
            let mut s = Vec::new();
            for i in 0..150_000u64 {
                let begin = from + i * 6;
                s.extend(span_frames_after(*at, begin, begin + 3));
                *at = begin + 3;
            }
            assert!(s.len() as u64 > dcap::INDEX_EVERY);
            s
        };
        let mut at = 0;
        let first = spans(1_000, &mut at);
        let mut body = [0u8; 64];
        let len = heartbeat_body(&mut body, &[1; 20], 1_000_000, 1_000_000, 0);
        let mut second = framed(&body[..len], 1_000_000 - at);
        at = 1_000_000;
        second.extend(spans(1_001_000, &mut at));
        let reads = vec![
            Read::Frames(hb(1)),
            Read::Frames(first),
            Read::Frames(second),
            Read::Frames(span_frames_after(at, 3_000_000, 3_000_500)),
        ];
        let mut r = run_on(reads, Some(elf), None, None);
        let Some(Out::Batch(b)) = r
            .engine
            .handle(In::Range {
                t0: 2_500_000_000,
                t1: 4_000_000_000,
            })
            .unwrap()
        else {
            panic!("a range answers with a batch")
        };
        assert_eq!(b.spans.len(), 1, "{:?}", b.spans);
        assert_eq!(b.spans[0].1, 3_000_000_000);
    }

    #[test]
    fn a_slow_subscriber_gets_coalesced_batches_not_an_unbounded_queue() {
        let (tx, _never_read) = sync_channel(1);
        let mut reads = vec![Read::Frames(hb(1))];
        let mut at = 0;
        for i in 1..=200 {
            reads.push(Read::Frames(span_frames_after(
                at,
                i * 1_000,
                i * 1_000 + 10,
            )));
            at = i * 1_000 + 10;
        }
        let r = run_with(reads, None, Some(tx));
        assert_eq!(
            r.engine.pending_batches(),
            1,
            "one coalesced batch waits; nothing queues without bound"
        );
        let slow = &r.engine.st.subs[1];
        assert_eq!(slow.pending.as_ref().unwrap().spans.len(), 200);
    }

    #[test]
    fn a_mark_is_recorded_and_shown_at_the_current_device_time() {
        let mut r = run_script(vec![Read::Frames(
            [hb(1), span_frames(1_000, 1_500)].concat(),
        )]);
        assert!(
            r.engine
                .handle(In::Mark {
                    label: "here".into()
                })
                .unwrap()
                .is_none()
        );
        r.engine.tick();
        let msgs = messages(&r.rx);
        let marked = msgs
            .iter()
            .filter(|m| m["type"] == "batch")
            .any(|m| m["events"][0][2] == "here" && m["marks"] == json!([[1_500_000, "here"]]));
        assert!(marked, "the mark goes to the pages as a mark and a line");
        let Some(Out::Batch(b)) = r
            .engine
            .handle(In::Range {
                t0: 0,
                t1: 2_000_000,
            })
            .unwrap()
        else {
            panic!("a range answers with a batch")
        };
        assert_eq!(
            b.marks,
            [(1_500_000, "here".to_owned())],
            "a range answer carries the capture's marks"
        );
        assert!(b.events.iter().any(|e| e.2 == "here" && e.0 == 1_500_000));
        assert!(b.events.is_sorted_by_key(|e| e.0));
        r.engine.st.close_capture().unwrap();
        let capture = dcap::Reader::open(r.engine.capture_path().unwrap()).unwrap();
        assert!(capture.chunks().any(|c| matches!(
            c,
            Chunk::Mark {
                device_ns: 1_500_000,
                ..
            }
        )));
    }

    #[test]
    fn stopping_and_splitting_the_recording() {
        let mut r = run_script(vec![Read::Frames(hb(1))]);
        let first = r.engine.capture_path().unwrap().to_path_buf();
        r.engine
            .handle(In::Record {
                action: RecordAction::Split,
            })
            .unwrap();
        let second = r.engine.capture_path().unwrap().to_path_buf();
        assert_ne!(first, second);
        r.engine
            .handle(In::Record {
                action: RecordAction::Stop,
            })
            .unwrap();
        assert!(r.engine.st.capture.is_none());
        assert_eq!(r.engine.capture_path(), Some(second.as_path()));
    }

    #[test]
    fn the_devices_confirmation_sets_a_channels_level_and_the_pages_hear_of_it() {
        let answer = format!(
            "CHANNEL-LEVEL hash={:08x} level=4 records=2",
            channel_hash(b"audio")
        );
        let r = run_script(vec![Read::Frames([hb(1), rust_log(&answer)].concat())]);
        let last = messages(&r.rx)
            .into_iter()
            .rfind(|m| m["type"] == "channels")
            .unwrap();
        let audio = last["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["channel"] == "audio")
            .unwrap()
            .clone();
        assert_eq!(audio["level"], "error");
        assert_eq!(
            confirmation("CHANNEL-LEVEL hash=0123abcd level=5 records=0"),
            Some((0x0123_abcd, 5))
        );
        assert_eq!(confirmation("CHANNEL-LEVEL hash=xyz level=5"), None);
    }

    #[test]
    fn utc_stamps_name_the_day_and_time() {
        assert_eq!(utc_stamp(0), "19700101-000000");
        assert_eq!(utc_stamp(1_767_225_600_000 + 3_723_000), "20260101-010203");
        assert_eq!(utc_stamp(951_782_400_000), "20000229-000000");
    }
}
