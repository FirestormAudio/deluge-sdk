/**
 * The command's WebSocket messages as `cargo deluge view` serializes them (its `view/protocol.rs`): what it sends
 * (`Out`) and what the page asks (`In`). The command decodes and renders; the page only lays out what it is sent.
 */

/** A channel's level, as the device and the level menus name them, coarsest first. */
export type Level = "off" | "error" | "warn" | "info" | "debug" | "trace";
export const LEVELS: readonly Level[] = ["off", "error", "warn", "info", "debug", "trace"];

export type Transport = "jlink-rtt" | "usb-sysex" | "usb-cdc" | "replay";
export type TrackKind = "tier" | "irq" | "executor" | "task" | "counter" | "log";

/** The session: the image, how it is read, and whether it is live or a capture played back. */
export interface Hello {
  type: "hello";
  build_id: string;
  elf: string;
  elf_matches: boolean;
  transport: Transport;
  live: boolean;
  tick_hz: number;
  capture_start_ms: number;
}

export interface FieldInfo {
  name: string;
  type: string;
}

export interface SiteInfo {
  id: number;
  kind: "log" | "span" | "counter" | "stat" | "check" | "freeze";
  channel: string;
  level: Level;
  /** The event the format names (its first word in capitals). */
  name?: string;
  format: string;
  fields: FieldInfo[];
  file: string | null;
  line: number | null;
}

export interface TrackInfo {
  id: number;
  kind: TrackKind;
  name: string;
  parent: number | null;
  /** Where the page draws it among the tracks, from the top. */
  order: number;
  /** The stream context whose spans the track holds; null for executors, tasks, counters and the log. */
  context: number | null;
}

export interface ChannelLevel {
  channel: string;
  hash: string;
  level: Level;
}

/** `[t_ns, site, text, fields]` */
export type EventRow = [number, number | null, string, Record<string, unknown>];
/** `[track, t_begin, t_end (null while open), site, text]` */
export type SpanRow = [number, number, number | null, number | null, string];

export interface Batch {
  type: "batch";
  events: EventRow[];
  spans: SpanRow[];
  /** `[track, t_ns, value]` */
  samples: [number, number, number][];
  /** `[t_ns, frames lost]` */
  drops: [number, number][];
  /** The time range a range request asked for, when this batch answers one. */
  range?: { t0: number; t1: number };
  /** `[t_ns, label]`: marks put in the capture; each is also a line among the events. */
  marks?: [number, string][];
}

export interface Frame {
  addr: string;
  function: string | null;
  file: string | null;
  line: number | null;
}

export interface Fault {
  type: "fault";
  t_ns: number;
  site: number | null;
  text: string;
  file: string | null;
  line: number | null;
  ecode: string | null;
  build_id: string;
  backtrace: Frame[];
}

export interface Status {
  type: "status";
  bytes_per_s: number;
  frames_per_s: number;
  drops: number;
  capture_bytes: number;
  link: string;
  /** The newest device time the command has seen; null before the first frame. */
  now_ns: number | null;
  /** The image's first device time the command saw: the capture holds nothing before it. */
  first_ns?: number | null;
  /** What the ring still held after a fault, once the command has halted the core and read it: the first row's time
   *  (null when the stream had brought every row already) and how many log lines. */
  postmortem?: { from_ns: number | null; events: number };
}

export type Out =
  | Hello
  | { type: "sites"; sites: SiteInfo[] }
  | { type: "tracks"; tracks: TrackInfo[] }
  | { type: "channels"; channels: ChannelLevel[] }
  | Batch
  | Fault
  | { type: "error"; message: string }
  | Status;

export type In =
  | { type: "set_level"; channel: string; level: Level }
  | { type: "range"; t0: number; t1: number }
  | { type: "record"; action: "start" | "stop" | "split" }
  | { type: "mark"; label: string };
