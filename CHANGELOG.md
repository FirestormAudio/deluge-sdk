# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Until 1.0, minor releases may contain
breaking changes.

## [Unreleased]

### Changed

- Breaking: `deluge-events --channels` and `cargo deluge view` list an image's channels by their name records; an
  image built without them lists its channels as `(unnamed)`. The view refuses a level for a hash two channels share.
- Breaking: `deluge`'s `usb-log` feature carries the event stream: its CDC-ACM port sends frames (whole ones, while
  the host holds DTR) and takes level commands, and `cargo deluge log` decodes them against the app's ELF. It no
  longer writes text.
- An SDK app's events ring is `deluge_events_emit::rtt::JLINK_EVENTS_MAX` (8 KiB), the most a J-Link reads without
  tearing a frame.
- A level command's `CHANNEL-LEVEL` answer is sent whatever the `rust` channel's level, and again while a full ring
  refuses it.
- `deluge-events` names tasks and executors from the ELF's symbol table, and backtrace functions from it when DWARF
  or `llvm-symbolizer` is missing (or DWARF leaves one unnamed), so an image without DWARF decodes the same way; DWARF
  still names inlined frames and gives files and lines. A frame without them has no `file` or `line` in JSON. A drop ends the tasks running, as it ends other spans.

- Breaking: `deluge`'s `rtt` feature no longer logs text: the RTT block is `deluge-events-emit`'s, and `events`
  (which turns `rtt` on) writes `log` calls as event frames, which `deluge-events` decodes against the ELF. An app
  with `events` links `deluge_events.x` and passes `--build-id=sha1` (`cargo deluge new`'s `build.rs` does); the
  scaffold and the examples name the feature `events`.
- Breaking: `Deluge::midi()` gives a connection's two halves, `(midi::MidiIn, midi::MidiOut)`: messages in
  as stamped UMP packets, UMP packets out, on the device, the simulator and linux. `Midi` and its byte
  `send`/`recv` are gone. The device receives MIDI on RXI with arrival ticks, so the MIDI receive DMA channel
  stays in `deluge::parts`.
- Breaking: the controller and demo firmwares run their USB-MIDI function on `usb_classes::midi` (one port,
  "Deluge") instead of embassy-usb's `MidiClass`, and bridge DIN and USB in messages: running status and
  SysEx follow the wire codecs, and a message sent while a SysEx is going out waits for its end.
- DAPP images are v2: a header and up to eight segments, each Raw or deflated, run in SDRAM or SRAM,
  each with a stored and a run CRC. The app-loader places every segment of a flash-slot image
  before it branches, checking both CRCs of each. USB UPDATE writes a DAPP image to the slot after
  checking it whole (the header and every stored CRC); it does not place it. SD `/APPS/` and dev
  upload ELFs are loaded segment by segment and have no run CRC. DAPP v1 is no longer read or
  written.
- `cargo deluge uf2` writes v2: every loadable segment of an ELF, SDRAM included. A 1.x `.bin` is
  packed as one raw SRAM segment of kind Legacy.
- A refused flash app returns to the menu with its code.
- `cargo-deluge`'s USB commands are behind its default `serial` feature.
- The loader's payload sits at its slot + `0x2000` (was `0x1000`), because the v2 validator did not
  fit the shim's old region.

### Added

- Channels name themselves: `dlog::channel!` writes a name record (`[len u8][name]`) into `.deluge.channel_names`,
  never loaded (`deluge_events.x` places it), and `deluge_events::channel::channel_names` reads them.
- `cargo deluge view`: uploads a build over USB or J-Link (or attaches to the running one), reads its event stream
  from the MIDI sysex debug cable, the SDK's CDC log port, RTT through a J-Link GDB server it starts or one you run,
  or a `.dcap` capture, records every session as a `.dcap`, and serves it to the debug view on localhost: a keyed
  WebSocket of decoded batches, tracks, sites, channels and faults (with the ring a fault left, read from the halted
  core), level changes, range queries, marks, and Perfetto and JSON lines exports. `--headless` prints the messages
  and takes requests on stdin. Behind the default `view` feature. It opens the page in the default browser unless
  `--no-open`: one self-contained page built into the command (its sources in `tools/deluge-view`), with a timeline
  of the tiers', interrupts' and tasks' spans, counters and marks, a log linked to it by one cursor, a filter bar
  with a query language, a fault banner with the symbolized backtrace, and a drawer of channel levels and in-view
  stats.
- The Deluge event stream, MIT OR Apache-2.0: `deluge-events` (its wire format, `no_std`: frames, reserved sites,
  and the site, channel and stat records), `deluge-events-decode` (decoding and rendering, with a C ABI for C and
  C++ hosts), `deluge-events-emit` (the device's writer: an RTT block it owns, drains, channel levels, interrupt
  and task tracks, stats, a `log` backend, a C ABI), `dlog` (typed call sites that write only their arguments),
  and `deluge-events-tool` (the `deluge-events` decoder, from a capture to text, JSON or a Perfetto trace).
- `deluge`'s `events` feature: the app's `log` calls and `dlog` sites as frames on RTT, with a heartbeat each second
  and the host's level commands; `floor-trace` … `floor-off` set the compile-time floor, and `floor-trace` adds a
  track per interrupt and the executor's task frames. `examples/baremetal/events_demo` shows it.
- `rza1-rt`: the fault dumps write the RTT up buffer `_rza1_rt_fault_up` names (0 unless the image's linker script
  sets it), so an image whose up 0 carries something other than text keeps its fault reports readable.
- `deluge-midi`: DIN and USB-MIDI 1.0 codecs to stamped Universal MIDI Packets and back, with their
  conformance and UMP vectors and fuzz targets. Imported from DelugeFirmware `src/midi/wire` at
  6439a9d94e, relicensed MIT OR Apache-2.0 by its author.
- `deluge_midi::connection`: a transport as a `Link` (its frames, codecs and the identity of its current
  connection), and the two halves over it. `Receiver` decodes frames into stamped UMP. `Sender` is the link's
  only encoder: each batch (one message or one SysEx) is encoded at once into one ordered queue, whole or not
  at all, and `pump` hands it to the link as its stamps fall due; a message written while its SysEx is open
  waits for the end, real-time messages never wait, and a quarter of the holding queue is kept for
  note-offs. Either half starts afresh when the link's identity changes. DelugeFirmware's timed-output rules,
  moved here with their tests. `Sender::sysex_open` and `end_sysex`, and `Thru`, which says when a stream
  passed through broke a SysEx off, so a thru ends it rather than holding what follows behind it for good.
  `kind::UTILITY`.
- `deluge_bsp::midi`: the DIN ports (`din()`) and the USB-MIDI device function (`device(state)`) as
  connections; `deluge_bsp::usb::host::connection(id)` for a hosted device, `next_device_event` to await its
  comings and goings. `rza1-hal`: `UartRx::wait_readable`, `UartTx::wait_free`.
- `usb_classes::midi::MidiState::session()`: the host's session (a nonzero number), started by a
  configuration and ended by a deconfigure, a bus reset or a pulled cable, which also empty the queues;
  `alternate_epoch()`, bumped at each alternate switch, which also empties them. UMP received on the MIDI 2.0
  alternate carry their transfer's tick, as packets do, and a transfer of more than the queue holds waits for
  room (it dropped the rest).
- `deluge-sdk`: `usb-midi` (`Deluge::usb_midi`, the Deluge as a USB-MIDI device; under `cargo deluge sim` the
  "Deluge Sim USB In"/"Deluge Sim USB Out" ports) and `usb-midi-host` (`Deluge::usb_midi_host`, hosted
  USB-MIDI devices as connections; on linux, `Deluge::usb_midi` is a pair with no connection).
  `deluge::UsbIdentity`.
- The app-loader holds in its menu for a debug probe and launches what the probe wrote
  (`deluge_image::probe`); the loader reads and writes the probe mailbox only through its uncached
  mirror.
- `hw-tests/place-probe`.
- `hw-tests/slot-writer`: a debug probe loads it into RAM to install a `.uf2` (a loader or an app)
  with `USB UPDATE`'s checks and the loader's own flash stores, and reads the outcome from RTT and a
  result block in retention RAM; it can reset through the watchdog.
- `hw-tests/settings-writer`: a debug probe loads it into RAM to turn the loader's dev mode on or
  off, or to write back a backed-up settings record or a blank sector, through the loader's own
  settings write (`deluge_loader::settings`, which the app-loader's `SETTINGS` screen now calls).
- `deluge_loader::store`: every flash store write goes through one guard that refuses anything
  starting below boot slot A or reaching outside the boot slots and the app slot.
- The app-loader's `USB UPDATE`: the unit shows a drive to drop a `.uf2` onto. An app goes into
  the flash app slot and the unit restarts; a loader goes into the inactive boot slot through the
  A/B self-update. Nothing is written until the whole file has arrived and validated; a file for
  another board, a damaged or a too-large one is refused with flash untouched.
  `cargo deluge uf2` packs an ELF, a Community `.bin` or a `LOADER.SLT`.
- `deluge_image::uf2` (UF2 blocks and the Deluge's family IDs), `deluge_loader::uf2` (the
  assembler, validation and the fake FAT16 volume), `rza1_hal::wdt::Watchdog::reset_now`.
- `deluge_bsp::audio::tx_block_signal()`: waits for the transmit ring's next 128-frame block to
  complete, as `rx_block_signal()` does for the receive ring, so a firmware can render one block
  each time the codec starts the next.
- `rza1_hal::spibsc::FlashMap::erase_sector_interruptible` and `program_interruptible`: the same
  manual-mode erase and program with interrupts left enabled, for a firmware that runs nothing
  from the flash. The masked forms hold interrupts off for a whole 64 KB block erase (about a
  quarter of a second), which stops a firmware's audio; the caller of these promises that nothing
  which can run meanwhile reads or executes from the flash window.
- `deluge_bsp::encoder` keeps each decoded run of edges with the time it was decoded:
  `take_timed_edges` hands them out oldest first, so a consumer that runs late can still accelerate on
  how fast the knob turned. `record_edges` records a run (the interrupts use it, and so can a simulator
  or a harness), and `take_edges` is the untimed take. `ENCODER_DELTAS` and `take_detents` are
  unchanged for their callers.
- USB MIDI device: the function serves a list of named ports (`usb_classes::midi::MidiPort`,
  1 to `MAX_PORTS` = 16), each an embedded IN and OUT jack pair on its own cable in MIDI 1.0 and a
  bidirectional Group Terminal Block in MIDI 2.0, named by one string descriptor. A name must fit
  the control buffer embassy-usb serves it from ((length - 3) / 2 UTF-16 units, 30 in a 64-byte
  buffer) and is refused at build otherwise. With more than one port the byte API serves port 0
  only (input on other cables is dropped, output goes on cable 0); the packet API serves them all.
- USB host MIDI: hosted devices by identity. `try_next_device_event()` reports each device as it
  is `Attached` and `Detached` (`Lost` when the queue of 16 overflowed: `attached()` then gives the
  devices there are). `device(id)` gives a `MidiDevice` whose `try_send`, `free` and `try_recv`
  report `Gone` once the device has left, even after another device takes its USB address; each
  device has its own receive queue of 128 packets, each stamped with the low 32 bits of the
  Embassy tick its transfer's read completed at. `info(id)` gives its `MidiDeviceInfo` (vendor and
  product IDs, the product or manufacturer string, the MIDIStreaming interface's cable counts and
  per-cable jack names), from `usb_classes::host::midi::MidiCables` and the new
  `usb_classes::host::strings` reader (string requests time out after 200 ms).
  `try_next_notice()` hands out `HostNotice`s (a device connected, a hub attached, a device not
  recognised, too many MIDI devices), one per attach.
- `deluge_bsp::usb::host::SupervisorStop` controls a run of `usb_host_supervisor`: `request` stops
  it before its first connection (`StopOutcome::Stopped`, or `HostKept` once a device connected),
  `shut_down` at any time (every device's task ends as if unplugged, then the controller stops),
  and once `ended` resolves the supervisor may be spawned again.

### Changed

- The Deluge's flash app slot holds a DAPP image (`deluge_image::app`): store-to-flash writes
  one, and `BOOT FLASH` checks its CRC before launching. An image stored by an earlier loader
  stops showing as `BOOT FLASH` until it's stored again.
- OLED drawing is faster. `deluge_bsp::oled::FrameBuffer` gains `fill_rect`, which writes a byte
  (eight rows) at a time, and `blit_columns`; its `embedded-graphics` `fill_solid` and `clear` use
  the byte-wide fill and `fill_contiguous` clips once instead of per pixel, and `deluge::Oled`
  forwards to them. The built-in 5×7 text draws a glyph as five column blits instead of 35 pixel
  writes.
- Breaking: every USB MIDI function builder takes `ports: &'static [MidiPort]`. External jacks
  are gone (they make no host port), and the bulk endpoints' MS_GENERAL descriptors list the
  embedded jacks USB MIDI 1.0 6.2.2 asks for (the OUT endpoint named the OUT jack before).
- Breaking: `usb_host_supervisor` takes a `&'static SupervisorStop`.
- Breaking: hosted MIDI devices are reached through `device(id)` (above). `MidiHandle`,
  `midi_handle`, `try_recv_midi`, `recv_midi` and the merged receive queue are gone, and `DeviceId`
  no longer exposes its address or generation.
- `rza1-hal`'s USB host control transfers are cancel-safe: dropped part-way, they cancel a pending
  SETUP, halt the DCP at NAK and forget the caller's buffer.

### Fixed

- `rza1-hal`: a transmitter without a DMA channel waiting for FIFO room (`UartTx::write`, `wait_free`)
  waits for the FIFO to drain to its trigger level. It read TDFE alone, which is set from reset until
  software clears it, so the wait was ready at once with the FIFO full and the writer kept the executor.
- The blocking PIC sends the panic and freeze screens use wait first for the async writer's DMA
  transfer to finish. They wrote straight into the transmit FIFO, so a panic or freeze that landed
  while a pad-colour or scroll command was going out put an OLED select or DC change inside it,
  where the PIC read it as a colour byte and one of the command's own bytes as a command.
  `rza1_hal::uart::UartTx::try_flush_blocking` and `deluge_bsp::uart::try_flush_pic_blocking` wait,
  polling and bounded, for the transmit DMA and the shift register to finish.
- USB mass storage of the SD card (`DATA TRANSFER`, `msc-firmware`): a card pulled or swapped
  while a computer is attached is re-identified. `deluge_bsp::usb::sd_block::SdBlock` forgets the
  old card on a card-detect edge, on a ready card that's no longer in the slot, or on a failed
  transfer (`deluge_bsp::sd::forget_stale_card`), so the next TEST UNIT READY brings the new card
  up. It used to keep addressing the old card, every read a medium error until BACK.
- `deluge-flash-protect`: a write that sets SR1 on its own re-sends SR2 with the QE bit that was
  read, so a part that clears SR2 on a one-byte `01h` keeps its QE; the read-back now checks QE
  too, so a write that loses it isn't reported as written.
- `flash-protect` loader: an app could unprotect the bootloader region. The `SSB UPDATE: ARM`
  request was saved in the settings sector, which sits outside the protected region, so an app
  could set it and the next power-on cleared the protection. `SETTINGS` → `SSB UPDATE` now
  clears the protection at once, from the menu, and nothing is saved.
  `deluge_image::settings::Settings` loses `ssb_write_enable`; flag bit 1 is ignored.
- The loader's settings write checks the record it programmed byte for byte. It compared the
  decoded settings, so a store of the defaults whose program did not take read the blank sector
  back as the defaults and was reported as stored.
- USB host: a device the bus reports gone leaves the registry at once and its task ends, so a
  sink-only device's task no longer outlives it; a new device's queues start empty, so nothing
  queued for or received from the address's last device reaches it or its reader.

### Removed

- `deluge_bsp::midi_stream` (`DinParser`, `payload_len`): `deluge-midi`'s codecs replace it.
- The `usb_classes::midi` byte API (`try_recv_from_host`, `try_send_to_host_byte`, `tx_free`, `tx_pending`
  and their `MidiState` methods), `use_packets`, `packets_enabled` and `connected()`: packets are the only
  MIDI 1.0 mode, and `session()` tells a host's session.

## [0.2.0] - 2026-11-09

The app-loader is rebuilt on deluge-sdk, and can run from the boot slots behind stage-0 as well as
from the stock bootloader.

### Added

- The app-loader can run from a boot slot behind stage-0 as well as from the stock bootloader: one
  binary for both. In a slot it confirms the slot it booted from, and offers `UPDATE LOADER` for a
  `/BOOT/LOADER.SLT` on the card, written into the other slot. Boot-region protection (provision
  on first boot, lock-down before an app) is behind the `flash-protect` feature, off by default.
- stage-0 boots slot B too: it picks the newest valid slot, tries a pending one, and rolls back
  to the other when the watchdog ended its last boot.
- `firmwares/loader-shim`: the slot image's shim, position-independent, so one `LOADER.SLT` fits
  either slot. `tools/loader-image.sh` builds `LOADER.SLT` and a stage-0 install image, and checks
  both.
- `deluge-loader`: the app-loader's logic, host-tested: the boot and protection sequence, the
  menu and auto-boot decision, app staging and self-update.
- `rza1_hal::wdt`: the watchdog (its clock select, up to 125 ms), and `spibsc::set_fast_read`
  (the SPI flash's 0Bh fast read at a given bit rate). `deluge_bsp::flash::set_stock_read_mode`
  puts the flash's reads back on the stock bootloader's timing.
- `deluge_bsp::flash::protect::reload`, `lift_volatile` and `restore_volatile`.
- `deluge_image::app`: a header for a flat image a loader copies into RAM and
  runs (`encode_app_header`, `validate_app`), and `mkslot app`, which flattens an ELF's
  `PT_LOAD` segments under it.
- `deluge_image::slot::decode_boot_info` reads back the word `boot_info` writes (refusing
  anything else), and `plan_update` picks a self-update's slot (the one not running) and sequence.
- `deluge::Sd::list` and `Sd::open_in`: list a root-level directory, and open a file in one
  (both names single, no paths), on the device and in the simulator.

### Changed

- **Breaking:** the Deluge's boot-slot layout is `deluge_image::slot::DELUGE`.
- `deluge::Deluge::sd` can be called again once the `Sd` it returned is dropped, and after a
  mount that failed: one `Sd` at a time instead of one per boot.

## [0.1.1] - 2026-11-08

### Fixed

- The app-loader boots from the stock Deluge bootloader again. In 0.1.0 it was linked at
  `0x20020000`, where the stock bootloader runs while it copies the image into SRAM: the copy
  overwrote its own loop about 11 KB in, and the half-copied app-loader died with a data abort
  at every power-on. It now builds with deluge-bsp's `zero-init-below-image`, which starts the
  image above the bootloader (about `0x2004A000`, as before 0.1.0), and its link fails if
  `_start` is ever below `0x20040000`.

- `usb_classes::midi`: the MIDI 2.0 alternate setting works on Linux. The Group Terminal Block
  descriptors now answer the standard `GET_DESCRIPTOR` (0x26 << 8 | alternate) the USB MIDI 2.0
  spec defines, instead of a class request no host sends, so Linux no longer gives up with
  "Failed to parse GTB"; and the block declares MIDI 2.0 (`bMIDIProtocol` 0x11), not MIDI 1.0
  with timestamps (0x02).
- The black encoders (the four with detents) start counting from the detent's resting state
  instead of the pins as read at boot. A boot read that caught contact bounce put every click
  out of step until the next reboot, and the first click after each reversal did nothing. The
  gold encoders still start at the pins as read.

### Added

- `deluge-image::slot`: the boot-slot layout (`SlotLayout`; the Deluge's is a constant) and the variant
  codes a stage-0 accepts are parameters (`parse_with`, `validate_with`, `encode_header_with`); the
  Deluge's are unchanged. `select` picks the
  slot to boot from both slots and the watchdog flag: the newest valid, a pending one tried, rolled
  back to the other if the watchdog killed its last boot, or tried again when it is the only one.
  `mkslot` takes `--variant-code`, `--slot-len`, `--slot-b`, the slot offsets and `--corrupt-body-b`.
- `deluge-flash-protect`: the status-register protection core (`recipe`, `plan`, `apply`, `SrBus`)
  moved out of `deluge-bsp` into a chip-neutral crate, which `deluge_bsp::flash::protect`
  re-exports. It adds the AT25QF641B (8 MB, bottom 1 MB), `protected_range_for` any capacity, and
  `lift_volatile`/`restore_volatile`: open a protected region for one program through the
  volatile status register, leaving the non-volatile protection alone (a failed write is undone
  by a software reset).
- `rza1-rt`'s `zero-init-below-image` feature (passed through by `deluge-bsp`) places `.bss`
  and the MMU translation table below the vector table instead of after the image, for an app
  whose heap starts at the image's end and reclaims its boot-only tail. The default layout is
  unchanged, and `link.x` now refuses a `__sram_heap_base` that lies below the zero-init data.
- `usb_classes::midi` and `usb_classes::midi_packets` can run more than one USB-MIDI device:
  `MidiState` and `PacketQueues` hold a device's queues and flags (one `static` each per device),
  with `build_with`, the `run_*_with` endpoint tasks and `MidiState::end_session` for a session
  dropped without a bus reset. The free functions, `build` and `run_*` keep working, on
  `DEFAULT_STATE`.
- `ClockOut::start`, `set_period`, `stop` and `is_running`. `set_period` and `set_pulse_width`
  take effect at the next period boundary, so a tempo change never gives a short or doubled
  pulse. Periods are clamped to 1 ms–2 s and the pulse width to under the period; the first
  clamp of each is logged at `warn`.

### Changed

- `deluge_bsp::flash::protect`'s `WriteMethod`, `SrBus`, `Goal`, `plan` and the rest come from
  the new `deluge-flash-protect` crate. `WriteMethod` is now that crate's type, not
  `rza1_hal::spibsc::WriteMethod`: an outside `SrBus` implementation converts with
  `protect::hal_method` when it calls the HAL.
- In bare-metal builds `ClockOut`'s edges come from the MTU2 channel 4 timer, so its timing no
  longer depends on the executor; native Linux and the simulator use a software loop.
  Dropping a `ClockOut` stops the clock and leaves the gate low, and `pulse()` while the clock
  runs returns at once.
- `Deluge::clock_out(ch)` panics up front for a gate channel of 4 or more; the Deluge has
  gates 0–3.
- The `clock_jacks` example free-runs a 24 ppqn clock and switches its tempo on PLAY. Its clock
  in no longer echoes to the clock out: it only toggles the SYNC LED and shows its BPM.

## [0.1.0] - 2026-11-05

The first developer preview of the Deluge SDK. The API is not stable yet: until 1.0, a minor
release may contain breaking changes.

The RZ/A1 chip crates and `deluge-embedded-fatfs` are released as 0.2.0, and
`deluge-block-device-adapters` as 0.3.0: earlier versions briefly published under those names
had a different API and were yanked.

### Added

- **The SDK** (`deluge-sdk`, imported as `deluge`): write apps for the OLED Deluge in async Rust.
  `#[deluge::app]` brings up heaps, clocks, interrupts, the Embassy executor and a panic handler;
  the `Deluge` capability handle gives each peripheral to one owner: OLED, pads, buttons,
  encoders, LEDs, stereo audio, CV/gate, clock in/out, DIN MIDI, jack detection, the SD card
  (async FAT, streaming files with seek) and the SYNC LED. Optional features route `log` to RTT
  or a USB serial port, register the SRAM heap, drive audio from the DMA interrupt, and select
  the simulator or Linux backend.
- **`cargo deluge`**: `new`, `build`, `run` (upload over USB and launch from RAM), `deploy` (copy
  to the SD card's `/APPS/`), `log`, `sim`, `linux`, `debug` and `trace`.
- **The app-loader**: a second-stage bootloader with a boot menu, USB dev-mode upload, SD
  `/APPS/` loading, storing an app to flash, and a recovery boot. Optional bootloader write
  protection (`flash-protect`, off by default) locks the bootloader region at app hand-off.
- **Board support** (`deluge-bsp`): the PIC front panel, SSD1309 OLED, codec and SSI audio, the
  MAX5136 CV DAC (`max5136`), SD card (with High-Speed mode where the card supports it), SPI
  flash identification and write protection, the SRAM and SDRAM heaps, USB device classes, and
  USB host with hubs.
- **USB** (`deluge-usb-classes`, imported as `usb_classes`): UAC2 audio, USB-MIDI (including raw packet mode), mass storage
  (Bulk-Only Transport) device classes; host-side USB-MIDI and UAC2 audio; and
  Elektron Overbridge 2 host and device classes.
- **RZ/A1 chip crates** (`rza1-pac`, `rza1-rt`, `rza1-rt-macros`, `rza1-hal`): a peripheral
  access crate generated from the vendor SVD for the RZ/A1L and RZ/A1H, a runtime with
  `#[entry]`, `#[irq]` and `#[fault]`, and an Embassy HAL including the SD card protocol. They
  form their own workspace under `rza1/` with no dependency on any `deluge-*` crate.
- **Async FAT** (`deluge-embedded-fatfs`, `deluge-block-device-adapters`): forks of MabezDev's
  `embedded-fatfs` and `block-device-adapters` with upstream fixes applied.
- **DSP and UI libraries**: `deluge-fixedpoint` and `arm-dsp` (`MIT OR Apache-2.0`);
  `deluge-ui-toolkit`, `deluge-grid-toolkit` and `deluge-fonts` (`GPL-3.0-or-later`, in the
  repository but not published to crates.io yet).
- **A desktop simulator** (`deluge-simulator`, run by `cargo deluge sim`) with an on-screen front
  panel, audio, MIDI and SD bridges, and headless golden-frame testing, plus a browser front panel
  (`tools/deluge-web-sim`). `deluge-panel-protocol` is the front-panel wire protocol shared by
  the simulator, the controller firmware and an external brain.
- **A native Linux backend** for apps that run on the Deluge's Linux userland: `libdeluge-sys`
  and `libdeluge`, bindings to its hardware library.
- **A from-scratch boot chain, in development**: `stage0`, an execute-in-place first stage that
  validates and enters a CRC-checked boot slot, and `mkslot`, the host tool that builds slot
  images. For development units only.
- **Examples** under `examples/` covering every capability, and hardware validation firmwares
  under `hw-tests/`.

[Unreleased]: https://github.com/FirestormAudio/deluge-sdk/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/FirestormAudio/deluge-sdk/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/FirestormAudio/deluge-sdk/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/FirestormAudio/deluge-sdk/releases/tag/v0.1.0
