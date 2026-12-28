import { EventWindow } from "./window";
import type { Batch, EventRow } from "./protocol";

const batch = (p: Partial<Batch>): Batch => ({ type: "batch", events: [], spans: [], samples: [], drops: [], ...p });
const ev = (t: number, text = `e${t}`): EventRow => [t, null, text, {}];

test("live batches append in time order", () => {
  const w = new EventWindow();
  w.add(batch({ events: [ev(1), ev(2)] }));
  w.add(batch({ events: [ev(3)] }));
  expect(w.events.map((e) => e[0])).toEqual([1, 2, 3]);
  expect([w.oldest, w.newest]).toEqual([1, 3]);
});

test("a late event is placed by its time", () => {
  const w = new EventWindow();
  w.add(batch({ events: [ev(1), ev(5)] }));
  w.add(batch({ events: [ev(3)] }));
  expect(w.events.map((e) => e[0])).toEqual([1, 3, 5]);
});

test("a range answer replaces what the window had in its span and keeps the rest", () => {
  const w = new EventWindow();
  w.add(batch({ events: [ev(10), ev(20), ev(30)] }));
  w.add(batch({ events: [ev(5), ev(12), ev(20, "again")], range: { t0: 0, t1: 25 } }));
  expect(w.events.map((e) => e[0])).toEqual([5, 12, 20, 30]);
  expect(w.events.filter((e) => e[0] === 20)).toHaveLength(1);
});

test("an open span is replaced when it closes", () => {
  const w = new EventWindow();
  w.add(batch({ spans: [[0, 100, null, 16, "render"]] }));
  w.add(batch({ spans: [[0, 100, 180, 16, "render"]] }));
  expect(w.spansOf(0)).toEqual([[0, 100, 180, 16, "render"]]);
});

test("the window holds at most its event count, dropping the oldest", () => {
  const w = new EventWindow({ maxEvents: 3, maxSpanNs: 1e12 });
  w.add(batch({ events: [ev(1), ev(2), ev(3), ev(4)] }));
  expect(w.events.map((e) => e[0])).toEqual([2, 3, 4]);
});

test("the window holds at most its time span, dropping what ended before it", () => {
  const w = new EventWindow({ maxEvents: 1e6, maxSpanNs: 100 });
  w.add(
    batch({
      events: [ev(0), ev(150)],
      spans: [
        [0, 0, 10, 16, "old"],
        [0, 120, 140, 16, "new"],
      ],
    }),
  );
  expect(w.events.map((e) => e[0])).toEqual([150]);
  expect(w.spansOf(0).map((s) => s[4])).toEqual(["new"]);
});

test("samples and drops are kept per track and in time", () => {
  const w = new EventWindow();
  w.add(
    batch({
      samples: [
        [3, 10, 1],
        [4, 11, 2],
        [3, 12, 5],
      ],
      drops: [[11, 7]],
    }),
  );
  expect(w.samplesOf(3).map((s) => s[2])).toEqual([1, 5]);
  expect(w.drops).toEqual([[11, 7]]);
});

test("every change bumps the version", () => {
  const w = new EventWindow();
  const v = w.version;
  w.add(batch({ events: [ev(1)] }));
  expect(w.version).toBeGreaterThan(v);
});

test("a range answer of hundreds of thousands of events merges whole", () => {
  const w = new EventWindow();
  w.add(batch({ events: [ev(1e9)] }));
  const many = Array.from({ length: 500_000 }, (_, i) => ev(i));
  w.add(batch({ events: many, range: { t0: 0, t1: 499_999 } }));
  expect(w.events).toHaveLength(500_001);
});

test("the newest time can be moved on without events, never back", () => {
  const w = new EventWindow();
  w.add(batch({ events: [ev(10)] }));
  w.reach(50);
  w.reach(20);
  expect(w.newest).toBe(50);
});

test("a range answer's open copy of a span leaves the closed one the window has", () => {
  const w = new EventWindow();
  w.add(batch({ spans: [[0, 100, null, 16, "render"]] }));
  w.add(batch({ spans: [[0, 100, 180, 16, "render"]] }));
  // the answer's read stopped at t1 = 150, while the span was still open
  w.add(batch({ spans: [[0, 100, null, 16, "render"]], range: { t0: 50, t1: 150 } }));
  expect(w.spansOf(0)).toEqual([[0, 100, 180, 16, "render"]]);
});

test("a range answer replaces samples, drops and marks in its span", () => {
  const w = new EventWindow();
  w.add(
    batch({
      samples: [
        [3, 10, 1],
        [3, 30, 2],
      ],
      drops: [[12, 1]],
      marks: [[14, "m"]],
    }),
  );
  w.add(batch({ samples: [[3, 10, 1]], drops: [[12, 1]], marks: [[14, "m"]], range: { t0: 0, t1: 20 } }));
  expect(w.samplesOf(3)).toEqual([
    [3, 10, 1],
    [3, 30, 2],
  ]);
  expect(w.drops).toEqual([[12, 1]]);
  expect(w.marks).toEqual([[14, "m"]]);
});

test("a range older than the time limit is held until the page lets it go", () => {
  const w = new EventWindow({ maxEvents: 1e6, maxSpanNs: 100 });
  w.add(batch({ events: [ev(1000)] }));
  w.add(batch({ events: [ev(10)], spans: [[0, 10, 20, 16, "old"]], range: { t0: 0, t1: 899 } }));
  expect(w.events.map((e) => e[0])).toEqual([10, 1000]);
  w.add(batch({ events: [ev(1001)] }));
  expect(w.events.map((e) => e[0])).toEqual([10, 1000, 1001]);
  expect(w.spansOf(0)).toHaveLength(1);
  w.release();
  expect(w.events.map((e) => e[0])).toEqual([1000, 1001]);
  expect(w.spansOf(0)).toHaveLength(0);
});

test("a held range gets as many events again before the count limit cuts it", () => {
  const w = new EventWindow({ maxEvents: 3, maxSpanNs: 100 });
  w.add(batch({ events: [ev(1000), ev(1001), ev(1002)] }));
  w.add(batch({ events: [ev(1), ev(2), ev(3)], range: { t0: 0, t1: 899 } }));
  expect(w.events).toHaveLength(6);
});

test("the spans in a view include long ones begun before it and open ones", () => {
  const w = new EventWindow();
  w.add(
    batch({
      spans: [
        [0, 0, 500, 16, "long"],
        [0, 10, 20, 16, "short"],
        [0, 30, null, 16, "open"],
        [0, 300, 310, 16, "in"],
        [0, 900, 910, 16, "after"],
      ],
    }),
  );
  expect(
    w
      .spansIn(0, 250, 400)
      .map((s) => s[4])
      .sort(),
  ).toEqual(["in", "long", "open"]);
});

test("each track holds at most its span and sample counts, dropping the oldest", () => {
  const w = new EventWindow({ maxEvents: 1e6, maxSpanNs: 1e12, maxPerTrack: 2 });
  w.add(
    batch({
      spans: [
        [0, 1, 2, 16, "a"],
        [0, 3, 4, 16, "b"],
        [0, 5, 6, 16, "c"],
      ],
      samples: [
        [1, 1, 1],
        [1, 2, 2],
        [1, 3, 3],
      ],
    }),
  );
  expect(w.spansOf(0).map((s) => s[4])).toEqual(["b", "c"]);
  expect(w.samplesOf(1).map((s) => s[1])).toEqual([2, 3]);
});

test("closing an open span among many finds it without a scan of the track", () => {
  const w = new EventWindow();
  const spans = Array.from({ length: 200_000 }, (_, i): [number, number, number, number, string] => [0, i, i, 16, "s"]);
  w.add(batch({ spans }));
  w.add(batch({ spans: [[0, 200_000, null, 16, "r"]] }));
  const t = performance.now();
  for (let i = 0; i < 1000; i++) w.add(batch({ spans: [[0, 200_000 + i, 200_000 + i + 1, 16, "r"]] }));
  expect(performance.now() - t).toBeLessThan(500);
  expect(w.spansIn(0, 200_000, 200_000)).toEqual([[0, 200_000, 200_001, 16, "r"]]);
});
