import type { SpanRow, TrackInfo } from "./protocol";
import { lowerBound, type Sample } from "./window";

export type Group = "tiers" | "interrupts" | "tasks" | "counters" | "marks";
/** One row of the timeline: the tracks it draws (several when tasks are collapsed); `collapsed` counts the tasks a
 *  collapsed row stands for, and `toggles` marks the executor whose many tasks can collapse or expand. */
export type Row = { key: string; label: string; group: Group; tracks: number[]; collapsed?: number; toggles?: true };
/** A span drawn, in pixels; a density block (`span` null) stands for `count` spans too narrow to draw alone. */
export type Block = { x0: number; x1: number; span: SpanRow | null; count: number };

/** More tasks than this under one executor draw as one row, until expanded. */
export const TASKS_COLLAPSE_AT = 8;

const GROUP: Record<TrackInfo["kind"], Group | null> = {
  tier: "tiers",
  irq: "interrupts",
  executor: "tasks",
  task: "tasks",
  counter: "counters",
  log: null,
};
const ORDER: Group[] = ["tiers", "interrupts", "tasks", "counters"];

/** The timeline's rows, top to bottom: each group in the command's order, tasks under their executor, then the row of
 *  marks and drops. The log's track draws no row: its lines are the log's. */
export function rows(tracks: readonly TrackInfo[], expandedTasks: boolean): Row[] {
  const sorted = [...tracks].sort((a, b) => a.order - b.order);
  const out: Row[] = [];
  for (const g of ORDER) {
    for (const t of sorted.filter((x) => GROUP[x.kind] === g && x.kind !== "task")) {
      const tasks = sorted.filter((x) => x.kind === "task" && x.parent === t.id);
      const many = t.kind === "executor" && tasks.length > TASKS_COLLAPSE_AT;
      out.push({
        key: `t${t.id}`,
        label: t.name,
        group: g,
        tracks: [t.id],
        ...(many ? { toggles: true as const } : {}),
      });
      if (t.kind !== "executor") continue;
      if (!expandedTasks && tasks.length > TASKS_COLLAPSE_AT) {
        out.push({
          key: `c${t.id}`,
          label: `${tasks.length} tasks`,
          group: g,
          tracks: tasks.map((x) => x.id),
          collapsed: tasks.length,
        });
      } else {
        for (const k of tasks) out.push({ key: `t${k.id}`, label: k.name, group: g, tracks: [k.id] });
      }
    }
  }
  out.push({ key: "marks", label: "marks · drops", group: "marks", tracks: [] });
  return out;
}

/**
 * @p spans (one row's, by begin) as blocks in a view of @p t0..@p t1 that is @p width pixels wide, an open span
 * running to @p now. Spans under a pixel merge with their neighbours into density blocks, so a zoomed-out row costs
 * its width in blocks, not its spans.
 */
export function blocks(spans: readonly SpanRow[], t0: number, t1: number, width: number, now: number): Block[] {
  const scale = width / (t1 - t0);
  const out: Block[] = [];
  let run: Block | null = null;
  for (const s of spans) {
    const end = s[2] ?? now;
    if (end < t0 || s[1] > t1) continue;
    const x0 = Math.max(0, (s[1] - t0) * scale);
    const x1 = Math.min(width, (end - t0) * scale);
    if (x1 - x0 >= 1) {
      if (run) {
        out.push(run);
        run = null;
      }
      out.push({ x0, x1, span: s, count: 1 });
    } else if (run && x0 <= run.x1 + 1) {
      run.x1 = Math.max(run.x1, x1, run.x0 + 1);
      run.count++;
      run.span = null;
    } else {
      if (run) out.push(run);
      // A run of one is that span, drawn a pixel wide; more make a density block.
      run = { x0, x1: Math.max(x1, x0 + 1), span: s, count: 1 };
    }
  }
  if (run) out.push(run);
  return out;
}

/** The span drawn at (@p x, @p y) among @p byRow (each row's blocks, rows @p rowH pixels tall); none in a gap or on a
 *  density block. */
export function blockAt(byRow: readonly (readonly Block[])[], x: number, y: number, rowH: number): SpanRow | null {
  const row = byRow[Math.floor(y / rowH)];
  if (!row) return null;
  for (const b of row) if (b.span && x >= b.x0 && x <= b.x1) return b.span;
  return null;
}

/**
 * A counter's line over @p t0..@p t1 as steps: the value of the last sample before the view carried in, each value
 * held until the next sample, the last held to the view's end or the newest time @p end, whichever is first; with the
 * largest value shown, for scaling. No points when no sample is at or before the view's end.
 */
export function counterSteps(
  samples: readonly Sample[],
  t0: number,
  t1: number,
  end: number,
): { points: [number, number][]; max: number } {
  const stop = Math.min(t1, end);
  const points: [number, number][] = [];
  let max = 0;
  let value: number | null = null;
  for (let i = Math.max(0, lowerBound(samples, t0 + 1, (s) => s[1]) - 1); i < samples.length; i++) {
    const [, t, v] = samples[i];
    if (t > stop) break;
    const x = Math.max(t, t0);
    if (value === null) points.push([x, v]);
    else points.push([x, value], [x, v]);
    value = v;
    max = Math.max(max, Math.abs(v));
  }
  if (value !== null && stop > points[points.length - 1][0]) points.push([stop, value]);
  return { points, max };
}
