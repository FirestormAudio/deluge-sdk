//! The image's linker build id, which the heartbeat carries so a reader knows it has the right ELF.

#[cfg(any(target_os = "none", test))]
use deluge_events::site::HEARTBEAT_ID_MAX;

/// An ELF note's type for a GNU build id.
#[cfg(any(target_os = "none", test))]
const NT_GNU_BUILD_ID: u32 = 3;

/// The id in @p note, an ELF note (name size, id size, type, the name padded to 4, the id); empty unless it is a GNU
/// build id of 1 to `HEARTBEAT_ID_MAX` bytes that lies inside @p note.
#[cfg(any(target_os = "none", test))]
fn note_id(note: &[u8]) -> &[u8] {
    let word = |at: usize| {
        note.get(at..at + 4)
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]) as usize)
    };
    let (Some(name_size), Some(id_size), Some(kind)) = (word(0), word(4), word(8)) else {
        return &[];
    };
    if kind != NT_GNU_BUILD_ID as usize || id_size == 0 || id_size > HEARTBEAT_ID_MAX {
        return &[];
    }
    let at = 12 + ((name_size + 3) & !3);
    note.get(at..at + id_size).unwrap_or(&[])
}

/// The linker's build id (`--build-id=sha1`), from the note `deluge_events_build_id.x` places; empty when the image was linked
/// without one.
#[cfg(target_os = "none")]
pub fn build_id() -> &'static [u8] {
    unsafe extern "C" {
        static __deluge_build_id_note: u8;
        static __deluge_build_id_end: u8;
    }
    // SAFETY: the linker script brackets the loaded note section with the two symbols; empty when there is no note.
    let note = unsafe {
        let start = &raw const __deluge_build_id_note;
        let end = &raw const __deluge_build_id_end;
        core::slice::from_raw_parts(start, (end as usize).saturating_sub(start as usize))
    };
    note_id(note)
}

/// A host build has no linker build id.
#[cfg(not(target_os = "none"))]
pub fn build_id() -> &'static [u8] {
    &[]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(name_size: u32, id_size: u32, kind: u32, rest: &[u8]) -> Vec<u8> {
        let mut n = Vec::new();
        for w in [name_size, id_size, kind] {
            n.extend_from_slice(&w.to_le_bytes());
        }
        n.extend_from_slice(rest);
        n
    }

    #[test]
    fn a_gnu_build_id_note_gives_its_id() {
        let n = note(4, 3, 3, b"GNU\0\xaa\xbb\xcc");
        assert_eq!(note_id(&n), [0xaa, 0xbb, 0xcc]);
    }

    #[test]
    fn no_note_or_another_kind_gives_none() {
        assert!(note_id(&[]).is_empty());
        assert!(note_id(&note(4, 3, 1, b"GNU\0\xaa\xbb\xcc")).is_empty());
    }

    #[test]
    fn an_id_past_the_note_or_too_long_gives_none() {
        assert!(note_id(&note(4, 8, 3, b"GNU\0\xaa\xbb\xcc")).is_empty());
        assert!(note_id(&note(4, 33, 3, &[0; 40])).is_empty());
        assert!(note_id(&note(u32::MAX, 3, 3, &[0; 8])).is_empty());
    }
}
