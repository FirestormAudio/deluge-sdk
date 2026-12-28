import { batch, computed, effect, signal } from "@preact/signals";
import { NO_FILTER, spanDimmed, type Filter } from "../filter";
import { initialView, step, type Action, type View } from "../follow";
import { rows } from "../layout";
import { FilteredLog } from "../logview";
import type { SpanRow } from "../protocol";
import { parse, type Subject } from "../query";
import type { Session } from "../session";
import type { Hover } from "../timeline";

/** What the page's views share besides the session: the view (time, follow, cursor), the hovered span, the filter,
 *  and whether many tasks show one row each. */
export class Ui {
  readonly view = signal<View>(initialView(0));
  readonly hover = signal<Hover | null>(null);
  readonly expandedTasks = signal(false);
  readonly drawerOpen = signal(localStorage.getItem("deluge-view.drawer") === "open");
  readonly rows = computed(() => rows(this.session.tracks.value, this.expandedTasks.value));
  readonly filter = signal<Filter>(NO_FILTER);
  /** The query's error, while what is typed does not parse; the last query that did stays in force. */
  readonly queryError = signal<string | null>(null);
  /** The query in force, compiled. */
  readonly match = signal<(s: Subject) => boolean>(() => true);
  /** Whether a span draws dimmed under the filter. */
  readonly dimmed = computed(() => {
    const f = this.filter.value;
    const tracks = new Map(this.session.tracks.value.map((t) => [t.id, t]));
    const sites = this.session.sites.value;
    return (s: SpanRow) => spanDimmed(f, s, tracks, sites);
  });
  /** The window's events the filter passes. */
  readonly log = new FilteredLog();
  /** Moves whenever the filtered log changes. */
  readonly logVersion = signal(0);
  private readonly stops: (() => void)[] = [];
  private faultsSeen = 0;

  constructor(readonly session: Session) {
    this.stops.push(
      // Following, every batch moves the right edge to the newest time.
      effect(() => {
        session.windowVersion.value;
        this.view.value = step(this.view.peek(), { kind: "now", now: session.window.newest }, session.window.newest);
      }),
      effect(() => {
        session.windowVersion.value;
        this.log.update(session.window, this.filter.value, this.match.value, session.sites.value);
        this.logVersion.value = this.logVersion.peek() + 1;
      }),
      // A new fault freezes the view on it, the cursor there.
      effect(() => {
        const faults = session.faults.value;
        if (faults.length > this.faultsSeen) {
          this.faultsSeen = faults.length;
          this.act({ kind: "fault", t: faults[faults.length - 1].t_ns });
        } else if (!faults.length) {
          this.faultsSeen = 0;
        }
      }),
      effect(() => localStorage.setItem("deluge-view.drawer", this.drawerOpen.value ? "open" : "closed")),
    );
  }

  act = (a: Action): void => {
    // Back to live, the window lets go of a range the log reached back for.
    if (a.kind === "live") this.session.release();
    this.view.value = step(this.view.value, a, this.session.window.newest);
  };

  /** Types @p query into the filter bar: in force once it parses. */
  setQuery(query: string): void {
    const q = parse(query);
    if (q.ok) {
      // Together: the log filters once for the new query.
      batch(() => {
        this.queryError.value = null;
        this.match.value = q.match;
        this.filter.value = { ...this.filter.value, query };
      });
    } else {
      this.queryError.value = q.error;
    }
  }

  /** Marks the capture at the newest time, labelled @p label: the command sends the mark back to every page. */
  mark(label: string): void {
    this.session.mark(label);
  }

  /** The times of the lines the query matches in @p t0..@p t1, for the timeline's ticks; none without a query. */
  hitsIn = (t0: number, t1: number): readonly number[] =>
    this.filter.peek().query.trim() ? this.log.timesIn(this.session.window, t0, t1, 4000) : [];

  dispose(): void {
    for (const stop of this.stops) stop();
  }
}
