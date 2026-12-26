# deluge-events-decode

Decoding and rendering of the Deluge event stream, shared by host log sinks and the `deluge-events` decoder (`tools/deluge-events`); the format itself is the `deluge-events` crate's.

- `stream`: the `Decoder`, from frames to events, and the device-form site records read from a `.deluge.sites`
  section.
- `format`, `args`, `render`: a site's format text, its argument bytes, and text / JSON / single-field rendering.
- `c-abi` feature: `deluge_events_render_text`, `deluge_events_render_json`, `deluge_events_field` and their
  `repr(C)` types, for a C or C++ host build.

Licensed under either of Apache License 2.0 or MIT, at your option.
