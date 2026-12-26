# deluge-events-decode

Decoding and rendering of the Deluge event stream, shared by host log sinks and the `deluge-events` decoder (`tools/deluge-events`); the format itself is the `deluge-events` crate's.

- `stream`: frames (`[len u8][site LEB128][Δt LEB128][payload]`), the reserved sites (heartbeat 0, drop 1, Rust log
  2, panic 3, text 4, backtrace 5, record 6, IRQ slot 7, task 8; records from 16) and the `Decoder`.
- `device_site`: the device-form site record (`.deluge.sites`).
- `format`, `args`, `render`: a site's format text, its argument bytes, and text / JSON / single-field rendering.
- `c-abi` feature: `deluge_events_render_text`, `deluge_events_render_json`, `deluge_events_field` and their
  `repr(C)` types, for a C or C++ host build.

Licensed under either of Apache License 2.0 or MIT, at your option.
