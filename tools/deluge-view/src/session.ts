import { batch as together, signal } from "@preact/signals";
import {
  LINK_HALTED,
  type ChannelLevel,
  type Fault,
  type Hello,
  type In,
  type Level,
  type Out,
  type SiteInfo,
  type Status,
  type TrackInfo,
} from "./protocol";
import { EventWindow, lowerBound, type Limits } from "./window";

/** How far behind the newest time the page asks for when it joins: enough to fill a screen, not the whole capture. */
export const JOIN_SPAN_NS = 30e9;

/** The session as the page knows it, fed by the command's messages; the UI reads its signals. */
export class Session {
  readonly hello = signal<Hello | null>(null);
  readonly sites = signal(new Map<number, SiteInfo>());
  readonly tracks = signal<TrackInfo[]>([]);
  readonly channels = signal<ChannelLevel[]>([]);
  /** Levels asked of the device and not yet confirmed, by channel. */
  readonly pending = signal(new Map<string, Level>());
  readonly status = signal<Status | null>(null);
  readonly faults = signal<Fault[]>([]);
  readonly errors = signal<string[]>([]);
  /** Each image the stream ran, from the newest time when it began: the timeline draws a divider there. */
  readonly images = signal<{ at: number; build_id: string }[]>([]);
  /** The time of the first event read from the halted core after a fault. */
  readonly postmortemFrom = signal<number | null>(null);
  /** The window's version, as a signal: views that draw from the window watch it. */
  readonly windowVersion = signal(0);
  readonly window: EventWindow;
  private joined = false;

  /** @p send carries the page's requests to the command; @p limits bound the window. */
  constructor(
    private readonly send: (m: In) => void,
    limits?: Limits,
    /** How far behind the newest time the page asks for when it joins. */
    private readonly joinSpanNs = JOIN_SPAN_NS,
  ) {
    this.window = new EventWindow(limits);
  }

  receive(m: Out): void {
    together(() => {
      switch (m.type) {
        case "hello":
          this.onHello(m);
          break;
        case "sites":
          this.sites.value = new Map(m.sites.map((s) => [s.id, s]));
          break;
        case "tracks": {
          const byId = new Map(this.tracks.value.map((t) => [t.id, t]));
          for (const t of m.tracks) byId.set(t.id, t);
          this.tracks.value = [...byId.values()].sort((a, b) => a.order - b.order);
          break;
        }
        case "channels": {
          this.channels.value = m.channels;
          const pending = new Map(this.pending.value);
          for (const c of m.channels) if (pending.get(c.channel) === c.level) pending.delete(c.channel);
          this.pending.value = pending;
          break;
        }
        case "batch":
          if (m.postmortem && this.postmortemFrom.value === null && m.events.length)
            this.postmortemFrom.value = m.events[0][0];
          this.window.add(m);
          this.windowVersion.value = this.window.version;
          break;
        case "fault":
          this.faults.value = [...this.faults.value, m];
          break;
        case "error":
          this.errors.value = [...this.errors.value, m.message];
          this.pending.value = new Map();
          break;
        case "status":
          this.status.value = m;
          if (m.now_ns !== null) {
            this.window.reach(m.now_ns);
            this.windowVersion.value = this.window.version;
          }
          if (!this.joined && m.now_ns !== null) {
            this.joined = true;
            this.wantRange(Math.max(0, m.now_ns - this.joinSpanNs), m.now_ns);
          }
          break;
      }
    });
  }

  /** The socket came back: the command tells the session again, and the page asks for its window again. */
  reconnected(): void {
    this.joined = false;
  }

  /** How many lines came from the halted core's ring after a fault: null until the command has halted it, 0 when the
   *  ring held nothing the stream had not already brought. */
  postmortemLines(): number | null {
    if (this.status.value?.link !== LINK_HALTED) return null;
    const from = this.postmortemFrom.value;
    if (from === null) return 0;
    const events = this.window.events;
    return events.length - lowerBound(events, from, (e) => e[0]);
  }

  wantRange(t0: number, t1: number): void {
    this.send({ type: "range", t0, t1 });
  }

  setLevel(channel: string, level: Level): void {
    this.pending.value = new Map(this.pending.value).set(channel, level);
    this.send({ type: "set_level", channel, level });
  }

  mark(label: string): void {
    this.send({ type: "mark", label });
  }

  dismissErrors(): void {
    this.errors.value = [];
  }

  /** Another image's hello clears what the last one left; the same one's, sent again on reconnecting, changes nothing. */
  private onHello(m: Hello): void {
    const known = this.hello.value;
    if (known?.build_id !== m.build_id) {
      if (known) {
        this.window.clear();
        this.windowVersion.value = this.window.version;
        this.faults.value = [];
        this.postmortemFrom.value = null;
      }
      this.images.value = [...this.images.value, { at: this.window.newest, build_id: m.build_id }];
    }
    this.hello.value = m;
  }
}
