//! J-Link: a GDB server started for a probe (local, or behind a J-Link Remote Server) or one someone else runs; an
//! image loaded through it; and, after a fault, the RTT ring's unread bytes read from the halted core.

use std::io::{self, Read as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use deluge_events_tool::elf::Elf;

use super::launch;
use super::rsp::Client;

/// How to reach the probe and the core behind it.
#[derive(Clone, Debug)]
pub(crate) struct Probe {
    /// The GDB server's `-select`: `USB` for a local probe, `IP=<host>` for one behind a J-Link Remote Server.
    pub select: String,
    pub device: String,
    pub interface: String,
    pub speed: String,
    /// The J-Link script; `None` uses the SDK's halt-only reset script.
    pub script: Option<PathBuf>,
}

impl Probe {
    pub(crate) fn new(select: &str) -> Self {
        Self {
            select: select.to_owned(),
            device: "R7S721020".into(),
            interface: "JTAG".into(),
            speed: "4000".into(),
            script: std::env::var_os("DELUGE_JLINKSCRIPT").map(PathBuf::from),
        }
    }
}

/// The GDB server: its GDB and RTT telnet ports, and the process when this command started it.
pub(crate) struct Server {
    child: Option<Child>,
    pub gdb_addr: String,
    pub rtt_addr: String,
}

/// What the GDB server says when it cannot reach the probe or the target.
const FAILURES: [&str; 3] = [
    "Could not connect",
    "Connecting to J-Link failed",
    "Connecting to target failed",
];

/// How long the GDB server may take to reach the target.
const START_WITHIN: Duration = Duration::from_secs(30);

fn free_port() -> io::Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// The SDK's J-Link script, written beside @p dir: without it the probe's reset asserts nRESET, and the boot ROM
/// runs instead of the loader.
fn sdk_script(dir: &Path) -> io::Result<PathBuf> {
    let path = dir.join("rza1_debug.JLinkScript");
    std::fs::write(&path, crate::new::TPL_JLINK)?;
    Ok(path)
}

impl Server {
    /// Starts `JLinkGDBServerCLExe` for @p probe on free local ports, its output logged to `jlink-gdb-server.log` in
    /// @p log_dir, and waits until it has reached the target and listens. Its port is never connected to to see:
    /// through a remote probe, a connection the server drops breaks the next one's handshake.
    pub(crate) fn start(probe: &Probe, log_dir: &Path) -> io::Result<Self> {
        let in_dir = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", log_dir.display()));
        std::fs::create_dir_all(log_dir).map_err(in_dir)?;
        let (gdb, rtt) = (free_port()?, free_port()?);
        let script = match &probe.script {
            Some(s) => s.clone(),
            None => sdk_script(log_dir).map_err(in_dir)?,
        };
        let mut child = Command::new("JLinkGDBServerCLExe")
            .args([
                "-select",
                &probe.select,
                "-device",
                &probe.device,
                "-if",
                &probe.interface,
            ])
            .args([
                "-speed",
                &probe.speed,
                "-endian",
                "little",
                "-nogui",
                "-noir",
            ])
            .args([
                "-port",
                &gdb.to_string(),
                "-rtttelnetport",
                &rtt.to_string(),
            ])
            .arg("-jlinkscriptfile")
            .arg(&script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("JLinkGDBServerCLExe: {e} (is J-Link installed?)"),
                )
            })?;
        let out = child.stdout.take().expect("piped");
        let mut log =
            std::fs::File::create(log_dir.join("jlink-gdb-server.log")).map_err(in_dir)?;
        let (ready_tx, ready_rx) = mpsc::channel();
        // The server's lines go to the log for as long as it runs; "Waiting for GDB connection" ends without a
        // newline, so the bytes are read as they come.
        std::thread::spawn(move || {
            let mut out = out;
            let (mut text, mut connected, mut answered) = (String::new(), false, false);
            let mut buf = [0u8; 512];
            while let Ok(n @ 1..) = out.read(&mut buf) {
                let _ = io::Write::write_all(&mut log, &buf[..n]);
                if answered {
                    continue;
                }
                text.push_str(&String::from_utf8_lossy(&buf[..n]));
                connected |= text.contains("Connected to target");
                let failed = text
                    .lines()
                    .find(|l| FAILURES.iter().any(|f| l.contains(f)));
                if let Some(line) = failed {
                    let _ = ready_tx.send(Err(line.trim().to_owned()));
                    answered = true;
                } else if connected && text.contains("Waiting for GDB connection") {
                    let _ = ready_tx.send(Ok(()));
                    answered = true;
                } else if let Some(nl) = text.rfind('\n') {
                    // What is still to come is on the line in progress.
                    text.drain(..=nl);
                }
            }
        });
        let server = Self {
            child: Some(child),
            gdb_addr: format!("127.0.0.1:{gdb}"),
            rtt_addr: format!("127.0.0.1:{rtt}"),
        };
        match ready_rx.recv_timeout(START_WITHIN) {
            Ok(Ok(())) => Ok(server),
            Ok(Err(line)) => Err(io::Error::other(format!(
                "J-Link GDB server: {line} (log in {})",
                log_dir.display()
            ))),
            Err(_) => Err(io::Error::other(format!(
                "J-Link GDB server did not reach the target within {} s (log in {})",
                START_WITHIN.as_secs(),
                log_dir.display()
            ))),
        }
    }

    /// A server someone else runs.
    pub(crate) fn attach(gdb_addr: String, rtt_addr: String) -> Self {
        Self {
            child: None,
            gdb_addr,
            rtt_addr,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(c) = &mut self.child {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Loads @p elf through the loader (`launch`), points the server's RTT at its control block, and lets it run.
pub(crate) fn load(client: &mut Client, elf: &Elf) -> io::Result<()> {
    let cb = rtt_block(elf)?;
    let plan = launch::plan(elf).map_err(io::Error::other)?;
    launch::load(client, &plan)?;
    set_rtt(client, cb)?;
    client.resume()
}

/// The RTT control block's address in @p elf.
pub(crate) fn rtt_block(elf: &Elf) -> io::Result<u32> {
    elf.symbol("_SEGGER_RTT")
        .ok_or_else(|| io::Error::other("the image has no _SEGGER_RTT: it writes no RTT stream"))
}

/// Tells the server where the RTT control block is, rather than have it search for one.
pub(crate) fn set_rtt(client: &mut Client, cb: u32) -> io::Result<()> {
    client
        .monitor(&format!("exec SetRTTAddr {cb:#x}"))
        .map(drop)
}

/// The unread bytes of a ring of `ring.len()` bytes whose writer is at @p wr and reader at @p rd.
pub(crate) fn unread(ring: &[u8], wr: usize, rd: usize) -> Vec<u8> {
    if wr >= rd {
        ring.get(rd..wr).unwrap_or_default().to_vec()
    } else {
        [
            ring.get(rd..).unwrap_or_default(),
            ring.get(..wr).unwrap_or_default(),
        ]
        .concat()
    }
}

/// The SEGGER control block's layout: its id, the channel counts, then each channel's descriptor (name, buffer, size,
/// write offset, read offset, flags), the up channels first.
const ID_LEN: u32 = 16;
const DESCRIPTOR_LEN: u32 = 24;

/// Up channel @p up's unread bytes, oldest first, read through @p client from the control block at @p cb (the core
/// halted), and marked read: its read offset moves to its write offset, so a probe that polls the ring while the
/// core is halted does not send them as well.
pub(crate) fn read_up_ring(client: &mut Client, cb: u32, up: u32) -> io::Result<Vec<u8>> {
    let head = client.read_memory(cb, (ID_LEN + 8) as usize)?;
    if !head.starts_with(b"SEGGER RTT") {
        return Err(io::Error::other(format!("no RTT control block at {cb:#x}")));
    }
    let word = |b: &[u8], i: usize| {
        u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]])
    };
    let max_up = word(&head[ID_LEN as usize..], 0);
    if up >= max_up {
        return Err(io::Error::other(format!(
            "the control block has {max_up} up channels, not {}",
            up + 1
        )));
    }
    let descriptor = cb + ID_LEN + 8 + DESCRIPTOR_LEN * up;
    let d = client.read_memory(descriptor, DESCRIPTOR_LEN as usize)?;
    let (buffer, size, wr, rd) = (word(&d, 1), word(&d, 2), word(&d, 3), word(&d, 4));
    if wr >= size || rd >= size {
        return Err(io::Error::other(format!(
            "up {up}'s offsets {wr}/{rd} are outside its {size} bytes"
        )));
    }
    let ring = client.read_memory(buffer, size as usize)?;
    client.write_memory(descriptor + 16, &wr.to_le_bytes())?;
    Ok(unread(&ring, wr as usize, rd as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unread_bytes_run_from_the_read_offset_to_the_write_offset_across_the_wrap() {
        let ring = [0, 1, 2, 3, 4, 5, 6, 7];
        assert_eq!(unread(&ring, 5, 2), vec![2, 3, 4]);
        assert_eq!(unread(&ring, 2, 6), vec![6, 7, 0, 1]);
        assert!(unread(&ring, 3, 3).is_empty());
    }

    #[test]
    fn the_post_mortem_read_follows_the_control_block_to_its_up_channel() {
        // A control block at 0x100 with two up channels and one down; up 1's buffer at 0x200, size 8, wr 3, rd 6.
        let mut mem = std::collections::BTreeMap::new();
        let mut cb = b"SEGGER RTT\0\0\0\0\0\0".to_vec();
        cb.extend(2u32.to_le_bytes());
        cb.extend(1u32.to_le_bytes());
        for v in [0u32, 0x300, 4, 0, 0, 0, 0, 0x200, 8, 3, 6, 0] {
            cb.extend(v.to_le_bytes());
        }
        mem.insert(0x100u32, cb);
        mem.insert(0x200u32, vec![10, 11, 12, 13, 14, 15, 16, 17]);
        mem.insert(0x300u32, vec![0; 4]);
        let (addr, _h) = crate::view::rsp::testing::memory_server(mem);
        let mut c = Client::connect(&addr).unwrap();
        assert_eq!(
            read_up_ring(&mut c, 0x100, 1).unwrap(),
            vec![16, 17, 10, 11, 12]
        );
        assert_eq!(
            read_up_ring(&mut c, 0x100, 1).unwrap(),
            Vec::<u8>::new(),
            "read once, marked read"
        );
        assert!(read_up_ring(&mut c, 0x100, 2).is_err());
        assert!(read_up_ring(&mut c, 0x300, 0).is_err());
    }

    /// Against the rig: loads `DELUGE_VIEW_ELF` through a GDB server started for `DELUGE_PROBE_HOST`'s probe, reads
    /// five seconds of its RTT stream into `DELUGE_VIEW_OUT`, then halts and reads up 0's unread bytes after it.
    #[test]
    #[ignore = "needs the rig"]
    fn a_live_load_streams_and_reads_back_its_ring() {
        use crate::view::rtt::RttTelnet;
        use crate::view::source::{Read, Source};
        let elf =
            Elf::parse(std::fs::read(std::env::var("DELUGE_VIEW_ELF").unwrap()).unwrap()).unwrap();
        let out = PathBuf::from(std::env::var("DELUGE_VIEW_OUT").unwrap());
        let probe = Probe::new(&format!(
            "IP={}",
            std::env::var("DELUGE_PROBE_HOST").unwrap()
        ));
        let server = Server::start(&probe, &out).unwrap();
        let mut client = Client::connect(&server.gdb_addr).unwrap();
        let started = std::time::Instant::now();
        load(&mut client, &elf).unwrap();
        println!("loaded in {:.1} s", started.elapsed().as_secs_f32());
        let mut rtt = RttTelnet::connect(&server.rtt_addr).unwrap();
        let mut stream = Vec::new();
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            if let Read::Frames(b) = rtt.read().unwrap() {
                stream.extend(b);
            }
        }
        std::fs::write(out.join("live.stream"), &stream).unwrap();
        client.halt().unwrap();
        let tail = read_up_ring(&mut client, rtt_block(&elf).unwrap(), 0).unwrap();
        std::fs::write(out.join("postmortem.stream"), &tail).unwrap();
        println!(
            "{} stream bytes, {} unread after the halt",
            stream.len(),
            tail.len()
        );
        client.resume().unwrap();
    }
}
