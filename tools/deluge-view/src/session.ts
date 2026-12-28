import { batch as together, computed, signal } from "@preact/signals";
import {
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
import { EventWindow, type Limits } from "./window";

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
  /** Each image the stream ran and its first time (null until the window has a row of it): the timeline draws a
   *  divider where each after the first began. */
  readonly images = signal<{ at: number | null; build_id: string }[]>([]);
  /** What the halted core's ring held after a fault, once the command has read it. */
  readonly postmortem = computed(() => this.status.value?.postmortem ?? null);
  /** Whether the page's socket to the command is open. */
  readonly connected = signal(false);
  /** The window's version, as a signal: views that draw from the window watch it. */
  readonly windowVersion = signal(0);
  readonly window: EventWindow;
  private joined = false;

  /** @p send carries the page's requests to the command; @p limits bound the window. */
  constructor(
    private readonly send: (m: In) => void,
    limits?: Partial<Limits>,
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
          // Sent as they first appear: the image's tracks so far, then each new one.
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
          this.window.add(m);
          this.windowVersion.value = this.window.version;
          this.placeImage();
          break;
        case "fault":
          // A reconnect's introduction says the image's faults again.
          if (!this.faults.value.some((f) => f.t_ns === m.t_ns && f.site === m.site && f.text === m.text))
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
            this.placeImage();
          }
          if (!this.joined && m.now_ns !== null) {
            this.joined = true;
            this.wantRange(Math.max(0, m.now_ns - this.joinSpanNs), m.now_ns);
          }
          break;
      }
    });
  }

  /** The socket opened; @p again when it had been open before: the command tells the session again, and the page
   *  asks for its window again. */
  linkUp(again: boolean): void {
    this.connected.value = true;
    if (again) this.joined = false;
  }

  linkDown(): void {
    this.connected.value = false;
  }

  /** Lets go of a range the log reached back for: the window's limits apply again. */
  release(): void {
    this.window.release();
    this.windowVersion.value = this.window.version;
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

  /** The newest image's first time, once the window holds a row of it. */
  private placeImage(): void {
    const images = this.images.peek();
    const last = images[images.length - 1];
    if (!last || last.at !== null || (!this.window.events.length && !this.window.newest)) return;
    this.images.value = [...images.slice(0, -1), { ...last, at: this.window.oldest }];
  }

  /** Another image's hello clears what the last one left; the same one's, sent again on reconnecting, changes nothing. */
  private onHello(m: Hello): void {
    const known = this.hello.value;
    if (known?.build_id !== m.build_id) {
      if (known) {
        this.window.clear();
        this.windowVersion.value = this.window.version;
        this.faults.value = [];
        this.tracks.value = [];
      }
      this.images.value = [...this.images.value, { at: null, build_id: m.build_id }];
    }
    this.hello.value = m;
  }
}
