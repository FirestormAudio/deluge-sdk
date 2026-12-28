import { computed, effect, signal } from "@preact/signals";
import { NO_FILTER, spanDimmed, type Filter } from "../filter";
import { initialView, step, type Action, type View } from "../follow";
import { rows } from "../layout";
import type { SpanRow } from "../protocol";
import { parse, type Subject } from "../query";
import type { Session } from "../session";
import type { Hover } from "../timeline";

/** What the page's views share besides the session: the view (time, follow, cursor), the hovered span, the marks the
 *  page made, and whether many tasks show one row each. */
export class Ui {
  readonly view = signal<View>(initialView(0));
  readonly hover = signal<Hover | null>(null);
  readonly marks = signal<number[]>([]);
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
  private readonly stop: () => void;

  constructor(readonly session: Session) {
    // Following, every batch moves the right edge to the newest time.
    this.stop = effect(() => {
      session.windowVersion.value;
      this.view.value = step(this.view.peek(), { kind: "now", now: session.window.newest }, session.window.newest);
    });
    effect(() => localStorage.setItem("deluge-view.drawer", this.drawerOpen.value ? "open" : "closed"));
  }

  act = (a: Action): void => {
    this.view.value = step(this.view.value, a, this.session.window.newest);
  };

  /** Types @p query into the filter bar: in force once it parses. */
  setQuery(query: string): void {
    const q = parse(query);
    if (q.ok) {
      this.queryError.value = null;
      this.match.value = q.match;
      this.filter.value = { ...this.filter.value, query };
    } else {
      this.queryError.value = q.error;
    }
  }

  /** Marks the capture at the newest time, labelled @p label. */
  mark(label: string): void {
    this.session.mark(label);
    this.marks.value = [...this.marks.value, this.session.window.newest];
  }

  dispose(): void {
    this.stop();
  }
}
