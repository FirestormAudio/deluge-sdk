//! `cargo deluge log`: connect to a running app's USB serial-log port and decode its event stream to stdout. The
//! decoding half is shared with `run --log`.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::util::arg_value;
use crate::{DELUGE_PID, DELUGE_VID, LOG_PRODUCT, UPLOAD_PRODUCT};

/// `cargo deluge log`: connect to a running app's USB serial-log port (the SDK's `usb-log` feature) and decode its
/// event stream to stdout until interrupted (Ctrl-C). With `--port` the discovery step is skipped. The ELF is `--elf`,
/// else the current app's (`--release` for its release build), else the one whose build id the stream names, from
/// `$DELUGE_ELF_ARCHIVE`.
pub(crate) fn cmd_log(args: &[String]) -> Result<(), String> {
    let elf = match arg_value(args, "--elf") {
        Some(e) => Some(PathBuf::from(e)),
        None => crate::build::app_elf(args.iter().any(|a| a == "--release"))
            .ok()
            .filter(|p| p.is_file()),
    };
    let path = match arg_value(args, "--port") {
        Some(p) => p,
        None => {
            println!("log: waiting for the app's USB log port to appear (Ctrl-C to stop)…");
            wait_for_log_port()?
        }
    };
    stream_log(&path, elf.as_deref())
}

/// Reconnect to the app's USB log port after it re-enumerates (used by `run --log`) and decode its stream against
/// @p elf.
pub(crate) fn tail_log(elf: Option<&Path>) -> Result<(), String> {
    println!("--log: waiting for the app's USB log port to appear (Ctrl-C to stop)…");
    let path = wait_for_log_port()?;
    stream_log(&path, elf)
}

/// Poll for the SDK USB-log CDC port to (re)appear for a few seconds, preferring
/// the log product string so it isn't confused with the dev-upload listener
/// (which shares the same VID/PID). Falls back to a lone non-upload Deluge port.
fn wait_for_log_port() -> Result<String, String> {
    for _ in 0..50 {
        if let Some(port) = find_log_port() {
            return Ok(port);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(
        "no Deluge SDK-log port appeared. Make sure an app built with the `usb-log` \
         feature is running and connected over USB; pass --port <path> to override."
            .to_string(),
    )
}

/// The Deluge's SDK-log serial port: the one whose product names it, or the only Deluge port when it is not the
/// dev-upload listener (which would sit there silently).
pub(crate) fn find_log_port() -> Option<String> {
    use serialport::SerialPortType;
    let deluge: Vec<(String, Option<String>)> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| match p.port_type {
            SerialPortType::UsbPort(info) if info.vid == DELUGE_VID && info.pid == DELUGE_PID => {
                Some((p.port_name, info.product))
            }
            _ => None,
        })
        .collect();
    if let Some((name, _)) = deluge
        .iter()
        .find(|(_, prod)| prod.as_deref().is_some_and(|s| s.contains(LOG_PRODUCT)))
    {
        return Some(name.clone());
    }
    match deluge.as_slice() {
        [(name, prod)] if !prod.as_deref().is_some_and(|s| s.contains(UPLOAD_PRODUCT)) => {
            Some(name.clone())
        }
        _ => None,
    }
}

/// A serial port as a stream that waits out its read timeouts: an idle app sends nothing for a while.
struct Patient(Box<dyn serialport::SerialPort>);

impl Read for Patient {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            match self.0.read(buf) {
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                r => return r,
            }
        }
    }
}

/// Opens @p path and decodes its event stream against @p elf to stdout, as `deluge-events` prints it, until
/// interrupted (Ctrl-C) or the port goes.
fn stream_log(path: &str, elf: Option<&Path>) -> Result<(), String> {
    let port = serialport::new(path, 115_200)
        .timeout(Duration::from_millis(500))
        .open()
        .map_err(|e| format!("opening {path}: {e}"))?;
    match elf {
        Some(e) => println!("log: decoding {path} against {}", e.display()),
        None => println!("log: decoding {path}; the ELF is found by the build id the stream names"),
    }
    let args = deluge_events_tool::Args {
        elf: elf.map(Path::to_path_buf),
        ..Default::default()
    };
    match deluge_events_tool::run(&args, Patient(port), std::io::stdout(), std::io::stderr()) {
        0 => Ok(()),
        _ => Err(format!("reading {path} ended")),
    }
}
