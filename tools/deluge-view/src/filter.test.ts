import { contextChoices, eventPasses, NO_FILTER, spanDimmed } from "./filter";
import { parse, type Subject } from "./query";
import type { SiteInfo, TrackInfo } from "./protocol";

const site = (id: number, channel: string, level: SiteInfo["level"], name?: string): SiteInfo => ({
  id,
  kind: "log",
  channel,
  level,
  name,
  format: "",
  fields: [],
  file: null,
  line: null,
});
const sites = new Map([
  [16, site(16, "audio", "debug")],
  [20, site(20, "storage", "warn", "STORAGE-OPEN")],
]);
const q = (src: string): ((s: Subject) => boolean) => {
  const r = parse(src);
  if (!r.ok) throw new Error(r.error);
  return r.match;
};
const all = q("");

test("no filter passes every line", () => {
  expect(eventPasses(NO_FILTER, all, [1, 16, "x", {}], sites)).toBe(true);
  expect(eventPasses(NO_FILTER, all, [1, null, "a view note", {}], sites)).toBe(true);
});

test("a channel chip keeps its channel's lines and lines of no site", () => {
  const f = { ...NO_FILTER, channels: new Set(["storage"]) };
  expect(eventPasses(f, all, [1, 16, "x", {}], sites)).toBe(false);
  expect(eventPasses(f, all, [1, 20, "x", {}], sites)).toBe(true);
  expect(eventPasses(f, all, [1, null, "note", {}], sites)).toBe(true);
});

test("the minimum level drops finer lines", () => {
  const f = { ...NO_FILTER, minLevel: "info" as const };
  expect(eventPasses(f, all, [1, 16, "x", {}], sites)).toBe(false);
  expect(eventPasses(f, all, [1, 20, "x", {}], sites)).toBe(true);
});

test("the query sees a line's event name and fields", () => {
  expect(
    eventPasses(NO_FILTER, q("STORAGE-OPEN path~a"), [1, 20, "STORAGE-OPEN a.wav", { path: "a.wav" }], sites),
  ).toBe(true);
  expect(eventPasses(NO_FILTER, q("STORAGE-OPEN path~a"), [1, 16, "x", { path: "a.wav" }], sites)).toBe(false);
});

test("the context menu dims spans on other contexts' tracks and leaves the log alone", () => {
  const tracks = new Map<number, TrackInfo>([
    [0, { id: 0, kind: "tier", name: "audio", parent: null, order: 0, context: 2 }],
    [1, { id: 1, kind: "irq", name: "irq 73", parent: null, order: 1, context: 16 }],
  ]);
  const f = { ...NO_FILTER, context: 16 };
  expect(spanDimmed(f, [0, 1, 2, 16, "render"], tracks, sites)).toBe(true);
  expect(spanDimmed(f, [1, 1, 2, 16, "irq"], tracks, sites)).toBe(false);
  expect(eventPasses(f, all, [1, 16, "x", {}], sites)).toBe(true);
});

test("a channel chip dims spans of other channels", () => {
  const tracks = new Map<number, TrackInfo>();
  const f = { ...NO_FILTER, channels: new Set(["storage"]) };
  expect(spanDimmed(f, [0, 1, 2, 16, "render"], tracks, sites)).toBe(true);
  expect(spanDimmed(NO_FILTER, [0, 1, 2, 16, "render"], tracks, sites)).toBe(false);
});

test("each context is offered once, by its named track when it has one", () => {
  const t = (id: number, kind: TrackInfo["kind"], name: string, context: number | null): TrackInfo => ({
    id,
    kind,
    name,
    parent: null,
    order: id,
    context,
  });
  const choices = contextChoices([
    t(0, "tier", "audio", 2),
    t(1, "tier", "context 16", 16),
    t(2, "irq", "irq 73", 16),
    t(3, "executor", "app", null),
  ]);
  expect(choices).toEqual([
    { context: 2, name: "audio" },
    { context: 16, name: "irq 73" },
  ]);
});
