/** Device time @p ns as seconds to the microsecond, as the log shows it. */
export function seconds(ns: number): string {
  return (ns / 1e9).toFixed(6);
}

/** A span of @p ns in the unit that keeps it short. */
export function duration(ns: number): string {
  if (ns < 1e3) return `${Math.round(ns)} ns`;
  if (ns < 1e6) return `${(ns / 1e3).toPrecision(3)} µs`;
  if (ns < 1e9) return `${(ns / 1e6).toPrecision(3)} ms`;
  return `${(ns / 1e9).toFixed(2)} s`;
}
