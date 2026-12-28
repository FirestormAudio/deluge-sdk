import { LEVELS, type EventRow, type Level, type SiteInfo, type SpanRow, type TrackInfo } from "./protocol";
import type { Subject } from "./query";

/** What the filter bar shows: channels (null for all), the finest level, a context (spans only), the query. */
export type Filter = { channels: Set<string> | null; minLevel: Level; context: number | null; query: string };
export const NO_FILTER: Filter = { channels: null, minLevel: "trace", context: null, query: "" };

const rank = (l: Level) => LEVELS.indexOf(l);

/** Whether log line @p e shows under @p f and the parsed query @p match. A line of no site (a note of the view's, a
 *  Rust log, a panic) passes the channel and level chips. */
export function eventPasses(
  f: Filter,
  match: (s: Subject) => boolean,
  e: EventRow,
  sites: ReadonlyMap<number, SiteInfo>,
): boolean {
  const s = e[1] === null ? undefined : sites.get(e[1]);
  if (s && f.channels && !f.channels.has(s.channel)) return false;
  if (s && rank(s.level) > rank(f.minLevel)) return false;
  return match({ text: e[2], name: s?.name, fields: e[3] });
}

/** Whether span @p s draws dimmed under @p f: on a track of another context than the one picked, or of a channel the
 *  chips leave out. Log lines carry no context, so the context menu acts on spans alone. */
export function spanDimmed(
  f: Filter,
  s: SpanRow,
  tracks: ReadonlyMap<number, TrackInfo>,
  sites: ReadonlyMap<number, SiteInfo>,
): boolean {
  if (f.context !== null && tracks.get(s[0])?.context !== f.context) return true;
  const site = s[3] === null ? undefined : sites.get(s[3]);
  return !!(site && f.channels && !f.channels.has(site.channel));
}
