//! `cargo deluge view`: what to read (an upload over USB or J-Link, a running device, or a capture), and where its
//! messages go (the local server, or standard output with `--headless`).

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deluge_events_tool::elf::Elf;

use super::cdc::Cdc;
use super::dcap;
use super::engine::{Engine, Options, Postmortem, SUBSCRIBER_DEPTH};
use super::jlink::{self, Probe, Server};
use super::protocol::{In, Out};
use super::rsp::Client;
use super::rtt::RttTelnet;
use super::server;
use super::source::{Replay, Source};
use super::sysex::Sysex;
use crate::util::arg_value;

/// Flags that take a value: a positional argument is none of these values.
const VALUED: [&str; 9] = [
    "--gdb",
    "--rtt",
    "--open",
    "--elf",
    "--midi",
    "--port",
    "--host",
    "--http-port",
    "--capture-dir",
];

/// How long a USB upload's stream may take to appear.
const USB_WAIT: Duration = Duration::from_secs(10);

/// Whether @p v is a J-Link `-select` value: `USB`, `USB=<serial>` or `IP=<host>`.
fn is_select(v: &str) -> bool {
    v == "USB" || v.starts_with("USB=") || v.starts_with("IP=")
}

fn jlink_select(args: &[String]) -> Option<String> {
    let i = args.iter().position(|a| a == "--jlink")?;
    let given = args.get(i + 1).filter(|v| is_select(v));
    Some(match given {
        Some(v) => v.clone(),
        None => std::env::var("DELUGE_PROBE_HOST")
            .map_or_else(|_| "USB".to_owned(), |h| format!("IP={h}")),
    })
}

/// The ELF named on the command line: `--elf`, or the one argument that is no flag's.
fn elf_arg(args: &[String]) -> Option<PathBuf> {
    if let Some(e) = arg_value(args, "--elf") {
        return Some(e.into());
    }
    let mut skip = false;
    for (i, a) in args.iter().enumerate() {
        if std::mem::take(&mut skip) {
            continue;
        }
        if a == "--jlink" {
            skip = args.get(i + 1).is_some_and(|v| is_select(v));
            continue;
        }
        if VALUED.contains(&a.as_str()) {
            skip = true;
            continue;
        }
        if !a.starts_with("--") {
            return Some(a.into());
        }
    }
    None
}

fn read_elf(path: &Path) -> Result<Elf, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Elf::parse(bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// The ELF a capture decodes against: the one named, else the one its header names if it is still that build, else
/// none (the session looks for it by build id).
fn capture_elf(given: Option<PathBuf>, header: &dcap::Header) -> Result<Option<PathBuf>, String> {
    if given.is_some() {
        return Ok(given);
    }
    if header.elf_path.is_empty() {
        return Ok(None);
    }
    let named = PathBuf::from(&header.elf_path);
    let same_build = read_elf(&named)
        .ok()
        .and_then(|e| e.build_id())
        .is_some_and(|id| id == header.build_id);
    if same_build {
        Ok(Some(named))
    } else {
        eprintln!(
            "view: the capture's ELF {} is gone or another build; looking for build {} by id (--elf names one)",
            named.display(),
            super::hex(&header.build_id)
        );
        Ok(None)
    }
}

/// The source the arguments name, the ELF to decode against, the post-mortem read when there is one, and the capture
/// being played back.
struct Setup {
    source: Box<dyn Source>,
    elf: Option<PathBuf>,
    postmortem: Option<Box<dyn Postmortem>>,
    replay_of: Option<PathBuf>,
    /// The GDB server this command started: it stops when this goes.
    server: Option<Server>,
}

fn setup(args: &[String], capture_dir: &Path) -> Result<Setup, String> {
    let elf = elf_arg(args);
    let upload = !args.iter().any(|a| a == "--no-upload");
    if let Some(path) = arg_value(args, "--open") {
        let reader = dcap::Reader::open(Path::new(&path)).map_err(|e| format!("{path}: {e}"))?;
        if reader.torn() {
            eprintln!(
                "view: {path} ends mid-chunk (the command that wrote it was stopped); reading what is whole"
            );
        }
        return Ok(Setup {
            source: Box::new(Replay::new(&reader)),
            elf: capture_elf(elf, reader.header())?,
            postmortem: None,
            replay_of: Some(path.into()),
            server: None,
        });
    }
    let gdb = arg_value(args, "--gdb");
    if gdb.is_none()
        && let Some(select) = jlink_select(args)
    {
        return jlink_setup(
            Server::start(&Probe::new(&select), &capture_dir.join("jlink")),
            elf,
            upload,
        );
    }
    if let Some(gdb) = gdb {
        let rtt = arg_value(args, "--rtt")
            .ok_or("--gdb needs --rtt <host:port>, the server's RTT telnet port")?;
        return jlink_setup(Ok(Server::attach(gdb, rtt)), elf, upload);
    }
    if args.iter().any(|a| a == "--usb") {
        if upload {
            let path = elf
                .as_deref()
                .ok_or("--usb uploads an ELF: name one, or pass --no-upload")?;
            crate::run::upload_elf(&crate::run::strip_for_upload(path)?, args)?;
        }
        return Ok(Setup {
            source: usb_source(args)?,
            elf,
            postmortem: None,
            replay_of: None,
            server: None,
        });
    }
    Err("view reads from --usb, --jlink, --gdb with --rtt, or --open <capture>".into())
}

/// Starts (or reaches) the GDB server, loads @p elf unless told not to, and reads RTT; after a fault the core stays
/// halted while its ring's unread bytes are read.
fn jlink_setup(
    server: io::Result<Server>,
    elf: Option<PathBuf>,
    upload: bool,
) -> Result<Setup, String> {
    let server = server.map_err(|e| e.to_string())?;
    let mut client = Client::connect(&server.gdb_addr)
        .map_err(|e| format!("GDB server {}: {e}", server.gdb_addr))?;
    let image = elf.as_deref().map(read_elf).transpose()?;
    let cb = match &image {
        Some(i) => Some(jlink::rtt_block(i).map_err(|e| e.to_string())?),
        None => None,
    };
    match (&image, upload) {
        (Some(i), true) => {
            eprintln!(
                "view: loading {} through the app-loader",
                elf.as_deref().unwrap_or(Path::new("")).display()
            );
            jlink::load(&mut client, i).map_err(|e| e.to_string())?;
        }
        (None, true) => return Err("--jlink loads an ELF: name one, or pass --no-upload".into()),
        (_, false) => {
            // Attaching halts the core; it runs on as it was.
            if let Some(cb) = cb {
                jlink::set_rtt(&mut client, cb).map_err(|e| e.to_string())?;
            }
            client.resume().map_err(|e| e.to_string())?;
        }
    }
    let source = RttTelnet::connect(&server.rtt_addr)
        .map_err(|e| format!("RTT {}: {e}", server.rtt_addr))?;
    let postmortem = cb.map(|cb| Box::new(JlinkRing { client, cb }) as Box<dyn Postmortem>);
    Ok(Setup {
        source: Box::new(source),
        elf,
        postmortem,
        replay_of: None,
        server: Some(server),
    })
}

/// Up 0 of the RTT control block at `cb`, read through the GDB server after a fault.
struct JlinkRing {
    client: Client,
    cb: u32,
}

impl Postmortem for JlinkRing {
    fn halt(&mut self) -> io::Result<()> {
        self.client.halt()
    }

    fn read_rest(&mut self) -> io::Result<Vec<u8>> {
        jlink::read_up_ring(&mut self.client, self.cb, 0)
    }
}

/// The sysex cable or the SDK's log port, whichever appears first.
fn usb_source(args: &[String]) -> Result<Box<dyn Source>, String> {
    let hint = arg_value(args, "--midi");
    let port = arg_value(args, "--port");
    let started = Instant::now();
    loop {
        if let Ok(s) = Sysex::open(hint.as_deref()) {
            eprintln!("view: reading the sysex cable {}", s.port_name());
            return Ok(Box::new(s));
        }
        if let Ok(c) = Cdc::open(port.as_deref()) {
            eprintln!("view: reading the log port {}", c.path());
            return Ok(Box::new(c));
        }
        if started.elapsed() > USB_WAIT {
            return Err(format!(
                "neither a MIDI port named like {:?} nor the SDK's log port appeared within {} s",
                hint.as_deref().unwrap_or("Deluge"),
                USB_WAIT.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The engine, and the GDB server it reads through when this command started one.
pub(crate) fn engine(args: &[String]) -> Result<(Engine, Option<Server>), String> {
    let capture_dir =
        arg_value(args, "--capture-dir").map_or_else(|| PathBuf::from("captures"), PathBuf::from);
    let s = setup(args, &capture_dir)?;
    let opts = Options {
        elf: s.elf,
        elf_dirs: Vec::new(),
        capture_dir,
        replay_of: s.replay_of,
        postmortem: s.postmortem,
    };
    Ok((
        Engine::new(s.source, opts).map_err(|e| e.to_string())?,
        s.server,
    ))
}

/// With `--headless`: each message as a line on @p out, until the source ends; each line from @p requests is a
/// request, as a page sends it, answered on @p out.
pub(crate) fn run_headless(
    args: &[String],
    requests: &Receiver<String>,
    out: &mut dyn Write,
) -> Result<(), String> {
    let (mut e, _server) = engine(args)?;
    headless(&mut e, requests, out)
}

/// Runs @p e until its source ends, each message a line on @p out, answering @p requests as they come.
pub(crate) fn headless(
    e: &mut Engine,
    requests: &Receiver<String>,
    out: &mut dyn Write,
) -> Result<(), String> {
    let (tx, rx) = sync_channel(SUBSCRIBER_DEPTH);
    e.subscribe(tx);
    let mut last_tick = Instant::now();
    loop {
        let read = e.read().map_err(|e| e.to_string())?;
        let more = e.step(read).map_err(|e| e.to_string())?;
        for line in requests.try_iter() {
            let answer = match serde_json::from_str::<In>(&line) {
                Ok(request) => e.handle(request).unwrap_or_else(|err| {
                    Some(Out::Error {
                        message: err.to_string(),
                    })
                }),
                Err(err) => Some(Out::Error {
                    message: format!("not a request: {err}"),
                }),
            };
            if let Some(a) = answer {
                writeln!(
                    out,
                    "{}",
                    serde_json::to_string(&a).expect("a message always serializes")
                )
                .map_err(|e| e.to_string())?;
            }
        }
        if !more || last_tick.elapsed() >= Duration::from_millis(50) {
            e.tick();
            last_tick = Instant::now();
        }
        for msg in rx.try_iter() {
            writeln!(out, "{msg}").map_err(|e| e.to_string())?;
        }
        out.flush().map_err(|e| e.to_string())?;
        if !more {
            return Ok(());
        }
    }
}

/// Standard input's lines, as they come.
fn stdin_lines() -> Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    rx
}

/// The page's address: an IPv6 literal goes in brackets.
fn page_url(host: &str, port: u16, key: &str) -> String {
    if host.contains(':') {
        format!("http://[{host}]:{port}/?key={key}")
    } else {
        format!("http://{host}:{port}/?key={key}")
    }
}

/// The program and arguments that open @p url in the default browser on @p os (as `std::env::consts::OS` names it).
fn opener(os: &str, url: &str) -> (&'static str, Vec<String>) {
    match os {
        "macos" => ("open", vec![url.to_owned()]),
        "windows" => (
            "rundll32",
            vec!["url.dll,FileProtocolHandler".into(), url.to_owned()],
        ),
        _ => ("xdg-open", vec![url.to_owned()]),
    }
}

/// Opens @p url in the default browser; says so when it cannot, the URL being printed already.
fn open_browser(url: &str) {
    let (program, args) = opener(std::env::consts::OS, url);
    let opened = std::process::Command::new(program)
        .args(&args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if let Err(e) = opened {
        eprintln!("view: could not open a browser ({program}: {e}); open the URL above");
    }
}

pub(crate) fn cmd_view(args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| a == "--headless") {
        return run_headless(args, &stdin_lines(), &mut io::stdout().lock());
    }
    let host = arg_value(args, "--host").unwrap_or_else(|| "127.0.0.1".into());
    let port = match arg_value(args, "--http-port") {
        Some(p) => p
            .parse()
            .map_err(|_| format!("--http-port {p} is not a port"))?,
        None => 0,
    };
    let (engine, _server) = engine(args)?;
    let engine = Arc::new(Mutex::new(engine));
    let key = server::new_key().map_err(|e| format!("a key for the view: {e}"))?;
    let port = server::serve(engine.clone(), &host, port, key.clone())
        .map_err(|e| format!("serving: {e}"))?;
    let url = page_url(&host, port, &key);
    println!("debug view: {url}");
    if !args.iter().any(|a| a == "--no-open") {
        open_browser(&url);
    }
    Engine::run(&engine, &AtomicBool::new(false)).map_err(|e| e.to_string())?;
    if let Some(p) = engine
        .lock()
        .ok()
        .and_then(|e| e.capture_path().map(Path::to_path_buf))
    {
        println!(
            "view: the stream has ended; {} stays served until Ctrl-C",
            p.display()
        );
    }
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::source::Read;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_elf_is_the_argument_no_flag_takes() {
        assert_eq!(
            elf_arg(&args(&["--jlink", "IP=pi", "x.elf"])),
            Some("x.elf".into())
        );
        assert_eq!(elf_arg(&args(&["--jlink", "x.elf"])), Some("x.elf".into()));
        assert_eq!(
            elf_arg(&args(&["--port", "/dev/ttyACM0", "--usb", "a.elf"])),
            Some("a.elf".into())
        );
        assert_eq!(
            elf_arg(&args(&["--elf", "b.elf", "a.elf"])),
            Some("b.elf".into())
        );
        assert_eq!(elf_arg(&args(&["--open", "c.dcap"])), None);
    }

    #[test]
    fn a_probe_is_chosen_by_its_value_or_the_probe_host() {
        assert_eq!(
            jlink_select(&args(&["--jlink", "IP=pi-top"])).as_deref(),
            Some("IP=pi-top")
        );
        assert_eq!(
            jlink_select(&args(&["--jlink", "USB", "a.elf"])).as_deref(),
            Some("USB")
        );
        assert_eq!(jlink_select(&args(&["--usb"])), None);
        // With several probes on USB, one is named by its serial number.
        let a = args(&["--jlink", "USB=933001354", "a.elf"]);
        assert_eq!(jlink_select(&a).as_deref(), Some("USB=933001354"));
        assert_eq!(elf_arg(&a), Some(PathBuf::from("a.elf")));
    }

    use crate::view::testing::{Levels, Script, capture, hb, scratch, spans_and_a_drop};
    use std::sync::atomic::Ordering;

    fn messages(text: &[u8]) -> Vec<serde_json::Value> {
        String::from_utf8(text.to_vec())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn a_replayed_capture_prints_hello_sites_tracks_channels_and_batches_in_order() {
        let dir = scratch();
        let fixture = capture(&dir.0, &spans_and_a_drop());
        let mut out = Vec::new();
        run_headless(
            &args(&["--open", fixture.to_str().unwrap(), "--headless"]),
            &std::sync::mpsc::channel().1,
            &mut out,
        )
        .unwrap();
        let msgs = messages(&out);
        let types: Vec<&str> = msgs.iter().map(|m| m["type"].as_str().unwrap()).collect();
        assert_eq!(
            &types[..4],
            ["hello", "sites", "tracks", "channels"],
            "{types:?}"
        );
        assert_eq!(
            (msgs[0]["live"].clone(), msgs[0]["transport"].clone()),
            (false.into(), "replay".into())
        );
        let spans: Vec<&serde_json::Value> = msgs
            .iter()
            .filter(|m| m["type"] == "batch")
            .flat_map(|m| m["spans"].as_array().unwrap())
            .collect();
        let closed: Vec<_> = spans.iter().filter(|s| !s[2].is_null()).collect();
        assert_eq!(
            closed.len(),
            3,
            "two spans, and the drop closed the third: {spans:?}"
        );
        assert!(
            msgs.iter()
                .any(|m| m["type"] == "batch" && m["drops"][0][1] == 7)
        );
    }

    #[test]
    fn the_pages_url_brackets_an_ipv6_host() {
        assert_eq!(page_url("127.0.0.1", 80, "k"), "http://127.0.0.1:80/?key=k");
        assert_eq!(page_url("::1", 80, "k"), "http://[::1]:80/?key=k");
        assert_eq!(page_url("localhost", 80, "k"), "http://localhost:80/?key=k");
    }

    #[test]
    fn the_page_opens_with_each_systems_opener() {
        let url = "http://127.0.0.1:1/?key=ab&x=1";
        assert_eq!(opener("linux", url), ("xdg-open", vec![url.to_owned()]));
        assert_eq!(opener("macos", url), ("open", vec![url.to_owned()]));
        // not through cmd, which would split the URL at its `&`
        assert_eq!(
            opener("windows", url),
            (
                "rundll32",
                vec!["url.dll,FileProtocolHandler".into(), url.to_owned()]
            )
        );
    }

    #[test]
    fn headless_answers_the_requests_on_its_input() {
        let dir = scratch();
        let levels: Levels = Default::default();
        let source = Script::new(vec![Read::Frames(hb(1))], levels.clone());
        let opts = Options {
            elf: None,
            elf_dirs: vec![],
            capture_dir: dir.0.join("captures"),
            replay_of: None,
            postmortem: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(r#"{"type":"set_level","channel":"audio","level":"warn"}"#.to_owned())
            .unwrap();
        tx.send("nonsense".to_owned()).unwrap();
        let mut out = Vec::new();
        let mut e = Engine::new(Box::new(source), opts).unwrap();
        headless(&mut e, &rx, &mut out).unwrap();
        let msgs = messages(&out);
        assert!(msgs.iter().any(|m| m["type"] == "error"));
        let last = msgs.iter().rfind(|m| m["type"] == "channels").unwrap();
        let audio = last["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["channel"] == "audio")
            .unwrap();
        assert_eq!(
            audio["level"], "warn",
            "the device's answer, read before the stream ended"
        );
        assert_eq!(
            *levels.lock().unwrap(),
            [(deluge_events::channel_hash(b"audio"), 3)]
        );
    }

    #[test]
    fn a_replay_shows_the_rings_rest_after_its_fault() {
        use crate::view::dcap::{Chunk, Header, Writer};
        use crate::view::testing::{panic_and_backtrace, rust_log};

        let dir = scratch();
        let path = dir.0.join("fault.dcap");
        let header = Header {
            build_id: vec![1; 20],
            elf_path: String::new(),
            elf_sha256: [0; 32],
            transport: "jlink-rtt".into(),
            wall_start_ms: 0,
            tick_hz: 1_000_000,
        };
        let mut w = Writer::create(std::fs::File::create(&path).unwrap(), &header).unwrap();
        w.frames(0, 0, &[hb(1), panic_and_backtrace()].concat())
            .unwrap();
        w.chunk(&Chunk::Postmortem {
            bytes: rust_log("left in the ring"),
        })
        .unwrap();
        w.flush().unwrap();
        drop(w);
        let (_tx, rx) = std::sync::mpsc::channel();
        let mut out = Vec::new();
        let args: Vec<String> = ["--open", path.to_str().unwrap(), "--headless"]
            .map(String::from)
            .into();
        run_headless(&args, &rx, &mut out).unwrap();
        let msgs = messages(&out);
        let fault = msgs.iter().position(|m| m["type"] == "fault").unwrap();
        let rest = msgs
            .iter()
            .position(|m| m["type"] == "batch" && m.to_string().contains("left in the ring"))
            .expect("the ring's rest");
        assert!(fault < rest);
        let status = msgs.iter().rev().find(|m| m["type"] == "status").unwrap();
        assert_eq!(status["postmortem"]["events"], 1);
    }

    #[test]
    fn a_replay_says_when_its_capture_began() {
        let dir = scratch();
        let path = crate::view::testing::capture(&dir.0, &hb(1));
        let (_tx, rx) = std::sync::mpsc::channel();
        let mut out = Vec::new();
        let args: Vec<String> = ["--open", path.to_str().unwrap(), "--headless"]
            .map(String::from)
            .into();
        run_headless(&args, &rx, &mut out).unwrap();
        let hello = messages(&out)
            .into_iter()
            .find(|m| m["type"] == "hello")
            .unwrap();
        // The capture's header says it began at 0 ms, not when it is played back.
        assert_eq!(hello["capture_start_ms"], 0, "{hello}");
    }

    /// Serves an engine on @p source in a thread of its own; the address, the key, and the flag that stops it.
    fn serve(
        source: Box<dyn Source>,
        replay_of: Option<PathBuf>,
        dir: &Path,
    ) -> (String, String, Arc<AtomicBool>) {
        let opts = Options {
            elf: None,
            elf_dirs: vec![],
            capture_dir: dir.join("captures"),
            replay_of,
            postmortem: None,
        };
        let engine = Arc::new(Mutex::new(Engine::new(source, opts).unwrap()));
        let key = server::new_key().unwrap();
        let port = server::serve(engine.clone(), "127.0.0.1", 0, key.clone()).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        std::thread::spawn(move || Engine::run(&engine, &flag));
        (format!("127.0.0.1:{port}"), key, stop)
    }

    fn serve_fixture(dir: &Path) -> (String, String, Arc<AtomicBool>, PathBuf) {
        let fixture = capture(dir, &spans_and_a_drop());
        let reader = dcap::Reader::open(&fixture).unwrap();
        let (addr, key, stop) = serve(Box::new(Replay::new(&reader)), Some(fixture.clone()), dir);
        (addr, key, stop, fixture)
    }

    fn http_get(url_path: &str, addr: &str) -> (String, Vec<u8>) {
        use std::io::Read as _;
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        write!(s, "GET {url_path} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (
            String::from_utf8_lossy(&all[..end]).into_owned(),
            all[end + 4..].to_vec(),
        )
    }

    /// The page's socket; a read that waits five seconds fails the test rather than hanging it.
    fn connect(
        addr: &str,
        key: &str,
    ) -> tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>> {
        let (ws, _) = tungstenite::connect(format!("ws://{addr}/events?key={key}")).unwrap();
        if let tungstenite::stream::MaybeTlsStream::Plain(s) = ws.get_ref() {
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        }
        ws
    }

    #[test]
    fn the_websocket_refuses_a_request_without_the_key() {
        let dir = scratch();
        let (addr, key, stop, _) = serve_fixture(&dir.0);
        assert!(tungstenite::connect(format!("ws://{addr}/events")).is_err());
        assert!(tungstenite::connect(format!("ws://{addr}/events?key={}", &key[1..])).is_err());
        let mut ws = connect(&addr, &key);
        let first: serde_json::Value =
            serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(first["type"], "hello");
        let (head, _) = http_get("/export/jsonl", &addr);
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
        stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn set_level_over_the_socket_is_answered_by_a_channels_message() {
        let dir = scratch();
        let levels: Levels = Default::default();
        let source = Script::live(vec![Read::Frames(hb(1))], levels.clone());
        let (addr, key, stop) = serve(Box::new(source), None, &dir.0);
        let mut ws = connect(&addr, &key);
        let request = r#"{"type":"set_level","channel":"audio","level":"trace"}"#;
        ws.send(tungstenite::Message::text(request)).unwrap();
        let answered = std::iter::from_fn(|| ws.read().ok())
            .filter_map(|m| serde_json::from_str::<serde_json::Value>(m.to_text().ok()?).ok())
            .find(|m| {
                m["type"] == "channels"
                    && m["channels"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|c| c["channel"] == "audio" && c["level"] == "trace")
            });
        assert!(answered.is_some());
        assert_eq!(
            *levels.lock().unwrap(),
            [(deluge_events::channel_hash(b"audio"), 0)]
        );
        let bad = r#"{"type":"set_level","channel":"audio","level":"loud"}"#;
        ws.send(tungstenite::Message::text(bad)).unwrap();
        let refused = std::iter::from_fn(|| ws.read().ok())
            .filter_map(|m| serde_json::from_str::<serde_json::Value>(m.to_text().ok()?).ok())
            .find(|m| m["type"] == "error");
        assert!(
            refused.unwrap()["message"]
                .as_str()
                .unwrap()
                .contains("loud")
        );
        stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn the_exports_are_the_clis_output_for_the_same_capture() {
        let dir = scratch();
        let (addr, key, stop, _) = serve_fixture(&dir.0);
        // The replay has been read once the socket's first batch arrives.
        let mut ws = connect(&addr, &key);
        let _ = ws.read().unwrap();
        let (head, served) = http_get(&format!("/export/perfetto?key={key}"), &addr);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let out = dir.0.join("cli.pftrace");
        let cli = deluge_events_tool::Args {
            perfetto: Some(out.clone()),
            ..Default::default()
        };
        assert_eq!(
            deluge_events_tool::run(&cli, spans_and_a_drop().as_slice(), io::sink(), io::sink()),
            0
        );
        assert_eq!(served, std::fs::read(&out).unwrap());

        let (_, served) = http_get(
            &format!("/export/jsonl?key={key}&t0=1800000&t1=2600000"),
            &addr,
        );
        let cli = deluge_events_tool::Args {
            json: true,
            from: Some(0.0018),
            to: Some(0.0026),
            ..Default::default()
        };
        let mut expected = Vec::new();
        assert_eq!(
            deluge_events_tool::run(
                &cli,
                spans_and_a_drop().as_slice(),
                &mut expected,
                io::sink()
            ),
            0
        );
        assert_eq!(
            String::from_utf8(served).unwrap(),
            String::from_utf8(expected).unwrap()
        );
        stop.store(true, Ordering::Relaxed);
    }
}
