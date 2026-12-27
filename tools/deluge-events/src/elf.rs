//! The parts of a 32-bit little-endian ELF the decoder reads: sections by name, the build id, bytes by address.

/// A loadable segment's program-header type.
pub const PT_LOAD: u32 = 1;
const SHT_SYMTAB: u32 = 2;
const SHT_NOTE: u32 = 7;
const SHT_NOBITS: u32 = 8;
const SHF_ALLOC: u32 = 2;

/// One section header.
#[derive(Clone, Debug)]
pub struct Section {
    pub name: String,
    pub kind: u32,
    pub flags: u32,
    pub addr: u32,
    pub offset: u32,
    pub size: u32,
}

/// A loadable segment with file contents: where it loads (its physical address) and its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment<'a> {
    pub paddr: u32,
    pub data: &'a [u8],
}

/// An ELF file's bytes and section headers; a clone shares the bytes.
#[derive(Clone)]
pub struct Elf {
    data: std::sync::Arc<[u8]>,
    pub sections: Vec<Section>,
}

fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(o..o + 2)?.try_into().ok()?))
}
fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(o..o + 4)?.try_into().ok()?))
}

impl Elf {
    pub fn parse(data: Vec<u8>) -> Result<Self, String> {
        if data.get(..4) != Some(b"\x7fELF") {
            return Err("not an ELF file".into());
        }
        if data.get(4..6) != Some(&[1, 1]) {
            return Err("not a 32-bit little-endian ELF".into());
        }
        let bad = || "truncated section headers".to_string();
        let shoff = u32_at(&data, 0x20).ok_or_else(bad)? as usize;
        let entsize = usize::from(u16_at(&data, 0x2e).ok_or_else(bad)?);
        let count = usize::from(u16_at(&data, 0x30).ok_or_else(bad)?);
        let strndx = usize::from(u16_at(&data, 0x32).ok_or_else(bad)?);
        let field = |i: usize, o: usize| u32_at(&data, shoff + i * entsize + o).ok_or_else(bad);
        let names = field(strndx, 0x10)? as usize;
        let mut sections = Vec::with_capacity(count);
        for i in 0..count {
            let at = names + field(i, 0)? as usize;
            let end = data
                .get(at..)
                .and_then(|s| s.iter().position(|&c| c == 0))
                .ok_or_else(bad)?;
            sections.push(Section {
                name: String::from_utf8_lossy(&data[at..at + end]).into_owned(),
                kind: field(i, 4)?,
                flags: field(i, 8)?,
                addr: field(i, 0xc)?,
                offset: field(i, 0x10)?,
                size: field(i, 0x14)?,
            });
        }
        Ok(Self {
            data: data.into(),
            sections,
        })
    }

    fn bytes(&self, s: &Section) -> Option<&[u8]> {
        if s.kind == SHT_NOBITS {
            return None;
        }
        // In usize: a malformed header's offset and size can overflow u32.
        self.data
            .get(s.offset as usize..s.offset as usize + s.size as usize)
    }

    /// The contents of the section named @p name.
    pub fn section(&self, name: &str) -> Option<&[u8]> {
        self.sections
            .iter()
            .find(|s| s.name == name)
            .and_then(|s| self.bytes(s))
    }

    /// The GNU build id, from the first note section that carries one.
    pub fn build_id(&self) -> Option<Vec<u8>> {
        self.sections
            .iter()
            .filter(|s| s.kind == SHT_NOTE)
            .find_map(|s| {
                let note = self.bytes(s)?;
                let (name_size, id_size, kind) =
                    (u32_at(note, 0)?, u32_at(note, 4)?, u32_at(note, 8)?);
                let id_at = 12 + ((name_size as usize + 3) & !3);
                (kind == 3 && note.get(12..15) == Some(b"GNU"))
                    .then(|| {
                        note.get(id_at..id_at + id_size as usize)
                            .map(<[u8]>::to_vec)
                    })
                    .flatten()
            })
    }

    /// The entry point.
    pub fn entry(&self) -> u32 {
        u32_at(&self.data, 0x18).unwrap_or(0)
    }

    /// The `PT_LOAD` segments with file contents, in header order: a segment of only zeroes to fill carries nothing
    /// to load.
    pub fn segments(&self) -> Vec<Segment<'_>> {
        let d = &self.data;
        let (Some(phoff), Some(entsize), Some(count)) =
            (u32_at(d, 0x1c), u16_at(d, 0x2a), u16_at(d, 0x2c))
        else {
            return Vec::new();
        };
        (0..usize::from(count))
            .filter_map(|i| {
                let at = phoff as usize + i * usize::from(entsize);
                let word = |o: usize| u32_at(d, at + o);
                let (kind, offset, paddr, filesz) = (word(0)?, word(4)?, word(0xc)?, word(0x10)?);
                (kind == PT_LOAD && filesz != 0).then_some(())?;
                Some(Segment {
                    paddr,
                    data: d.get(offset as usize..offset as usize + filesz as usize)?,
                })
            })
            .collect()
    }

    /// The value of the symbol named @p name in the symbol table.
    pub fn symbol(&self, name: &str) -> Option<u32> {
        let symtab = self.sections.iter().find(|s| s.kind == SHT_SYMTAB)?;
        // A symbol table's names are in the section its sh_link names; the section list keeps no links, so the
        // string table is the one called `.strtab`.
        let strtab = self.section(".strtab")?;
        let syms = self.bytes(symtab)?;
        syms.as_chunks::<16>().0.iter().find_map(|sym| {
            let at = u32_at(sym, 0)? as usize;
            let len = strtab.get(at..)?.iter().position(|&c| c == 0)?;
            (&strtab[at..at + len] == name.as_bytes())
                .then(|| u32_at(sym, 4))
                .flatten()
        })
    }

    /// @p len bytes at address @p addr in a loaded section.
    pub fn read(&self, addr: u32, len: usize) -> Option<&[u8]> {
        let s = self.sections.iter().find(|s| {
            s.flags & SHF_ALLOC != 0
                && s.addr <= addr
                && u64::from(addr) + len as u64 <= u64::from(s.addr) + u64::from(s.size)
        })?;
        let at = (addr - s.addr) as usize;
        self.bytes(s)?.get(at..at + len)
    }
}

/// A minimal ELF32 for tests: the given sections, then a section-name table.
#[cfg(any(test, feature = "testing"))]
pub fn build_elf(sections: &[(&str, u32, u32, u32, &[u8])]) -> Vec<u8> {
    let mut names = vec![0u8];
    let mut name_at = Vec::new();
    for (name, ..) in sections {
        name_at.push(names.len() as u32);
        names.extend_from_slice(name.as_bytes());
        names.push(0);
    }
    let strtab_name = names.len() as u32;
    names.extend_from_slice(b".shstrtab\0");
    let mut data = vec![0u8; 52];
    let mut placed = Vec::new();
    for (_, _, _, _, bytes) in sections {
        placed.push(data.len() as u32);
        data.extend_from_slice(bytes);
    }
    let names_at = data.len() as u32;
    data.extend_from_slice(&names);
    while data.len() % 4 != 0 {
        data.push(0);
    }
    let shoff = data.len() as u32;
    let mut header = |name: u32, kind: u32, flags: u32, addr: u32, offset: u32, size: u32| {
        for v in [name, kind, flags, addr, offset, size, 0, 0, 4, 0] {
            data.extend_from_slice(&v.to_le_bytes());
        }
    };
    header(0, 0, 0, 0, 0, 0);
    for (i, (_, kind, flags, addr, bytes)) in sections.iter().enumerate() {
        header(
            name_at[i],
            *kind,
            *flags,
            *addr,
            placed[i],
            bytes.len() as u32,
        );
    }
    header(strtab_name, 3, 0, 0, names_at, names.len() as u32);
    data[..4].copy_from_slice(b"\x7fELF");
    data[4] = 1;
    data[5] = 1;
    data[6] = 1;
    data[0x20..0x24].copy_from_slice(&shoff.to_le_bytes());
    data[0x2e..0x30].copy_from_slice(&40u16.to_le_bytes());
    data[0x30..0x32].copy_from_slice(&((sections.len() + 2) as u16).to_le_bytes());
    data[0x32..0x34].copy_from_slice(&((sections.len() + 1) as u16).to_le_bytes());
    data
}

/// @p elf with program headers for @p segments (`(type, paddr, bytes, memsz)`) and entry @p entry, for tests.
#[cfg(any(test, feature = "testing"))]
pub fn with_segments(mut elf: Vec<u8>, entry: u32, segments: &[(u32, u32, &[u8], u32)]) -> Vec<u8> {
    let mut offsets = Vec::new();
    for (_, _, bytes, _) in segments {
        offsets.push(elf.len() as u32);
        elf.extend_from_slice(bytes);
    }
    while elf.len() % 4 != 0 {
        elf.push(0);
    }
    let phoff = elf.len() as u32;
    for (i, (kind, paddr, bytes, memsz)) in segments.iter().enumerate() {
        for v in [
            *kind,
            offsets[i],
            *paddr,
            *paddr,
            bytes.len() as u32,
            *memsz,
            5,
            4,
        ] {
            elf.extend_from_slice(&v.to_le_bytes());
        }
    }
    elf[0x18..0x1c].copy_from_slice(&entry.to_le_bytes());
    elf[0x1c..0x20].copy_from_slice(&phoff.to_le_bytes());
    elf[0x2a..0x2c].copy_from_slice(&32u16.to_le_bytes());
    elf[0x2c..0x2e].copy_from_slice(&(segments.len() as u16).to_le_bytes());
    elf
}

/// A GNU build-id note holding @p id.
#[cfg(any(test, feature = "testing"))]
pub fn build_id_note(id: &[u8]) -> Vec<u8> {
    let mut note = Vec::new();
    for v in [4u32, id.len() as u32, 3] {
        note.extend_from_slice(&v.to_le_bytes());
    }
    note.extend_from_slice(b"GNU\0");
    note.extend_from_slice(id);
    note
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_build_ids_and_loaded_bytes_read_back() {
        let note = build_id_note(&[1, 2, 3, 4]);
        let elf = Elf::parse(build_elf(&[
            (".rodata", 1, SHF_ALLOC, 0x2000_0000, b"src/a.rs"),
            (
                ".note.gnu.build-id",
                SHT_NOTE,
                SHF_ALLOC,
                0x2000_0010,
                &note,
            ),
            (".deluge.sites", 1, 0, 0, &[9; 16]),
        ]))
        .unwrap();
        assert_eq!(elf.section(".deluge.sites"), Some(&[9u8; 16][..]));
        assert_eq!(elf.build_id(), Some(vec![1, 2, 3, 4]));
        assert_eq!(elf.read(0x2000_0004, 4), Some(&b"a.rs"[..]));
        assert_eq!(elf.read(0x2000_0006, 4), None);
    }

    #[test]
    fn the_loadable_segments_with_contents_and_the_entry_read_back() {
        let elf = Elf::parse(with_segments(
            build_elf(&[]),
            0x0c00_0040,
            &[
                (PT_LOAD, 0x0c00_0000, b"code", 4),
                // Only zeroes to fill: nothing to load.
                (PT_LOAD, 0x2002_0000, b"", 64),
                // Not loadable.
                (4, 0, b"note", 4),
                (PT_LOAD, 0x2003_0000, b"data", 8),
            ],
        ))
        .unwrap();
        assert_eq!(elf.entry(), 0x0c00_0040);
        assert_eq!(
            elf.segments(),
            [
                Segment {
                    paddr: 0x0c00_0000,
                    data: b"code"
                },
                Segment {
                    paddr: 0x2003_0000,
                    data: b"data"
                },
            ]
        );
    }

    #[test]
    fn a_symbol_is_found_by_its_name() {
        let strtab = b"\0_start\0_SEGGER_RTT\0";
        let mut symtab = vec![0u8; 16];
        for (name, value) in [(1u32, 0x0c00_0040u32), (8, 0x602e_ff80)] {
            symtab.extend_from_slice(&name.to_le_bytes());
            symtab.extend_from_slice(&value.to_le_bytes());
            symtab.extend_from_slice(&[0; 8]);
        }
        let elf = Elf::parse(build_elf(&[
            (".symtab", SHT_SYMTAB, 0, 0, &symtab),
            (".strtab", 3, 0, 0, strtab),
        ]))
        .unwrap();
        assert_eq!(elf.symbol("_SEGGER_RTT"), Some(0x602e_ff80));
        assert_eq!(elf.symbol("_start"), Some(0x0c00_0040));
        assert_eq!(elf.symbol("_SEGGER"), None);
    }

    #[test]
    fn other_files_are_refused() {
        assert!(Elf::parse(b"hello".to_vec()).is_err());
    }
}
