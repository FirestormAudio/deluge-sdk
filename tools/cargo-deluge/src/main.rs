//! `cargo deluge` — build and scaffold Deluge SDK apps.
//!
//! A thin host-side cargo subcommand so app authors never touch `-Zbuild-std`,
//! linker flags, or the embedded target triple. Pure std apart from the optional
//! `serialport` (the `serial` feature) for the USB upload path.
//!
//! Subcommands:
//! - `cargo deluge new <name>`  — scaffold a new app crate.
//! - `cargo deluge build [--release]` — build the current app → ELF.
//! - `cargo deluge run [--release] [--port <path>] [--log]` — build, then upload
//!   the ELF straight to a Deluge over USB (dev mode) and launch it from RAM.
//! - `cargo deluge upload <path> [--port <path>] [--log]` — upload an
//!   already-built ELF or appliance image without rebuilding.
//! - `cargo deluge deploy [--release] [--dest <sd-mount>]` — copy the ELF to a
//!   mounted Deluge SD card's `/APPS/` instead.
//! - `cargo deluge log [--port <path>]` — connect to a running app's USB
//!   serial-log channel (the `usb-log` feature) and stream it to stdout.
//! - `cargo deluge sim [--release] [--audio-in <wav>] [--audio-out <wav>]
//!   [--hardware [<port>]] [--headless] [--script <file>] [--out <dir>]` — build for the
//!   host and run in the desktop simulator.
//! - `cargo deluge linux [--bare] [--profile <base|platform>] [--overlay <dir>] [--out <NAME>]
//!   [--features <list>] [--no-strip] [--debug] [--run]`
//!   — build the current app for the Deluge's Linux userland and pack it with
//!   the bundle's deluge-mkimage. Needs DELUGE_BASE set to an unpacked bundle.
//!   `--run` then dev-uploads + launches the packed appliance image from RAM
//!   (needs the Deluge in dev mode on the boot menu).
//! - `cargo deluge loader [--dest <sd-mount>]` — build the app-loader's
//!   flashable `app-loader.bin` (inside an SDK checkout only).
//! - `cargo deluge uf2 <input> [--loader] [--variant oled|7seg] [-o <out>]` — pack an app or
//!   a loader into a `.uf2` for the boot menu's `USB UPDATE`.
//! - `cargo deluge debug [--release] [-- <args>]` — build, then `probe-rs run`
//!   (J-Link).
//! - `cargo deluge trace [--release] [--flow] [--duration-ms N] [-- <args>]` —
//!   build, then `probe-rs read-trace` (J-Link, `trace-a9` fork).
//!
//! Apps are loaded by the app-loader as **ELF** and run from RAM; `uf2` packs one (or a
//! loader) into a `.uf2` for the boot menu's `USB UPDATE`, which writes it to flash.
//!
//! Each subcommand lives in its own module; this file is just argument dispatch,
//! the shared device constants, and the help text ([`HELP`], which the README's table copies).

mod build;
mod deploy;
#[cfg_attr(not(feature = "serial"), allow(dead_code))]
mod frame;
mod linux;
mod loader;
#[cfg(feature = "serial")]
mod log;
mod new;
mod probe;
#[cfg(feature = "serial")]
mod run;
mod sim;
mod uf2;
mod util;
#[cfg(feature = "view")]
mod view;

use std::env;
use std::process::ExitCode;

/// Embedded target triple for the Deluge (RZ/A1L, Cortex-A9).
pub(crate) const TARGET: &str = "armv7a-none-eabihf";
/// probe-rs chip identifier for the RZ/A1L on the Deluge.
pub(crate) const CHIP: &str = "R7S721020";

/// USB VID/PID the Deluge presents in every device mode (shared with the
/// app-loader / firmware — see `firmwares/app-loader/src/devupload.rs`).
#[cfg(feature = "serial")]
pub(crate) const DELUGE_VID: u16 = 0x16D0;
#[cfg(feature = "serial")]
pub(crate) const DELUGE_PID: u16 = 0x0EDA;
/// Product string the dev-upload CDC listener advertises.
#[cfg(feature = "serial")]
pub(crate) const UPLOAD_PRODUCT: &str = "Dev Upload";
/// Substring of the product string the SDK's USB-log CDC advertises
/// (`deluge::usb_debug` sets `"Deluge (SDK log)"`); used to single it out from
/// the dev-upload listener, which shares the same VID/PID.
#[cfg(feature = "serial")]
pub(crate) const LOG_PRODUCT: &str = "SDK log";

fn main() -> ExitCode {
    let mut args: Vec<String> = env::args().skip(1).collect();
    // When invoked as `cargo deluge …`, cargo passes "deluge" as the first arg.
    if args.first().map(String::as_str) == Some("deluge") {
        args.remove(0);
    }

    let cmd = args.first().cloned().unwrap_or_default();
    let rest = &args[args.len().min(1)..];

    let result = match cmd.as_str() {
        "new" => new::cmd_new(rest),
        "build" => build::cmd_build(rest).map(|_| ()),
        #[cfg(feature = "serial")]
        "run" => run::cmd_run(rest),
        #[cfg(feature = "serial")]
        "upload" => run::cmd_upload(rest),
        "deploy" => deploy::cmd_deploy(rest),
        #[cfg(feature = "serial")]
        "log" => log::cmd_log(rest),
        #[cfg(not(feature = "serial"))]
        "run" | "upload" | "log" => Err(no_serial(&cmd)),
        "sim" => sim::cmd_sim(rest),
        "linux" => linux::cmd_linux(rest),
        "loader" => loader::cmd_loader(rest),
        "uf2" => uf2::cmd_uf2(rest),
        #[cfg(feature = "view")]
        "view" => view::cmd::cmd_view(rest),
        #[cfg(not(feature = "view"))]
        "view" => Err("`view` needs cargo-deluge built with its `view` feature".into()),
        "debug" => probe::cmd_debug(rest),
        "trace" => probe::cmd_trace(rest),
        "" | "help" | "-h" | "--help" => {
            print_help();
            Ok(())
        }
        other => Err(format!("unknown subcommand `{other}`\n\n{HELP}")),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

const HELP: &str = "\
Usage: cargo deluge <command>

`run`, `upload` and `log` (and `linux --run`) need the `serial` feature, which is on by
default; a build without it packs images only.

Commands:
  new <name>                 Scaffold a new Deluge app crate
  build [--release]          Build the current app for the Deluge (-> ELF)
  run [--release] [opts]     Build, then upload the ELF to a Deluge over USB and
                             launch it from RAM (requires DEV MODE on the unit).
                             The ELF is stripped to its loadable segments first.
                               --port <path>  serial port override (else auto)
                               --log          tail the app's USB log after launch
                               --no-strip     send the full ELF (debug info etc.)
  upload <path> [opts]       Upload an already-built ELF or appliance image over
                             USB and launch it from RAM, without rebuilding.
                               --port <path>  serial port override (else auto)
                               --log          tail the app's USB log after launch
  deploy [--release] [opts]  Build, then copy the ELF to a mounted Deluge SD card.
                               --dest <dir>   copy to <dir>/APPS/ (else print how)
  log [opts]                 Decode a running app's event stream from its USB serial-log
                             port (the `usb-log` feature) to stdout.
                               --port <path>  serial port override (else auto)
                               --elf <path>   the ELF (else the current app's build,
                                              or one by build id from
                                              $DELUGE_ELF_ARCHIVE)
                               --release      the current app's release build
  sim [opts]                 Build for the host and run the app in the desktop
                             simulator (OLED/pads/LEDs/audio), no hardware needed.
                               --release          optimized build
                               --audio-in <wav>   feed a WAV (looped) as the input
                               --audio-out <wav>  record the output to a WAV
                               --hardware [port]  also drive the app from a Deluge
                                                  running controller-firmware
                               --headless         no window: replay a script and
                                                  write snapshots (CI)
                               --script <file>    the headless input script
                               --out <dir>        where headless snapshots go
  linux [opts]               Build the current app for the Deluge's Linux userland
                             (armv7 musl, static) and pack it with the bundle's
                             deluge-mkimage. Needs DELUGE_BASE=<unpacked bundle>.
                             Builds with --no-default-features (plus --features).
                               --bare           emit the bare /LINUX/APPS/ binary
                               --profile P      rootfs profile to bake into:
                                                base (default) or platform
                                                (getty + USB net + SSH)
                               --overlay DIR    extra files baked over the
                                                rootfs (test an init/service
                                                change without a Buildroot
                                                rebuild)
                               --out N          image basename (else PACKAGE-NAME)
                               --features LIST  cargo --features to build with
                               --no-strip       keep debug info (larger image)
                               --debug          debug profile instead of release
                               --run            dev-upload + launch the packed
                                                image from RAM (needs DEV MODE
                                                on the boot menu; not with --bare)
  loader [opts]              Build the app-loader's flashable app-loader.bin (run
                             inside a deluge-sdk checkout; no cargo-binutils needed).
                               --dest <dir>   copy it to <dir>/ on the SD card
  uf2 <input> [opts]         Pack an app (ELF, or a .bin with the boot header) or a
                             loader (LOADER.SLT) into a .uf2 for the boot menu's
                             USB UPDATE: drop it on the drive the unit shows.
                               --loader          the input is a loader slot image
                               --variant V       oled (default) or 7seg
                               -o <path>         output (else <input>.uf2)
  view [opts] [<elf>]        Upload a build (USB or J-Link) or attach to the running one,
                             read its event stream, record it, and serve it to the
                             debug view on localhost (the `view` feature, on by default).
                               --usb               upload over USB (dev mode); stream
                                                   from the sysex cable or the SDK log
                                                   port, whichever appears
                               --jlink [<select>]  upload over J-Link (USB, USB=<serial>
                                                   among several, or IP=<host>
                                                   for a remote probe; default
                                                   $DELUGE_PROBE_HOST as IP=…); stream
                                                   RTT up 0
                               --gdb <host:port> --rtt <host:port>
                                                   use a running J-Link GDB server
                               --no-upload         attach to what runs
                               --open <file.dcap>  replay a capture (no device)
                               --elf <path>        the ELF (attach, or --open when the
                                                   capture's has moved)
                               --midi <name>       the MIDI port to read (default: the
                                                   first named like \"Deluge\")
                               --port <path>       the CDC / upload serial port
                               --host <addr>       serve on <addr> (default 127.0.0.1)
                               --http-port <n>     server port (default: a free one)
                               --no-open           print the page's URL, open no browser
                               --capture-dir <d>   where captures go (default ./captures)
                               --headless          no server: protocol messages to
                                                   stdout, one per line; requests
                                                   (JSON, one per line) from stdin
  debug [--release] [-- ...] Build, then `probe-rs run` over J-Link (--chip set)
  trace [--release] [opts]   Build, then `probe-rs read-trace` (trace-a9 fork):
                               --flow         compact execution-flow view
                               --duration-ms N capture window (default 2000)
  help                       Show this help";

fn print_help() {
    println!("{HELP}");
}

#[cfg(not(feature = "serial"))]
fn no_serial(cmd: &str) -> String {
    format!("`{cmd}` needs cargo-deluge built with its `serial` feature")
}

#[cfg(test)]
mod tests {
    use super::HELP;

    #[test]
    fn help_lists_every_subcommand() {
        // Every arm of the dispatch in `main`, read from this file's source.
        let src = include_str!("main.rs");
        let dispatch =
            &src[src.find("match cmd.as_str()").unwrap()..src.find("other => Err").unwrap()];
        let names: Vec<&str> = dispatch
            .lines()
            .filter_map(|l| l.trim().strip_prefix('"')?.split('"').next())
            .filter(|n| !n.is_empty() && !n.starts_with('-'))
            .collect();
        assert!(names.contains(&"upload"), "{names:?}");
        for name in names {
            assert!(
                HELP.lines()
                    .any(|l| l.trim_start().starts_with(&format!("{name} ")) || l.trim() == name),
                "`{name}` is missing from the help"
            );
        }
    }
}
