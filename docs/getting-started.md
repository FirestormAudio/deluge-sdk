# Getting started with the Deluge SDK

The **Deluge SDK** lets you write apps for the [Synthstrom Deluge] in async Rust.
A single attribute — `#[deluge::app]` — absorbs all of the platform bring-up
(heaps, clocks, interrupts, the async executor, and a panic handler), and a
`Deluge` capability handle hands you the hardware: OLED, pads, buttons, encoders,
LEDs, audio DSP, CV/gate, MIDI, the SD card, and more.

Apps are **ELF binaries that run from RAM**, loaded by the on-device app-loader
either straight over USB (dev mode) or from the `/APPS/` folder on the SD card.
That means:

- **You can't easily brick the device.** An app runs from RAM and leaves the
  bootloaders alone, so a crash or hang is a power cycle away from the boot menu.
- **Iteration is push-to-run.** With **DEV MODE** on, `cargo deluge run` uploads
  the ELF over USB and the loader launches it from RAM — no SD shuffling, no
  probe. (Or copy the ELF to `/APPS/` and reboot.)

<p align="center">
  <img src="dev-loop.svg" alt="Push-to-run dev loop: edit code → cargo deluge run → ELF over USB upload → loader → RAM → app runs → back to edit code." width="440">
</p>

> **Licensing:** the SDK (`deluge`) and core libraries are `MIT OR Apache-2.0`.
> The optional OLED UI toolkit (`deluge-ui-toolkit`) and its fonts are
> `GPL-3.0-or-later`; an app that opts into the toolkit becomes GPL. See the
> [root README](../README.md#licensing).

---

## 1. Prerequisites

This guide assumes your Deluge is already set up to run apps. If it isn't,
install the app-loader first — see the
[App Loader Manual](app-loader.md#installing-the-loader). The checklist you need
here:

- **Rust toolchain** — pinned in [`rust-toolchain.toml`](../rust-toolchain.toml);
  `rustup show` installs it on first run (nightly + the `armv7a-none-eabihf`
  target + `rust-src`).
- **`cargo deluge`** — the host tool that scaffolds, builds, and deploys apps so
  you never touch `-Zbuild-std`, linker flags, or the target triple by hand:
  `cargo install cargo-deluge`.
- **A Deluge running the app-loader** — the on-device menu that launches your
  app ELFs. Flashing it is a one-time step
  ([Installing the loader](app-loader.md#installing-the-loader); see
  [`firmwares/app-loader/README.md`](../firmwares/app-loader/README.md) for its internals).
- **DEV MODE: ON** — required for `cargo deluge run`'s USB upload. On the boot
  menu, select **`SETTINGS`**, then press SELECT on **`DEV MODE: OFF`** to flip it
  to **`DEV MODE: ON`**, and choose **`BACK`** to save (persistent,
  default-off, survives reboots). Without it, deploy to the SD card's `/APPS/`
  instead with `cargo deluge deploy`.

---

## 2. Your first app in 5 minutes

```sh
cargo deluge new myapp
cd myapp
cargo deluge run            # build + upload over USB, launched from RAM (DEV MODE)
```

With **DEV MODE: ON** and the Deluge sitting on its boot menu, `cargo deluge run`
finds the unit's USB serial port, uploads the ELF, and the loader launches it
straight from RAM. The scaffolded app blinks the SYNC LED. Add `--log` to tail
the app's USB log after it starts; pass `--port <path>` if auto-detection picks
the wrong port.

> Prefer the SD card? `cargo deluge deploy --dest /run/media/you/DELUGE` copies
> the ELF to `<dest>/APPS/`; then power-cycle and pick `myapp` from the menu.

`cargo deluge new` works anywhere. The new app depends on `deluge-sdk` from crates.io;
created inside a clone of this repository, it depends on the SDK by path instead, so your
local changes to the SDK apply to it.

It generates a **fully self-contained app crate**:

```
myapp/
├── Cargo.toml            # depends on `deluge` + embassy-time
├── rust-toolchain.toml   # pinned nightly + armv7a-none-eabihf
├── .cargo/config.toml    # target triple, Cortex-A9/NEON flags
├── build.rs              # selects the linker script (the memory layout comes from deluge-bsp)
├── rza1_debug.JLinkScript
├── .vscode/              # rust-analyzer settings, cargo deluge tasks, J-Link debug config
└── src/main.rs           # a working blinky
```

The generated `src/main.rs`:

```rust
// `no_std`/`no_main` only on the device; `cargo deluge sim` builds the same
// source as a normal std binary for the desktop simulator.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
// Required by the Embassy task the `#[deluge::app]` macro generates.
#![feature(impl_trait_in_assoc_type)]

use deluge::prelude::*;
use embassy_time::Timer;

#[deluge::app]
async fn main(dlg: Deluge) {
    // The platform (heaps, clocks, interrupts, executor, panic handler) is
    // already up. Capabilities are taken from the `dlg` handle:
    //   let mut oled = dlg.oled().await;
    //   let input = dlg.input();
    //   let mut pads = dlg.pads().await;
    let mut led = dlg.sync_led();
    loop {
        led.toggle();
        Timer::after_millis(200).await;
    }
}
```

> **No USB upload available?** If the unit isn't in dev mode (or you have no USB
> link), use `cargo deluge deploy --dest <sd-mount>` to copy the ELF to `/APPS/`,
> or enter the Deluge's **DATA TRANSFER** mode (the card mounts as a drive) and
> copy it across by hand, then power-cycle / pick it from the app menu.

---

## 3. Anatomy of an app

### The four inner attributes

Every app crate root needs these:

| Attribute | Why |
|-----------|-----|
| `#![no_std]` | Bare-metal target; there is no `std`. |
| `#![no_main]` | The macro provides the real `extern "C" fn main`. |
| `#![feature(impl_trait_in_assoc_type)]` | Required by the Embassy task the macro expands to. |
| `use deluge::prelude::*;` | Brings in the macro, the `Deluge` handle, all capability types, `controls`, `Color`, `Event`, and the `log` macros. |

The scaffold writes the first two as `#![cfg_attr(target_os = "none", …)]`, so the
same source also builds as a normal host binary for the desktop simulator.

### The entry point

```rust
#[deluge::app]
async fn main(dlg: Deluge) { /* ... */ }
```

The annotated function **must be `async`** and may take **at most one argument**
— the `Deluge` handle. (If you don't need it, write `async fn main()` or
`async fn main(_dlg: Deluge)`.)

The macro ([`crates/deluge-sdk-macros/src/lib.rs`](../crates/deluge-sdk-macros/src/lib.rs))
expands your function into:

- an `#[embassy_executor::task]` wrapping your body,
- an `extern "C" fn main` that runs the SDK runtime, and
- a `#[panic_handler]`.

The runtime startup sequence
([`crates/deluge-sdk/src/lib.rs`](../crates/deluge-sdk/src/lib.rs), `__rt::run`) is:

> logging → heaps + clocks → optional `setup()` (interrupts masked) → enable
> interrupts → start the executor and spawn your `main`.

### The optional `setup` hook

`setup =` is the **only** argument the macro accepts. It names a synchronous
function that runs *after* clocks are up but *before* interrupts are enabled —
the window for peripheral or GIC bring-up that must happen with IRQs masked:

```rust
#[deluge::app(setup = setup)]
async fn main(dlg: Deluge) { /* interrupts on, executor running */ }

fn setup() { /* interrupts masked; register ISRs, configure GIC sources */ }
```

Most apps don't need it.

### Panics are handled for you

If your app panics, the SDK draws `APP PANIC` plus the source `file:line` to the
OLED (best-effort) and strobes the SYNC LED forever — a visible crash indicator
even without a debug probe. You don't write a panic handler.

---

## 4. The `Deluge` handle and the take-once model

Each capability is taken from the `dlg` handle. **Each accessor is take-once: a
second call panics.** Owning the returned handle is what stops two parts of your
app from driving the same hardware — no `unsafe`, no shared globals.

```rust
let mut led = dlg.sync_led();   // OK
let mut led2 = dlg.sync_led();  // panics: "sync_led() called more than once"
```

Some accessors are `async` because they bring up and wait on shared services
(the PIC co-processor, the panel init sequence, the SD card): `oled()`, `leds()`,
`pads()`, and `sd()`. Spawn your own background tasks with `dlg.spawner()`.

---

## 5. Capability tour

Each subsection is drawn from a runnable example under
[`examples/`](../examples/baremetal/) — read the full example for context.

### SYNC LED — [`examples/baremetal/blinky`](../examples/baremetal/blinky)

```rust
let mut led = dlg.sync_led();
led.toggle();           // also: on(), off(), set(bool)
```

`SyncLed` implements the `embedded-hal` `OutputPin`/`StatefulOutputPin` traits.

### OLED display — [`examples/baremetal/oled_hello`](../examples/baremetal/oled_hello)

`dlg.oled().await` brings up the PIC service, runs the panel init, and returns an
`Oled` that is an `embedded-graphics` `DrawTarget` over `BinaryColor` — so the
whole embedded-graphics ecosystem (fonts, shapes) works directly:

```rust
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10},
    pixelcolor::BinaryColor,
    prelude::*,
    text::Text,
};

let mut oled = dlg.oled().await;
let style = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);

oled.clear();
Text::new("hello deluge", Point::new(2, 12), style).draw(&mut oled).ok();
oled.flush().await;
```

For quick text without pulling in embedded-graphics, `Oled` also has a built-in
font: `oled.text(x, y, "BPM 120")`. Note the panel's top rows sit behind the
faceplate — `Oled::VISIBLE_TOP` / `Oled::VISIBLE_HEIGHT` give the visible window.

### Input stream — [`examples/baremetal/input_demo`](../examples/baremetal/input_demo)

`dlg.input()` merges pads, buttons, and encoders into one async event queue:

```rust
let input = dlg.input();
loop {
    match input.next().await {
        Event::Pad { x, y, pressed } => { /* x: 0..18, y: 0..8 */ }
        Event::Button { id, pressed } => { /* id matches controls::button::* */ }
        Event::Encoder { index, delta } => { /* signed detents */ }
        _ => {}
    }
}
```

Use `input.try_next()` for a non-blocking poll. Named control ids live in
`controls::{button, encoder, encoder_button}`.

### RGB pads — [`examples/baremetal/pad_paint`](../examples/baremetal/pad_paint)

```rust
let mut pads = dlg.pads().await;          // 18 × 8 grid (Pads::COLS / Pads::ROWS)
pads.set(x, y, Color::hsv(hue, 255, 200)); // also Color::rgb(r,g,b), Color::scale(f)
pads.flush().await;                        // sends only changed columns
```

`Color` has named constants (`RED`, `GREEN`, `BLACK`, …). `pads.fill(color)` and
`pads.clear()` cover the whole grid; pad coordinates match `Event::Pad`.

### Button LEDs + gold knobs — [`examples/baremetal/button_leds`](../examples/baremetal/button_leds)

```rust
let mut leds = dlg.leds().await;
leds.set(id, pressed).await;          // also on(id)/off(id)/clear(); id 0..36
leds.gold_knob(0, [255; 4]).await;    // knob 0..2, 4 LEDs bottom→top, 0..256
```

### Audio DSP — [`examples/baremetal/audio_passthru`](../examples/baremetal/audio_passthru)

`dlg.audio().process(...)` runs a per-block callback over the codec forever; each
block arrives pre-loaded with line-in and is written back to line-out:

```rust
dlg.audio()
    .process(|block: &mut [StereoFrame]| {
        for f in block {
            f.l *= 0.5;   // samples are f32 in [-1.0, 1.0]
            f.r *= 0.5;
        }
    })
    .await
```

A clean passthrough is `.process(|_| {})`. Acquire `audio()` before your main
loop (its one-time bring-up blocks briefly), and don't also run a USB-audio
stack. For a drift-free, lower-latency clock, enable the **`audio-irq`** feature
(same `process()` API) — see [`examples/baremetal/audio_passthru_irq`](../examples/baremetal/audio_passthru_irq).

### CV / gate and MIDI — [`examples/baremetal/midi_cv`](../examples/baremetal/midi_cv)

```rust
let (mut midi_in, midi_out) = dlg.midi(); // DIN MIDI, as UMP packets
let mut cv = dlg.cv();      // 2 channels (Cv::CHANNELS)
let mut gate = dlg.gate();  // 4 channels (Gate::CHANNELS)

let msg = midi_in.recv().await;     // a whole message, stamped; also try_recv()
midi_out.send(&[msg.ump]).await.ok(); // also try_send(), try_send_at(stamp, …)
cv.set_volts(0, 1.0).await;         // also set(ch, code: u16)
gate.set(0, true);
```

### Clock I/O and jacks — [`examples/baremetal/clock_jacks`](../examples/baremetal/clock_jacks)

```rust
let mut clk_in = dlg.clock_in();
if let Some(dt) = clk_in.tick().await { /* dt = interval since last pulse */ }

let mut clk_out = dlg.clock_out(0);                 // pulses gate channel 0 (gates 0-3)
clk_out.start(ClockOut::period_from_bpm(120.0, 24)); // first edge now, then every period
clk_out.set_period(ClockOut::period_from_bpm(140.0, 24)); // applied at the next boundary
clk_out.stop();                                      // gate low; also happens on drop
// or: clk_out.run(period).await;                    // start, then never return

let mut jacks = dlg.jacks();
if jacks.headphone() { /* ... */ }
jacks.apply_speaker_mute();   // stock policy: amp off when HP/line-out present
```

> `clock_out(ch)` pulses a V-trig gate output — don't also drive that channel
> through `gate()`. The Deluge has gates 0–3; a higher channel panics.

In bare-metal builds the clock's edges come from the MTU2 channel 4 timer, so their timing
doesn't depend on what the executor is doing; native Linux and the simulator use a software
loop. `start` makes the first rising edge at once, and the next one a period later.
`set_period` and `set_pulse_width` take effect at the next period boundary, so a tempo change
never gives a short or doubled pulse. `is_running()` says whether the clock is running.
Dropping the `ClockOut` stops the clock and leaves the gate low; `pulse()` while the clock runs
returns at once, and a cancelled `pulse()` ends low at once. Starting a running clock begins a
new period at once and cuts the current pulse.

A period outside 1 ms–2 s is clamped to that range, and the pulse width is clamped to under the
period. The first period clamp logs one warning at `warn`, and so does the first width clamp,
each giving the value asked for and the value used.

### SD card — [`examples/baremetal/sd_demo`](../examples/baremetal/sd_demo)

`dlg.sd().await` brings the card up, mounts its FAT volume and returns a handle to the
root directory's files (`Err` if there's no card or no FAT volume). Long file names work.
Every call is `async`: it awaits the card, so audio and input keep running during a transfer.

```rust
let mut sd = dlg.sd().await?;          // returns Result<Sd, SdError>
let mut buf = [0u8; 32];
sd.write("CONFIG.TXT", b"hello").await?;     // FatError on failure; Ok = on the card
let n = sd.read("CONFIG.TXT", &mut buf).await?;
```

For a file bigger than a buffer, `open` it and read it a chunk at a time, with `seek` and
`len`. Reading into an `AlignedBuf` whose length is a multiple of 512, from a file position
that is a multiple of 32, goes straight to the card in multi-block transfers, the full-speed
path:

```rust
use deluge::sd::AlignedBuf;
let mut chunk = AlignedBuf([0u8; 32768]);
let mut file = sd.open("sample.raw").await?;
file.seek(64).await?;                  // skip a header (a multiple of 32 keeps full speed)
while file.read(&mut chunk.0).await? > 0 { /* ... */ }
file.close().await?;
```

Let every `Sd` and `File` call finish: don't put one in a `select` or under a timeout. A card
transfer cut off mid-way leaves the card unusable until the next power-up.

### Fixed-point DSP math

For DSP in audio callbacks, `deluge::fixed` re-exports the `fixedpoint` crate
(type-safe `Q31`/`Q16`/… arithmetic that maps onto the Cortex-A9's hardware DSP
instructions).

---

## 6. OLED UI toolkit (optional, GPL)

For richer screens, the **`deluge-ui-toolkit`** crate provides immediate-mode
menus: a vertical `Menu` (settings form) and a horizontal `HMenu` (parameter
columns / performance view). See [`examples/baremetal/oled_menu`](../examples/baremetal/oled_menu)
and [`examples/baremetal/oled_hmenu`](../examples/baremetal/oled_hmenu).

The toolkit needs a global allocator, so an app that uses it must:

- enable the `deluge` crate's **`alloc`** feature (registers the on-chip SRAM
  heap), and
- build with `-Zbuild-std=core,alloc` (`cargo deluge build` and the in-repo
  `cargo build-fw` alias both do).

Remember this makes your app **GPL-3.0** (see [Licensing](../README.md#licensing)).

---

## 7. Debugging & logging

Use the `log` macros (`info!`, `warn!`, `error!`, `debug!`, from the prelude), or
`dlog`'s typed sites (`dlog::info!("channel", "n={}", n)`), which write only their
arguments and are formatted on the host. Both write the event stream, which needs a way out, chosen by feature flag.

- **`usb-log` (recommended, no probe)** — the event stream over a USB CDC serial
  port. Build with the feature (the scaffold has one: `--features usb-log`), plug in
  USB, and run `cargo deluge log` to decode it against the app's ELF. See
  [`examples/baremetal/usb_log`](../examples/baremetal/usb_log).
- **`events` (J-Link / probe)** — the event stream: `log` calls and `dlog` sites
  as frames on SEGGER RTT, which `deluge-events` decodes against the app's ELF;
  reserves SRAM only when enabled. See
  [`examples/baremetal/events_demo`](../examples/baremetal/events_demo) and the
  [root README's Debugging section](../README.md#debugging) for J-Link and
  probe-rs details.
- **Panics** show `APP PANIC` + `file:line` on the OLED and strobe the SYNC LED
  (always on, no setup).

---

## 8. Feature-flag reference (`deluge` crate)

All features are **off by default**.

| Feature | Effect | Build implication |
|---------|--------|-------------------|
| `usb-log` | The event stream (`events`) over a USB CDC serial port as well (no probe). | Turns on `events`; the app's build script links the stream's sections (the scaffold's does). |
| `events` | The event stream: `log` calls and `dlog` sites as frames on RTT, over a debug probe. | Reserves SRAM (`deluge-bsp`'s `memory_rtt.x`); the app's `build.rs` links `deluge_events.x` (the scaffold's does). |
| `rtt` | The RTT control block alone: the HAL's fault reports and a panic's message, as text on up 1; `events` turns it on. | Reserves SRAM, as `events`. |
| `floor-trace` … `floor-off` | The compile-time floor of `dlog` sites and `log` calls (default debug). | `floor-trace` adds interrupt and task tracks. |
| `audio-irq` | Drift-free, DMA-clocked audio (same `process()` API). | — |
| `alloc` | Register the on-chip SRAM heap as the global allocator (needed by the GPL UI toolkit). | Needs `-Zbuild-std=core,alloc` (`cargo deluge build` and `cargo build-fw` already pass it). |
| `usb-serial` | Take USB0 as your own CDC-ACM serial device via `Deluge::usb_serial`. | Device-only; can't be combined with `usb-log` at runtime. |
| `sim` | Desktop-simulator backend (see [the simulator guide](simulator.md)). | Host builds only. |
| `linux` | Run on the Deluge's Linux userland through `libdeluge`. | Built with `cargo deluge linux`. |

Enable them on the `deluge` dependency, e.g. `deluge = { ..., features = ["sim"] }`,
or via your app's own feature that forwards to `deluge/<feature>` (the scaffold
already wires up `events` and `usb-log` this way, which `events` needs: its build script
links the stream's sections when the app's `events` feature is on).

---

## 9. Building & deploying (reference)

| Command | What it does |
|---------|--------------|
| `cargo deluge new <name>` | Scaffold a new app crate. |
| `cargo deluge build [--release]` | Build the current app crate → ELF. |
| `cargo deluge run [--release] [--port <p>] [--log]` | Build, then upload the ELF over USB and launch it from RAM (requires **DEV MODE: ON** on the unit). `--port` overrides port auto-detection; `--log` tails the app's USB log after launch. |
| `cargo deluge deploy [--release] --dest <sd-mount>` | Build, then copy the ELF to `<sd-mount>/APPS/<name>.elf` (omit `--dest` to print how to deploy by hand). |
| `cargo deluge log [--port <p>] [--elf <path>]` | Decode a running app's event stream from its USB serial port (`usb-log` feature). |
| `cargo deluge sim [--release] [--headless …]` | Build for the host and run the app in the [desktop simulator](simulator.md). |
| `cargo deluge linux [opts]` | Build for the Deluge's Linux userland and pack a bootable image (needs `DELUGE_BASE` set to an unpacked bundle; see `cargo deluge help`). |
| `cargo deluge debug [--release] [-- <args>]` | Build, then `probe-rs run` over J-Link (chip preset to `R7S721020`). Needs the `trace-a9` probe-rs fork. |
| `cargo deluge trace [--release] [--flow] [--duration-ms N] [-- <args>]` | Build, then `probe-rs read-trace` (Cortex-A9 PTM trace). `--flow` for the compact execution-flow view, else decoded packets. |

The ELF lands in `target/armv7a-none-eabihf/{debug,release}/<name>`. The
scaffold's `.cargo/config.toml` selects the target and CPU flags; `cargo deluge
build` adds the `-Zbuild-std` flags the bare-metal target needs.

**In-repo examples** build through the workspace aliases instead:

```sh
cargo build-fw -p blinky        # debug ELF for one example
./tools/build-examples.sh       # compile-prove all examples
```

---

## 10. Troubleshooting

App and runtime issues are below; for loader problems (no boot menu, app
missing from the menu) see the [App Loader Manual](app-loader.md#recovery).

- **Panic: `… called more than once`** — a capability accessor was taken twice;
  acquire each handle once and pass it around.
- **`run` can't find the Deluge** — make sure **DEV MODE: ON** and the unit is
  sitting on its boot menu (its USB listener only runs there); pass `--port <p>`
  to override auto-detection, or fall back to `--dest <sd-mount>` / DATA TRANSFER.
- **`cargo deluge debug`/`trace` say `probe-rs not found`** — install the
  `trace-a9` fork (the command prints the two-line install).
- **UI toolkit won't link / allocation errors** — enable the `alloc` feature and
  build with `-Zbuild-std=core,alloc` (`cargo deluge build` does this).
- **No log output** — turn on the event stream (`usb-log`, or `events` with a probe);
  without it the `log` macros are no-ops.
- **Audio glitches / `audio()` blocks at startup** — acquire `audio()` (and
  `cv()`) before entering your main loop; their one-time bring-up reconfigures
  shared hardware.

---

## 11. Where to go next

- **Examples** — every capability has a runnable example:

  | Example | Shows |
  |---------|-------|
  | [`blinky`](../examples/baremetal/blinky) | Minimal app; SYNC LED |
  | [`oled_hello`](../examples/baremetal/oled_hello) | OLED text via embedded-graphics |
  | [`input_demo`](../examples/baremetal/input_demo) | Unified pad/button/encoder stream |
  | [`pad_paint`](../examples/baremetal/pad_paint) | RGB pads + input |
  | [`button_leds`](../examples/baremetal/button_leds) | Indicator LEDs + gold knobs |
  | [`audio_passthru`](../examples/baremetal/audio_passthru) / [`audio_passthru_irq`](../examples/baremetal/audio_passthru_irq) | Per-block audio DSP (poll / DMA-IRQ) |
  | [`midi_cv`](../examples/baremetal/midi_cv) | MIDI → CV/gate |
  | [`clock_jacks`](../examples/baremetal/clock_jacks) | Clock I/O + jack detection |
  | [`sd_demo`](../examples/baremetal/sd_demo) | SD-card read/write |
  | [`oled_menu`](../examples/baremetal/oled_menu) / [`oled_hmenu`](../examples/baremetal/oled_hmenu) | OLED UI toolkit menus (GPL, `alloc`) |
  | [`usb_log`](../examples/baremetal/usb_log) | The event stream over USB CDC, no probe |

- **Going deeper** — the [Advanced developer guide](advanced-guide.md) covers
  Embassy tasks, interrupts/GIC, SDRAM allocation, dropping to the HAL/BSP, audio
  internals, and the Cortex-A9 probe-rs trace/PMU tooling.
- **No hardware?** — the [desktop simulator](simulator.md) runs the same app on
  your computer.
- **Lower layers** — the board support package
  ([`crates/deluge-bsp`](../crates/deluge-bsp/README.md)) and HAL
  ([`rza1/rza1-hal`](../rza1/rza1-hal/README.md)), for advanced use: add
  them as dependencies alongside `deluge` (it doesn't re-export them).
- **API reference** — [rustdoc for every public crate](https://firestormaudio.github.io/deluge-sdk/).
- **Questions** — the [FAQ](faq.md).
- **Repository overview** — the [root README](../README.md).

[Synthstrom Deluge]: https://synthstrom.com/product/deluge/
