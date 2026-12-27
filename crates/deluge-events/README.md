# deluge-events

The Deluge event stream's wire format, `no_std`: what its writers (`deluge-events-emit`, the Deluge firmware's C++
sites) and its decoder (`deluge-events-decode`) share.

- `frame`: a frame is `[len u8][site LEB128][Δt LEB128][payload]`, at most `MAX_FRAME` bytes; LEB128 both ways.
- `site`: the reserved sites (heartbeat 0, drop 1, Rust log 2, panic 3, text 4, backtrace 5, record 6, IRQ slot 7,
  task 8) and their payloads' bodies; records from `FIRST_RECORD` (16).
- `site_record`: the device-form call-site record's header (`.deluge.sites`), and the site kinds and levels.
- `channel`: a channel's record (`.deluge.channels`), its name's hash, its name record (`.deluge.channel_names`) and
  their parser, and the level command a host sends.
- `stat`: a stat's record (`.deluge.stats`) and its frame's body.
- `types`: an argument's type code.

Licensed under either of Apache License 2.0 or MIT, at your option.
