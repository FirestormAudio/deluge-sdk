# App Loader Manual

The **app loader** is the second-stage bootloader from the Deluge SDK. Once
installed it runs every time you power the unit on: it puts a small boot menu
on the OLED and lets you pick which application firmware to launch — from
the SD card, from on-board flash, or straight over USB while you are developing.

This document is the user manual: how to install it, what each menu entry
means, and the day-to-day controls.

---

## What it is

The Deluge's *first-stage* bootloader (in SPI flash, untouched by the SDK) loads
the app loader from flash into SRAM, above the bootloader's own code, and jumps to it. From there
the app loader is in charge: it brings the platform up, finds the firmware images
available to it, and hands control to the one you choose.

Apps are **ELF binaries that run from RAM**. The loader copies a chosen image's
`PT_LOAD` segments to their physical addresses, flushes the caches, and branches
to the image's entry point. Nothing your *app* does has to touch flash, so a
misbehaving app can never brick the unit — power-cycle and you are back at the
menu.

| | |
|---|---|
| Role | Second-stage bootloader / application launcher |
| Loaded at | SRAM, at or above `0x20040000` (by the first-stage bootloader) |
| Display | 128 × 48 OLED, encoder-driven menu |
| Boots from | SD card `/APPS/`, on-board flash slot, or USB (dev mode) |
| Updates from | a `.uf2` dropped on the `USB UPDATE` drive, or the SD card |

---

## Installing the loader

The app loader is flashed onto your Deluge exactly like a normal Deluge firmware
update: the first-stage bootloader programs the `.bin` into the region normally
occupied by the Deluge firmware, making the loader the new default firmware.

1. Get `app-loader.bin`: download it from the latest
   [release](https://github.com/FirestormAudio/deluge-sdk/releases) (check it against the
   release's `SHA256SUMS`), or build it inside an SDK checkout with
   `cargo deluge loader` (it lands in `target/armv7a-none-eabihf/release/`).
2. Copy `app-loader.bin` to the top level of your SD card, or let
   `cargo deluge loader --dest <sd-mount>` copy it there.
3. Insert the card and **hold SHIFT while powering on**. The first-stage
   bootloader flashes the image to internal memory.
4. Power-cycle. You should land on the app-loader's **boot menu**.

Because it installs through the same update path as stock firmware, you can always
re-flash, including back to the previous Official or Community firmwares.

---

## Flash layout

The loader only ever writes to three regions of the SPI-NOR chip: the **app slot**,
its own **settings** sector, and the **Deluge device settings**. All three sit *above*
the bottom 1 MB that holds both bootloaders, so storing an app or changing a setting
can never overwrite anything the unit needs to boot.

<p align="center">
  <img src="flash-layout.svg" alt="Deluge SPI-NOR flash layout: the first-stage bootloader, a reserved region and the second-stage bootloader in the bottom 1 MB; the writable app slot at 0x100000, the app-loader settings at 0x3C0000, the Deluge device settings at 0x3D0000, and 128 KB free." width="640">
</p>

| Offset | Size | Region | Writable |
|--------|------|--------|----------|
| `0x000000` | 256 KB | First-Stage Bootloader (FSB) | no |
| `0x040000` | 256 KB | Reserved (the former device-settings record at `0x07F000`) | no |
| `0x080000` | 512 KB | Second-Stage Bootloader (SSB): the app loader | no |
| `0x100000` | 2.75 MB | **App slot** (`SLOT_OFFSET`) — flashed app (a DAPP image) | **yes** |
| `0x3C0000` | 64 KB | **App-loader settings** (`SETTINGS_OFFSET`) — auto-boot, dev mode | **yes** |
| `0x3D0000` | 64 KB | **Deluge device settings** (`DELUGE_SETTINGS_OFFSET`) | **yes** |
| `0x3E0000` | 128 KB | free | no |

The three writable windows are the *only* offsets the loader's flash routines will
erase or program; the driver refuses everything else. On first boot the loader copies
an existing device-settings record from `0x07F000` up to `0x3D0000`, once, so the
bottom 1 MB can be write-protected (see [Bootloader write protection](#bootloader-write-protection)).
The old copy is left in place.

---

## Boot sequence

On power-up the loader:

1. **Initialises the platform** — MMU, caches, SDRAM, GIC, and the OSTM timers,
   then the PIC link and OLED, which then shows the Deluge droplet building up
   block by block at the stock bootloader's pace: in about two thirds of a second
   before the menu (with `(D)` in the corner throughout in dev mode, `(R)` when
   LOAD is held), or on an `INSTANT` unit through the steps below and the load,
   until the hand-off.
2. **Probes the on-flash app slot.** If a valid image is present it becomes the
   default boot entry, listed first as **`BOOT FLASH`**. This is independent of
   the SD card, so a unit with flashed firmware boots with no card inserted.
3. **Mounts the SD card** and lists ELF images from the `/APPS/` folder. A
   missing or unreadable card is not fatal — the menu just omits SD entries.
4. **Builds the boot menu** and shows it on the OLED, auto-booting the default
   entry after the configured delay (5 seconds out of the box — see
   [`SETTINGS`](#settings--auto-boot-and-dev-mode)).
5. **Launches your selection** — streams the chosen ELF while the droplet fills
   in, at the stock bootloader's pace (a fast load waits for it to complete),
   loads its `PT_LOAD` segments, flushes the caches, leaves the droplet on the
   OLED, quiesces all DMA/timers/IRQs, and branches to the entry point. Once the
   branch is taken the app owns the machine until the next power-cycle. An image the
   loader refuses before that point (see `FLASH APP BAD` below) returns to the menu.

---

## The boot menu

```text
┌───────────────────────────────┐
│ BOOT IN 5s                  ▓ │   ← title bar (countdown, then "SELECT APP")
│ ──────────────────────────────│
│ ▶ BOOT FLASH                ▓ │   ← default entry (on-flash firmware)
│   MYSYNTH.ELF               ░ │   ← SD /APPS images
│   SEQUENCER.ELF             ░ │
│   DATA TRANSFER             ░ │   ← synthetic entries (always present)
│   SETTINGS                  ░ │
└───────────────────────────────┘
     scrollbar on the right edge ┘
```

The menu lists, in order:

1. **`BOOT FLASH`** — the image stored in the on-board flash slot, if one is
   present. This is the auto-boot default.
2. **Your SD `/APPS/` images** — every loadable ELF on the card, by filename.
3. **`DATA TRANSFER`** — a synthetic entry; see below.
4. **`USB UPDATE`** — a synthetic entry; see below.
5. **`SETTINGS`** — a synthetic entry opening the settings screen (auto-boot
   delay and dev mode).

Up to four entries are visible at once; a proportional scrollbar appears on the
right when the list is longer. A solid triangle (`▶`) marks the highlighted
entry.

### Controls

| Action | Control |
|--------|---------|
| Move the cursor | Turn the **SELECT** encoder |
| Launch the highlighted entry | **Short-press** SELECT |
| Store an SD app to flash | **Long-press** SELECT (hold ≥ 0.7 s) on an SD entry |
| Cancel the auto-boot countdown | Turn the encoder (any movement) |
| Exit a USB mode back to the menu | Press **BACK** |
| **Force the boot menu (recovery)** | **Hold LOAD while powering on** |

The countdown auto-boots the default entry after the delay set in
[`SETTINGS`](#settings--auto-boot-and-dev-mode) — **5 seconds** out of the box.
Turning the encoder cancels it and hands control to you indefinitely. It does not
run when there is no real boot target, when dev mode is on, or once you have
already been round the menu once this session (returning from `DATA TRANSFER`
will not boot out from under you).

### Recovery — always reach the menu

**Hold the LOAD button down while powering the unit on.** The loader
shows the droplet with `(R)` in the corner, then the boot menu with no countdown, waiting indefinitely —
whatever the auto-boot setting says.

This is the way back from an `AUTO-BOOT: INSTANT` unit whose flashed firmware is
broken: the loader runs before that firmware ever does, so the menu (and with it
`DATA TRANSFER`, re-flashing from SD, and `SETTINGS`) is always reachable.
Nothing is persisted — your auto-boot setting is left exactly as you set it.

---

## Synthetic menu entries

### `DATA TRANSFER` — SD card over USB

Selecting **`DATA TRANSFER`** exposes the raw SD card to the host as a USB Mass
Storage device, so you can drop ELF files into `/APPS/`, back up projects, or
reformat the card from your computer. Press **BACK** on the Deluge to leave this
mode and return to the menu.

This entry is always present, even when the card appears absent — the Deluge's
card-detect pin is unreliable, and the backend retries the card on demand when
the host probes it. With no card the host simply sees an empty drive; this also
guarantees the menu always has at least one entry.

### `USB UPDATE` — install firmware by drag-and-drop

Selecting **`USB UPDATE`** shows the unit to your computer as a small drive named `DELUGE`,
holding `INFO_UF2.TXT` (the loader's version and what's in the app slot) and `INDEX.HTM` (a link
back to this manual). Drag a `.uf2` file onto it:

```text
USB UPDATE
DROP A .UF2 FILE
████████░░░░░░  61%
BACK TO CANCEL
```

- **An app** (official, Community or your own firmware) goes into the flash app slot and becomes
  `BOOT FLASH`. The unit shows `UPDATED` / `APP` and restarts.
- **A loader** (`LOADER.SLT` packed as a `.uf2`) goes into the boot slot that isn't running, as
  `UPDATE LOADER` does. The unit shows `LOADER UPDATED` / `POWER-CYCLE NOW`; power it off and on
  to start the new loader, which confirms itself or is rolled back.

Nothing is written until the whole file has arrived and checked out. A file for another board or
display, a damaged or truncated one, or one too large for its slot is refused with
`WRONG BOARD`, `DAMAGED FILE` or `TOO LARGE`, and flash is left exactly as it was. A loader file
on a unit whose loader was started by the stock bootloader gets `NEEDS SLOT BOOT`. If the flash
itself fails while writing, the unit shows `UPDATE FAILED` / `WRITE FAILED` and goes back to the
drive; the app slot then reads empty (its header is written last), so drop the file again. Press **BACK**
to leave at any time before writing starts; once it starts, it runs to the end.

Dev mode isn't needed: choosing `USB UPDATE` on the unit is what lets the drive accept firmware.
Your computer may warn that the drive was removed without ejecting when the unit disconnects to
write; that's harmless.

To make a `.uf2` from an ELF, a Community `.bin` or a `LOADER.SLT`, use
`cargo deluge uf2 <file> [--loader] [--variant oled|7seg]`. The loader runs on OLED units only,
so only OLED files install today.

### `SETTINGS` — auto-boot and dev mode

Selecting **`SETTINGS`** opens this screen:

```text
SETTINGS
▶ AUTO-BOOT: 5S
  DEV MODE: OFF
  FLASH INFO
  BACK
```

A loader built with `flash-protect` adds an `SSB UPDATE` row before `BACK`.

- **`AUTO-BOOT`** — how long the menu waits before launching the default entry.
  Press SELECT to edit (the value is bracketed, `<5S>`, while live), turn the
  encoder to walk the dial, press SELECT to confirm, or BACK to cancel the edit.

  | Value | Behaviour |
  |-------|-----------|
  | `INSTANT` | The menu is **never drawn** — the default entry launches at once. Hold LOAD at power-on to get the menu back. |
  | `1S` … `20S` | The menu is shown and counts down, then boots the default entry. |
  | `NEVER` | The menu is shown and waits indefinitely. Dev mode's menu behaviour, without dev mode's USB listener. |

- **`DEV MODE`** — press SELECT to flip the persistent dev-mode flag. See
  [Dev mode](#dev-mode) below.

- **`FLASH INFO`** — shows which flash chip the unit has and its JEDEC ID (the Deluge
  ships with one of three compatible parts). Read-only; press BACK to return.

- **`SSB UPDATE`** (`flash-protect` builds only) — see
  [Bootloader write protection](#bootloader-write-protection).

- **`BACK`** — leave the screen. Settings are written to the flash settings
  sector **on exit**, and only if you changed something; `SETTINGS SAVED`
  confirms, and the menu rebuilds with the new values. **Nothing is launched.**

If the flash write does not stick, the loader stays responsive and shows a
diagnostic line with the chip's JEDEC ID and status register (e.g.
`ID 01 02 20 SR..`) so a write-protected settings sector can be diagnosed.

---

## Dev mode

Dev mode is a **persistent, default-off** setting stored in the flash settings
sector (`0x3C0000`). Because it survives reboots and is independent of the SD
card, a stock unit will **never** accept firmware over USB until you explicitly
turn it on — turn it off again to lock the unit back down.

While dev mode is **on**, the loader:

- runs a USB **CDC-ACM upload listener** in the background, alongside the boot
  menu — there is no separate "upload mode" to enter; and
- **disables the auto-boot countdown**, so the unit waits indefinitely on the
  menu for either a menu selection or a USB upload. (This overrides `AUTO-BOOT`
  entirely, including `INSTANT`. If you want a menu that waits but no USB
  listener, set `AUTO-BOOT: NEVER` instead.)

This is the foundation of the push-to-run dev loop. With dev mode on, run:

```sh
cargo deluge run
```

The host frames your ELF (`DLUP | version | flags | len | crc32 | <ELF>`) and
pushes it over USB. The listener streams it into a high-SDRAM scratch window,
validates the CRC, loads its `PT_LOAD` segments to RAM, and launches it — exactly
like the SD `/APPS/` path, but with no card shuffling and no debug probe. Edit,
`cargo deluge run`, watch it run, repeat.

Making a menu selection while the listener is live tears the CDC device down
first, so a later `DATA TRANSFER` mode has the USB port free.

---

## Storing an app to flash

To make an SD app boot with **no card inserted**, store it into the on-board
flash slot:

1. Highlight the SD `/APPS/` ELF entry.
2. **Long-press** SELECT (hold ≥ 0.7 s). A `WRITE TO FLASH?` prompt appears.
3. Choose **`YES`**.

The loader flattens the ELF into a flat image, validates its first-stage-boot
(FSB) metadata, puts a DAPP header on it (load address, entry, length, CRC), and programs it
into the app slot (`0x100000`). A progress bar
tracks the flatten (first half) and the program (second half). On success it
shows `FLASHED OK / NOW DEFAULT` and the image becomes the first/default
**`BOOT FLASH`** entry on the next menu pass.

Safety notes:

- Only **fully SRAM-linked** images can be stored. The image's CRC is checked again every time
  `BOOT FLASH` launches it; a damaged slot shows `FLASH APP BAD` / `CODE nn` (the number is
  the refusal's `AppError::code()`, the same as the shim's blinks) and the loader returns to the
  menu, where you can store or drop a good app. With auto-boot on, the next power cycle tries the
  damaged slot again; hold **LOAD** while powering on to reach the menu with no countdown. The
  loader rejects anything that fails FSB validation *before* touching the slot, so a bad ELF can
  never corrupt an image already in flash. Errors are reported on the OLED (`BAD MAGIC`,
  `WRONG FORMAT`, `NOT FLASHABLE`, `TOO LARGE`, `VERIFY FAILED`, …) and the loader returns to the
  menu.
- Long-pressing the existing `BOOT FLASH` entry or `DATA TRANSFER` does nothing
  special — only SD ELF entries can be stored.

---

## Loading from a debug probe

A debug probe loads an app through the menu, never around the loader. When the probe asks (a
mailbox word in data-retention RAM, written before the reset), the loader holds in its menu with
no auto-boot, answers that it is holding, and waits. The probe then writes the app's segments
(SDRAM ones where they run, SRAM ones into the staging window) and a launch request. The loader
checks the request and launches through the same hand-off as every other source. A refused
request shows `PROBE BAD` / `CODE nn` for 2 s (31 CRC, 32 count, 33 a segment descriptor, 34
entry, 36 a segment the hand-off could not route; 35, a truncated request, comes only from a host
tool's parser, as the loader always reads the whole mailbox). The loader writes the same code into
the mailbox (word `0x08`) before it answers that it is holding again, and goes on holding.
Pressing a menu button ends the hold.
The step-by-step protocol is in the [app-loader README](../firmwares/app-loader/README.md#probe-loads).

---

## Bootloader write protection

A loader built with the `flash-protect` feature sets the flash chip's
block-protect bits over the bottom 1 MB and locks them each time it launches an app. Until
the next power cycle, nothing the app runs can erase or overwrite either bootloader, by
accident or otherwise. The boot menu itself always runs unlocked.

The protection has two parts that behave differently:

- **The region protection** (the block-protect bits) is non-volatile: it stays on across power
  cycles, until `SSB UPDATE` clears it. The first-stage bootloader runs before the loader,
  so it can't write a new second-stage image while it is on, whether that's a new loader or
  stock or Community firmware.
- **The lock** (the status register made read-only) lasts only until the next power cycle. The
  loader sets it again each time it launches an app.

To update the loader on a protected unit, or to install stock or Community firmware on it:

1. Power the unit on holding LOAD to reach the boot menu. It has to be a power-on: after a
   warm reset the lock is still set, and the next step shows `SSB UNLOCK REFUSED`.
2. **`SETTINGS` → `SSB UPDATE`**. The loader clears the protection, launches nothing, and
   shows `SSB UPDATE READY / POWER-CYCLE NOW`.
3. Install the new loader, or the firmware's `.bin`, as in
   [Installing the loader](#installing-the-loader).

Stock and Community firmware never set the protection again, so a unit returned to them stays
unprotected. If you select `SSB UPDATE` by mistake, power-cycle: the next launch sets the
protection again.

`SSB UPDATE` acts at once instead of being saved for the next boot. The settings sector sits
outside the protected region, so a saved request is one any app could make.

The protection recipe is written only for the three parts `FLASH INFO` can identify; on any
other part the loader launches unlocked and logs why. Nothing the feature writes is permanent:
a power cycle clears the lock, `SSB UPDATE` clears the region protection, holding LOAD at
power-on reaches the menu unlocked, and a J-Link can clear the protection while the loader runs.

The feature is off in the default build and in the CI image. To build it:

```sh
cargo objcopy -Zbuild-std=core -Zbuild-std-features=compiler-builtins-mem --release \
  --no-default-features --features flash-protect -p app-loader \
  -- -O binary target/armv7a-none-eabihf/release/app-loader.bin
```

---

## Recovery

The loader is designed so you can always get back to a working state:

- **A bad app** can't brick anything — apps run from RAM. Power-cycle to return
  to the menu.
- **No SD card / unreadable card** — the menu still appears; use `BOOT FLASH`
  if a flashed image is present, or `DATA TRANSFER` to fix the card from a host.
- **A corrupt or unformatted card** — select `DATA TRANSFER` and reformat or
  repopulate `/APPS/` from your computer.
- **Locking a unit down** — turn dev mode **off** so it will no longer accept
  USB uploads.
- **Reinstalling the loader itself** — repeat
  [Installing the loader](#installing-the-loader). On a loader built with `flash-protect`, run
  `SSB UPDATE` first (see [Bootloader write protection](#bootloader-write-protection)); the
  same goes for going back to stock or Community firmware.

---

## See also

- [Getting started guide](getting-started.md) — toolchain, `cargo deluge`, and
  your first app.
- [`firmwares/app-loader/README.md`](../firmwares/app-loader/README.md) — module-by-module source
  reference.
