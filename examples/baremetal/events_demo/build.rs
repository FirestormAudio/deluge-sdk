fn main() {
    // rza1-rt puts `link.x` on the linker search path and deluge-bsp puts the Deluge's
    // `memory.x` next to it; this selects the script. Host (simulator) builds use the
    // platform's own linker setup.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("none") {
        println!("cargo:rustc-link-arg-bins=-Tlink.x");
        // The event stream (`events`): its records' sections, and the build id its
        // heartbeat carries so a reader knows it has this ELF.
        if std::env::var_os("CARGO_FEATURE_EVENTS").is_some() {
            println!("cargo:rustc-link-arg-bins=-Tdeluge_events.x");
            println!("cargo:rustc-link-arg-bins=--build-id=sha1");
        }
    }
}
