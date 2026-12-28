import { FilteredLog, ReachBack, ROW_H, visibleRange } from "./logview";
import { EventWindow } from "./window";
import { NO_FILTER } from "./filter";
import { parse, type Subject } from "./query";
import type { EventRow, SiteInfo } from "./protocol";

const ev = (t: number, text: string): EventRow => [t, null, text, {}];
const add = (w: EventWindow, ...e: EventRow[]) => w.add({ type: "batch", events: e, spans: [], samples: [], drops: [] });
const q = (src: string): ((s: Subject) => boolean) => {
  const r = parse(src);
  if (!r.ok) throw new Error(r.error);
  return r.match;
};
const sites = new Map<number, SiteInfo>();
const texts = (log: FilteredLog, w: EventWindow) => log.rows().map((i) => w.events[i][2]);

test("appended lines are filtered without reading the window again", () => {
  const w = new EventWindow();
  const log = new FilteredLog();
  const match = q("a");
  let calls = 0;
  const counted = (s: Subject) => (calls++, match(s));
  add(w, ev(1, "a"), ev(2, "b"));
  log.update(w, NO_FILTER, counted, sites);
  add(w, ev(3, "a again"));
  log.update(w, NO_FILTER, counted, sites);
  expect(texts(log, w)).toEqual(["a", "a again"]);
  expect(calls).toBe(3);
});

test("another query reads the window again", () => {
  const w = new EventWindow();
  const log = new FilteredLog();
  add(w, ev(1, "a"), ev(2, "b"));
  log.update(w, NO_FILTER, q(""), sites);
  log.update(w, NO_FILTER, q("b"), sites);
  expect(texts(log, w)).toEqual(["b"]);
});

test("lines trimmed from the window's front leave the log, the rest kept in place", () => {
  const w = new EventWindow({ maxEvents: 3, maxSpanNs: 1e12 });
  const log = new FilteredLog();
  const xs = q("/^x/");
  add(w, ev(1, "x1"), ev(2, "y1"), ev(3, "x2"));
  log.update(w, NO_FILTER, xs, sites);
  add(w, ev(4, "y2"));
  log.update(w, NO_FILTER, xs, sites);
  expect(texts(log, w)).toEqual(["x2"]);
});

test("a range answer or a late line reads the window again", () => {
  const w = new EventWindow();
  const log = new FilteredLog();
  const some = q("/^(a|late|older)$/");
  add(w, ev(10, "a"), ev(20, "b"));
  log.update(w, NO_FILTER, some, sites);
  w.add({ type: "batch", events: [ev(5, "older")], spans: [], samples: [], drops: [], range: { t0: 0, t1: 9 } });
  log.update(w, NO_FILTER, some, sites);
  expect(texts(log, w)).toEqual(["older", "a"]);
  add(w, ev(15, "late"));
  log.update(w, NO_FILTER, some, sites);
  expect(texts(log, w)).toEqual(["older", "a", "late"]);
});

test("the row nearest a time is found", () => {
  const w = new EventWindow();
  const log = new FilteredLog();
  add(w, ev(10, "a"), ev(20, "b"), ev(30, "c"));
  log.update(w, NO_FILTER, q(""), sites);
  expect(log.nearest(w, 19)).toBe(1);
  expect(log.nearest(w, 100)).toBe(2);
  expect(log.nearest(w, 0)).toBe(0);
});

test("the passing lines' times in a span are found, at most so many", () => {
  const w = new EventWindow();
  const log = new FilteredLog();
  add(w, ...Array.from({ length: 100 }, (_, i) => ev(i, "x")));
  log.update(w, NO_FILTER, q(""), sites);
  expect(log.timesIn(w, 10, 19, 1000)).toEqual([10, 11, 12, 13, 14, 15, 16, 17, 18, 19]);
  expect(log.timesIn(w, 0, 99, 10).length).toBeLessThanOrEqual(10);
});

test("only the rows in sight are drawn, with some to spare", () => {
  const [first, last] = visibleRange(100 * ROW_H, 10 * ROW_H, 1000);
  expect(first).toBeLessThanOrEqual(100);
  expect(last).toBeGreaterThanOrEqual(110);
  expect(last - first).toBeLessThan(40);
  expect(visibleRange(0, 10 * ROW_H, 3)).toEqual([0, 3]);
});

test("reaching back asks for the time before the earliest asked so far, down to zero", () => {
  const r = new ReachBack(10);
  expect(r.next(25)).toEqual([15, 24]);
  // an empty answer leaves the window's oldest where it was: the next ask goes further back anyway
  expect(r.next(25)).toEqual([5, 14]);
  expect(r.next(25)).toEqual([0, 4]);
  expect(r.done).toBe(true);
  expect(r.next(25)).toBeNull();
});

test("reaching back starts from the window's oldest when it is earlier than asked", () => {
  const r = new ReachBack(10);
  r.next(100);
  expect(r.next(50)).toEqual([40, 49]);
  r.reset();
  expect(r.next(100)).toEqual([90, 99]);
});
