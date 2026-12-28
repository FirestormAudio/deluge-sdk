import { useSignal, useSignalEffect } from "@preact/signals";
import { useEffect, useLayoutEffect, useRef } from "preact/hooks";
import { ReachBack, ROW_H, visibleRange } from "../logview";
import { seconds } from "../time";
import type { Ui } from "./state";

/** How far before the oldest line the log reaches back when scrolled to its top. */
const REACH_BACK_NS = 10e9;

/**
 * The log: the filtered lines, only those in sight drawn. Following, it stays scrolled to the newest; clicking a line
 * freezes the view with the cursor there; the cursor moved on the timeline brings its line into sight; scrolling to
 * the top asks the command for the time before the oldest line.
 */
export function Log({ ui }: { ui: Ui }) {
  const box = useRef<HTMLDivElement>(null);
  const scroll = useSignal(0);
  const height = useSignal(400);
  const reach = useRef(new ReachBack(REACH_BACK_NS));
  const images = useRef(0);
  const { session } = ui;
  const w = session.window;
  ui.logVersion.value;
  const rows = ui.log.rows();
  const following = ui.view.value.mode === "follow";
  const cursor = ui.view.value.cursor;
  const fault = session.postmortem.value?.from_ns ?? null;
  const sites = session.sites.value;
  if (session.images.value.length !== images.current) {
    images.current = session.images.value.length;
    reach.current.reset();
  }
  const captureFirst = session.status.value?.first_ns ?? 0;
  const reachBack = () => {
    const r = reach.current.next(w.oldest, captureFirst);
    if (r) session.wantRange(r[0], r[1]);
  };
  // Above the lines while there is earlier time: the way back for a log too short to scroll.
  const head = reach.current.canReach(w.oldest, captureFirst) ? ROW_H : 0;
  // Where the log last scrolled itself: the scroll event that follows is not the user's.
  const settledTop = useRef<number | null>(null);
  const [first, end] = visibleRange(Math.max(0, scroll.value - head), height.value, rows.length);

  // Following, the newest line is in sight; frozen, the cursor's is, when it can be. Run after each render and each
  // resize (a fault banner opening or the drawer shrinks the log).
  const settle = () => {
    const el = box.current;
    if (!el) return;
    height.value = el.clientHeight;
    if (ui.view.peek().mode === "follow") {
      el.scrollTop = el.scrollHeight;
    } else {
      const c = ui.view.peek().cursor;
      if (c === null || !ui.log.rows().length) return;
      const top = head + ui.log.nearest(w, c) * ROW_H;
      if (top < el.scrollTop || top + ROW_H > el.scrollTop + el.clientHeight) el.scrollTop = top - el.clientHeight / 2;
    }
    settledTop.current = el.scrollTop;
    scroll.value = el.scrollTop;
  };

  useLayoutEffect(() => {
    if (following) settle();
  });

  useSignalEffect(() => {
    ui.view.value.cursor;
    ui.logVersion.value;
    settle();
  });

  const latest = useRef(settle);
  latest.current = settle;
  useEffect(() => {
    const observer = new ResizeObserver(() => latest.current());
    observer.observe(box.current!);
    return () => observer.disconnect();
  }, []);

  // The user's scroll: leaving the newest line freezes the view; reaching the top reaches back.
  const onScroll = () => {
    const el = box.current!;
    scroll.value = el.scrollTop;
    const mine = settledTop.current !== null && Math.abs(el.scrollTop - settledTop.current) < 1;
    settledTop.current = null;
    if (mine) return;
    if (ui.view.peek().mode === "follow" && el.scrollTop + el.clientHeight < el.scrollHeight - ROW_H)
      ui.act({ kind: "freeze" });
    if (el.scrollTop === 0 && el.scrollHeight > el.clientHeight) reachBack();
  };

  const items = [];
  for (let r = first; r < end; r++) {
    const e = w.events[rows[r]];
    const site = e[1] === null ? undefined : sites.get(e[1]);
    const prev = r > 0 ? w.events[rows[r - 1]][0] : -1;
    const afterFault = fault !== null && e[0] >= fault && prev < fault;
    const channel = site?.channel ?? (typeof e[3].target === "string" ? e[3].target : "");
    const level = site?.level ?? (typeof e[3].level === "string" ? e[3].level : "");
    items.push(
      <div
        key={rows[r]}
        class={`log-row${e[0] === cursor ? " at-cursor" : ""}${afterFault ? " after-fault" : ""}`}
        style={{ top: `${r * ROW_H}px` }}
        data-testid="log-row"
        onClick={() => ui.act({ kind: "select", t: e[0] })}
      >
        <span class="t" data-testid="log-time">
          {seconds(e[0])}
        </span>
        <span class="ch">{channel}</span>
        <span class={`lv ${level}`}>{level}</span>
        <span class="text">{e[2]}</span>
        {site?.file && (
          <span class="at dim">
            {site.file}:{site.line}
          </span>
        )}
      </div>,
    );
  }
  return (
    <section class="log" ref={box} data-testid="log" onScroll={onScroll}>
      {head > 0 && (
        <button class="earlier" data-testid="earlier" onClick={reachBack}>
          ↑ earlier
        </button>
      )}
      <div class="log-body" style={{ height: `${rows.length * ROW_H}px` }}>
        {items}
      </div>
    </section>
  );
}
