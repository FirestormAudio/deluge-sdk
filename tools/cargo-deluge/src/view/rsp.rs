//! A GDB remote serial protocol client: the J-Link GDB server's memory, run control and monitor commands, without a
//! gdb binary. Binary `X` writes escape `#`, `$`, `}` and `*` as `}` then the byte xor 0x20.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

pub(crate) fn checksum(payload: &[u8]) -> u8 {
    payload.iter().fold(0u8, |s, b| s.wrapping_add(*b))
}

pub(crate) fn packet(payload: &str) -> Vec<u8> {
    format!("${payload}#{:02x}", checksum(payload.as_bytes())).into_bytes()
}

pub(crate) struct Client {
    stream: TcpStream,
    /// Whether the core runs: the server answers the interrupt byte only then.
    running: bool,
    /// The most data bytes one memory packet carries: half the server's packet size, less room for the command, so
    /// a read's hex reply or a write's escaped bytes always fit.
    chunk: usize,
}

/// The chunk for a server that names no packet size.
const DEFAULT_CHUNK: usize = 1024;

/// The data a memory packet may carry, from a `qSupported` reply's `PacketSize` (hex).
fn chunk_for(supported: &str) -> usize {
    supported
        .split(';')
        .find_map(|f| f.strip_prefix("PacketSize="))
        .and_then(|n| usize::from_str_radix(n, 16).ok())
        .map_or(DEFAULT_CHUNK, |size| (size.saturating_sub(32) / 2).max(16))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> io::Result<Vec<u8>> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16))
        .collect::<Result<_, _>>()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn escaped(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for &b in data {
        if matches!(b, b'#' | b'$' | b'}' | b'*') {
            out.extend_from_slice(&[b'}', b ^ 0x20]);
        } else {
            out.push(b);
        }
    }
    out
}

impl Client {
    pub(crate) fn connect(addr: &str) -> io::Result<Self> {
        let stream = TcpStream::connect(addr)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_nodelay(true)?;
        let mut client = Self {
            stream,
            running: false,
            chunk: DEFAULT_CHUNK,
        };
        client.chunk = chunk_for(&client.request("qSupported")?);
        // The J-Link GDB server halts the core when it attaches; `?` reads that stop.
        client.request("?")?;
        Ok(client)
    }

    fn send_raw(&mut self, framed: &[u8]) -> io::Result<String> {
        self.stream.write_all(framed)?;
        self.reply()
    }

    /// The next packet's payload, acked; acks and stray bytes before its `$` are passed over.
    fn reply(&mut self) -> io::Result<String> {
        let mut b = [0u8; 1];
        loop {
            self.stream.read_exact(&mut b)?;
            if b[0] == b'$' {
                break;
            }
        }
        let mut payload = Vec::new();
        loop {
            self.stream.read_exact(&mut b)?;
            if b[0] == b'#' {
                break;
            }
            payload.push(b[0]);
        }
        let mut sum = [0u8; 2];
        self.stream.read_exact(&mut sum)?;
        self.stream.write_all(b"+")?;
        Ok(String::from_utf8_lossy(&payload).into_owned())
    }

    fn request(&mut self, payload: &str) -> io::Result<String> {
        let r = self.send_raw(&packet(payload))?;
        if r.starts_with('E') && r.len() == 3 {
            return Err(io::Error::other(format!("{payload}: {r}")));
        }
        Ok(r)
    }

    pub(crate) fn read_memory(&mut self, addr: u32, len: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let n = (len - out.len()).min(self.chunk);
            let at = addr + out.len() as u32;
            out.extend(unhex(&self.request(&format!("m{at:x},{n:x}"))?)?);
        }
        Ok(out)
    }

    pub(crate) fn write_memory(&mut self, addr: u32, data: &[u8]) -> io::Result<()> {
        for (i, chunk) in data.chunks(self.chunk).enumerate() {
            let at = addr + (i * self.chunk) as u32;
            let mut body = format!("X{at:08x},{:x}:", chunk.len()).into_bytes();
            body.extend(escaped(chunk));
            let mut framed = vec![b'$'];
            framed.extend(&body);
            framed.extend(format!("#{:02x}", checksum(&body)).bytes());
            let r = self.send_raw(&framed)?;
            if r != "OK" {
                return Err(io::Error::other(format!("X at {at:#x}: {r}")));
            }
        }
        Ok(())
    }

    /// Stops the core: the interrupt byte, then the stop reply. A stopped core stays as it is.
    pub(crate) fn halt(&mut self) -> io::Result<()> {
        if !self.running {
            return Ok(());
        }
        self.stream.write_all(&[0x03])?;
        self.reply()?;
        self.running = false;
        Ok(())
    }

    /// Lets the core run; the stop reply that `c` would wait for is not read (the next halt reads it).
    pub(crate) fn resume(&mut self) -> io::Result<()> {
        self.stream.write_all(&packet("c"))?;
        self.running = true;
        Ok(())
    }

    /// Register @p n as gdb numbers ARM's: 15 the PC, 25 the CPSR.
    pub(crate) fn register(&mut self, n: u32) -> io::Result<u32> {
        let r = self.request(&format!("p{n:x}"))?;
        let bytes = unhex(&r)?;
        let word: [u8; 4] = bytes
            .get(..4)
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| io::Error::other(format!("register {n}: {r:?}")))?;
        Ok(u32::from_le_bytes(word))
    }

    /// A `monitor` command: its console output (`O` packets) until the final reply.
    pub(crate) fn monitor(&mut self, cmd: &str) -> io::Result<String> {
        let mut text = Vec::new();
        let mut r = self.request(&format!("qRcmd,{}", hex(cmd.as_bytes())))?;
        while let Some(out) = r.strip_prefix('O').filter(|o| !o.is_empty() && *o != "K") {
            text.extend(unhex(out)?);
            r = self.reply()?;
        }
        Ok(String::from_utf8_lossy(&text).into_owned())
    }
}

/// A fake GDB server for tests.
#[cfg(test)]
pub(crate) mod testing {
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    use super::packet;

    /// A server over a memory map, until the client goes: `m` is answered from the region holding its address, `X`
    /// writes into it, `qSupported` and `?` as the J-Link server answers them, anything else `OK`.
    pub(crate) fn memory_server(mut mem: BTreeMap<u32, Vec<u8>>) -> (String, JoinHandle<()>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 1];
            loop {
                if s.read_exact(&mut b).is_err() {
                    return;
                }
                if b[0] != b'$' {
                    continue;
                }
                let mut payload = Vec::new();
                while s.read_exact(&mut b).is_ok() && b[0] != b'#' {
                    if b[0] == 0x7d && s.read_exact(&mut b).is_ok() {
                        b[0] ^= 0x20;
                    }
                    payload.push(b[0]);
                }
                if payload.first() == Some(&b'X') {
                    let colon = payload.iter().position(|&c| c == b':').unwrap();
                    let head = String::from_utf8_lossy(&payload[1..colon]).into_owned();
                    let at = u32::from_str_radix(head.split_once(',').unwrap().0, 16).unwrap();
                    let data = &payload[colon + 1..];
                    if let Some((base, bytes)) = mem.range_mut(..=at).next_back() {
                        let from = (at - base) as usize;
                        bytes[from..from + data.len()].copy_from_slice(data);
                    }
                    payload.truncate(1);
                }
                let mut sum = [0u8; 2];
                if s.read_exact(&mut sum).is_err() {
                    return;
                }
                let request = String::from_utf8_lossy(&payload).into_owned();
                let reply = match request.as_str() {
                    "qSupported" => "PacketSize=1000".to_owned(),
                    "?" => "S05".to_owned(),
                    m if m.starts_with('m') => {
                        let (at, len) = m[1..].split_once(',').unwrap();
                        let (at, len) = (
                            u32::from_str_radix(at, 16).unwrap(),
                            usize::from_str_radix(len, 16).unwrap(),
                        );
                        match mem.range(..=at).next_back() {
                            Some((base, bytes)) if (at - base) as usize + len <= bytes.len() => {
                                let from = (at - base) as usize;
                                bytes[from..from + len]
                                    .iter()
                                    .map(|b| format!("{b:02x}"))
                                    .collect()
                            }
                            _ => "E01".to_owned(),
                        }
                    }
                    _ => "OK".to_owned(),
                };
                if s.write_all(b"+")
                    .and_then(|()| s.write_all(&packet(&reply)))
                    .is_err()
                {
                    return;
                }
            }
        });
        (addr, h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn a_packet_carries_its_payload_and_the_mod_256_sum() {
        assert_eq!(packet("m0,4"), b"$m0,4#fd".to_vec());
        assert_eq!(checksum(b"OK"), 0x9a);
    }

    /// A one-connection fake: for each request packet it reads (or interrupt byte, recorded as "^C"), it acks and
    /// writes every packet of the next reply group, then returns what it was sent. The socket comes back with it, so
    /// it stays open until the test ends: closing it with the client's last ack unread would reset the connection.
    fn fake(
        groups: Vec<Vec<&'static str>>,
    ) -> (String, std::thread::JoinHandle<(Vec<String>, TcpStream)>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut seen = Vec::new();
            for group in groups {
                let mut b = [0u8; 1];
                // Skip the client's acks; an interrupt byte is a request of its own.
                loop {
                    s.read_exact(&mut b).unwrap();
                    if b[0] != b'+' {
                        break;
                    }
                }
                if b[0] == 0x03 {
                    seen.push("^C".to_string());
                } else {
                    assert_eq!(b[0], b'$');
                    let mut payload = Vec::new();
                    loop {
                        s.read_exact(&mut b).unwrap();
                        if b[0] == b'#' {
                            break;
                        }
                        payload.push(b[0]);
                    }
                    let mut sum = [0u8; 2];
                    s.read_exact(&mut sum).unwrap();
                    s.write_all(b"+").unwrap();
                    seen.push(String::from_utf8_lossy(&payload).into_owned());
                }
                for r in group {
                    s.write_all(&packet(r)).unwrap();
                }
            }
            (seen, s)
        });
        (addr, h)
    }

    #[test]
    fn memory_reads_and_writes_go_out_as_m_and_x_packets() {
        let (addr, h) = fake(vec![vec![""], vec!["S05"], vec!["deadbeef"], vec!["OK"]]);
        let mut c = Client::connect(&addr).unwrap();
        assert_eq!(
            c.read_memory(0x6000_0000, 4).unwrap(),
            vec![0xde, 0xad, 0xbe, 0xef]
        );
        c.write_memory(0x0c00_0000, &[1, 2]).unwrap();
        let (seen, _s) = h.join().unwrap();
        assert_eq!(seen[..2], ["qSupported", "?"]);
        assert_eq!(seen[2], "m60000000,4");
        assert!(seen[3].starts_with("X0c000000,2:"));
    }

    #[test]
    fn only_a_running_core_is_sent_the_interrupt() {
        let (addr, h) = fake(vec![vec![""], vec!["S05"], vec![], vec!["S02"]]);
        let mut c = Client::connect(&addr).unwrap();
        c.halt().unwrap();
        c.resume().unwrap();
        c.halt().unwrap();
        assert_eq!(h.join().unwrap().0, ["qSupported", "?", "c", "^C"]);
    }

    #[test]
    fn a_register_reads_as_its_little_endian_word() {
        let (addr, h) = fake(vec![vec![""], vec!["S05"], vec!["3c000c00"]]);
        let mut c = Client::connect(&addr).unwrap();
        assert_eq!(c.register(15).unwrap(), 0x000c_003c);
        assert_eq!(h.join().unwrap().0[2], "pf");
    }

    #[test]
    fn memory_packets_are_sized_from_the_servers_packet_size() {
        assert_eq!(
            chunk_for("PacketSize=4000;qXfer:features:read+"),
            (0x4000 - 32) / 2
        );
        assert_eq!(chunk_for("qXfer:features:read+"), DEFAULT_CHUNK);
        assert_eq!(chunk_for(""), DEFAULT_CHUNK);
    }

    #[test]
    fn an_error_reply_is_an_error() {
        let (addr, _h) = fake(vec![vec![""], vec!["S05"], vec!["E01"]]);
        let mut c = Client::connect(&addr).unwrap();
        assert!(c.read_memory(0, 4).is_err());
    }

    #[test]
    fn a_monitor_command_is_hex_in_qrcmd_and_its_o_output_is_collected() {
        // "O" packets carry hex console output before the final OK.
        let (addr, h) = fake(vec![vec![""], vec!["S05"], vec!["O6869", "OK"]]);
        let mut c = Client::connect(&addr).unwrap();
        assert_eq!(c.monitor("halt").unwrap(), "hi");
        assert_eq!(h.join().unwrap().0[2], "qRcmd,68616c74");
    }

    /// Against a live J-Link GDB server (`DELUGE_RSP_ADDR`, e.g. `127.0.0.1:2331`) and the address of the running
    /// image's `_SEGGER_RTT` (`DELUGE_RTT_ADDR`, hex): halt, read the control block's id, run again, then a
    /// halt-only reset.
    #[test]
    #[ignore = "needs a J-Link GDB server attached to a Deluge"]
    fn a_live_server_halts_reads_and_resets() {
        let addr = std::env::var("DELUGE_RSP_ADDR").unwrap();
        let rtt = u32::from_str_radix(&std::env::var("DELUGE_RTT_ADDR").unwrap(), 16).unwrap();
        let mut c = Client::connect(&addr).unwrap();
        c.halt().unwrap();
        let id = c.read_memory(rtt, 16).unwrap();
        assert!(id.starts_with(b"SEGGER RTT"), "{id:?}");
        c.resume().unwrap();
        c.halt().unwrap();
        println!("reset: {:?}", c.monitor("reset").unwrap());
        let id = c.read_memory(rtt, 16).unwrap();
        println!("after reset, id bytes {id:02x?}");
        c.resume().unwrap();
    }
}
