//! The parts of a 32-bit little-endian ELF the decoder reads: sections by name, the build id, bytes by address, and
//! the symbols that addresses lie in.

use std::ops::Range;
use std::sync::{Arc, OnceLock};

/// A loadable segment's program-header type.
pub const PT_LOAD: u32 = 1;
const SHT_SYMTAB: u32 = 2;
const SHT_STRTAB: u32 = 3;
const SHT_NOTE: u32 = 7;
const SHT_NOBITS: u32 = 8;
const SHF_ALLOC: u32 = 2;
const STT_OBJECT: u8 = 1;
const STT_FUNC: u8 = 2;

/// One section header.
#[derive(Clone, Debug)]
pub struct Section {
    pub name: String,
    pub kind: u32,
    pub flags: u32,
    pub addr: u32,
    pub offset: u32,
    pub size: u32,
    /// The section this one refers to: a symbol table's string table.
    pub link: u32,
}

/// What a symbol names, among those addresses are looked up in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymbolKind {
    Data,
    Function,
}

/// A defined symbol: where it starts (a Thumb function's without its mode bit), its size, and its name's bytes in
/// the file.
#[derive(Clone, Debug)]
struct Symbol {
    kind: SymbolKind,
    start: u32,
    size: u32,
    name: Range<usize>,
}

/// A symbol an address lies in: its name as the symbol table spells it, where it starts, and its size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found<'a> {
    pub name: &'a str,
    pub start: u32,
    pub size: u32,
}

impl Symbol {
    /// Whether @p addr lies in the symbol; a symbol of no size holds only its own address.
    fn holds(&self, addr: u32) -> bool {
        addr == self.start || addr.wrapping_sub(self.start) < self.size
    }
}

/// A loadable segment with file contents: where it loads (its physical address) and its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment<'a> {
    pub paddr: u32,
    pub data: &'a [u8],
}

/// An ELF file's bytes and section headers; a clone shares the bytes and the symbol table, read once when first
/// asked.
#[derive(Clone)]
pub struct Elf {
    data: Arc<[u8]>,
    pub sections: Vec<Section>,
    symbols: Arc<OnceLock<Vec<Symbol>>>,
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
                link: field(i, 0x18)?,
            });
        }
        Ok(Self {
            data: data.into(),
            sections,
            symbols: Arc::default(),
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

    /// The symbol table's entries and the string table their names are in.
    fn symbol_table(&self) -> Option<(&[u8], &Section)> {
        let symtab = self.sections.iter().find(|s| s.kind == SHT_SYMTAB)?;
        let strtab = self
            .sections
            .get(symtab.link as usize)
            .filter(|s| s.kind == SHT_STRTAB)?;
        Some((self.bytes(symtab)?, strtab))
    }

    /// The name at @p at in string table @p strtab, as a range of the file's bytes.
    fn name_in(&self, strtab: &Section, at: u32) -> Option<Range<usize>> {
        let start = strtab.offset as usize + at as usize;
        let end = strtab.offset as usize + strtab.size as usize;
        let len = self.data.get(start..end)?.iter().position(|&c| c == 0)?;
        Some(start..start + len)
    }

    /// The value of the symbol named @p name in the symbol table.
    pub fn symbol(&self, name: &str) -> Option<u32> {
        let (syms, strtab) = self.symbol_table()?;
        syms.as_chunks::<16>().0.iter().find_map(|sym| {
            let at = self.name_in(strtab, u32_at(sym, 0)?)?;
            (&self.data[at] == name.as_bytes())
                .then(|| u32_at(sym, 4))
                .flatten()
        })
    }

    /// The defined data and function symbols.
    fn symbols(&self) -> &[Symbol] {
        self.symbols.get_or_init(|| {
            let Some((syms, strtab)) = self.symbol_table() else {
                return Vec::new();
            };
            syms.as_chunks::<16>()
                .0
                .iter()
                .filter_map(|sym| {
                    let defined = u16_at(sym, 14)? != 0;
                    let (start, kind) = match sym[12] & 0xf {
                        STT_OBJECT => (u32_at(sym, 4)?, SymbolKind::Data),
                        STT_FUNC => (u32_at(sym, 4)? & !1, SymbolKind::Function),
                        _ => return None,
                    };
                    defined.then_some(())?;
                    Some(Symbol {
                        kind,
                        start,
                        size: u32_at(sym, 8)?,
                        name: self.name_in(strtab, u32_at(sym, 0)?)?,
                    })
                })
                .collect()
        })
    }

    /// The @p kind symbol that @p addr lies in: the innermost when several do, and one with a size before a label of
    /// none at the same address.
    pub fn symbol_at(&self, addr: u32, kind: SymbolKind) -> Option<Found<'_>> {
        let s = self
            .symbols()
            .iter()
            .filter(|s| s.kind == kind && s.holds(addr))
            .max_by_key(|s| (s.start, s.size != 0))?;
        Some(Found {
            name: std::str::from_utf8(&self.data[s.name.clone()]).ok()?,
            start: s.start,
            size: s.size,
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
    let mut header =
        |name: u32, kind: u32, flags: u32, addr: u32, offset: u32, size: u32, link: u32| {
            for v in [name, kind, flags, addr, offset, size, link, 0, 4, 0] {
                data.extend_from_slice(&v.to_le_bytes());
            }
        };
    // A symbol table's names are in the section called `.strtab`.
    let strtab_index = sections
        .iter()
        .position(|(name, ..)| *name == ".strtab")
        .map_or(0, |i| i as u32 + 1);
    header(0, 0, 0, 0, 0, 0, 0);
    for (i, (_, kind, flags, addr, bytes)) in sections.iter().enumerate() {
        let link = if *kind == SHT_SYMTAB { strtab_index } else { 0 };
        header(
            name_at[i],
            *kind,
            *flags,
            *addr,
            placed[i],
            bytes.len() as u32,
            link,
        );
    }
    header(
        strtab_name,
        SHT_STRTAB,
        0,
        0,
        names_at,
        names.len() as u32,
        0,
    );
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

/// A symbol table and its string table for tests: each symbol's name, value, size and kind, all defined.
#[cfg(any(test, feature = "testing"))]
pub fn symbol_table(symbols: &[(&str, u32, u32, SymbolKind)]) -> (Vec<u8>, Vec<u8>) {
    let (mut symtab, mut strtab) = (vec![0u8; 16], vec![0u8]);
    for (name, value, size, kind) in symbols {
        let kind = match kind {
            SymbolKind::Data => STT_OBJECT,
            SymbolKind::Function => STT_FUNC,
        };
        symtab.extend_from_slice(&(strtab.len() as u32).to_le_bytes());
        symtab.extend_from_slice(&value.to_le_bytes());
        symtab.extend_from_slice(&size.to_le_bytes());
        symtab.extend_from_slice(&[kind, 0, 1, 0]);
        strtab.extend_from_slice(name.as_bytes());
        strtab.push(0);
    }
    (symtab, strtab)
}

/// @p symbols as the `.symtab` and `.strtab` sections of [`build_elf`].
#[cfg(any(test, feature = "testing"))]
pub fn with_symbols(
    sections: &[(&str, u32, u32, u32, &[u8])],
    symbols: &[(&str, u32, u32, SymbolKind)],
) -> Vec<u8> {
    let (symtab, strtab) = symbol_table(symbols);
    let mut all = sections.to_vec();
    all.push((".symtab", SHT_SYMTAB, 0, 0, &symtab));
    all.push((".strtab", SHT_STRTAB, 0, 0, &strtab));
    build_elf(&all)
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
        let elf = Elf::parse(with_symbols(
            &[],
            &[
                ("_start", 0x0c00_0041, 8, SymbolKind::Function),
                ("_SEGGER_RTT", 0x602e_ff80, 96, SymbolKind::Data),
            ],
        ))
        .unwrap();
        assert_eq!(elf.symbol("_SEGGER_RTT"), Some(0x602e_ff80));
        assert_eq!(elf.symbol("_start"), Some(0x0c00_0041));
        assert_eq!(elf.symbol("_SEGGER"), None);
    }

    #[test]
    fn an_address_is_named_by_the_innermost_symbol_of_its_kind() {
        let elf = Elf::parse(with_symbols(
            &[],
            &[
                ("POOL", 0x2004_0000, 0x50, SymbolKind::Data),
                ("inner", 0x2004_0010, 0x10, SymbolKind::Data),
                ("label", 0x2004_0040, 0, SymbolKind::Data),
                ("sized", 0x2004_0040, 8, SymbolKind::Data),
                // A Thumb function's value carries its mode bit.
                ("main", 0x0c00_0101, 0x20, SymbolKind::Function),
            ],
        ))
        .unwrap();
        let data = |a| elf.symbol_at(a, SymbolKind::Data).map(|f| f.name);
        assert_eq!(data(0x2004_0000), Some("POOL"));
        assert_eq!(data(0x2004_0014), Some("inner"));
        assert_eq!(data(0x2004_0040), Some("sized"));
        assert_eq!(data(0x2004_0050), None);
        let main = Found {
            name: "main",
            start: 0x0c00_0100,
            size: 0x20,
        };
        assert_eq!(elf.symbol_at(0x0c00_0100, SymbolKind::Function), Some(main));
        assert_eq!(elf.symbol_at(0x0c00_011f, SymbolKind::Function), Some(main));
        assert_eq!(elf.symbol_at(0x0c00_0100, SymbolKind::Data), None);
    }

    #[test]
    fn other_files_are_refused() {
        assert!(Elf::parse(b"hello".to_vec()).is_err());
    }
}
