import { computed, effect, signal } from "@preact/signals";
import { initialView, step, type Action, type View } from "../follow";
import { rows } from "../layout";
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

  /** Marks the capture at the newest time, labelled @p label. */
  mark(label: string): void {
    this.session.mark(label);
    this.marks.value = [...this.marks.value, this.session.window.newest];
  }

  dispose(): void {
    this.stop();
  }
}
