# deluge-events-emit

The Deluge event stream's writer, `no_std`: frames (`deluge-events`) into an RTT ring a J-Link reads, and everything
around it.

- `rtt`: the SEGGER RTT control block the emitter owns: up 0 frames, up 1 text, down 0 the host's input.
  `rtt_init!(events: …, text: …, input: …)` declares it and its buffers in `.rtt_buffer` and binds them.
- `set_contexts!(T)`: the app's execution contexts (`T: Contexts`), bound at link time; a span records the one it
  runs on, or its interrupt's slot.
- `emit`, `emit_span`, `text`, `panic`, `heartbeat`, `ready`, `now`, `drain`: the ring, written with interrupts
  masked; `drain` moves whole frames on (over a cable of the app's, say).
- `channels`: channel records (`.deluge.channels`), level commands (`L <hash> <level>`), `poll_levels`.
- `stats`: stat records (`.deluge.stats`), reported at each heartbeat.
- `log_backend::install`, `sink::install`: `log` calls and `dlog` sites as frames.
- `irq` (`floor-trace`): interrupt slots, through rza1-hal's `trace` hooks. `tasks` (`executor-trace`): Embassy's
  task hooks.
- `c-abi`: the C functions C and C++ sites call (`c_abi`, public so an app can pin them against its header).
- `rtt_init!`: declares the RTT block and its buffers, sized by the app, and points the HAL's fault reports at the
  text buffer (up 1).
- `deluge_events.x`: the linker fragment an image with the stream names (`-Tdeluge_events.x`, with
  `--build-id=sha1`) for the records' sections and the build id.

The `deluge` facade's `events` feature wires all of it into an SDK app.

Licensed under either of Apache License 2.0 or MIT, at your option.
