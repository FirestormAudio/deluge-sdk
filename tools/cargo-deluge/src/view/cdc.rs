//! The SDK's CDC port: an app built with `usb-log` writes its event frames there and reads level lines back.

use std::io::{self, Read as _, Write as _};
use std::time::{Duration, Instant};

use serialport::SerialPort;

use super::rtt::level_line;
use super::source::{Read, Source, Transport};
use crate::log::find_log_port;

/// How long a lost port is waited for, and how often it is looked for.
const REOPEN_FOR: Duration = Duration::from_secs(30);
const REOPEN_EVERY: Duration = Duration::from_millis(500);

pub(crate) struct Cdc {
    /// The port named on the command line; `None` finds the SDK-log port each time it is opened.
    given: Option<String>,
    path: String,
    port: Box<dyn SerialPort>,
}

fn open_port(given: Option<&str>) -> io::Result<(String, Box<dyn SerialPort>)> {
    let path = match given {
        Some(p) => p.to_owned(),
        None => find_log_port().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no Deluge SDK-log port: is an app built with `usb-log` running? (--port names one)",
            )
        })?,
    };
    let port = serialport::new(&path, 115_200)
        .timeout(Duration::from_millis(50))
        .open()
        .map_err(|e| io::Error::other(format!("opening {path}: {e}")))?;
    Ok((path, port))
}

impl Cdc {
    /// The port at @p path, or the SDK-log port the Deluge names.
    pub(crate) fn open(path: Option<&str>) -> io::Result<Self> {
        let (found, port) = open_port(path)?;
        Ok(Self {
            given: path.map(str::to_owned),
            path: found,
            port,
        })
    }

    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    fn reopen(&mut self) -> io::Result<()> {
        let started = Instant::now();
        loop {
            std::thread::sleep(REOPEN_EVERY);
            match open_port(self.given.as_deref()) {
                Ok((path, port)) => {
                    (self.path, self.port) = (path, port);
                    return Ok(());
                }
                Err(e) if started.elapsed() >= REOPEN_FOR => return Err(e),
                Err(_) => {}
            }
        }
    }
}

impl Source for Cdc {
    fn transport(&self) -> Transport {
        Transport::UsbCdc
    }

    fn read(&mut self) -> io::Result<Read> {
        let mut buf = [0u8; 4096];
        match self.port.read(&mut buf) {
            Ok(n) if n > 0 => return Ok(Read::Frames(buf[..n].to_vec())),
            Ok(_) => return Ok(Read::Idle),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(Read::Idle);
            }
            // The device reset or was unplugged: its port goes and comes back.
            Err(_) => {}
        }
        self.reopen()?;
        Ok(Read::Reconnected)
    }

    fn set_level(&mut self, hash: u32, level: u8) -> io::Result<()> {
        self.port.write_all(level_line(hash, level).as_bytes())?;
        self.port.flush()
    }
}
