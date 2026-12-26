//! Puts the event stream's linker fragments on the link search path: an image names `deluge_events.x` (`-T`), which
//! includes the rest.

use std::path::PathBuf;

const FRAGMENTS: [&str; 5] = [
    "deluge_events.x",
    "sites.x",
    "build_id.x",
    "channels.x",
    "stats.x",
];

fn main() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    for f in FRAGMENTS {
        println!("cargo:rerun-if-changed=link/{f}");
        std::fs::copy(PathBuf::from("link").join(f), out.join(f)).expect("copy a linker fragment");
    }
    println!("cargo:rustc-link-search={}", out.display());
}
