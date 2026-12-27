# deluge-events-emit

The Deluge event stream's writer, `no_std`: frames (`deluge-events`) into an RTT ring a J-Link reads, and everything
around it.

- `rtt`: the SEGGER RTT control block the emitter owns: up 0 frames, up 1 text, down 0 the host's input.
  `rtt_init!(events: …, text: …, input: …)` declares it and its buffers in `.rtt_buffer` and binds them. An events
  buffer a J-Link reads is at most `rtt::JLINK_EVENTS_MAX` (8 KiB): J-Link's software reads RTT in 8 KiB pieces and
  loses the tail of the frame a piece ends inside.
- `set_contexts!(T)`: the app's execution contexts (`T: Contexts`), bound at link time; a span records the one it
  runs on, or its interrupt's slot.
- `emit`, `emit_span`, `text`, `panic`, `heartbeat`, `ready`, `now`, `drain`: the ring, written with interrupts
  masked; `drain` moves whole frames on: the SDK's `usb-log` sends them over a CDC-ACM port, the firmware over a
  MIDI sysex cable.
- `channels`: channel records (`.deluge.channels`), level commands (`L <hash> <level>`), `poll_levels`. Each command
  is answered by a `CHANNEL-LEVEL` record on `rust`, sent whatever that channel's level and again at each report
  while a full ring refuses it.
- `stats`: stat records (`.deluge.stats`), reported at each heartbeat.
- `log_backend::install`, `sink::install`: `log` calls and `dlog` sites as frames.
- `irq` (`floor-trace`): interrupt slots, through rza1-hal's `trace` hooks. `tasks` (`executor-trace`): Embassy's
  task hooks.
- `c-abi`: the C functions C and C++ sites call (`c_abi`, public so an app can pin them against its header).
- `rtt_init!`: declares the RTT block and its buffers, sized by the app, and points the HAL's fault reports at the
  text buffer (up 1).
- `deluge_events.x`: the linker fragment an image with the stream names (`-Tdeluge_events.x`, with
  `--build-id=sha1`) for the records' sections and the build id; channel names (`.deluge.channel_names`) and site
  records are never loaded.

The `deluge` facade's `events` feature wires all of it into an SDK app.

Licensed under either of Apache License 2.0 or MIT, at your option.
