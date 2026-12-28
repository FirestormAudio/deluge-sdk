import { initialView, MIN_WIDTH_NS, step } from "./follow";

test("following, the right edge is now", () => {
  const v = step(initialView(10e9, 4e9), { kind: "now", now: 12e9 }, 12e9);
  expect(v).toMatchObject({ mode: "follow", t0: 8e9, t1: 12e9 });
});

test("zooming freezes the view about the point zoomed at", () => {
  const v = step(initialView(10e9, 4e9), { kind: "zoom", at: 8e9, factor: 0.5 }, 10e9);
  expect(v.mode).toBe("frozen");
  expect([v.t0, v.t1]).toEqual([7e9, 9e9]);
});

test("frozen, time passing moves nothing", () => {
  const frozen = step(initialView(10e9), { kind: "pan", dt: -1e9 }, 10e9);
  expect(frozen.mode).toBe("frozen");
  expect(step(frozen, { kind: "now", now: 20e9 }, 20e9)).toEqual(frozen);
});

test("selecting freezes and puts the cursor there, keeping the view", () => {
  const v0 = initialView(10e9);
  const v = step(v0, { kind: "select", t: 3e9 }, 10e9);
  expect(v).toMatchObject({ mode: "frozen", cursor: 3e9, t0: v0.t0, t1: v0.t1 });
});

test("selecting outside the view brings it into view at the same width", () => {
  const v = step(initialView(10e9, 4e9), { kind: "select", t: 1e9 }, 10e9);
  expect(v.t0 <= 1e9 && 1e9 <= v.t1).toBe(true);
  expect(v.t1 - v.t0).toBe(4e9);
});

test("back to live keeps the width and follows now again", () => {
  const z = step(initialView(10e9, 4e9), { kind: "zoom", at: 8e9, factor: 0.5 }, 10e9);
  const v = step(z, { kind: "live" }, 30e9);
  expect(v).toMatchObject({ mode: "follow", t0: 28e9, t1: 30e9 });
});

test("a fault freezes on it with the cursor there, the fault in view", () => {
  const v = step(initialView(10e9, 4e9), { kind: "fault", t: 9.5e9 }, 10e9);
  expect(v.mode).toBe("frozen");
  expect(v.cursor).toBe(9.5e9);
  expect(v.t0 <= 9.5e9 && 9.5e9 <= v.t1).toBe(true);
});

test("zoom stops at the narrowest width", () => {
  let v = initialView(10e9, 4e9);
  for (let i = 0; i < 100; i++) v = step(v, { kind: "zoom", at: 9e9, factor: 0.1 }, 10e9);
  expect(v.t1 - v.t0).toBeGreaterThanOrEqual(MIN_WIDTH_NS);
});

test("freezing stops following where the view is, the cursor untouched", () => {
  const v0 = initialView(10e9, 4e9);
  const v = step(v0, { kind: "freeze" }, 10e9);
  expect(v).toEqual({ ...v0, mode: "frozen" });
  expect(step(v, { kind: "now", now: 20e9 }, 20e9)).toEqual(v);
});
