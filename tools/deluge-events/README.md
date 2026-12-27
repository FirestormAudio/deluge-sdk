# deluge-events

Decodes a Deluge's event stream against the ELF that wrote it: text (default), JSON lines (`--json`) or a Perfetto
trace (`--perfetto <file>`). The stream comes from a file or standard input — RTT up channel 0 through a probe, the
MIDI debug cable's frames, or a saved capture. The ELF is named with `--elf`, or found by the stream's build id in
`--elf-dir` directories (and `$DELUGE_ELF_ARCHIVE`).

    cargo install --path tools/deluge-events
    deluge-events --elf app.elf capture.stream

`--channels` lists the image's channels, `<hash> <name>` each, by the name records its channels leave in
`.deluge.channel_names`; a channel record no name gives, as in an image built without them, is `(unnamed)`.

Tasks and executors are named by their statics in the ELF's symbol table. Backtrace PCs are named, with the
functions inlined at them, and located by file and line from the ELF's DWARF through `llvm-symbolizer` (from
`$DELUGE_LLVM_ROOT/bin` when that is set, else from `PATH`); what DWARF does not name, the symbol table does. Without
DWARF or the symbolizer, a frame is its function from the symbol table, a site or frame has no location, and the rest
decodes the same.

The library (`deluge_events_tool`) is the same decoder for other host tools; it decodes with
`deluge-events-decode` (`crates/deluge-events-decode`).

Licensed under either of Apache License 2.0 or MIT, at your option.
