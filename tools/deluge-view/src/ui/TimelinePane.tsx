import { useSignalEffect } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import { duration } from "../time";
import { ROW_H, TimelineCanvas } from "../timeline";
import type { SpanRow } from "../protocol";
import type { Ui } from "./state";

/** The timeline: row labels in a gutter, the canvas beside them, and the hovered span's text, duration and place. */
export function TimelinePane({
  ui,
  dimmed,
  hits,
}: {
  ui: Ui;
  dimmed: () => (span: SpanRow) => boolean;
  hits: () => readonly number[];
}) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const timeline = useRef<TimelineCanvas | null>(null);
  const { session } = ui;

  useEffect(() => {
    const t = new TimelineCanvas(canvas.current!, {
      window: session.window,
      rows: () => ui.rows.peek(),
      view: () => ui.view.peek(),
      now: () => session.window.newest,
      dimmed: (s) => dimmed()(s),
      hits,
      marks: () => ui.marks.peek(),
      images: () => session.images.peek().slice(1).map((i) => i.at),
      act: ui.act,
      hover: (h) => (ui.hover.value = h),
    });
    timeline.current = t;
    const resize = new ResizeObserver(() => t.draw());
    resize.observe(canvas.current!);
    return () => {
      resize.disconnect();
      t.dispose();
    };
  }, []);

  useSignalEffect(() => {
    session.windowVersion.value;
    ui.view.value;
    ui.rows.value;
    dimmed();
    hits();
    timeline.current?.draw();
  });

  const hover = ui.hover.value;
  const site = hover && hover.span[3] !== null ? session.sites.value.get(hover.span[3]) : undefined;
  return (
    <section class="timeline" data-testid="timeline">
      <div class="gutter">
        {ui.rows.value.map((r) =>
          r.collapsed !== undefined || r.toggles ? (
            <button
              key={r.key}
              class="row-label toggle"
              style={{ height: `${ROW_H}px` }}
              onClick={() => (ui.expandedTasks.value = !ui.expandedTasks.value)}
            >
              {r.label} {r.collapsed !== undefined ? "▸" : "▾"}
            </button>
          ) : (
            <div key={r.key} class={`row-label ${r.group}`} style={{ height: `${ROW_H}px` }} title={r.label}>
              {r.label}
            </div>
          ),
        )}
      </div>
      <div class="lanes">
        <canvas ref={canvas} />
        {hover && (
          <div class="tooltip" style={{ left: `${hover.x + 12}px`, top: `${hover.y + 12}px` }}>
            <div>{hover.span[4]}</div>
            <div class="dim">
              {hover.span[2] === null ? "open" : duration(hover.span[2] - hover.span[1])}
              {site?.file ? ` · ${site.file}:${site.line}` : ""}
            </div>
          </div>
        )}
      </div>
    </section>
  );
}
