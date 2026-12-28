import type { Batch, EventRow, SpanRow } from "./protocol";

export type Sample = [track: number, t: number, value: number];
export type Drop = [t: number, count: number];
export type Mark = [t: number, label: string];
export interface Limits {
  maxEvents: number;
  maxSpanNs: number;
  /** Spans, and samples, each track holds. */
  maxPerTrack: number;
}

/** About two million events or ten minutes of device time, whichever the stream reaches first; half a million spans
 *  and samples a track. */
export const DEFAULT_LIMITS: Limits = { maxEvents: 2_000_000, maxSpanNs: 600e9, maxPerTrack: 500_000 };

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

/** Replaces the rows of @p rows (in time order by @p at) inside @p t0..@p t1 with @p fresh (in time order). */
function replaceIn<T>(rows: T[], t0: number, t1: number, fresh: readonly T[], at: (r: T) => number): T[] {
  const lo = lowerBound(rows, t0, at);
  const hi = lowerBound(rows, t1 + 1, at);
  // One answer may hold more rows than a call can take as arguments, so no spread.
  return rows.slice(0, lo).concat(fresh, rows.slice(hi));
}

/** Places @p row by its time (by @p at) among @p rows: at the end, but for the odd late one. */
function place<T>(rows: T[], row: T, at: (r: T) => number): boolean {
  const n = rows.length;
  if (!n || at(rows[n - 1]) <= at(row)) {
    rows.push(row);
    return false;
  }
  rows.splice(lowerBound(rows, at(row) + 1, at), 0, row);
  return true;
}

/** A span sent open is the same span when it arrives closed: same begin, site and text on its track. */
const sameSpan = (a: SpanRow, b: SpanRow) => a[1] === b[1] && a[3] === b[3] && a[4] === b[4];
const begin = (s: SpanRow) => s[1];

/** One track's spans by begin, with what finding a view's spans needs: the longest closed one, the open ones. */
class SpanTrack {
  rows: SpanRow[] = [];
  open = new Set<SpanRow>();
  longest = 0;

  /** Adds @p s, or closes the open span it is: a closed span is never opened again by a late open copy. */
  add(s: SpanRow): void {
    for (let i = lowerBound(this.rows, s[1], begin); i < this.rows.length && this.rows[i][1] === s[1]; i++) {
      const had = this.rows[i];
      if (!sameSpan(had, s)) continue;
      if (had[2] !== null && s[2] === null) return;
      this.rows[i] = s;
      this.open.delete(had);
      this.note(s);
      return;
    }
    place(this.rows, s, begin);
    this.note(s);
  }

  /** A range answer's spans in place of those begun inside it: an answer read before a span closed keeps the
   *  window's closed copy. */
  replace(t0: number, t1: number, fresh: readonly SpanRow[]): void {
    const from = Math.min(t0, fresh.length ? fresh[0][1] : t0);
    const lo = lowerBound(this.rows, from, begin);
    const hi = lowerBound(this.rows, t1 + 1, begin);
    const had = this.rows.slice(lo, hi);
    const merged = fresh.map((s) => (s[2] === null ? (had.find((h) => sameSpan(h, s) && h[2] !== null) ?? s) : s));
    for (const h of had) this.open.delete(h);
    this.rows = this.rows.slice(0, lo).concat(merged, this.rows.slice(hi));
    for (const s of merged) this.note(s);
  }

  /** The spans that overlap @p t0..@p t1. */
  within(t0: number, t1: number): SpanRow[] {
    const lo = lowerBound(this.rows, t0 - this.longest, begin);
    const hi = lowerBound(this.rows, t1 + 1, begin);
    const out: SpanRow[] = [];
    for (const s of this.open) if (s[1] < (this.rows[lo]?.[1] ?? Infinity) && s[1] <= t1) out.push(s);
    for (let i = lo; i < hi; i++) {
      const s = this.rows[i];
      if (s[2] === null || s[2] >= t0) out.push(s);
    }
    return out.sort((a, b) => a[1] - b[1]);
  }

  /** Cuts the closed spans that ended before @p floor from the front, and the oldest past @p most. */
  trim(floor: number, most: number): void {
    let cut = Math.max(0, this.rows.length - most);
    while (cut < this.rows.length && this.rows[cut][2] !== null && this.rows[cut][2]! < floor) cut++;
    if (!cut) return;
    for (let i = 0; i < cut; i++) this.open.delete(this.rows[i]);
    this.rows = this.rows.slice(cut);
  }

  private note(s: SpanRow): void {
    if (s[2] === null) this.open.add(s);
    else this.longest = Math.max(this.longest, s[2] - s[1]);
  }
}

const sampleTime = (s: Sample) => s[1];
const rowTime = (r: { 0: number }) => r[0];

/**
 * What the page holds of the stream: events, spans, samples, drops and marks in time order, bounded by its limits.
 * Live batches append; a batch answering a `range` replaces what the window had inside that range. The time limit
 * trims against live time, but a range older than it (one the log reached back for) is held, with as many events
 * again, until the page lets it go.
 */
export class EventWindow {
  events: EventRow[] = [];
  drops: Drop[] = [];
  marks: Mark[] = [];
  /** The newest device time live batches reached. */
  newest = 0;
  /** Bumped by every change, so views know to redraw. */
  version = 0;
  /** How many events trimming has taken from the front, ever: an index from before is this much less now. */
  shifted = 0;
  /** Bumped by every change but appending and trimming (a range merged, a late event placed, a clear): indices from
   *  before mean nothing after it. */
  edits = 0;
  private spans = new Map<number, SpanTrack>();
  private samples = new Map<number, Sample[]>();
  /** The start of the oldest range held past the time limit. */
  private heldFrom: number | null = null;

  private readonly limits: Limits;

  /** @p limits in part: the rest are the defaults. */
  constructor(limits: Partial<Limits> = {}) {
    this.limits = { ...DEFAULT_LIMITS, ...limits };
  }

  /** The oldest event's time; the newest time when there is none. */
  get oldest(): number {
    return this.events.length ? this.events[0][0] : this.newest;
  }

  /** Track @p track's spans by begin. */
  spansOf(track: number): readonly SpanRow[] {
    return this.spans.get(track)?.rows ?? [];
  }

  /** Track @p track's spans that overlap @p t0..@p t1, by begin. */
  spansIn(track: number, t0: number, t1: number): SpanRow[] {
    return this.spans.get(track)?.within(t0, t1) ?? [];
  }

  samplesOf(track: number): readonly Sample[] {
    return this.samples.get(track) ?? [];
  }

  add(b: Batch): void {
    const marks = b.marks ?? [];
    if (b.range) this.merge(b, b.range.t0, b.range.t1, marks);
    else this.append(b, marks);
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

  /** Lets a held range go: the limits apply again. */
  release(): void {
    if (this.heldFrom === null) return;
    this.heldFrom = null;
    this.trim();
    this.version++;
  }

  clear(): void {
    this.edits++;
    this.events = [];
    this.drops = [];
    this.marks = [];
    this.spans.clear();
    this.samples.clear();
    this.heldFrom = null;
    this.newest = 0;
    this.version++;
  }

  private append(b: Batch, marks: readonly Mark[]): void {
    let last = 0;
    for (const e of b.events) {
      if (place(this.events, e, rowTime)) this.edits++;
      last = Math.max(last, e[0]);
    }
    for (const s of b.spans) {
      this.spanTrack(s[0]).add(s);
      last = Math.max(last, s[2] ?? s[1]);
    }
    for (const s of b.samples) {
      place(this.sampleList(s[0]), s, sampleTime);
      last = Math.max(last, s[1]);
    }
    for (const d of b.drops) {
      place(this.drops, d, rowTime);
      last = Math.max(last, d[0]);
    }
    for (const m of marks) place(this.marks, m, rowTime);
    this.newest = Math.max(this.newest, last);
  }

  private merge(b: Batch, t0: number, t1: number, marks: readonly Mark[]): void {
    this.events = replaceIn(this.events, t0, t1, b.events, rowTime);
    this.edits++;
    const byTrack = <T extends { 0: number }>(rows: readonly T[]) => {
      const m = new Map<number, T[]>();
      for (const r of rows) {
        let list = m.get(r[0]);
        if (!list) m.set(r[0], (list = []));
        list.push(r);
      }
      return m;
    };
    const spans = byTrack(b.spans);
    for (const t of new Set([...this.spans.keys(), ...spans.keys()])) {
      this.spanTrack(t).replace(
        t0,
        t1,
        (spans.get(t) ?? []).sort((x, y) => x[1] - y[1]),
      );
    }
    const samples = byTrack(b.samples);
    for (const t of new Set([...this.samples.keys(), ...samples.keys()])) {
      this.samples.set(t, replaceIn(this.sampleList(t), t0, t1, samples.get(t) ?? [], sampleTime));
    }
    this.drops = replaceIn(this.drops, t0, t1, b.drops, rowTime);
    this.marks = replaceIn(this.marks, t0, t1, marks, rowTime);
    if (t0 < this.newest - this.limits.maxSpanNs) this.heldFrom = Math.min(this.heldFrom ?? t0, t0);
  }

  private spanTrack(track: number): SpanTrack {
    let t = this.spans.get(track);
    if (!t) this.spans.set(track, (t = new SpanTrack()));
    return t;
  }

  private sampleList(track: number): Sample[] {
    let list = this.samples.get(track);
    if (!list) this.samples.set(track, (list = []));
    return list;
  }

  private trim(): void {
    const held = this.heldFrom !== null;
    const floor = Math.min(this.newest - this.limits.maxSpanNs, this.heldFrom ?? Infinity);
    const most = held ? 2 * this.limits.maxEvents : this.limits.maxEvents;
    const cut = Math.max(this.events.length - most, lowerBound(this.events, floor, rowTime));
    if (cut > 0) {
      this.events.splice(0, cut);
      this.shifted += cut;
    }
    const perTrack = held ? 2 * this.limits.maxPerTrack : this.limits.maxPerTrack;
    for (const t of this.spans.values()) t.trim(floor, perTrack);
    for (const [k, list] of this.samples) {
      const from = Math.max(list.length - perTrack, lowerBound(list, floor, sampleTime));
      if (from > 0) this.samples.set(k, list.slice(from));
    }
    const drops = lowerBound(this.drops, floor, rowTime);
    if (drops) this.drops = this.drops.slice(drops);
    const marks = lowerBound(this.marks, floor, rowTime);
    if (marks) this.marks = this.marks.slice(marks);
  }
}
