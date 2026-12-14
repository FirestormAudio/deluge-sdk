//! Host-simulator backend ops (the `deluge_simulator::link::SharedPanel`).
use core::sync::atomic::{AtomicBool, Ordering};

use deluge_bsp::oled::FrameBuffer;
use deluge_bsp::rgb::{COLS, PadLeds, ROWS};
use embassy_executor::Spawner;
use embassy_time::Instant;

/// Host: exchange audio blocks with the simulator through [`super::sim_panel`].
///
/// The simulator's audio device plays at the device rate, so this loop is paced
/// by real time without a hardware clock: it renders while the output has room,
/// and waits half a block when it has none.
pub(crate) async fn audio_run<F: FnMut(&mut [crate::audio::StereoFrame]) + Send + 'static>(
    mut f: F,
) -> ! {
    use super::sim_panel::{BLOCK_FRAMES, SAMPLE_RATE_HZ};
    use embassy_time::{Duration, Timer};

    let mut block = [crate::audio::StereoFrame::default(); BLOCK_FRAMES];
    let period_us = (BLOCK_FRAMES as u64 * 1_000_000) / SAMPLE_RATE_HZ as u64;
    let wait = Duration::from_micros(period_us / 2);

    loop {
        let rendered = super::sim_panel::render_block(|frames| {
            for (fr, s) in block.iter_mut().zip(frames.iter()) {
                fr.l = s[0];
                fr.r = s[1];
            }
            f(&mut block);
            for (s, fr) in frames.iter_mut().zip(block.iter()) {
                *s = [fr.l, fr.r];
            }
        });
        if !rendered {
            Timer::after(wait).await;
        }
    }
}

pub(crate) async fn oled_init_panel() {}
pub(crate) async fn oled_flush(fb: &FrameBuffer) {
    crate::host::panel().set_display(fb.as_bytes());
}

pub(crate) async fn pads_flush(leds: &mut PadLeds) {
    let grid = leds.grid();
    let mut buf = [0u8; deluge_simulator::link::ALL_PADS_BYTES];
    for col in 0..COLS {
        for row in 0..ROWS {
            let o = (col * ROWS + row) * 3;
            buf[o..o + 3].copy_from_slice(&grid[col][row]);
        }
    }
    crate::host::panel().set_all_pads(&buf);
}
pub(crate) async fn pads_set_brightness_interval(interval: u8) {
    let _ = interval;
}

pub(crate) async fn leds_set(id: u8, on: bool) {
    crate::host::panel().set_led(id as usize, on);
}
pub(crate) async fn leds_clear() {
    crate::host::panel().clear_all_leds();
}
pub(crate) async fn leds_gold_knob(knob: u8, brightness: [u8; 4]) {
    crate::host::panel().set_knob_indicator(knob as usize, brightness);
}

static PIC_STARTED: AtomicBool = AtomicBool::new(false);

/// Host: nothing to wait for.
pub(crate) async fn pic_wait_ready() {}

/// Host: there is no PIC co-processor to bring up.
pub(crate) fn pic_ensure_started(_spawner: Spawner) {
    let _ = PIC_STARTED.swap(true, Ordering::Relaxed);
}

pub(crate) fn sync_led_init() -> bool {
    false
}
pub(crate) fn sync_led_set(on: bool) {
    crate::host::panel().set_synced_led(on);
}
pub(crate) fn sync_led_is_set_high(state: bool) -> bool {
    state
}
pub(crate) fn sync_led_is_set_low(state: bool) -> bool {
    !state
}

pub(crate) fn cv_gate_init() {}
pub(crate) async fn cv_set(ch: u8, code: u16) {
    crate::host::panel().set_cv(ch as usize, code);
}
pub(crate) fn gate_set(ch: u8, on: bool) {
    crate::host::panel().set_gate(ch as usize, on);
}

/// The clock out: a task times it with `Timer`s (see `clock::soft`).
pub(crate) use crate::clock::soft::{
    clock_out_init, clock_out_pulse, clock_out_retime, clock_out_running, clock_out_start,
    clock_out_stop,
};

/// Bytes the panel holds for the GUI before the link takes no more: the wire's room, which the GUI frees as it
/// drains them.
pub(crate) const MIDI_OUT_ROOM: usize = 256;

pub(crate) fn midi_init() {}

/// A simulator MIDI port: bytes through the panel's queues, stamped as they are read — the DIN ports' (`USB` false) or
/// the app's USB-MIDI port's. Its identity is `Some(0)` once the panel is installed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SimMidiLink<const USB: bool>;

/// The simulator's DIN ports.
pub(crate) type MidiLink = SimMidiLink<false>;
pub(crate) const MIDI_LINK: MidiLink = SimMidiLink;

/// The simulator's USB-MIDI port ("Deluge Sim USB In/Out").
#[cfg(feature = "usb-midi")]
pub(crate) type UsbMidiLink = SimMidiLink<true>;
#[cfg(feature = "usb-midi")]
pub(crate) const USB_MIDI_LINK: UsbMidiLink = SimMidiLink;
/// The USB-MIDI port's sender: bytes, as the DIN ports'.
#[cfg(feature = "usb-midi")]
pub(crate) type UsbMidiPort =
    crate::midi::Port<UsbMidiLink, deluge_midi::connection::EntryQueue, 64>;
#[cfg(feature = "usb-midi")]
pub(crate) const fn usb_midi_port() -> UsbMidiPort {
    crate::midi::Port::new(USB_MIDI_LINK, deluge_midi::connection::EntryQueue::new())
}

impl<const USB: bool> deluge_midi::connection::Link for SimMidiLink<USB> {
    type Frame = u8;
    type Decoder = deluge_midi::DinDecoder;
    type Encoder = deluge_midi::DinEncoder;

    fn identity(&self) -> Option<u32> {
        super::sim_panel::panel().map(|_| 0)
    }

    fn decoder(&self) -> deluge_midi::DinDecoder {
        deluge_midi::DinDecoder::new()
    }

    fn encoder(&self) -> deluge_midi::DinEncoder {
        deluge_midi::DinEncoder::new()
    }

    fn try_recv(&mut self) -> Option<(u8, u32)> {
        let panel = super::sim_panel::panel()?;
        let byte = if USB {
            panel.pop_usb_midi_in()
        } else {
            panel.pop_midi_in()
        }?;
        Some((byte, crate::midi::now()))
    }

    fn free(&self) -> usize {
        super::sim_panel::panel().map_or(0, |p| {
            let queued = if USB {
                p.usb_midi_out_len()
            } else {
                p.midi_out_len()
            };
            MIDI_OUT_ROOM.saturating_sub(queued)
        })
    }

    fn send(&mut self, frame: u8) -> bool {
        super::sim_panel::panel().is_some_and(|p| {
            if USB {
                p.push_usb_midi_out(&[frame]);
            } else {
                p.push_midi_out(&[frame]);
            }
            true
        })
    }

    /// The panel wakes nothing: looks again each millisecond (the latency is inaudible).
    async fn wait_recv(&mut self) {
        embassy_time::Timer::after_millis(1).await;
    }

    async fn wait_free(&mut self) {
        if self.free() == 0 {
            embassy_time::Timer::after_millis(1).await;
        }
    }
}

pub(crate) fn clock_in_init() {}
pub(crate) async fn clock_in_wait_edge() -> u64 {
    core::future::pending::<u64>().await
}
pub(crate) fn clock_in_count() -> u32 {
    0
}
pub(crate) fn clock_in_last_edge() -> Option<Instant> {
    None
}

pub(crate) fn jacks_init() {}
pub(crate) fn jacks_headphone() -> bool {
    false
}
pub(crate) fn jacks_line_in() -> bool {
    false
}
pub(crate) fn jacks_mic() -> bool {
    false
}
pub(crate) fn jacks_line_out_left() -> bool {
    false
}
pub(crate) fn jacks_line_out_right() -> bool {
    false
}
pub(crate) fn jacks_set_speaker(on: bool) {
    let _ = on;
}

/// The simulated card: a host directory (`DELUGE_SIM_SD`, default `./sim-sd`), always present.
pub(crate) struct SdCard;

/// Host: the simulated card is always available.
pub(crate) async fn sd_mount() -> Result<SdCard, crate::sd::SdError> {
    Ok(SdCard)
}

/// The simulated SD-card root directory (`DELUGE_SIM_SD`, default `./sim-sd`).
fn sim_sd_root() -> std::path::PathBuf {
    std::env::var_os("DELUGE_SIM_SD")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("sim-sd"))
}

impl From<std::io::Error> for crate::sd::FatError {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::NotFound => crate::sd::FatError::NotFound,
            _ => crate::sd::FatError::Card,
        }
    }
}

impl SdCard {
    /// Read a root-directory file into `buf`; returns the number of bytes read.
    pub(crate) async fn read(
        &mut self,
        name: &str,
        buf: &mut [u8],
    ) -> Result<usize, crate::sd::FatError> {
        let mut file = self.open(name).await?;
        file.read(buf).await
    }

    /// Write `data` to a root-directory file, creating or truncating it.
    pub(crate) async fn write(
        &mut self,
        name: &str,
        data: &[u8],
    ) -> Result<(), crate::sd::FatError> {
        let root = sim_sd_root();
        std::fs::create_dir_all(&root)?;
        let path = root.join(name);
        // A directory's name isn't a file's, as on the card.
        if path.is_dir() {
            return Err(crate::sd::FatError::InvalidName);
        }
        std::fs::write(path, data)?;
        Ok(())
    }

    /// Call `f` with each entry of root-level directory `dir`, in name order.
    pub(crate) async fn list(
        &mut self,
        dir: &str,
        f: &mut dyn FnMut(&crate::sd::DirEntry<'_>),
    ) -> Result<(), crate::sd::FatError> {
        let path = sim_sd_root().join(dir);
        if !path.is_dir() {
            return Err(crate::sd::FatError::NotFound);
        }
        let mut entries: std::vec::Vec<_> = std::fs::read_dir(path)?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let meta = e.metadata()?;
            let name = e.file_name();
            f(&crate::sd::DirEntry {
                name: &name.to_string_lossy(),
                len: if meta.is_dir() {
                    0
                } else {
                    u32::try_from(meta.len()).unwrap_or(u32::MAX)
                },
                is_dir: meta.is_dir(),
            });
        }
        Ok(())
    }

    /// Open file `name` in root-level directory `dir` to read.
    pub(crate) async fn open_in(
        &mut self,
        dir: &str,
        name: &str,
    ) -> Result<SdFile<'_>, crate::sd::FatError> {
        Self::open_path(sim_sd_root().join(dir).join(name))
    }

    /// Open a root-directory file to read.
    pub(crate) async fn open(&mut self, name: &str) -> Result<SdFile<'_>, crate::sd::FatError> {
        Self::open_path(sim_sd_root().join(name))
    }

    fn open_path<'a>(path: std::path::PathBuf) -> Result<SdFile<'a>, crate::sd::FatError> {
        let file = std::fs::File::open(path)?;
        let meta = file.metadata()?;
        // A directory isn't a file, as on the card.
        if !meta.is_file() {
            return Err(crate::sd::FatError::NotFound);
        }
        let len = u32::try_from(meta.len()).unwrap_or(u32::MAX);
        Ok(SdFile {
            file,
            len,
            _card: core::marker::PhantomData,
        })
    }
}

/// An open simulated-card file.
pub(crate) struct SdFile<'a> {
    file: std::fs::File,
    len: u32,
    _card: core::marker::PhantomData<&'a mut SdCard>,
}

impl SdFile<'_> {
    pub(crate) fn len(&self) -> u32 {
        self.len
    }

    /// Fill `buf` unless the file ends first: the bytes read.
    pub(crate) async fn read(&mut self, buf: &mut [u8]) -> Result<usize, crate::sd::FatError> {
        use std::io::Read;
        let mut n = 0;
        while n < buf.len() {
            match self.file.read(&mut buf[n..])? {
                0 => break,
                got => n += got,
            }
        }
        Ok(n)
    }

    pub(crate) async fn seek(&mut self, offset: u32) -> Result<(), crate::sd::FatError> {
        use std::io::Seek;
        if offset > self.len {
            return Err(crate::sd::FatError::SeekPastEnd);
        }
        self.file.seek(std::io::SeekFrom::Start(offset.into()))?;
        Ok(())
    }

    pub(crate) async fn close(self) -> Result<(), crate::sd::FatError> {
        Ok(())
    }
}

static INPUT_PUMP_STARTED: AtomicBool = AtomicBool::new(false);

/// Host: start the pump that forwards GUI input from the shared panel into the
/// SDK event queue. Called once by the host runtime before the app runs.
pub(crate) fn input_start_pump(spawner: Spawner) {
    if INPUT_PUMP_STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    spawner.spawn(host_input_pump().unwrap());
}

/// Host: poll the shared panel for GUI input and enqueue it as
/// [`crate::input::Event`]s.
#[embassy_executor::task]
async fn host_input_pump() {
    use deluge_simulator::link::InputEvent;
    use embassy_time::{Duration, Timer};
    loop {
        while let Some(ev) = crate::host::panel().pop_event() {
            let mapped = match ev {
                InputEvent::Pad { x, y, pressed } => crate::input::Event::Pad { x, y, pressed },
                InputEvent::Button { id, pressed } => crate::input::Event::Button { id, pressed },
                InputEvent::Encoder { index, delta } => {
                    crate::input::Event::Encoder { index, delta }
                }
            };
            let _ = crate::input::EVENTS.try_send(mapped);
        }
        // Poll cadence: low enough latency to feel instant, cheap on the host.
        Timer::after(Duration::from_millis(1)).await;
    }
}
