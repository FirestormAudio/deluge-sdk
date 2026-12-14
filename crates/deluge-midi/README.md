# deluge-midi

MIDI for `no_std`, with no dependencies and no allocation.

- **`wire`**: DIN bytes and USB-MIDI 1.0 event packets to stamped Universal MIDI Packets (UMP), and back. Every codec
  is a fixed-size state machine driven one byte or one packet at a time, with no panic on any input. Conformance and
  UMP vectors run in `tests/`; `fuzz/` holds the cargo-fuzz targets (nightly, `fuzz/run.sh`).
- **`connection`**: a transport's raw frames as stamped UMP through one generic `Receiver` and `Sender` per link. The
  sender is the link's only encoder and keeps one ordered, stamp-scheduled queue.

Imported from DelugeFirmware's `src/midi/wire` at 6439a9d94e and relicensed MIT OR Apache-2.0 by its author.

## License

MIT OR Apache-2.0, at your option.
