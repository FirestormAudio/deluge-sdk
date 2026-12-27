//! The J-Link GDB server's RTT telnet port: up channel 0's bytes, without the banner the server sends each new
//! connection; what is written to it goes to down channel 0, where the emitter reads level lines.

use std::io::{self, Read as _, Write as _};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use super::source::{Read, Source, Transport};

/// The lines J-Link's GDB server opens each RTT connection with: itself, the probe, its process.
const BANNER_LINES: [&[u8]; 2] = [b"SEGGER J-", b"Process: "];

/// The bytes after a connection's banner. Bytes are held while they may still be a banner line; a whole banner line
/// is dropped, and the first byte that cannot begin one starts the stream, which passes through from then on.
pub(crate) struct BannerStrip {
    /// `None` once the stream has begun.
    head: Option<Vec<u8>>,
}

impl BannerStrip {
    pub(crate) fn new() -> Self {
        Self {
            head: Some(Vec::new()),
        }
    }

    fn maybe_banner(head: &[u8]) -> bool {
        BANNER_LINES
            .iter()
            .any(|p| p.starts_with(&head[..head.len().min(p.len())]))
    }

    pub(crate) fn strip(&mut self, bytes: &[u8]) -> Vec<u8> {
        let Some(head) = &mut self.head else {
            return bytes.to_vec();
        };
        head.extend_from_slice(bytes);
        // A head that may be a banner line and holds a newline starts with a whole one.
        while !head.is_empty() && Self::maybe_banner(head) {
            let Some(nl) = head.iter().position(|&b| b == b'\n') else {
                break;
            };
            head.drain(..=nl);
        }
        if !head.is_empty() && !Self::maybe_banner(head) {
            return self.head.take().unwrap_or_default();
        }
        Vec::new()
    }

    /// The connection closed: what was held, unless it may be a piece of a banner line.
    pub(crate) fn finish(&mut self) -> Vec<u8> {
        match self.head.take() {
            Some(head) if !Self::maybe_banner(&head) => head,
            Some(_) => Vec::new(),
            None => Vec::new(),
        }
    }
}

/// A level line as the emitter reads it on down channel 0 (and the SDK's CDC port): `L <hash hex> <level>\n`.
pub(crate) fn level_line(hash: u32, level: u8) -> String {
    format!("L {hash:08x} {level}\n")
}

/// How long a lost RTT connection is retried, and how often.
const RECONNECT_FOR: Duration = Duration::from_secs(30);
const RECONNECT_EVERY: Duration = Duration::from_millis(500);

pub(crate) struct RttTelnet {
    addr: String,
    stream: TcpStream,
    banner: BannerStrip,
    /// The server closed the connection after the last bytes were handed on: the next read reconnects.
    closed: bool,
}

fn open(addr: &str) -> io::Result<TcpStream> {
    let stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_millis(50)))?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

impl RttTelnet {
    pub(crate) fn connect(addr: &str) -> io::Result<Self> {
        Ok(Self {
            addr: addr.to_owned(),
            stream: open(addr)?,
            banner: BannerStrip::new(),
            closed: false,
        })
    }

    /// Connects again after the server closed the connection, for up to `RECONNECT_FOR`.
    fn reconnect(&mut self) -> io::Result<()> {
        let started = Instant::now();
        loop {
            std::thread::sleep(RECONNECT_EVERY);
            match open(&self.addr) {
                Ok(s) => {
                    self.stream = s;
                    self.banner = BannerStrip::new();
                    return Ok(());
                }
                Err(e) if started.elapsed() >= RECONNECT_FOR => {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("RTT port {}: {e}", self.addr),
                    ));
                }
                Err(_) => {}
            }
        }
    }
}

impl Source for RttTelnet {
    fn transport(&self) -> Transport {
        Transport::JlinkRtt
    }

    fn read(&mut self) -> io::Result<Read> {
        if std::mem::take(&mut self.closed) {
            self.reconnect()?;
            return Ok(Read::Reconnected);
        }
        let mut buf = [0u8; 16 * 1024];
        match self.stream.read(&mut buf) {
            Ok(0) => {}
            Ok(n) => {
                let bytes = self.banner.strip(&buf[..n]);
                return Ok(if bytes.is_empty() {
                    Read::Idle
                } else {
                    Read::Frames(bytes)
                });
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(Read::Idle);
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::Interrupted) => return Ok(Read::Idle),
            Err(e)
                if !matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                ) =>
            {
                return Err(e);
            }
            Err(_) => {}
        }
        // Closed: the server went (a reset of the probe session) or the target was reset under it. What the banner
        // check still held is the stream's last bytes.
        let held = self.banner.finish();
        if !held.is_empty() {
            self.closed = true;
            return Ok(Read::Frames(held));
        }
        self.reconnect()?;
        Ok(Read::Reconnected)
    }

    fn set_level(&mut self, hash: u32, level: u8) -> io::Result<()> {
        self.stream.write_all(level_line(hash, level).as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What J-Link's GDB server sends first on each connection to its RTT port.
    const BANNER: &[u8] = b"SEGGER J-Link V10.10 - Real time terminal output\r\n\
SEGGER J-Trace Pro V3.0, SN=933001354\r\n\
Process: JLinkGDBServerCLExe\r\n";

    fn stripped(chunks: &[&[u8]]) -> Vec<u8> {
        let mut s = BannerStrip::new();
        let mut out = Vec::new();
        for c in chunks {
            out.extend(s.strip(c));
        }
        out.extend(s.finish());
        out
    }

    #[test]
    fn the_banner_is_dropped_however_it_is_split() {
        let stream: &[u8] = b"\x2c\x00\x93frame";
        let whole = [BANNER, stream].concat();
        for cut in 1..whole.len() {
            assert_eq!(
                stripped(&[&whole[..cut], &whole[cut..]]),
                stream,
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn a_first_frame_whose_length_is_a_banner_letter_is_kept() {
        for first in [&b"S\x10\x00"[..], b"P\x14\x01", b"SE\x00"] {
            assert_eq!(stripped(&[first, b"rest"]), [first, b"rest"].concat());
        }
    }

    #[test]
    fn a_first_frame_of_length_ten_is_kept() {
        assert_eq!(stripped(&[BANNER, b"\n\x10\x00"]), b"\n\x10\x00");
    }

    #[test]
    fn a_banner_line_after_the_stream_has_begun_is_data() {
        assert_eq!(stripped(&[b"\x05x", BANNER]), [b"\x05x", BANNER].concat());
    }

    #[test]
    fn a_connection_closed_inside_the_banner_gives_nothing() {
        assert_eq!(stripped(&[&BANNER[..10]]), b"");
    }

    #[test]
    fn a_level_line_is_the_emitters_form() {
        assert_eq!(level_line(0x0123_abcd, 5), "L 0123abcd 5\n");
        assert!(level_line(u32::MAX, 5).len() <= 16);
    }

    #[test]
    fn the_telnet_source_reads_frames_and_writes_level_lines() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.write_all(BANNER).unwrap();
            s.write_all(&[2, 0, 0]).unwrap();
            let mut line = [0u8; 13];
            s.read_exact(&mut line).unwrap();
            line
        });
        let mut src = RttTelnet::connect(&addr).unwrap();
        let mut got = Vec::new();
        while got.len() < 3 {
            if let Read::Frames(b) = src.read().unwrap() {
                got.extend(b);
            }
        }
        assert_eq!(got, [2, 0, 0]);
        src.set_level(0x0123_abcd, 5).unwrap();
        assert_eq!(&h.join().unwrap(), b"L 0123abcd 5\n");
    }

    #[test]
    fn a_closed_connection_is_reconnected_with_a_fresh_banner_strip() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.write_all(&[1, 0]).unwrap();
            drop(s);
            let (mut s, _) = l.accept().unwrap();
            s.write_all(BANNER).unwrap();
            s.write_all(&[3]).unwrap();
            // Held open until the client has read.
            let mut b = [0u8; 1];
            let _ = s.read(&mut b);
        });
        let mut src = RttTelnet::connect(&addr).unwrap();
        let mut reads = Vec::new();
        while reads.last() != Some(&Read::Frames(vec![3])) {
            match src.read().unwrap() {
                Read::Idle => {}
                r => reads.push(r),
            }
        }
        assert_eq!(
            reads,
            [
                Read::Frames(vec![1, 0]),
                Read::Reconnected,
                Read::Frames(vec![3])
            ]
        );
        drop(src);
        h.join().unwrap();
    }
}
