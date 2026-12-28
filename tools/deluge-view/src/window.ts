import type { Batch, EventRow, SpanRow } from "./protocol";

export type Sample = [track: number, t: number, value: number];
export type Drop = [t: number, count: number];
export interface Limits {
  maxEvents: number;
  maxSpanNs: number;
}

/** About two million events or ten minutes of device time, whichever the stream reaches first. */
export const DEFAULT_LIMITS: Limits = { maxEvents: 2_000_000, maxSpanNs: 600e9 };

/** The first index in @p rows whose time (by @p at) is at least @p t; rows are in time order. */
export function lowerBound<T>(rows: readonly T[], t: number, at: (r: T) => number): number {
  let lo = 0;
  let hi = rows.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (at(rows[mid]) < t) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/** A span sent open is the same span when it arrives closed: same begin, site and text on its track. */
const spanKey = (s: SpanRow) => `${s[1]}|${s[3]}|${s[4]}`;

/**
 * What the page holds of the stream: events, spans, samples and drops in time order, bounded by its limits. Live
 * batches append; a batch answering a `range` replaces what the window had inside that range. The time limit trims
 * against live time only, so an older range fetched by scrolling back stays until live time moves on.
 */
export class EventWindow {
  events: EventRow[] = [];
  drops: Drop[] = [];
  /** The newest device time live batches reached. */
  newest = 0;
  /** Bumped by every change, so views know to redraw. */
  version = 0;
  /** How many events trimming has taken from the front, ever: an index from before is this much less now. */
  shifted = 0;
  /** Bumped by every change but appending and trimming (a range merged, a late event placed, a clear): indices from
   *  before mean nothing after it. */
  edits = 0;
  private spans = new Map<number, Map<string, SpanRow>>();
  private samples = new Map<number, Sample[]>();

  constructor(private readonly limits: Limits = DEFAULT_LIMITS) {}

  /** The oldest event's time; the newest time when there is none. */
  get oldest(): number {
    return this.events.length ? this.events[0][0] : this.newest;
  }

  /** Track @p track's spans by begin. */
  spansOf(track: number): readonly SpanRow[] {
    return [...(this.spans.get(track)?.values() ?? [])].sort((a, b) => a[1] - b[1]);
  }

  samplesOf(track: number): readonly Sample[] {
    return this.samples.get(track) ?? [];
  }

  add(b: Batch): void {
    let last = 0;
    if (b.range) {
      const lo = lowerBound(this.events, b.range.t0, (e) => e[0]);
      const hi = lowerBound(this.events, b.range.t1 + 1, (e) => e[0]);
      // One answer may hold more events than a call can take as arguments, so no spread.
      this.events = this.events.slice(0, lo).concat(b.events, this.events.slice(hi));
      this.edits++;
    } else {
      for (const e of b.events) {
        this.insertEvent(e);
        last = Math.max(last, e[0]);
      }
    }
    for (const s of b.spans) {
      let m = this.spans.get(s[0]);
      if (!m) this.spans.set(s[0], (m = new Map()));
      m.set(spanKey(s), s);
      last = Math.max(last, s[2] ?? s[1]);
    }
    for (const s of b.samples) {
      let list = this.samples.get(s[0]);
      if (!list) this.samples.set(s[0], (list = []));
      list.splice(lowerBound(list, s[1] + 1, (x) => x[1]), 0, s);
      last = Math.max(last, s[1]);
    }
    for (const d of b.drops) {
      this.drops.splice(lowerBound(this.drops, d[0] + 1, (x) => x[0]), 0, d);
      last = Math.max(last, d[0]);
    }
    if (!b.range) this.newest = Math.max(this.newest, last);
    this.trim();
    this.version++;
  }

  /** Moves the newest time on to @p t, which the command reports even when no batch carried it. */
  reach(t: number): void {
    if (t <= this.newest) return;
    this.newest = t;
    this.trim();
    this.version++;
  }

  clear(): void {
    this.edits++;
    this.events = [];
    this.drops = [];
    this.spans.clear();
    this.samples.clear();
    this.newest = 0;
    this.version++;
  }

  /** Events arrive in time order but for the odd late frame, which goes where its time puts it. */
  private insertEvent(e: EventRow): void {
    const n = this.events.length;
    if (!n || this.events[n - 1][0] <= e[0]) {
      this.events.push(e);
    } else {
      this.events.splice(lowerBound(this.events, e[0] + 1, (x) => x[0]), 0, e);
      this.edits++;
    }
  }

  private trim(): void {
    const floor = this.newest - this.limits.maxSpanNs;
    const cut = Math.max(
      this.events.length - this.limits.maxEvents,
      lowerBound(this.events, floor, (e) => e[0]),
    );
    if (cut > 0) {
      this.events.splice(0, cut);
      this.shifted += cut;
    }
    for (const m of this.spans.values()) {
      for (const [k, s] of m) if (s[2] !== null && s[2] < floor) m.delete(k);
    }
    for (const [k, list] of this.samples) {
      const from = lowerBound(list, floor, (x) => x[1]);
      if (from) this.samples.set(k, list.slice(from));
    }
    const from = lowerBound(this.drops, floor, (x) => x[0]);
    if (from) this.drops = this.drops.slice(from);
  }
}
