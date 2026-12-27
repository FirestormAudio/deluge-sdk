# deluge-events

Decodes a Deluge's event stream against the ELF that wrote it: text (default), JSON lines (`--json`) or a Perfetto
trace (`--perfetto <file>`). The stream comes from a file or standard input — RTT up channel 0 through a probe, the
MIDI debug cable's frames, or a saved capture. The ELF is named with `--elf`, or found by the stream's build id in
`--elf-dir` directories (and `$DELUGE_ELF_ARCHIVE`).

    cargo install --path tools/deluge-events
    deluge-events --elf app.elf capture.stream

Names come from the ELF's symbol table: tasks and executors by their statics, backtrace PCs by their functions.
Files and lines come from its DWARF through `llvm-symbolizer`, from `$DELUGE_LLVM_ROOT/bin` when that is set, else
from `PATH`; without either, a site or frame has no location and the rest decodes the same.

The library (`deluge_events_tool`) is the same decoder for other host tools; it decodes with
`deluge-events-decode` (`crates/deluge-events-decode`).

Licensed under either of Apache License 2.0 or MIT, at your option.
