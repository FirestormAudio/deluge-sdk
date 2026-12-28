import { exportUrl } from "../stats";
import { seconds } from "../time";
import type { Ui } from "./state";

const kb = (bytes: number) => `${(bytes / 1024).toFixed(bytes < 10240 ? 1 : 0)} KB`;

/** The top bar: how the stream is read, the image and whether the ELF is its, the link's health, live or frozen,
 *  the cursor's time, a mark, the Perfetto export (the view's time; with shift, the whole capture), the drawer. */
export function TopBar({ ui }: { ui: Ui }) {
  const { session } = ui;
  const hello = session.hello.value;
  const status = session.status.value;
  const view = ui.view.value;
  const link = !session.connected.value ? "disconnected, retrying" : (status?.link ?? "connecting");
  return (
    <header class="top-bar">
      <span class="transport">{hello?.transport ?? "…"}</span>
      {hello && (
        <span class={hello.elf_matches ? "build ok" : "build bad"} data-testid="build" title={hello.elf || "no ELF"}>
          {hello.build_id.slice(0, 12) || "host"} {hello.elf_matches ? "✓" : "✗ not the ELF's"}
        </span>
      )}
      <span class={link === "up" || link === "ended" ? "link" : "link warn"} data-testid="link">
        {link}
      </span>
      {status && (
        <span class="dim">
          {kb(status.bytes_per_s)}/s · {status.frames_per_s} frames/s · capture {kb(status.capture_bytes)}
        </span>
      )}
      {status && status.drops > 0 && <span class="bad-text">{status.drops} dropped</span>}
      <span class="spacer" />
      <span data-testid="live-state" class={view.mode === "follow" ? "live" : "frozen"}>
        {view.mode === "follow" ? "● live" : "❚❚ frozen"}
      </span>
      {view.mode === "frozen" && <button onClick={() => ui.act({ kind: "live" })}>back to live</button>}
      <span class="dim" data-testid="cursor-time">
        {view.cursor === null ? "" : seconds(view.cursor)}
      </span>
      <button
        title="mark the capture now"
        onClick={() => {
          const label = window.prompt("mark", "");
          if (label !== null) ui.mark(label);
        }}
      >
        ⚑
      </button>
      <a
        class="button"
        data-testid="export-perfetto"
        download="deluge.pftrace"
        href={exportUrl("perfetto", location, view)}
        title="the view's time as a Perfetto trace; with shift, the whole capture"
        onClick={(e) => {
          // Set on every click: the element outlives a shift-click, and the view may not have moved since.
          e.currentTarget.href = e.shiftKey
            ? exportUrl("perfetto", location)
            : exportUrl("perfetto", location, ui.view.peek());
        }}
      >
        ⤓ Perfetto
      </a>
      <button data-testid="drawer-toggle" onClick={() => (ui.drawerOpen.value = !ui.drawerOpen.value)}>
        ☰
      </button>
      {session.errors.value.length > 0 && (
        <div class="errors" data-testid="errors">
          {session.errors.value.map((m, i) => (
            <div key={i}>{m}</div>
          ))}
          <button onClick={() => session.dismissErrors()}>dismiss</button>
        </div>
      )}
    </header>
  );
}
