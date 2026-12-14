# deluge-image

Pure firmware-image format logic for the Deluge SSB, with **no hardware
dependencies** so it unit-tests on the host and is shared by the on-device
app-loader — keeping the format decisions in one place.

This crate's one dependency is `miniz_oxide` (`no_std`, no allocator), which decodes the deflated
segments. It is pure logic with no hardware access, so it builds and tests on the host. The
host-side image builder, `app_build`, is behind the `std` feature.

## Modules

| Module | Description |
|---|---|
| `elf` | `PT_LOAD` classification used by the streaming SD loader (uncached-mirror resolution, SRAM-staging / SDRAM-direct decisions), the slice-sourced load plan the USB dev-upload path uses, and FSB-metadata validation (`elf::validate_fsb_metadata`) the flash-store path runs before programming an image. |
| `crc` | The shared CRC-32 the USB upload framing and the on-flash settings record agree on, so the host tool and the device compute the same checksum. |
| `settings` | On-flash settings record layout. |
| `app` | The DAPP v2 image the loader places in RAM and runs: a header and up to eight Raw or deflated segments, each with a stored and a run CRC. Parsing, validation and the header encoder; the byte tables are in the [`app`](src/app.rs) rustdoc. |
| `app_build` | Host-side building of DAPP images from an ELF's loadable bytes, deflated where that helps (`std` feature). Used by `mkslot` and the place-probe hw-test. |
| `inflate` | Raw-deflate decoding into one fixed output window, for deflated segments; allocation-free, so the loader can use it. See the [`inflate`](src/inflate.rs) rustdoc. |
| `probe` | The mailbox through which a debug probe has the loader launch an image the probe wrote; the handshake and layout are in the [`probe`](src/probe.rs) rustdoc. |

## Usage

```toml
[dependencies]
deluge-image = "0.1"
```

The crate is `no_std`; `cfg(test)` pulls in `std` so the test harness works,
which is why it builds on both the host and the embedded target.

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at
your option.
