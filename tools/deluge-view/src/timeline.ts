import type { Action, View } from "./follow";
import { blockAt, blocks, counterSteps, type Block, type Group, type Row } from "./layout";
import type { SpanRow } from "./protocol";
import type { EventWindow } from "./window";

/** Each row's height in CSS pixels; the label gutter beside the canvas uses the same. */
export const ROW_H = 18;
/** A press that moves less than this is a click, not a drag. */
const DRAG_PX = 3;

/** What the canvas draws from and how it reports what the pointer does. */
export interface TimelineInput {
  window: EventWindow;
  rows: () => Row[];
  view: () => View;
  /** The newest device time: where open spans end. */
  now: () => number;
  dimmed: (span: SpanRow) => boolean;
  /** Times of the log lines the query matches in a time span, drawn as ticks. */
  hits: (t0: number, t1: number) => readonly number[];
  marks: () => readonly number[];
  /** Times another image began, drawn as dividers. */
  images: () => readonly number[];
  act: (a: Action) => void;
  hover: (h: Hover | null) => void;
}

export type Hover = { x: number; y: number; span: SpanRow };

const FILL: Record<Group, string> = {
  tiers: "#5aa9e6",
  interrupts: "#c792ea",
  tasks: "#8cc265",
  counters: "#e6b450",
  marks: "#8a9099",
};

/** Merges @p lists, each in begin order, into one in begin order. */
/** A row's spans in view, from each of its tracks', by begin. */
function inView(lists: SpanRow[][]): SpanRow[] {
  return lists.length === 1 ? lists[0] : lists.flat().sort((a, b) => a[1] - b[1]);
}

/** The timeline's canvas: draws the visible time of every row at most once a frame, and turns wheel, drag, hover and
 *  click into actions on the view. */
export class TimelineCanvas {
  private frame = 0;
  private byRow: Block[][] = [];
  private press: { x: number; t0: number; dragged: boolean } | null = null;
  private readonly listeners: [string, EventListener][] = [];

  constructor(
    private readonly canvas: HTMLCanvasElement,
    private readonly input: TimelineInput,
  ) {
    this.on("wheel", (e) => this.wheel(e as WheelEvent));
    this.on("pointerdown", (e) => this.down(e as PointerEvent));
    this.on("pointermove", (e) => this.move(e as PointerEvent));
    this.on("pointerup", (e) => this.up(e as PointerEvent));
    this.on("pointerleave", () => this.input.hover(null));
  }

  /** Draws on the next frame; several calls in a frame draw once. */
  draw(): void {
    if (!this.frame) this.frame = requestAnimationFrame(() => this.paint());
  }

  dispose(): void {
    cancelAnimationFrame(this.frame);
    for (const [kind, fn] of this.listeners) this.canvas.removeEventListener(kind, fn);
  }

  private on(kind: string, fn: EventListener): void {
    this.canvas.addEventListener(kind, fn, { passive: kind !== "wheel" });
    this.listeners.push([kind, fn]);
  }

  private get width(): number {
    return this.canvas.clientWidth;
  }

  private timeAt(x: number): number {
    const v = this.input.view();
    return v.t0 + (x / this.width) * (v.t1 - v.t0);
  }

  private xOf(t: number): number {
    const v = this.input.view();
    return ((t - v.t0) / (v.t1 - v.t0)) * this.width;
  }

  private paint(): void {
    this.frame = 0;
    const { input, canvas } = this;
    const rows = input.rows();
    const view = input.view();
    const width = this.width;
    const height = rows.length * ROW_H;
    const ratio = window.devicePixelRatio || 1;
    canvas.style.height = `${height}px`;
    canvas.width = Math.round(width * ratio);
    canvas.height = Math.round(height * ratio);
    const g = canvas.getContext("2d");
    if (!g) return;
    g.setTransform(ratio, 0, 0, ratio, 0, 0);
    g.clearRect(0, 0, width, height);
    const now = input.now();
    this.byRow = rows.map((row, i) => {
      const y = i * ROW_H;
      g.fillStyle = i % 2 ? "#181a1e" : "#1b1e22";
      g.fillRect(0, y, width, ROW_H);
      if (row.group === "marks") {
        this.paintMarks(g, y);
        return [];
      }
      if (row.group === "counters") {
        this.paintCounter(g, row, y);
        return [];
      }
      const spans = inView(row.tracks.map((t) => input.window.spansIn(t, view.t0, view.t1)));
      const drawn = blocks(spans, view.t0, view.t1, width, now);
      for (const b of drawn) {
        g.globalAlpha = b.span && input.dimmed(b.span) ? 0.3 : 1;
        g.fillStyle = FILL[row.group];
        if (b.span) {
          g.fillRect(b.x0, y + 3, Math.max(1, b.x1 - b.x0), ROW_H - 6);
        } else {
          // density: the more spans a pixel run stands for, the more solid it draws
          g.globalAlpha = Math.min(1, 0.35 + Math.log2(1 + b.count) * 0.12);
          g.fillRect(b.x0, y + 5, b.x1 - b.x0, ROW_H - 10);
        }
      }
      g.globalAlpha = 1;
      return drawn;
    });
    g.fillStyle = "#e6b450";
    for (const t of input.hits(view.t0, view.t1)) g.fillRect(this.xOf(t), 0, 1, 3);
    g.fillStyle = "#d7dae0";
    for (const t of input.images()) g.fillRect(this.xOf(t), 0, 2, height);
    if (view.cursor !== null) {
      g.fillStyle = "#f07178";
      g.fillRect(Math.round(this.xOf(view.cursor)), 0, 1, height);
    }
  }

  private paintCounter(g: CanvasRenderingContext2D, row: Row, y: number): void {
    const view = this.input.view();
    g.strokeStyle = FILL.counters;
    for (const t of row.tracks) {
      const { points, max } = counterSteps(this.input.window.samplesOf(t), view.t0, view.t1, this.input.window.newest);
      const scale = (ROW_H - 4) / Math.max(max, 1e-9);
      g.beginPath();
      points.forEach(([t, v], i) => {
        const x = this.xOf(t);
        const h = y + ROW_H - 2 - Math.abs(v) * scale;
        if (i === 0) g.moveTo(x, h);
        else g.lineTo(x, h);
      });
      g.stroke();
    }
  }

  private paintMarks(g: CanvasRenderingContext2D, y: number): void {
    g.fillStyle = "#f07178";
    for (const [t] of this.input.window.drops) g.fillRect(this.xOf(t), y + 2, 2, ROW_H - 4);
    g.fillStyle = "#e6b450";
    for (const t of this.input.marks()) {
      const x = this.xOf(t);
      g.beginPath();
      g.moveTo(x, y + 2);
      g.lineTo(x + 7, y + 6);
      g.lineTo(x, y + 10);
      g.fill();
    }
  }

  private wheel(e: WheelEvent): void {
    e.preventDefault();
    this.input.act({ kind: "zoom", at: this.timeAt(e.offsetX), factor: Math.exp(e.deltaY * 0.002) });
  }

  private down(e: PointerEvent): void {
    this.canvas.setPointerCapture(e.pointerId);
    this.press = { x: e.offsetX, t0: this.input.view().t0, dragged: false };
  }

  private move(e: PointerEvent): void {
    if (this.press) {
      const dx = e.offsetX - this.press.x;
      if (this.press.dragged || Math.abs(dx) > DRAG_PX) {
        this.press.dragged = true;
        const v = this.input.view();
        const dt = this.press.t0 - (dx / this.width) * (v.t1 - v.t0) - v.t0;
        this.input.act({ kind: "pan", dt });
      }
      return;
    }
    const span = blockAt(this.byRow, e.offsetX, e.offsetY, ROW_H);
    this.input.hover(span ? { x: e.offsetX, y: e.offsetY, span } : null);
  }

  private up(e: PointerEvent): void {
    const press = this.press;
    this.press = null;
    if (!press || press.dragged) return;
    const span = blockAt(this.byRow, e.offsetX, e.offsetY, ROW_H);
    this.input.act({ kind: "select", t: span ? span[1] : this.timeAt(e.offsetX) });
  }
}
