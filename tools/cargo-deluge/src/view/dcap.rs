//! The `.dcap` capture: what a view session received, as it came, so the session can be replayed, exported or read
//! again. `MAGIC`, a version (`u16` LE), the header's length (`u32` LE) and the header as JSON, then chunks
//! `[tag u8][len u32 LE][body]`: frame bytes with the host time they arrived, an index to seek them by device time,
//! the ring a fault left, marks and level changes. A chunk is written whole or not at all, so a capture cut short
//! (the command killed, the disk full) reads up to its last whole chunk.

use std::io::{self, Write};
use std::path::Path;

pub(crate) const MAGIC: &[u8; 8] = b"DCAP\r\n\x1a\n";
pub(crate) const VERSION: u16 = 1;
/// Frame bytes between index chunks.
pub(crate) const INDEX_EVERY: u64 = 1 << 20;

const FRAMES: u8 = 1;
const INDEX: u8 = 2;
const POSTMORTEM: u8 = 3;
const MARK: u8 = 4;
const LEVEL: u8 = 5;

/// What the capture is of: the image (its build id and the ELF it was decoded against), how it was read, and when.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Header {
    pub build_id: Vec<u8>,
    pub elf_path: String,
    pub elf_sha256: [u8; 32],
    pub transport: String,
    pub wall_start_ms: u64,
    pub tick_hz: u32,
}

/// The header as its JSON spells it: byte strings in hex.
#[derive(serde::Serialize, serde::Deserialize)]
struct HeaderJson {
    build_id: String,
    elf_path: String,
    elf_sha256: String,
    transport: String,
    wall_start_ms: u64,
    tick_hz: u32,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> io::Result<Vec<u8>> {
    if text.len() % 2 != 0 {
        return Err(invalid("odd-length hex"));
    }
    (0..text.len() / 2)
        .map(|i| {
            u8::from_str_radix(&text[2 * i..2 * i + 2], 16).map_err(|e| invalid(&e.to_string()))
        })
        .collect()
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("not a .dcap capture: {what}"),
    )
}

impl Header {
    fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(&HeaderJson {
            build_id: hex(&self.build_id),
            elf_path: self.elf_path.clone(),
            elf_sha256: hex(&self.elf_sha256),
            transport: self.transport.clone(),
            wall_start_ms: self.wall_start_ms,
            tick_hz: self.tick_hz,
        })
        .expect("a header always serializes")
    }

    fn from_json(bytes: &[u8]) -> io::Result<Self> {
        let j: HeaderJson = serde_json::from_slice(bytes).map_err(|e| invalid(&e.to_string()))?;
        Ok(Self {
            build_id: unhex(&j.build_id)?,
            elf_path: j.elf_path,
            elf_sha256: unhex(&j.elf_sha256)?
                .try_into()
                .map_err(|_| invalid("elf_sha256 is not 32 bytes"))?,
            transport: j.transport,
            wall_start_ms: j.wall_start_ms,
            tick_hz: j.tick_hz,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Chunk {
    /// Stream bytes as they arrived, at host time `host_us` since the capture began.
    Frames { host_us: u64, bytes: Vec<u8> },
    /// The Frames chunk at file offset `offset` starts at device time `device_ns`.
    Index { device_ns: u64, offset: u64 },
    /// The ring's unread bytes, read from a halted device after a fault.
    Postmortem { bytes: Vec<u8> },
    /// A label the user put on the timeline.
    Mark { device_ns: u64, label: String },
    /// A channel's level set from the view.
    Level {
        device_ns: u64,
        channel: String,
        level: u8,
    },
}

impl Chunk {
    fn encode(&self) -> (u8, Vec<u8>) {
        let mut body = Vec::new();
        let tag = match self {
            Chunk::Frames { host_us, bytes } => {
                body.extend(host_us.to_le_bytes());
                body.extend(bytes);
                FRAMES
            }
            Chunk::Index { device_ns, offset } => {
                body.extend(device_ns.to_le_bytes());
                body.extend(offset.to_le_bytes());
                INDEX
            }
            Chunk::Postmortem { bytes } => {
                body.extend(bytes);
                POSTMORTEM
            }
            Chunk::Mark { device_ns, label } => {
                body.extend(device_ns.to_le_bytes());
                body.extend(label.as_bytes());
                MARK
            }
            Chunk::Level {
                device_ns,
                channel,
                level,
            } => {
                body.extend(device_ns.to_le_bytes());
                body.push(*level);
                body.extend(channel.as_bytes());
                LEVEL
            }
        };
        (tag, body)
    }

    /// The chunk tagged @p tag with @p body; `None` for a tag this version does not know, or a body too short.
    fn decode(tag: u8, body: &[u8]) -> Option<Self> {
        let u64_at = |at: usize| {
            body.get(at..at + 8)
                .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
        };
        let text_from =
            |at: usize| String::from_utf8_lossy(body.get(at..).unwrap_or(&[])).into_owned();
        Some(match tag {
            FRAMES => Chunk::Frames {
                host_us: u64_at(0)?,
                bytes: body[8..].to_vec(),
            },
            INDEX => Chunk::Index {
                device_ns: u64_at(0)?,
                offset: u64_at(8)?,
            },
            POSTMORTEM => Chunk::Postmortem {
                bytes: body.to_vec(),
            },
            MARK => Chunk::Mark {
                device_ns: u64_at(0)?,
                label: text_from(8),
            },
            LEVEL => Chunk::Level {
                device_ns: u64_at(0)?,
                level: *body.get(8)?,
                channel: text_from(9),
            },
            _ => return None,
        })
    }
}

/// Writes a capture; the offsets it indexes are counted from the start of @p out.
pub(crate) struct Writer<W: Write> {
    out: W,
    offset: u64,
    /// Frame bytes written since the last index chunk; `None` before the first.
    since_index: Option<u64>,
}

impl<W: Write> Writer<W> {
    pub(crate) fn create(mut out: W, header: &Header) -> io::Result<Self> {
        let json = header.to_json();
        out.write_all(MAGIC)?;
        out.write_all(&VERSION.to_le_bytes())?;
        out.write_all(&(json.len() as u32).to_le_bytes())?;
        out.write_all(&json)?;
        let offset = (MAGIC.len() + 2 + 4 + json.len()) as u64;
        Ok(Self {
            out,
            offset,
            since_index: None,
        })
    }

    /// Appends raw frame bytes received at @p host_us. @p device_ns is the device time of their first frame: it
    /// names them in the index, written before the first frames and then every `INDEX_EVERY` bytes of them.
    pub(crate) fn frames(&mut self, host_us: u64, device_ns: u64, bytes: &[u8]) -> io::Result<()> {
        if self.since_index.is_none_or(|n| n >= INDEX_EVERY) {
            // The Frames chunk comes straight after this index chunk of 1 + 4 + 16 bytes.
            let offset = self.offset + 21;
            self.chunk(&Chunk::Index { device_ns, offset })?;
            self.since_index = Some(0);
        }
        self.chunk(&Chunk::Frames {
            host_us,
            bytes: bytes.to_vec(),
        })?;
        self.since_index = self.since_index.map(|n| n + bytes.len() as u64);
        Ok(())
    }

    pub(crate) fn chunk(&mut self, c: &Chunk) -> io::Result<()> {
        let (tag, body) = c.encode();
        let mut whole = Vec::with_capacity(5 + body.len());
        whole.push(tag);
        whole.extend((body.len() as u32).to_le_bytes());
        whole.extend(body);
        self.out.write_all(&whole)?;
        self.offset += whole.len() as u64;
        Ok(())
    }

    pub(crate) fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }

    #[cfg(test)]
    pub(crate) fn into_inner(self) -> W {
        self.out
    }
}

/// A capture read whole: its header and chunks, each with its file offset.
pub(crate) struct Reader {
    header: Header,
    chunks: Vec<(u64, Chunk)>,
    torn: bool,
}

impl Reader {
    /// Reads @p path. A torn last chunk (the capture cut short) is dropped and reported by `torn`; a chunk of a
    /// kind this version does not know is passed over.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        Self::parse(&std::fs::read(path)?)
    }

    pub(crate) fn parse(data: &[u8]) -> io::Result<Self> {
        let rest = data
            .strip_prefix(MAGIC.as_slice())
            .ok_or_else(|| invalid("no magic"))?;
        let (version, rest) = rest
            .split_first_chunk::<2>()
            .ok_or_else(|| invalid("no version"))?;
        if u16::from_le_bytes(*version) != VERSION {
            return Err(invalid(&format!(
                "version {}",
                u16::from_le_bytes(*version)
            )));
        }
        let (len, rest) = rest
            .split_first_chunk::<4>()
            .ok_or_else(|| invalid("no header"))?;
        let len = u32::from_le_bytes(*len) as usize;
        let json = rest.get(..len).ok_or_else(|| invalid("a short header"))?;
        let header = Header::from_json(json)?;
        let mut at = MAGIC.len() + 2 + 4 + len;
        let (mut chunks, mut torn) = (Vec::new(), false);
        while at < data.len() {
            let Some(&[tag, a, b, c, d]) = data.get(at..at + 5) else {
                torn = true;
                break;
            };
            let n = u32::from_le_bytes([a, b, c, d]) as usize;
            let Some(body) = data.get(at + 5..at + 5 + n) else {
                torn = true;
                break;
            };
            if let Some(chunk) = Chunk::decode(tag, body) {
                chunks.push((at as u64, chunk));
            }
            at += 5 + n;
        }
        Ok(Self {
            header,
            chunks,
            torn,
        })
    }

    pub(crate) fn header(&self) -> &Header {
        &self.header
    }

    pub(crate) fn torn(&self) -> bool {
        self.torn
    }

    pub(crate) fn chunks(&self) -> impl Iterator<Item = &Chunk> {
        self.chunks.iter().map(|(_, c)| c)
    }

    /// The offset of the last indexed Frames chunk at or before @p device_ns; the first Frames chunk's offset when
    /// none is (0 when the capture has none).
    pub(crate) fn seek(&self, device_ns: u64) -> u64 {
        self.chunks
            .iter()
            .filter_map(|(_, c)| match c {
                Chunk::Index {
                    device_ns: at,
                    offset,
                } if *at <= device_ns => Some(*offset),
                _ => None,
            })
            .next_back()
            .or_else(|| {
                self.chunks
                    .iter()
                    .find(|(_, c)| matches!(c, Chunk::Frames { .. }))
                    .map(|(at, _)| *at)
            })
            .unwrap_or(0)
    }

    /// The chunks from file offset @p offset on.
    pub(crate) fn chunks_from(&self, offset: u64) -> impl Iterator<Item = &Chunk> {
        self.chunks
            .iter()
            .skip_while(move |(at, _)| *at < offset)
            .map(|(_, c)| c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn header() -> Header {
        Header {
            build_id: vec![1, 2, 3, 4],
            elf_path: "/x/app.elf".into(),
            elf_sha256: [7; 32],
            transport: "jlink-rtt".into(),
            wall_start_ms: 1_766_000_000_000,
            tick_hz: 1_000_000,
        }
    }

    fn write(chunks: &[Chunk]) -> Vec<u8> {
        let mut w = Writer::create(Cursor::new(Vec::new()), &header()).unwrap();
        for c in chunks {
            w.chunk(c).unwrap();
        }
        w.flush().unwrap();
        w.into_inner().into_inner()
    }

    fn read(bytes: &[u8]) -> Reader {
        let dir = std::env::temp_dir().join(format!("dcap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(format!("{:x}.dcap", bytes.len()));
        std::fs::write(&p, bytes).unwrap();
        Reader::open(&p).unwrap()
    }

    #[test]
    fn every_chunk_kind_reads_back_as_written() {
        let chunks = vec![
            Chunk::Frames {
                host_us: 5,
                bytes: vec![3, 4, 0, 0],
            },
            Chunk::Mark {
                device_ns: 9,
                label: "here".into(),
            },
            Chunk::Level {
                device_ns: 10,
                channel: "storage".into(),
                level: 5,
            },
            Chunk::Postmortem { bytes: vec![1, 2] },
        ];
        let r = read(&write(&chunks));
        assert_eq!(r.header(), &header());
        assert_eq!(r.chunks().cloned().collect::<Vec<_>>(), chunks);
        assert!(!r.torn());
    }

    #[test]
    fn a_torn_last_chunk_is_dropped_and_the_rest_reads() {
        let mut bytes = write(&[
            Chunk::Frames {
                host_us: 1,
                bytes: vec![1; 10],
            },
            Chunk::Frames {
                host_us: 2,
                bytes: vec![2; 10],
            },
        ]);
        bytes.truncate(bytes.len() - 4);
        let r = read(&bytes);
        assert!(r.torn());
        assert_eq!(r.chunks().count(), 1);
    }

    #[test]
    fn frames_are_indexed_every_mebibyte_and_seek_finds_the_chunk_before() {
        let mut w = Writer::create(Cursor::new(Vec::new()), &header()).unwrap();
        for i in 0..5u64 {
            w.frames(i, i * 1_000_000, &vec![0u8; 400 * 1024]).unwrap();
        }
        w.flush().unwrap();
        let r = read(&w.into_inner().into_inner());
        let index: Vec<u64> = r
            .chunks()
            .filter_map(|c| match c {
                Chunk::Index { device_ns, .. } => Some(*device_ns),
                _ => None,
            })
            .collect();
        assert_eq!(index, vec![0, 3_000_000]);
        let at = r.seek(3_500_000);
        assert!(matches!(
            r.chunks_from(at).next(),
            Some(Chunk::Frames { host_us: 3, .. })
        ));
        assert_eq!(r.seek(10), r.seek(0));
    }

    #[test]
    fn a_chunk_of_an_unknown_kind_is_passed_over() {
        let mark = Chunk::Mark {
            device_ns: 1,
            label: "after".into(),
        };
        let header_len = write(&[]).len();
        let mut bytes = write(&[Chunk::Postmortem { bytes: vec![9] }]);
        // Tag 200, two bytes of body.
        bytes.extend([200, 2, 0, 0, 0, 1, 2]);
        bytes.extend(&write(std::slice::from_ref(&mark))[header_len..]);
        let r = Reader::parse(&bytes).unwrap();
        assert!(!r.torn());
        assert_eq!(
            r.chunks().cloned().collect::<Vec<_>>(),
            [Chunk::Postmortem { bytes: vec![9] }, mark]
        );
    }

    #[test]
    fn a_file_without_the_magic_is_refused() {
        let dir = std::env::temp_dir();
        let p = dir.join("not-a-dcap.bin");
        std::fs::write(&p, b"hello").unwrap();
        assert!(Reader::open(&p).is_err());
    }
}
