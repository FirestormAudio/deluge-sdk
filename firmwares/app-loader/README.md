# app-loader

Second-stage bootloader / **app loader** for the [Synthstrom Deluge] (RZ/A1L).
The Deluge first-stage bootloader loads this image from SPI flash into SRAM, at
`_start` (about `0x2004A000`: above the bootloader's own code, see below); the app loader then picks and launches an application firmware
image from the SD card or on-board flash, can store an SD app into the on-board
flash slot, accepts a direct USB upload in **dev mode**, and provides a USB
data-transfer mode.

| | |
|---|---|
| Package | `app-loader` |
| Binary | `app-loader` |
| Target | `armv7a-none-eabihf` (RZ/A1L, Cortex-A9) |
| Loaded at | SRAM, at or above `0x20040000` (by the first-stage bootloader) |

## Load address

The stock first-stage bootloader runs from SRAM at `0x20020000` while it copies this image into
SRAM, its code reaching about `0x20033000`, so the image has to start above it: an image linked
at `0x20020000` overwrites the bootloader's copy loop and stops copying itself about 11 KB in.
The app-loader builds with deluge-bsp's `zero-init-below-image`, which puts `.bss` and the MMU
table below the image and so starts it about `0x2004A000`, and `stock_fsb.x` fails the link if
`_start` is ever below `0x20040000`.

## Boot sequence

1. Initialise the platform (MMU, caches, SDRAM, GIC, OSTM).
2. Mount the SD card's first FAT volume.
3. Enumerate ELF application images from `/APPS/` on the card.
4. Present a GRUB-style boot menu on the OLED with encoder-wheel selection and a
   configurable auto-boot of the default entry (`AUTO-BOOT`, 5 s out of the box;
   see `SETTINGS` below). A valid on-flash
   image is listed first (`BOOT FLASH`) and is the auto-boot default.
5. **Short-press** SELECT to launch the highlighted entry: stream the selected
   ELF, load its `PT_LOAD` segments to their physical addresses, flush all
   caches, and branch to `e_entry`.

The menu also exposes these synthetic entries:

- **`DATA TRANSFER`** — expose the raw SD card over USB Mass Storage.
- **`USB UPDATE`** — a drive to drop a `.uf2` onto (`cargo deluge uf2`): an app is written
  into the flash app slot, a loader into the inactive boot slot, once the whole file has
  arrived and checked out (`src/uf2.rs`, logic in `deluge_loader::uf2`).
- **`SETTINGS`** — opens the settings screen: the `AUTO-BOOT` delay
  (`INSTANT` / `1S`–`20S` / `NEVER`) and the persistent dev-mode flag. Written to
  flash on exit.

**Recovery:** hold **LOAD** while powering on to force the boot menu with no
countdown, whatever `AUTO-BOOT` is set to.

### Dev mode (USB upload-and-run)

Dev mode is a **persistent, default-off** setting stored in the SPI-flash
**settings block** (`0x3C0000`, one 64 KB erase block directly above the app
slot, outside the FSB / device-settings / SSB regions — see the flash map in
`deluge_bsp::flash`, whose writable windows guard it). Because it survives reboots and is
independent of the SD card, a stock unit never accepts firmware over USB until
the user explicitly turns it on.

While dev mode is **on**, the loader:

- runs a USB **CDC-ACM upload listener** in the background alongside the boot
  menu (`src/device/devupload.rs`) — there is no separate "upload mode" to enter; and
- **disables the auto-boot countdown**, so the unit waits indefinitely on the
  menu for either a selection or an upload.

When the host (`cargo deluge run`) pushes a framed ELF
(`DLUP | version | flags | len | crc32 | <ELF>`), the listener streams it into a
high-SDRAM scratch window, validates the CRC, loads its `PT_LOAD` segments to RAM
(`elf::load_from_slice`), and launches it — exactly like the SD `/APPS/` path, but
sourced from USB and with no SD shuffling. A menu selection while listening tears
the CDC device down first so a later `DATA TRANSFER` MSC init has the port free.

### Store an app to flash

**Long-press** SELECT on an SD `/APPS` ELF entry to pop up a `WRITE TO FLASH?`
prompt. Choosing `YES` flattens the ELF into a flat image, validates its FSB
metadata, puts a DAPP header on it (`deluge_image::app`), and programs it into the flash app slot (`0x100000`, above the FSB /
settings / SSB, which the `deluge_bsp::flash` writable-window guard protects). The
stored image then becomes the first/default `BOOT FLASH` entry and the unit can
boot it with no SD card present. Only fully SRAM-linked images can be stored.

## Probe loads

A debug probe loads an image through the menu, never around the loader:

1. The probe writes `PHLD` at `0x2000F000` (data-retention RAM) through its uncached mirror at
   `0x6000F000`, and resets the board.
2. The loader holds in its menu with no auto-boot, cleans its caches, writes `0` at `0x2000F008`
   and answers `LHLD`.
3. The probe writes the image's segments through the uncached mirror: SDRAM ones where they run,
   SRAM ones into the staging window.
4. The probe writes the request (`deluge_image::probe`) whole, from `0x2000F004`: the CRC, entry,
   count and descriptors, and, last, `PLCH`. Every request is written whole after `LHLD`, never
   patched over an earlier one: a refusal overwrites its entry word.
5. The loader copies the request out and writes `0` to the state word: consumed, not yet
   accepted. It checks the request and launches through its trampoline.
6. A request the loader refuses is answered, a moment after the `0`, with its code at
   `0x2000F008` (mailbox word `0x08`, `deluge_image::probe::REFUSAL_CODE`: 31 CRC, 32 count, 33 a
   descriptor, 34 entry, 36 a descriptor the hand-off could not route), then `LHLD` again; the
   panel shows `PROBE BAD` / `CODE nn` for 2 s, and the loader goes on holding for a corrected
   request. The word holds the code only until the probe starts its next request. Pressing a menu
   button ends the hold (the state word goes back to `0`).

SDRAM is configured in one place, the loader.

## Modules

`src/` —

| Module | Role |
|--------|------|
| [`elf`](src/device/elf.rs) | Streaming ELF32-LE loader for ARM firmware images, slice loader (`load_from_slice`) + flatten-to-flash-staging |
| [`devupload`](src/device/devupload.rs) | Dev-mode USB CDC upload listener: receive a framed ELF, load it to RAM, and launch |
| [`settings`](src/device/settings.rs) | Persistent loader settings (auto-boot delay, dev-mode flag) in the SPI-flash settings block (format in `deluge-image`) |
| [`file_browser`](src/file_browser.rs) | Enumerates loadable ELF images from `/APPS` on the SD card |
| [`flashboot`](src/device/flashboot.rs) | Probes/launches the DAPP image stored in SPI flash, and programs the flash slot |
| [`launcher`](src/device/launcher.rs) | Cache flush + branch-to-application handoff |
| [`place`](src/device/place.rs) | The loader's physical RAM, as `deluge_loader::place` writes a DAPP image's segments into it |
| [`probe_launch`](src/device/probe_launch.rs) | The probe mailbox: hold in the menu, then launch what the probe wrote |
| [`ui`](src/ui.rs) | OLED + encoder boot menu (128×48), long-press detection, `WRITE TO FLASH?` prompt |
| [`usbmsc`](src/device/usbmsc.rs) | USB MSC sessions: DATA TRANSFER (raw SD card) and the `USB UPDATE` drive |
| [`uf2`](src/uf2.rs) | `USB UPDATE`: the UF2 drive, its screen, and writing what was dropped |

## Building

Run from the workspace root (aliases in `.cargo/config.toml` supply the required
`-Zbuild-std=core` flags):

| Command | Output |
|---------|--------|
| `cargo build-app-loader` | `target/armv7a-none-eabihf/debug/app-loader` (debug ELF) |
| `cargo build-app-loader-bin` | `target/armv7a-none-eabihf/release/app-loader.bin` (raw image — flash as the device firmware) |

Install `app-loader.bin` onto a unit as described in
[Installing the loader](../../docs/app-loader.md#installing-the-loader); see the
[workspace README](../../README.md#debugging) for probe-based loading and
debugging. The [App Loader Manual](../../docs/app-loader.md) covers day-to-day use.

SD `/APPS` images are ordinary RAM-linked firmware ELFs (the same ones the
`firmwares/` builds and `cargo deluge` produce).

[Synthstrom Deluge]: https://synthstrom.com/product/deluge/
