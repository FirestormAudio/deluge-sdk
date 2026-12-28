import { lowerBound, type Sample } from "./window";

/** A counter's or stat's samples in a time span: how many, their mean, their largest, the last. */
export type WindowStats = { n: number; mean: number; max: number; last: number };

/** @p samples (in time order) in @p t0..@p t1, summed up; null when none fall there. */
export function windowStats(samples: readonly Sample[], t0: number, t1: number): WindowStats | null {
  const lo = lowerBound(samples, t0, (s) => s[1]);
  const hi = lowerBound(samples, t1 + 1, (s) => s[1]);
  if (hi <= lo) return null;
  let sum = 0;
  let max = -Infinity;
  for (let i = lo; i < hi; i++) {
    sum += samples[i][2];
    max = Math.max(max, samples[i][2]);
  }
  return { n: hi - lo, mean: sum / (hi - lo), max, last: samples[hi - 1][2] };
}

/** The command's export of the capture as @p kind, for the page at @p page (its key), over @p range when given. */
export function exportUrl(
  kind: "perfetto" | "jsonl",
  page: Pick<Location, "href" | "search">,
  range?: { t0: number; t1: number },
): string {
  const u = new URL(`/export/${kind}`, page.href);
  u.searchParams.set("key", new URLSearchParams(page.search).get("key") ?? "");
  if (range) {
    u.searchParams.set("t0", String(Math.max(0, Math.round(range.t0))));
    u.searchParams.set("t1", String(Math.max(0, Math.round(range.t1))));
  }
  return u.toString();
}

/** How much a counter (@p samples in time order) changed over @p t0..@p t1: its value at the view's end less the one
 *  carried in from before it (zero before its first sample); null when it has no sample by the view's end. */
export function counterTotal(samples: readonly Sample[], t0: number, t1: number): number | null {
  const end = lowerBound(samples, t1 + 1, (s) => s[1]) - 1;
  if (end < 0) return null;
  const before = lowerBound(samples, t0, (s) => s[1]) - 1;
  return samples[end][2] - (before >= 0 ? samples[before][2] : 0);
}
