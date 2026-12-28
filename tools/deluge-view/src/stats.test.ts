import { counterTotal, exportUrl, windowStats } from "./stats";
import type { Sample } from "./window";

test("stats are over the samples in the window only", () => {
  const s: Sample[] = [
    [1, 5, 100],
    [1, 10, 2],
    [1, 20, 4],
    [1, 30, 9],
  ];
  expect(windowStats(s, 10, 20)).toEqual({ n: 2, mean: 3, max: 4, last: 4 });
  expect(windowStats(s, 40, 50)).toBeNull();
});

test("an export link carries the key and, for a window, its range in whole ns", () => {
  const page = { href: "http://h:1/?key=abc", search: "?key=abc" };
  expect(exportUrl("perfetto", page)).toBe("http://h:1/export/perfetto?key=abc");
  expect(exportUrl("jsonl", page, { t0: 1.4, t1: 2.6 })).toBe("http://h:1/export/jsonl?key=abc&t0=1&t1=3");
  expect(exportUrl("perfetto", page, { t0: -5, t1: 2 })).toBe("http://h:1/export/perfetto?key=abc&t0=0&t1=2");
});

test("a counter's total over the view is its change: the last value in view less the one carried in", () => {
  const s: Sample[] = [
    [1, 5, 100],
    [1, 10, 104],
    [1, 20, 110],
    [1, 30, 150],
  ];
  expect(counterTotal(s, 8, 25)).toBe(10);
  expect(counterTotal(s, 0, 25)).toBe(110);
  expect(counterTotal(s, 40, 50)).toBe(0);
  expect(counterTotal(s, -10, -5)).toBeNull();
});
