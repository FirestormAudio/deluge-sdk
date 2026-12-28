import { blockAt, blocks, counterSteps, rows, TASKS_COLLAPSE_AT } from "./layout";
import type { SpanRow, TrackInfo } from "./protocol";

const t = (id: number, kind: TrackInfo["kind"], name: string, order = id, parent: number | null = null): TrackInfo => ({
  id,
  kind,
  name,
  parent,
  order,
  context: null,
});

test("rows come in groups: tiers, interrupts, tasks, counters, then marks and drops", () => {
  const r = rows(
    [
      t(0, "counter", "voices"),
      t(1, "irq", "IRQ 73"),
      t(2, "tier", "audio"),
      t(3, "executor", "main"),
      t(4, "task", "blink", 4, 3),
    ],
    false,
  );
  expect(r.map((x) => x.group)).toEqual(["tiers", "interrupts", "tasks", "tasks", "counters", "marks"]);
});

test("a task row follows its executor's", () => {
  const r = rows(
    [t(3, "executor", "a"), t(5, "executor", "b"), t(4, "task", "under a", 4, 3), t(6, "task", "under b", 6, 5)],
    false,
  );
  expect(r.filter((x) => x.group === "tasks").map((x) => x.label)).toEqual(["a", "under a", "b", "under b"]);
});

test("many tasks of an executor collapse to one row that counts them, until expanded", () => {
  const tasks = Array.from({ length: TASKS_COLLAPSE_AT + 1 }, (_, i) => t(10 + i, "task", `t${i}`, 10 + i, 3));
  const collapsed = rows([t(3, "executor", "main"), ...tasks], false).filter((x) => x.collapsed !== undefined);
  expect(collapsed).toHaveLength(1);
  expect(collapsed[0].collapsed).toBe(TASKS_COLLAPSE_AT + 1);
  expect(collapsed[0].tracks).toHaveLength(TASKS_COLLAPSE_AT + 1);
  expect(rows([t(3, "executor", "main"), ...tasks], true)[0].toggles).toBe(true);
  expect(rows([t(3, "executor", "main"), tasks[0]], false)[0].toggles).toBeUndefined();
  expect(rows([t(3, "executor", "main"), ...tasks], true).filter((x) => x.group === "tasks")).toHaveLength(
    TASKS_COLLAPSE_AT + 2,
  );
});

test("the log track draws no row", () => {
  expect(rows([t(0, "log", "log")], false).map((x) => x.group)).toEqual(["marks"]);
});

test("a span is a block where its time falls, clipped to the view", () => {
  const b = blocks([[0, 25, 75, 16, "s"]], 0, 100, 200, 100);
  expect(b).toEqual([{ x0: 50, x1: 150, span: [0, 25, 75, 16, "s"], count: 1 }]);
  expect(blocks([[0, -50, 50, 16, "s"]], 0, 100, 100, 100)[0].x0).toBe(0);
});

test("an open span runs to now", () => {
  expect(blocks([[0, 50, null, 16, "s"]], 0, 100, 100, 80)[0].x1).toBe(80);
});

test("spans narrower than a pixel merge into density blocks that count them", () => {
  const tiny: SpanRow[] = Array.from({ length: 50 }, (_, i) => [0, i * 0.1, i * 0.1 + 0.05, 16, "t"]);
  const b = blocks(tiny, 0, 100, 100, 100);
  expect(b.length).toBeLessThan(10);
  expect(b.reduce((n, x) => n + x.count, 0)).toBe(50);
  expect(b.every((x) => x.span === null)).toBe(true);
});

test("spans out of view draw nothing", () => {
  expect(blocks([[0, 200, 300, 16, "s"]], 0, 100, 100, 400)).toEqual([]);
});

test("a point in a block finds its span; a point in a gap or a density block finds none", () => {
  const byRow = [
    [
      { x0: 10, x1: 20, span: [0, 1, 2, 16, "s"] as SpanRow, count: 1 },
      { x0: 30, x1: 31, span: null, count: 9 },
    ],
  ];
  expect(blockAt(byRow, 15, 5, 18)?.[4]).toBe("s");
  expect(blockAt(byRow, 25, 5, 18)).toBeNull();
  expect(blockAt(byRow, 30.5, 5, 18)).toBeNull();
  expect(blockAt(byRow, 15, 40, 18)).toBeNull();
});

test("a counter's steps carry its value in from before the view and hold it to the end", () => {
  const s: [number, number, number][] = [
    [1, 0, 5],
    [1, 10, 7],
    [1, 30, 2],
    [1, 50, 9],
  ];
  // value 7 since t=10 carries into a view starting at 20; 2 holds from 30 to the end (40)
  expect(counterSteps(s, 20, 40, 45)).toEqual({
    points: [
      [20, 7],
      [30, 7],
      [30, 2],
      [40, 2],
    ],
    max: 7,
  });
  // nothing before the view and nothing in it: no line
  expect(counterSteps(s, -20, -10, 45).points).toEqual([]);
  // a view wholly after the last sample holds its value, up to the newest time only
  expect(counterSteps(s, 60, 80, 70)).toEqual({
    points: [
      [60, 9],
      [70, 9],
    ],
    max: 9,
  });
});

test("a counter's largest value is found over many samples without spreading them", () => {
  const s = Array.from({ length: 300_000 }, (_, i): [number, number, number] => [1, i, i % 1000]);
  expect(counterSteps(s, 0, 299_999, 299_999).max).toBe(999);
});

test("a lone span too short to see stays a span, to hover and click", () => {
  const s: SpanRow = [0, 500, 501, 16, "tick"];
  const [b] = blocks([s], 0, 1e6, 100, 1e6);
  expect(b.span).toBe(s);
  expect(blockAt([[b]], b.x0, 1, 18)).toBe(s);
  const two = blocks([s, [0, 502, 503, 16, "tock"]], 0, 1e6, 100, 1e6);
  expect(two).toHaveLength(1);
  expect(two[0].span).toBeNull();
});
