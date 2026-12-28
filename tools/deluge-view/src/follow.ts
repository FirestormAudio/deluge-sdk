/** What the timeline and the log show: a time span, whether it follows the newest time, and the cursor. */
export type View = { mode: "follow" | "frozen"; t0: number; t1: number; cursor: number | null };

export type Action =
  | { kind: "now"; now: number }
  | { kind: "zoom"; at: number; factor: number }
  | { kind: "pan"; dt: number }
  | { kind: "select"; t: number }
  | { kind: "live" }
  | { kind: "freeze" }
  | { kind: "fault"; t: number };

/** The narrowest view: a microsecond. */
export const MIN_WIDTH_NS = 1_000;
export const DEFAULT_WIDTH_NS = 10e9;
/** A fault is shown with this much time before it at most, and a fifth as much after. */
const FAULT_WIDTH_NS = 2e9;

export const initialView = (now: number, width = DEFAULT_WIDTH_NS): View => ({
  mode: "follow",
  t0: now - width,
  t1: now,
  cursor: null,
});

/** The view after @p a, @p now being the newest device time. Any interaction freezes; only "live" follows again. */
export function step(v: View, a: Action, now: number): View {
  const width = v.t1 - v.t0;
  switch (a.kind) {
    case "now":
      return v.mode === "follow" ? { ...v, t0: now - width, t1: now } : v;
    case "zoom": {
      const w = Math.max(MIN_WIDTH_NS, width * a.factor);
      const left = (a.at - v.t0) / width;
      const t0 = a.at - left * w;
      return { ...v, mode: "frozen", t0, t1: t0 + w };
    }
    case "pan":
      return { ...v, mode: "frozen", t0: v.t0 + a.dt, t1: v.t1 + a.dt };
    case "select": {
      if (a.t >= v.t0 && a.t <= v.t1) return { ...v, mode: "frozen", cursor: a.t };
      return { mode: "frozen", t0: a.t - width / 2, t1: a.t + width / 2, cursor: a.t };
    }
    case "live":
      return { ...v, mode: "follow", t0: now - width, t1: now };
    case "freeze":
      return { ...v, mode: "frozen" };
    case "fault": {
      const w = Math.min(width, FAULT_WIDTH_NS);
      return { mode: "frozen", t0: a.t - w * 0.8, t1: a.t + w * 0.2, cursor: a.t };
    }
  }
}
