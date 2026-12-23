# deluge-events

Decodes a Deluge's event stream against the ELF that wrote it: text (default), JSON lines (`--json`) or a Perfetto
trace (`--perfetto <file>`). The stream comes from a file or standard input — RTT up channel 0 through a probe, the
MIDI debug cable's frames, or a saved capture. The ELF is named with `--elf`, or found by the stream's build id in
`--elf-dir` directories (and `$DELUGE_ELF_ARCHIVE`).

    cargo install --path tools/deluge-events
    deluge-events --elf app.elf capture.stream

Symbolizing uses `llvm-symbolizer` from `$DELUGE_LLVM_ROOT/bin` when that is set, else from `PATH`.

The library (`deluge_events_tool`) is the same decoder for other host tools; the format itself is the
`deluge-events` crate's (`crates/deluge-events`).

Licensed under either of Apache License 2.0 or MIT, at your option.
