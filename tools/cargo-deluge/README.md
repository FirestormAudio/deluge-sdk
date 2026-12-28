# cargo-deluge

The `cargo deluge` host subcommand: builds, scaffolds, uploads and runs apps written against the
[`deluge`](../../crates/deluge-sdk) SDK, so an app author never has to pass `-Zbuild-std`, linker
flags or the `armv7a-none-eabihf` target triple by hand. Apps are built as ELF files, which the
[app-loader](../../docs/app-loader.md) loads and runs from RAM. The tool is plain `std` Rust; its
only dependency besides the deflater is `serialport`, for the USB upload path. That path is the
default `serial` Cargo feature; built with `--no-default-features` the tool packs images only
(`run`, `upload`, `log` and `linux --run` then refuse).

## Install

```sh
cargo install cargo-deluge
```

Or, from a clone of the repository, `cargo install --path tools/cargo-deluge`. It builds on
stable Rust 1.88 or later. On Linux, `serialport` needs the udev headers and `pkg-config`
(`libudev-dev` and `pkg-config` on Debian and Ubuntu, `systemd-libs` and `pkgconf` on Arch).

New apps use the dated nightly the SDK is tested with: `cargo deluge new` writes a
`rust-toolchain.toml` naming it, and `rustup` installs it on first use.

Cargo then runs the installed `cargo-deluge` binary for `cargo deluge <command>`.
`cargo deluge help` prints every command with its options.

## Commands

The table follows `cargo deluge help`, which lists every option.

| Command | Does |
|---------|------|
| `cargo deluge new <name>` | Scaffold a new app crate (sources, `.cargo/config.toml`, VS Code tasks and launch configuration) |
| `cargo deluge build [--release]` | Build the current app to an ELF |
| `cargo deluge run [--release] [--port <p>] [--log]` | Build, upload the ELF over USB and launch it from RAM (needs dev mode on the app-loader) |
| `cargo deluge upload <path> [--port <p>] [--log]` | Upload an already-built ELF or appliance image without rebuilding |
| `cargo deluge deploy [--release] [--dest <mount>]` | Build, then copy the ELF to a mounted SD card's `/APPS/` |
| `cargo deluge log [--port <p>] [--elf <path>]` | Decode a running app's event stream from its USB serial port (the app's `usb-log` feature) |
| `cargo deluge sim [opts]` | Build for the host and run the app in the [desktop simulator](../../docs/simulator.md) |
| `cargo deluge linux [opts]` | Build for the Deluge's Linux userland and pack a bootable image (needs `DELUGE_BASE`) |
| `cargo deluge loader [--dest <dir>]` | Build the app-loader's flashable `app-loader.bin` (inside an SDK checkout) |
| `cargo deluge uf2 <input> [--loader] [--variant oled\|7seg] [-o <out>]` | Pack an app (ELF or boot-header `.bin`) or a loader (`LOADER.SLT`) into a `.uf2` for the boot menu's `USB UPDATE` |
| `cargo deluge view [opts] [<elf>]` | Upload a build (USB or J-Link) or attach to the running one, record its event stream, and serve it to the debug view on localhost |
| `cargo deluge debug [--release] [-- ...]` | Build, then `probe-rs run` over J-Link |
| `cargo deluge trace [--release] [--flow] [-- ...]` | Build, then `probe-rs read-trace` (needs the `trace-a9` probe-rs fork) |

Notes on the less obvious ones:

- **`run`** strips the ELF to its loadable segments before sending it (`--no-strip` sends the
  whole file) and finds the Deluge's serial port by its USB identity unless `--port` is given.
  `--log` decodes the app's event stream from its USB log port after launch.
- **`deploy`** is the path for a unit without dev mode. Without `--dest` it builds and prints
  where to copy the file.
- **`uf2`** writes an app as a DAPP v2 image. From an ELF, every loadable segment, SDRAM included, is
  stored raw or deflated, whichever is smaller. A 1.x `.bin` is stored as one raw SRAM segment. The
  image must fit the 2,883,584-byte app slot.
- **`sim`** takes `--release`, `--audio-in <wav>` (fed, looped, as the input),
  `--audio-out <wav>` (records the output), `--hardware [<port>]` (also drive the app from a
  Deluge running controller-firmware), and for CI `--headless`, `--script <file>` and
  `--out <dir>` (replay a script without a window and write snapshots).
- **`linux`** cross-builds a static armv7 musl binary and packs it with the bundle's
  `deluge-mkimage`; `DELUGE_BASE` points at an unpacked release bundle. It sets the bundle's
  `arm-linux-gcc` as the linker and a static CRT itself, so any app builds without its own
  cross configuration, and it builds with `--no-default-features` plus `--features <list>`.
  Options: `--bare`, `--profile <base|platform>`, `--overlay <dir>`, `--out <name>`,
  `--features <list>`, `--no-strip`, `--debug` (debug profile) and `--run` (dev-upload the packed
  image and launch it from RAM).
- **`view`** reads the app's event stream (the `deluge` crate's `events` feature) from one of four
  places. `--usb` uploads in dev mode, then reads the MIDI sysex debug cable or the SDK log port,
  whichever appears first. `--jlink [USB|USB=<serial>|IP=<host>]` starts a J-Link GDB server (the probe behind
  `$DELUGE_PROBE_HOST` by default), loads the ELF through the app-loader's probe mailbox, and reads
  RTT up 0; after a panic it halts the core and reads what the ring still holds.
  `--gdb <host:port> --rtt <host:port>` uses a GDB server you run. `--open <file.dcap>` replays a
  capture. `--no-upload` attaches to what runs.
  Every session is recorded to `./captures/` (`--capture-dir`) as a `.dcap`. The command prints
  the page's URL, keyed so that no other page can read the stream: a WebSocket at `/events`, and
  the capture as a Perfetto trace or JSON lines at `/export/perfetto` and `/export/jsonl`
  (`t0`/`t1` in device nanoseconds pick a window). `--headless` prints the WebSocket's messages to
  stdout instead, one per line, and takes its requests (`set_level`, `range`, `record`, `mark`)
  from stdin, one JSON object per line. A level for a channel the image's ELF does not name is refused, as is one
  for a hash two of its channels share (a level command names the hash).
  A `.dcap` is `DCAP\r\n\x1a\n`, a version (`u16` LE), the header's length (`u32` LE) and the header as JSON (build
  id, ELF path and SHA-256, transport, wall start, tick rate), then chunks `[tag u8][len u32 LE][body]`: frame bytes
  with their host time, an index by device time every MiB, the ring read after a fault, marks and level changes. A
  capture cut short reads up to its last whole chunk.
  The command opens the page in the default browser (`--no-open` only prints its URL). The page is one file built
  into the command (its sources and their tests are in [`tools/deluge-view`](../deluge-view)), in parts:
  - the **top bar**: how the stream is read, the image's build id and whether the ELF is its, the link's health and
    rates (and the page's own socket, while it is down and retrying), live or frozen and the cursor's time, a mark, the Perfetto export of the visible time (with shift, of the
    whole capture), and the drawer's toggle;
  - the **fault banner**, after a fault: its text, where it was raised, its E-code, its backtrace symbolized against
    the ELF, and, once the command has halted the core, how many lines its ring still held (a page that opens later
    learns it too); a fault freezes the view on it;
  - the **timeline**: the tiers, interrupts and executors with their tasks (many tasks fold into one row) as spans,
    counters as steps, marks (every page's, and the capture's) and drops; the wheel zooms about the pointer, a drag pans, hovering names a span, and a
    click puts the cursor there and freezes the view; spans too short to see merge into density blocks;
  - the **filter bar**: channel chips, the finest level shown, a context menu, and a query (words, `/regex/`, field
    tests such as `VOICE-CAP n>30` or `STORAGE-OPEN path~SONG`, joined by `&&` and `||`) whose matches tick the
    timeline. Log lines carry no context, so the context menu dims the other contexts' spans and leaves the log alone;
  - the **log**: the lines that pass, the cursor's line in sight; a click moves the cursor there and scrolling away
    from the newest line freezes the view; scrolling to the top (or "earlier") asks for the time before the window,
    back to where the capture begins, and what it brings is held until back to live; a divider marks the lines read
    from a halted core;
  - the **drawer**: each channel's level on the device, with a menu that sets it (pending until the device answers),
    and the counters' samples over the visible time (count, mean, largest, last, and the change).
  The J-Link GDB server runs with the RZ/A1L's device, interface and speed, and logs to `jlink/jlink-gdb-server.log`
  under the capture directory. Names and locations come as `deluge-events` finds them: the symbol table names tasks and
  executors, and backtrace functions when DWARF or `llvm-symbolizer` is missing.
  A Deluge on another machine is read over USB/IP: there, `sudo modprobe usbip_host`, `sudo usbipd -D` and
  `sudo usbip bind -b <busid>` (from `usbip list -l`); here, `sudo modprobe vhci-hcd` and
  `sudo usbip attach -r <host> -b <busid>`; then `--usb` finds it as if it were plugged in. Unbind it there before
  the device goes away for good.
- **`debug`** and **`trace`** pass the RZ/A1L chip name to `probe-rs`; anything after `--` is
  forwarded to it. `trace` also takes `--duration-ms <n>` (default 2000).

## Usage

```sh
cargo deluge new myapp
cd myapp
cargo deluge run           # or: cargo deluge sim
```

See [Getting started](../../docs/getting-started.md) for the toolchain and the first app.

## License

Licensed under either of [MIT](../../LICENSE-MIT) or [Apache-2.0](../../LICENSE-APACHE) at your
option.
