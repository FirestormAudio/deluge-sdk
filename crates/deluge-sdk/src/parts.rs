//! The board's peripherals that no SDK capability has claimed yet.
//!
//! `#[deluge::app]` brings the board up before `setup` runs and keeps here the peripherals its
//! capabilities drive. Each capability takes its own the first time it is used: [`Deluge::midi`]
//! takes SCIF0 and its receive DMA channel, and so on. An app that drives one of these through
//! `deluge-bsp` itself takes it first, with [`with`]. The capability that needed it then panics,
//! naming the peripheral, instead of driving hardware the app owns.
//!
//! [`Deluge::midi`]: crate::Deluge::midi

use core::cell::RefCell;

use deluge_bsp::board::{
    AudioSsi, ClockTimer, EncoderPollTimer, GateTimer, MidiRxDma, MidiScif, OledDma, PicRxDma,
    PicScif, PicTxDma, ScuxFfd0Dma, SdCard, SdRxDma, SdTxDma, SharedSpi, SsiRxDma, SsiTxDma,
};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use rza1_hal::Peri;
use rza1_hal::peripherals::USB0;

/// The unclaimed peripherals. A `None` field has been taken.
pub struct Parts {
    /// RSPI0, for `deluge_bsp::bus::init` (the OLED and CV).
    pub shared_spi: Option<Peri<'static, SharedSpi>>,
    /// The OLED's DMA channel, for `deluge_bsp::bus::init`.
    pub oled_dma: Option<Peri<'static, OledDma>>,
    /// RSPI0's pins, for `deluge_bsp::bus::init`.
    pub spi_pins: Option<deluge_bsp::board::SpiPins>,
    /// SCIF0, for `deluge_bsp::uart::init_midi`.
    pub midi_uart: Option<Peri<'static, MidiScif>>,
    /// MIDI's receive DMA channel, for `deluge_bsp::uart::init_midi`. `Deluge::midi` receives on RXI instead
    /// (`init_midi_stamped`), so this stays here.
    pub midi_rx_dma: Option<Peri<'static, MidiRxDma>>,
    /// SCIF0's pins, for `deluge_bsp::uart::init_midi`.
    pub midi_pins: Option<deluge_bsp::board::MidiPins>,
    /// SCIF1, for `deluge_bsp::uart::init_pic`.
    pub pic_uart: Option<Peri<'static, PicScif>>,
    /// The PIC link's receive DMA channel, for `deluge_bsp::uart::init_pic`.
    pub pic_rx_dma: Option<Peri<'static, PicRxDma>>,
    /// The PIC link's transmit DMA channel, for `deluge_bsp::uart::init_pic`.
    pub pic_tx_dma: Option<Peri<'static, PicTxDma>>,
    /// SCIF1's pins, for `deluge_bsp::uart::init_pic`.
    pub pic_pins: Option<deluge_bsp::board::PicPins>,
    /// MTU2 channel 2, for `deluge_bsp::midi_gate::setup`.
    pub gate_timer: Option<Peri<'static, GateTimer>>,
    /// MTU2 channel 3, for `deluge_bsp::encoder::irq_init`.
    pub encoder_poll_timer: Option<Peri<'static, EncoderPollTimer>>,
    /// MTU2 channel 4, for `deluge_bsp::clock_out::init`.
    pub clock_timer: Option<Peri<'static, ClockTimer>>,
    /// SDHI1, for `deluge_bsp::sd::init_hw`.
    pub sd_card: Option<Peri<'static, SdCard>>,
    /// The SD card's transmit DMA channel, for `deluge_bsp::sd::init_hw`.
    pub sd_tx_dma: Option<Peri<'static, SdTxDma>>,
    /// The SD card's receive DMA channel, for `deluge_bsp::sd::init_hw`.
    pub sd_rx_dma: Option<Peri<'static, SdRxDma>>,
    /// The SD slot's pins, for `deluge_bsp::sd::init_hw`.
    pub sd_pins: Option<deluge_bsp::board::SdPins>,
    /// SSIF0, the codec's I²S port, for `deluge_bsp::audio::{init, init_with_scux}`.
    pub audio_ssi: Option<Peri<'static, AudioSsi>>,
    /// SSI's transmit DMA channel, for `deluge_bsp::audio::init`.
    pub ssi_tx_dma: Option<Peri<'static, SsiTxDma>>,
    /// SSI's receive DMA channel, for `deluge_bsp::audio::{init, init_with_scux}`.
    pub ssi_rx_dma: Option<Peri<'static, SsiRxDma>>,
    /// SCUX FFD0's DMA channel, for `deluge_bsp::audio::init_with_scux`.
    pub scux_ffd0_dma: Option<Peri<'static, ScuxFfd0Dma>>,
    /// The SCUX, for `rza1_hal::scux::Scux::new` (channel 0 goes to
    /// `deluge_bsp::audio::init_with_scux`).
    pub scux: Option<Peri<'static, rza1_hal::peripherals::SCUX>>,
    /// USB0, when neither `usb-log` nor `usb-serial` claims it, for `rza1_hal::usb::init_*_mode`.
    pub usb0: Option<Peri<'static, USB0>>,
    /// The codec's pins, for `deluge_bsp::audio::{init, init_with_scux, init_with_scux_src}`.
    pub audio_pins: Option<deluge_bsp::board::AudioPins>,
    /// The jack detects and the speaker enable, for `deluge_bsp::jacks::init`.
    pub jack_pins: Option<deluge_bsp::board::JackPins>,
    /// The CV DAC's chip select and the gates, for `deluge_bsp::cv_gate::init`.
    pub cv_gate_pins: Option<deluge_bsp::board::CvGatePins>,
    /// The encoders' pins, for `deluge_bsp::encoder::irq_init`.
    pub encoder_pins: Option<deluge_bsp::board::EncoderPins>,
    /// The trigger-clock input (P1_14), for `deluge_bsp::trigger_clock::irq_init`.
    pub trigger_pin: Option<Peri<'static, rza1_hal::peripherals::P1_14>>,
    /// The SYNC LED (P6_7), for [`Deluge::sync_led`](crate::Deluge::sync_led).
    pub sync_led: Option<Peri<'static, rza1_hal::peripherals::P6_7>>,
}

static PARTS: Mutex<CriticalSectionRawMutex, RefCell<Option<Parts>>> =
    Mutex::new(RefCell::new(None));

/// Keep `parts` for the capabilities and the app. The runtime calls this once, before `setup`.
pub(crate) fn stash(parts: Parts) {
    PARTS.lock(|p| *p.borrow_mut() = Some(parts));
}

/// Run `f` on the unclaimed peripherals, in a critical section. Take one with `Option::take`:
///
/// ```ignore
/// let timer = deluge::parts::with(|p| p.gate_timer.take()).expect("MTU2 channel 2 is free");
/// deluge_bsp::midi_gate::setup(timer);
/// ```
///
/// # Panics
/// Before `#[deluge::app]` has brought the board up, or if `f` calls `with` again.
pub fn with<R>(f: impl FnOnce(&mut Parts) -> R) -> R {
    PARTS.lock(|p| {
        f(p.borrow_mut()
            .as_mut()
            .expect("deluge::parts::with ran before #[deluge::app] brought the board up"))
    })
}

/// Take the peripheral `f` picks, for a capability.
///
/// # Panics
/// Naming `what`, if the app took it through [`with`].
pub(crate) fn take<T>(what: &str, f: impl FnOnce(&mut Parts) -> Option<T>) -> T {
    with(f).unwrap_or_else(|| panic!("{what} was taken by the app through deluge::parts"))
}
