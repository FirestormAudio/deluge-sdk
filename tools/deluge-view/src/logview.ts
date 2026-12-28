import type { Filter } from "./filter";
import { eventPasses } from "./filter";
import type { SiteInfo } from "./protocol";
import type { Subject } from "./query";
import { lowerBound, type EventWindow } from "./window";

/** Each log row's height in CSS pixels. */
export const ROW_H = 18;
/** Rows drawn beyond the visible ones, above and below, so a scroll shows no gap before the next frame. */
const SPARE = 10;

/**
 * The window's events that pass the filter, as indices into `window.events`, kept up to date as the window changes.
 * While the filter stays the same, events appended are filtered alone and events trimmed from the front shift the
 * indices; anything else (another filter, a range merged, a late event placed) filters the window again.
 */
export class FilteredLog {
  private indices: number[] = [];
  private seen = 0;
  private shifted = 0;
  private edits = -1;
  private filter: Filter | null = null;
  private match: ((s: Subject) => boolean) | null = null;
  private sites: ReadonlyMap<number, SiteInfo> | null = null;

  update(w: EventWindow, filter: Filter, match: (s: Subject) => boolean, sites: ReadonlyMap<number, SiteInfo>): void {
    const same = filter === this.filter && match === this.match && sites === this.sites && w.edits === this.edits;
    let from = 0;
    if (same) {
      const gone = w.shifted - this.shifted;
      if (gone) {
        let keep = 0;
        for (const i of this.indices) if (i >= gone) this.indices[keep++] = i - gone;
        this.indices.length = keep;
      }
      from = Math.max(0, this.seen - gone);
    } else {
      this.indices = [];
    }
    for (let i = from; i < w.events.length; i++) if (eventPasses(filter, match, w.events[i], sites)) this.indices.push(i);
    Object.assign(this, { seen: w.events.length, shifted: w.shifted, edits: w.edits, filter, match, sites });
  }

  /** The passing events' indices into the window, in time order. */
  rows(): readonly number[] {
    return this.indices;
  }

  /** The row whose time is nearest after-or-at @p t (the last row when all are earlier). */
  nearest(w: EventWindow, t: number): number {
    const r = lowerBound(this.indices, t, (i) => w.events[i][0]);
    return Math.min(r, this.indices.length - 1);
  }

  /** The times of passing events in @p t0..@p t1, at most @p most of them (evenly taken when there are more). */
  timesIn(w: EventWindow, t0: number, t1: number, most: number): number[] {
    const lo = lowerBound(this.indices, t0, (i) => w.events[i][0]);
    const hi = lowerBound(this.indices, t1 + 1, (i) => w.events[i][0]);
    const stride = Math.max(1, Math.ceil((hi - lo) / most));
    const out: number[] = [];
    for (let r = lo; r < hi; r += stride) out.push(w.events[this.indices[r]][0]);
    return out;
  }
}

/** The rows to draw for a list scrolled to @p scrollTop, @p height pixels tall, of @p count rows: `[first, end)`. */
export function visibleRange(scrollTop: number, height: number, count: number): [number, number] {
  const first = Math.max(0, Math.floor(scrollTop / ROW_H) - SPARE);
  const end = Math.min(count, Math.ceil((scrollTop + height) / ROW_H) + SPARE);
  return [first, end];
}

/** The log's steps back before the window: each asks for @p stepNs before the earliest time asked for so far (or the
 *  window's oldest, if earlier), so an empty answer does not ask the same again; asking from zero is the last step. */
export class ReachBack {
  private from: number | null = null;
  done = false;

  constructor(private readonly stepNs: number) {}

  /** The range to ask for, `[t0, t1]`, with the window's oldest at @p oldest; null once at zero. */
  next(oldest: number): [number, number] | null {
    if (this.done) return null;
    const from = Math.min(this.from ?? oldest, oldest);
    if (from <= 0) {
      this.done = true;
      return null;
    }
    const t0 = Math.max(0, from - this.stepNs);
    this.from = t0;
    this.done = t0 === 0;
    return [t0, from - 1];
  }

  /** Forgets the steps taken: a new image's times start again. */
  reset(): void {
    this.from = null;
    this.done = false;
  }
}
