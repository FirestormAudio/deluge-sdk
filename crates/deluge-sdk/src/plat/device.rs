//! Device backend ops (deluge-bsp peripherals).
use core::convert::Infallible;
use core::future::poll_fn;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use core::task::Poll;

use deluge_bsp::audio_block::{self, BlockState};
use deluge_bsp::encoder;
use deluge_bsp::jacks::{self, Jack};
use deluge_bsp::oled::{self, FrameBuffer};
use deluge_bsp::pic;
use deluge_bsp::rgb::PadLeds;
use deluge_bsp::trigger_clock;
use deluge_bsp::uart as bsp_uart;
use embassy_executor::Spawner;
#[cfg(not(feature = "audio-irq"))]
use embassy_time::Ticker;
use embassy_time::{Duration, Instant};
use embedded_hal::digital::{OutputPin, StatefulOutputPin};
use rza1_hal::gpio::{Level, LevelWriter};

use crate::clock::timing::{ClampWarnings, MAX_PERIOD, MIN_PERIOD, PulseTiming, pulse_timing};

/// Run `f` over every audio block, forever.
pub(crate) async fn audio_run<F: FnMut(&mut [crate::audio::StereoFrame]) + Send + 'static>(
    mut f: F,
) -> ! {
    // Prime the TX ring with dither, then anchor read/write heads.
    audio_block::prime_tx();
    let mut state = BlockState::new();
    let mut block = [crate::audio::StereoFrame::default(); audio_block::BLOCK_FRAMES];

    // Default: Ticker-paced poll loop. The codec crystal is the effective master
    // (try_read_block skips on underrun / re-anchors on overrun), so OSTM vs
    // codec drift costs at most an occasional one-block glitch.
    #[cfg(not(feature = "audio-irq"))]
    {
        let period_us =
            (audio_block::BLOCK_FRAMES as u64 * 1_000_000) / audio_block::SAMPLE_RATE_HZ as u64;
        let mut tick = Ticker::every(Duration::from_micros(period_us));
        loop {
            tick.next().await;
            if !state.try_read_block(&mut block) {
                continue; // not enough input yet — try next tick
            }
            f(&mut block);
            state.write_output_block(&block);
        }
    }

    // `audio-irq`: per-block RX DMA interrupt clock — codec-locked, drift-free.
    #[cfg(feature = "audio-irq")]
    loop {
        audio_block::wait_block().await;
        // Drain every completed block (usually one) so a missed wake can't
        // back the read head up.
        while state.try_read_block(&mut block) {
            f(&mut block);
            state.write_output_block(&block);
        }
    }
}

/// The SYNC LED (P6_7), from the board's pins.
pub(crate) type SyncLedPin = rza1_hal::gpio::Flex<'static>;

/// Bring up RSPI0, which the OLED and the CV DAC share, the first time either needs it, unless
/// the app already did.
fn ensure_shared_spi() {
    if deluge_bsp::bus::is_initialised() {
        return;
    }
    let spi = crate::parts::take("RSPI0 (the OLED and CV bus)", |p| p.shared_spi.take());
    let dma = crate::parts::take("the OLED DMA channel", |p| p.oled_dma.take());
    let pins = crate::parts::take("RSPI0's pins", |p| p.spi_pins.take());
    deluge_bsp::bus::init(spi, pins, dma);
}

pub(crate) async fn oled_init_panel() {
    ensure_shared_spi();
    oled::init().await;
}
pub(crate) async fn oled_flush(fb: &FrameBuffer) {
    oled::send_frame(fb).await;
}

pub(crate) async fn pads_flush(leds: &mut PadLeds) {
    leds.flush().await;
}
pub(crate) async fn pads_set_brightness_interval(interval: u8) {
    deluge_bsp::pic::set_refresh_time(interval).await;
}

pub(crate) async fn leds_set(id: u8, on: bool) {
    if on {
        pic::led_on(id).await;
    } else {
        pic::led_off(id).await;
    }
}
pub(crate) async fn leds_clear() {
    for id in 0..crate::leds::Leds::NUM_INDICATOR_LEDS {
        pic::led_off(id).await;
    }
}
pub(crate) async fn leds_gold_knob(knob: u8, brightness: [u8; 4]) {
    pic::set_gold_knob_indicators(knob, brightness).await;
}

/// PIC UART link speed at power-on (`pic::init` then switches to the fast baud).
const PIC_BAUD: u32 = 31_250;

static PIC_STARTED: AtomicBool = AtomicBool::new(false);

/// Wait for the PIC to finish configuring.
pub(crate) async fn pic_wait_ready() {
    pic::wait_ready().await;
}

/// Ensure the PIC UART is up and the RX pump is running. Idempotent.
pub(crate) fn pic_ensure_started(spawner: Spawner) {
    if PIC_STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    // Runs once (guarded above). `init_pic` binds its handlers before it enables their sources,
    // so it is safe with interrupts already enabled.
    let uart = crate::parts::take("SCIF1 (the PIC link)", |p| p.pic_uart.take());
    let rx = crate::parts::take("the PIC receive DMA channel", |p| p.pic_rx_dma.take());
    let tx = crate::parts::take("the PIC transmit DMA channel", |p| p.pic_tx_dma.take());
    let pins = crate::parts::take("the PIC link's pins", |p| p.pic_pins.take());
    bsp_uart::init_pic(uart, pins, rx, tx, PIC_BAUD);
    // `#[embassy_executor::task]` returns a Result in this Embassy version; the
    // only failure is pool exhaustion, impossible for this single spawn.
    spawner.spawn(pic_pump().unwrap());
}

/// PIC RX pump: configure the PIC, then forward decoded events.
///
/// OLED chip-select echoes go to the waiters in
/// [`oled::send_frame`](deluge_bsp::oled::send_frame); pad and button events go
/// to the input queue.
#[embassy_executor::task]
async fn pic_pump() {
    // Configures debounce/refresh, switches to the fast baud, and signals
    // `pic::wait_ready()`.
    pic::init().await;

    let mut parser = pic::Parser::new();
    loop {
        let byte = pic::read_byte().await;
        let Some(event) = parser.push(byte) else {
            continue;
        };
        match event {
            pic::Event::OledSelected => pic::notify_oled_selected(),
            pic::Event::OledDeselected => pic::notify_oled_deselected(),
            // Pads, buttons, etc. go to the input event queue (dropped there if
            // no `input()` consumer is draining it).
            other => crate::input::route_pic_event(other),
        }
    }
}

pub(crate) fn sync_led_init() -> SyncLedPin {
    let pin = crate::parts::take("the SYNC LED (P6_7)", |p| p.sync_led.take());
    let mut led = rza1_hal::gpio::Flex::new(pin);
    // Keep whatever level the LED's output latch already holds: only the direction changes.
    let level = led.is_set_high().into();
    led.set_as_output(level);
    led
}
pub(crate) fn sync_led_set_high(pin: &mut SyncLedPin) -> Result<(), Infallible> {
    OutputPin::set_high(pin)
}
pub(crate) fn sync_led_set_low(pin: &mut SyncLedPin) -> Result<(), Infallible> {
    OutputPin::set_low(pin)
}
pub(crate) fn sync_led_toggle(pin: &mut SyncLedPin) -> Result<(), Infallible> {
    StatefulOutputPin::toggle(pin)
}
pub(crate) fn sync_led_is_set_high(pin: &mut SyncLedPin) -> Result<bool, Infallible> {
    StatefulOutputPin::is_set_high(pin)
}
pub(crate) fn sync_led_is_set_low(pin: &mut SyncLedPin) -> Result<bool, Infallible> {
    StatefulOutputPin::is_set_low(pin)
}

pub(crate) fn cv_gate_init() {
    ensure_shared_spi();
    // SAFETY: runs once, after the bus is up. Configures GPIO and runs the DAC's ~10 ms
    // linearity init (poll-based delays). Acquire CV/gate before entering a
    // loop that also drives the OLED, so this one-time RSPI0 setup can't race an
    // in-flight OLED transfer (see docs/advanced-guide.md §7).
    let pins = crate::parts::take("the CV chip select and the gates", |p| {
        p.cv_gate_pins.take()
    });
    deluge_bsp::cv_gate::init(pins);
}
pub(crate) async fn cv_set(ch: u8, code: u16) {
    deluge_bsp::cv_gate::cv_set(ch, code).await;
}
pub(crate) fn gate_set(ch: u8, on: bool) {
    deluge_bsp::cv_gate::gate_set(ch, on);
}

/// The gate channel the clock out drives.
static CLOCK_OUT_CH: AtomicU8 = AtomicU8::new(0);

/// Bind the clock out to gate channel `ch` and MTU2 channel 4. Runs once; the timer's
/// interrupts drive the gate, so no task is spawned.
pub(crate) fn clock_out_init(ch: u8, _spawner: Spawner) {
    let timer = crate::parts::take("MTU2 channel 4 (the clock out)", |p| p.clock_timer.take());
    deluge_bsp::clock_out::init(timer);
    CLOCK_OUT_CH.store(ch, Ordering::Relaxed);
}

/// The clock out's gate, for its interrupt handlers to drive.
fn clock_out_gate() -> LevelWriter {
    deluge_bsp::cv_gate::gate_writer(CLOCK_OUT_CH.load(Ordering::Relaxed))
        .expect("the gate outputs are configured before the clock out")
}

/// `period` and `width` as MTU2 channel 4's prescaler and compare values, logging the first
/// period clamp and the first width clamp.
fn clock_out_timing(period: Duration, width: Duration) -> PulseTiming {
    static WARNINGS: ClampWarnings = ClampWarnings::new();
    let hz = deluge_bsp::system::CLOCKS.p0_hz();
    let (timing, clamped) = pulse_timing(
        period,
        width,
        hz,
        rza1_hal::mtu2::prescalers(4),
        u32::from(u16::MAX),
    );
    let warn = WARNINGS.first(clamped);
    if warn.period {
        log::warn!(
            "clock out: period {} us is out of range, running at {} us",
            period.as_micros(),
            timing.period_time(hz).as_micros()
        );
    }
    if warn.width {
        log::warn!(
            "clock out: pulse width {} us is out of range, running at {} us",
            width.as_micros(),
            timing.width_time(hz).as_micros()
        );
    }
    timing
}

// The timing's compare values fit 16 bits: `clock_out_timing` caps them at `u16::MAX`.
pub(crate) fn clock_out_start(period: Duration, width: Duration) {
    let t = clock_out_timing(period, width);
    deluge_bsp::clock_out::start(
        clock_out_gate(),
        Level::Low,
        t.prescaler,
        t.period as u16,
        t.width as u16,
    );
}
pub(crate) fn clock_out_retime(period: Duration, width: Duration) {
    let t = clock_out_timing(period, width);
    deluge_bsp::clock_out::retime(t.prescaler, t.period as u16, t.width as u16);
}
pub(crate) fn clock_out_stop() {
    deluge_bsp::clock_out::stop();
}
pub(crate) fn clock_out_running() -> bool {
    deluge_bsp::clock_out::running()
}
/// Ends a single shot still in flight when dropped, so a cancelled pulse ends low at once, as
/// the soft backend's does.
struct PulseInFlight;

impl Drop for PulseInFlight {
    fn drop(&mut self) {
        deluge_bsp::clock_out::cancel_pulse();
    }
}

/// One pulse of `width`, its end timed by compare B. Dropped before it ends, it ends at once.
pub(crate) async fn clock_out_pulse(width: Duration) {
    // A period of twice the width picks the finest prescaler that holds the width. Clamped here,
    // so only a width out of range is logged.
    let period = width
        .checked_mul(2)
        .unwrap_or(MAX_PERIOD)
        .clamp(MIN_PERIOD, MAX_PERIOD);
    let t = clock_out_timing(period, width);
    deluge_bsp::clock_out::pulse(clock_out_gate(), Level::Low, t.prescaler, t.width as u16);
    let _in_flight = PulseInFlight;
    poll_fn(|cx| {
        deluge_bsp::clock_out::PULSE_DONE.register(cx.waker());
        if deluge_bsp::clock_out::pulse_pending() {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
}

/// MIDI DIN baud rate.
const MIDI_BAUD: u32 = 31_250;

pub(crate) fn midi_init() {
    // Runs once. Binds SCIF0's handlers before it enables their sources, so it is safe at runtime. Received bytes are
    // stamped as they arrive (RXI), so the MIDI receive DMA channel stays with the board's parts.
    let uart = crate::parts::take("SCIF0 (DIN MIDI)", |p| p.midi_uart.take());
    let pins = crate::parts::take("DIN MIDI's pins", |p| p.midi_pins.take());
    static mut RX_BUF: [u8; 256] = [0; 256];
    static mut RX_TICKS: [u64; 256] = [0; 256];
    // SAFETY: runs once (`Deluge::midi` is take-once and owns SCIF0 from here), so the buffers are borrowed once.
    let (buf, ticks) = unsafe {
        (
            &mut *core::ptr::addr_of_mut!(RX_BUF),
            &mut *core::ptr::addr_of_mut!(RX_TICKS),
        )
    };
    deluge_bsp::uart::init_midi_stamped(uart, pins, MIDI_BAUD, buf, ticks);
}

/// The DIN ports' link: SCIF0's stamped receive ring and its transmit FIFO.
pub(crate) type MidiLink = deluge_bsp::midi::DinLink;
pub(crate) const MIDI_LINK: MidiLink = deluge_bsp::midi::DinLink;

/// The USB-MIDI device function's link (`usb-midi`).
#[cfg(feature = "usb-midi")]
pub(crate) type UsbMidiLink = deluge_bsp::midi::DeviceLink;
#[cfg(feature = "usb-midi")]
pub(crate) const USB_MIDI_LINK: UsbMidiLink =
    deluge_bsp::midi::DeviceLink::new(&crate::usb_midi::STATE);
/// The USB-MIDI function's sender: 1,024 frames, 32 a pump, 256 held.
#[cfg(feature = "usb-midi")]
pub(crate) type UsbMidiPort = crate::midi::Port<
    UsbMidiLink,
    deluge_midi::connection::PacketQueue<deluge_midi::connection::UsbFrame>,
    256,
>;
#[cfg(feature = "usb-midi")]
pub(crate) const fn usb_midi_port() -> UsbMidiPort {
    crate::midi::Port::new(USB_MIDI_LINK, deluge_midi::connection::PacketQueue::new())
}

pub(crate) fn clock_in_init() {
    // SAFETY: runs once. Registers the P1_14/IRQ6 handler and enables the
    // GIC line. Registered lazily, after interrupts are enabled, as the
    // encoder IRQs are in `input_start_pump`.
    let pin = crate::parts::take("the trigger-clock input (P1_14)", |p| p.trigger_pin.take());
    unsafe { trigger_clock::irq_init(pin) };
}
pub(crate) async fn clock_in_wait_edge() -> u64 {
    let start = trigger_clock::EDGE_COUNT.load(Ordering::Relaxed);
    poll_fn(|cx| {
        trigger_clock::EDGE_WAKER.register(cx.waker());
        if trigger_clock::EDGE_COUNT.load(Ordering::Relaxed) != start {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    trigger_clock::LAST_EDGE_TICKS.load(Ordering::Relaxed)
}
pub(crate) fn clock_in_count() -> u32 {
    trigger_clock::EDGE_COUNT.load(Ordering::Relaxed)
}
pub(crate) fn clock_in_last_edge() -> Option<Instant> {
    match trigger_clock::LAST_EDGE_TICKS.load(Ordering::Relaxed) {
        0 => None,
        t => Some(Instant::from_ticks(t)),
    }
}

pub(crate) fn jacks_init() {
    // Runs once. The five jack-detect inputs and the speaker-enable output (left disabled).
    let pins = crate::parts::take("the jack detects and the speaker enable", |p| {
        p.jack_pins.take()
    });
    jacks::init(pins);
}
pub(crate) fn jacks_headphone() -> bool {
    jacks::is_inserted(Jack::Headphone)
}
pub(crate) fn jacks_line_in() -> bool {
    jacks::is_inserted(Jack::LineIn)
}
pub(crate) fn jacks_mic() -> bool {
    jacks::is_inserted(Jack::Mic)
}
pub(crate) fn jacks_line_out_left() -> bool {
    jacks::is_inserted(Jack::LineOutL)
}
pub(crate) fn jacks_line_out_right() -> bool {
    jacks::is_inserted(Jack::LineOutR)
}
pub(crate) fn jacks_set_speaker(on: bool) {
    jacks::set_speaker_enable(on);
}

/// The card's FAT volume, over the BSP's async block device.
pub(crate) type SdCard = crate::sd::fat::Volume<deluge_bsp::sd_block::SdBlockDevice>;
/// A file open on it.
pub(crate) type SdFile<'a> = crate::sd::fat::FatFile<'a, deluge_bsp::sd_block::SdBlockDevice>;

/// Bring the card up and mount its FAT volume.
pub(crate) async fn sd_mount() -> Result<SdCard, crate::sd::SdError> {
    use crate::sd::SdError;
    // The slot's hardware comes up once, here unless the app brought it up itself through
    // `deluge::parts`; the card protocol runs on every call.
    if !deluge_bsp::sd::hw_ready() {
        let card = crate::parts::take("SDHI1 (the SD card slot)", |p| p.sd_card.take());
        let tx = crate::parts::take("the SD transmit DMA channel", |p| p.sd_tx_dma.take());
        let rx = crate::parts::take("the SD receive DMA channel", |p| p.sd_rx_dma.take());
        let pins = crate::parts::take("the SD slot's pins", |p| p.sd_pins.take());
        deluge_bsp::sd::init_hw(card, pins, tx, rx);
    }
    deluge_bsp::sd::init().await.map_err(|e| match e {
        deluge_bsp::sd::SdError::NoCard => SdError::NoCard,
        e => {
            log::warn!("sd: the card didn't come up: {e:?}");
            SdError::Failed
        }
    })?;
    crate::sd::fat::Volume::mount(deluge_bsp::sd_block::SdBlockDevice)
        .await
        .map_err(|e| {
            log::warn!("sd: no FAT volume mounted: {e:?}");
            SdError::Failed
        })
}

static INPUT_PUMP_STARTED: AtomicBool = AtomicBool::new(false);

/// Configure the encoder GPIO interrupts and spawn the encoder pump. Idempotent.
///
/// Pads/buttons additionally require the PIC service; [`Deluge::input`] starts
/// that too.
pub(crate) fn input_start_pump(spawner: Spawner) {
    if INPUT_PUMP_STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    // SAFETY: runs once (guarded above). `irq_init` registers each encoder's GIC
    // handler before enabling its source, so it is safe with interrupts enabled.
    let poll_timer = crate::parts::take("MTU2 channel 3 (the encoder poll)", |p| {
        p.encoder_poll_timer.take()
    });
    let pins = crate::parts::take("the encoders' pins", |p| p.encoder_pins.take());
    unsafe { encoder::irq_init(poll_timer, pins) };
    spawner.spawn(encoder_pump().unwrap());
}

/// Wake on encoder IRQ, drain detent deltas, and enqueue [`crate::input::Event::Encoder`].
#[embassy_executor::task]
async fn encoder_pump() {
    let mut acc = [0i8; encoder::NUM_ENCODERS];
    loop {
        // Sleep until an ISR records a non-zero delta on some encoder.
        poll_fn(|cx| {
            encoder::ENCODER_WAKER.register(cx.waker());
            if encoder::ENCODER_DELTAS
                .iter()
                .any(|d| d.load(Ordering::Relaxed) != 0)
            {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;

        for (i, acc_i) in acc.iter_mut().enumerate() {
            let delta = encoder::take_detents(i, acc_i);
            if delta != 0 {
                let _ = crate::input::EVENTS.try_send(crate::input::Event::Encoder {
                    index: i as u8,
                    delta,
                });
            }
        }
    }
}
