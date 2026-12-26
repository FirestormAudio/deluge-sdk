//! The image's linker build id, which the heartbeat carries so a reader knows it has the right ELF.

/// The linker's build id (`--build-id`), from the note `build_id.x` places; at most 32 bytes.
#[cfg(target_os = "none")]
pub fn build_id() -> &'static [u8] {
    unsafe extern "C" {
        static __deluge_build_id_note: [u32; 3];
    }
    // SAFETY: the note is loaded and laid out as an ELF note: name size, id size, type, the name padded to 4, the id.
    unsafe {
        let note = &raw const __deluge_build_id_note;
        let [name_size, id_size, _] = *note;
        let id = note.cast::<u8>().add(12 + ((name_size as usize + 3) & !3));
        core::slice::from_raw_parts(
            id,
            (id_size as usize).min(deluge_events::site::HEARTBEAT_ID_MAX),
        )
    }
}

/// A host build has no linker build id.
#[cfg(not(target_os = "none"))]
pub fn build_id() -> &'static [u8] {
    &[]
}
