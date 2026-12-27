//! deluge-events: the device's event stream decoded against its ELF, as text or JSON.

pub mod elf;
pub mod output;
pub mod perfetto;
pub mod session;
pub mod symbolize;
pub mod timeline;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use clap::Parser;
use deluge_events_decode::stream::{Event, device_sites};

use crate::elf::Elf;
use crate::output::{Context, hex};
use crate::session::{Clock, Note, Session, Step};
use crate::timeline::{Item, Timeline};

/// Decode a Deluge event stream (RTT up channel 0, or a saved capture) against the ELF that wrote it.
#[derive(Parser, Debug, Default)]
#[command(name = "deluge-events")]
pub struct Args {
    /// The image's ELF. Without it, the first heartbeat's build id picks one from --elf-dir.
    #[arg(long)]
    pub elf: Option<PathBuf>,
    /// Directories searched for the ELF by build id; $DELUGE_ELF_ARCHIVE is searched too.
    #[arg(long = "elf-dir")]
    pub elf_dirs: Vec<PathBuf>,
    /// One JSON object per event.
    #[arg(long)]
    pub json: bool,
    /// Show heartbeats in text mode.
    #[arg(long)]
    pub meta: bool,
    /// List the ELF's log channels, one `<hash> <name>` line each (the hash a level command names it by), and exit.
    #[arg(long)]
    pub channels: bool,
    /// Print one site's record, `<id> <kind> <channel> <level> <file>:<line> <format>` (`-` for an unknown location),
    /// and exit: the site id a halt screen shows, in hex (`0x` optional).
    #[arg(long)]
    pub site: Option<String>,
    /// Also write a Perfetto trace of the capture to PATH: spans as slices on their context's track, counters and
    /// stats (mean and max) as counter tracks, log lines as instants on a `log` track.
    #[arg(long, value_name = "PATH")]
    pub perfetto: Option<PathBuf>,
    /// Only what happens from this device time on, in seconds.
    #[arg(long, value_name = "SECONDS")]
    pub from: Option<f64>,
    /// Only what happens up to this device time, in seconds; spans open then still end in the trace.
    #[arg(long, value_name = "SECONDS")]
    pub to: Option<f64>,
    /// The capture to read; standard input when absent or `-`.
    pub input: Option<PathBuf>,
}

/// @p path's ELF and the context it gives: its records and their locations.
pub fn load(path: &Path) -> Result<Context, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let elf = Elf::parse(data).map_err(|e| format!("{}: {e}", path.display()))?;
    let sites = device_sites(elf.section(".deluge.sites").unwrap_or(&[]));
    let addresses: Vec<u32> = sites.values().map(|s| s.at).collect();
    let locations = symbolize::locations(path, &addresses);
    Ok(Context {
        sites,
        locations,
        elf: Some(elf),
        elf_path: Some(path.to_path_buf()),
        data_names: Default::default(),
    })
}

/// The ELF among @p dirs' files whose build id is @p id.
pub fn find_by_build_id(dirs: &[PathBuf], id: &[u8]) -> Option<PathBuf> {
    let has_id = |p: &PathBuf| {
        std::fs::read(p)
            .ok()
            .and_then(|d| Elf::parse(d).ok())
            .and_then(|e| e.build_id())
            .as_deref()
            == Some(id)
    };
    // An archive files each ELF as `<build id>.elf` (CI's elf-archive), found without reading the rest.
    let named = format!("{}.elf", hex(id));
    dirs.iter()
        .map(|d| d.join(&named))
        .find(&has_id)
        .or_else(|| {
            dirs.iter()
                .filter_map(|d| std::fs::read_dir(d).ok())
                .flatten()
                .filter_map(Result::ok)
                .map(|e| e.path())
                .find(&has_id)
        })
}

/// The channels @p ctx's image has, by name, with their hashes: its name records' (`.deluge.channel_names`) names,
/// sorted and each once, then any channel record no name gives, as `(unnamed)`. Two names may share a hash: both are
/// listed. Without an ELF, the channels the stream's own site records name: a host stream carries no channel records.
pub fn channels(ctx: &Context) -> Vec<(u32, String)> {
    use deluge_events::channel::{NAMES_SECTION, channel_hash, channel_names};
    use std::collections::BTreeSet;
    let Some(elf) = &ctx.elf else {
        let names: BTreeSet<String> = ctx
            .sites
            .values()
            .filter(|s| s.kind != deluge_events::site_record::KIND_CONTRACT)
            .map(|s| s.site().channel.to_string())
            .collect();
        return names
            .into_iter()
            .map(|n| (channel_hash(n.as_bytes()), n))
            .collect();
    };
    let names: BTreeSet<String> = channel_names(elf.section(NAMES_SECTION).unwrap_or(&[]))
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .collect();
    let mut found: Vec<(u32, String)> = names
        .into_iter()
        .map(|n| (channel_hash(n.as_bytes()), n))
        .collect();
    // A 32-bit image's records: a 4-byte hash, then a 4-byte level address.
    let records = elf.section(".deluge.channels").unwrap_or(&[]);
    let mut unnamed: Vec<u32> = records
        .as_chunks::<8>()
        .0
        .iter()
        .map(|r| u32::from_le_bytes([r[0], r[1], r[2], r[3]]))
        .filter(|h| !found.iter().any(|(f, _)| f == h))
        .collect();
    unnamed.sort_unstable();
    unnamed.dedup();
    found.extend(unnamed.into_iter().map(|h| (h, "(unnamed)".into())));
    found
}

/// A site id as the halt screen and `site_line` print it: hex, with or without `0x`. Never decimal, so an id of
/// decimal digits off a screen is not read as another site.
fn parse_id(text: &str) -> Option<u64> {
    let hex = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    u64::from_str_radix(hex, 16).ok()
}

/// Site @p id's record as one line: `<id> <kind> <channel> <level> <file>:<line> <format>`.
fn site_line(ctx: &Context, id: u64) -> Option<String> {
    let s = ctx.sites.get(&id)?;
    let kind = output::kind_name(s.kind);
    let level = deluge_events::site_record::LEVEL_NAMES
        .get(usize::from(s.level))
        .copied()
        .unwrap_or("?");
    let location = ctx
        .location_of(s)
        .map_or_else(|| "-".to_string(), |(file, line)| format!("{file}:{line}"));
    Some(format!(
        "{id:#x} {kind} {} {level} {location} {}",
        s.channel, s.format
    ))
}

/// Decodes @p input to @p out until it ends; diagnostics to @p err. The exit status.
pub fn run(args: &Args, mut input: impl Read, mut out: impl Write, mut err: impl Write) -> i32 {
    let ctx = match &args.elf {
        Some(path) => match load(path) {
            Ok(c) => Some(c),
            Err(e) => {
                let _ = writeln!(err, "deluge-events: {e}");
                return 2;
            }
        },
        None => None,
    };
    if args.channels {
        let Some(c) = &ctx else {
            let _ = writeln!(err, "deluge-events: --channels needs --elf");
            return 2;
        };
        for (hash, name) in channels(c) {
            let _ = writeln!(out, "{hash:08x} {name}");
        }
        return 0;
    }
    if let Some(text) = &args.site {
        let (Some(c), Some(path)) = (&ctx, &args.elf) else {
            let _ = writeln!(err, "deluge-events: --site needs --elf");
            return 2;
        };
        let Some(id) = parse_id(text) else {
            let _ = writeln!(err, "deluge-events: {text} is not a site id");
            return 2;
        };
        let Some(line) = site_line(c, id) else {
            let _ = writeln!(err, "deluge-events: no site {id:#x} in {}", path.display());
            return 2;
        };
        let _ = writeln!(out, "{line}");
        return 0;
    }
    let mut session = Session::new(ctx, args.elf_dirs.clone());
    let mut p = Printer {
        args,
        out,
        err,
        trace: args
            .perfetto
            .as_ref()
            .map(|_| (Timeline::new(), perfetto::Writer::new())),
        open: std::collections::HashMap::new(),
        failed: None,
    };
    let mut buf = [0u8; 4096];
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                let _ = writeln!(p.err, "deluge-events: {e}");
                return 1;
            }
        };
        session.feed(&buf[..n], |s| p.step(s));
        if let Some(e) = p.failed.take() {
            // A reader that has gone (a closed pipe) ends the run.
            return if e.kind() == std::io::ErrorKind::BrokenPipe {
                0
            } else {
                1
            };
        }
        if p.out.flush().is_err() {
            return 0;
        }
    }
    // A stream that ended before naming its ELF still prints what it had, without records.
    session.finish(|s| p.step(s));
    if let (Some((_, w)), Some(path)) = (p.trace, &args.perfetto)
        && let Err(e) = std::fs::write(path, w.finish())
    {
        let _ = writeln!(p.err, "deluge-events: {}: {e}", path.display());
        return 1;
    }
    0
}

/// Where `run` sends what the session hands on: the printed events, the notes, and the Perfetto trace.
struct Printer<'a, O, E> {
    args: &'a Args,
    out: O,
    err: E,
    trace: Option<(Timeline, perfetto::Writer)>,
    /// Each track's spans begun inside the window and not yet ended: only those end in the trace.
    open: std::collections::HashMap<u32, usize>,
    /// The first write that failed: nothing more is printed after it.
    failed: Option<std::io::Error>,
}

impl<O: Write, E: Write> Printer<'_, O, E> {
    fn step(&mut self, s: Step<'_>) {
        match s {
            // The view starts a capture per image; the command line has nothing to say about it.
            Step::Note(Note::NewImage(_)) => {}
            Step::Note(n) => {
                let _ = writeln!(self.err, "deluge-events: {n}");
            }
            Step::Event(c, clock, e) => {
                if self.failed.is_some() {
                    return;
                }
                let seconds = clock.seconds(e.ticks());
                let before = self.args.from.is_some_and(|from| seconds < from);
                let after = self.args.to.is_some_and(|to| seconds > to);
                if let Some((t, w)) = &mut self.trace {
                    for item in t.push(c, |ticks| clock.ns(ticks), &e) {
                        let keep = match &item {
                            // Tracks are announced whenever they appear, so a window's items have theirs.
                            Item::NewTrack(_) => true,
                            Item::Begin { track, .. } => {
                                let inside = !before && !after;
                                if inside {
                                    *self.open.entry(*track).or_default() += 1;
                                }
                                inside
                            }
                            Item::End { track, .. } => match self.open.get_mut(track) {
                                Some(n) if *n > 0 => {
                                    *n -= 1;
                                    true
                                }
                                _ => false,
                            },
                            Item::Sample { .. } | Item::Instant { .. } => !before && !after,
                        };
                        if keep {
                            w.add(&item);
                        }
                    }
                }
                if before || after {
                    return;
                }
                if let Err(e) = print(self.args, c, clock, &e, &mut self.out, &mut self.err) {
                    self.failed = Some(e);
                }
            }
        }
    }
}

/// Writes @p e as @p args asks: JSON, a text line, or (a drop in text mode) a note on @p err.
fn print(
    args: &Args,
    c: &Context,
    clock: Clock,
    e: &Event,
    out: &mut impl Write,
    err: &mut impl Write,
) -> std::io::Result<()> {
    let seconds = clock.seconds(e.ticks());
    if args.json {
        writeln!(out, "{}", c.json(e, seconds))
    } else if let Some(line) = c.text(e, seconds, args.meta) {
        writeln!(out, "{line}")
    } else if let Event::Drop { count, .. } = e {
        writeln!(err, "deluge-events: {count} frames dropped")
    } else if let Event::Resync { bytes, .. } = e {
        writeln!(
            err,
            "deluge-events: {bytes} bytes passed over to find the next whole frame"
        )
    } else {
        Ok(())
    }
}

/// The whole command line, as the `deluge-events` binary runs it: parses the arguments, reads the stream from the
/// named file or standard input, writes to standard output and standard error. Returns the exit status.
pub fn cli_main() -> i32 {
    use std::io::{self, IsTerminal};

    let args = Args::parse();
    let stdout = io::stdout().lock();
    let stderr = io::stderr();
    match args.input.as_deref() {
        Some(p) if p.as_os_str() != "-" => match std::fs::File::open(p) {
            Ok(f) => run(&args, f, stdout, stderr),
            Err(e) => {
                eprintln!("deluge-events: {}: {e}", p.display());
                2
            }
        },
        _ => {
            if io::stdin().is_terminal() {
                eprintln!("deluge-events: reading the stream from standard input");
            }
            run(&args, io::stdin().lock(), stdout, stderr)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_id;

    #[test]
    fn a_site_id_is_hex_with_or_without_its_prefix() {
        assert_eq!(parse_id("5f0"), Some(0x5f0));
        assert_eq!(parse_id("0x5f0"), Some(0x5f0));
        assert_eq!(parse_id("0X5F0"), Some(0x5f0));
        assert_eq!(parse_id("1240"), Some(0x1240));
        assert_eq!(parse_id("site"), None);
    }
}
