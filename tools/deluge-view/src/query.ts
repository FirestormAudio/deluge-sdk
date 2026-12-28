/** What a query looks at in a log line: its rendered text, its event name, its decoded fields. */
export type Subject = { text: string; name?: string; fields: Record<string, unknown> };
type Match = (s: Subject) => boolean;

/**
 * @p src cut at each `&&` and `||` outside a `/regex/`, as `[[and-terms…] …]` (one list per `||` alternative). A
 * regex is a term that begins with `/`: a slash inside a word (`SONGS/a`) is the word's.
 */
function terms(src: string): string[][] {
  const ors: string[][] = [[]];
  let start = 0;
  let inRegex = false;
  let atTermStart = true;
  const cut = (i: number) => ors[ors.length - 1].push(src.slice(start, i).trim());
  for (let i = 0; i < src.length; i++) {
    const c = src[i];
    if (inRegex) {
      if (c === "\\") i++;
      else if (c === "/") inRegex = false;
      continue;
    }
    if (atTermStart && c === "/") {
      inRegex = true;
      atTermStart = false;
      continue;
    }
    const sep = src.startsWith("&&", i) ? "&&" : src.startsWith("||", i) ? "||" : null;
    if (sep) {
      cut(i);
      if (sep === "||") ors.push([]);
      start = i + 2;
      i++;
      atTermStart = true;
      continue;
    }
    if (c !== " " && c !== "\t") atTermStart = false;
  }
  cut(src.length);
  return ors;
}

/** `[NAME ]field op value`, op one of `>= <= != = > < ~`. */
const FIELD = /^(?:([A-Z][A-Z0-9_-]*)\s+)?([A-Za-z_][\w.]*)\s*(>=|<=|!=|=|>|<|~)\s*(.+)$/;
const REGEX = /^\/(.*)\/([imsu]*)$/;

function compare(v: unknown, op: string, raw: string): boolean {
  const n = typeof v === "number" ? v : Number(v);
  const want = Number(raw);
  const d = Number.isNaN(n) || Number.isNaN(want) || raw.trim() === "" ? String(v).localeCompare(raw) : n - want;
  switch (op) {
    case ">":
      return d > 0;
    case "<":
      return d < 0;
    case ">=":
      return d >= 0;
    case "<=":
      return d <= 0;
    case "=":
      return d === 0;
    default:
      return d !== 0;
  }
}

/** One term as a test; throws on a regex that does not compile. */
function term(src: string): Match {
  const re = REGEX.exec(src);
  if (re) {
    const r = new RegExp(re[1], re[2]);
    return (s) => r.test(s.text);
  }
  const f = FIELD.exec(src);
  if (f) {
    const [, name, field, op, raw] = f;
    return (s) => {
      if (name && s.name !== name) return false;
      if (!Object.hasOwn(s.fields, field)) return false;
      const v = s.fields[field];
      return op === "~" ? String(v).includes(raw) : compare(v, op, raw);
    };
  }
  const needle = src.toLowerCase();
  return (s) => s.text.toLowerCase().includes(needle);
}

/**
 * The filter bar's query: words (a substring of the text, case aside), `/regex/flags` (on the text), field tests
 * (`VOICE-CAP n>30`, `STORAGE-OPEN path~SONG`: an optional event name, a field, an operator, a value), joined by `&&`
 * and `||` (`&&` binds tighter). Empty matches everything.
 */
export function parse(src: string): { ok: true; match: Match } | { ok: false; error: string } {
  if (!src.trim()) return { ok: true, match: () => true };
  try {
    const ors = terms(src).map((ands) => ands.filter((t) => t !== "").map(term));
    return { ok: true, match: (s) => ors.some((ands) => ands.length > 0 && ands.every((t) => t(s))) };
  } catch (e) {
    return { ok: false, error: (e as Error).message };
  }
}
