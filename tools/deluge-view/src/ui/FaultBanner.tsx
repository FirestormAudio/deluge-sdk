import { useSignal } from "@preact/signals";
import type { Ui } from "./state";

/** The newest fault: its text, where it was raised, its E-code and image; its symbolized backtrace on request; and,
 *  once the command has halted the core, how many lines its ring still held. */
export function FaultBanner({ ui }: { ui: Ui }) {
  const open = useSignal(false);
  const { session } = ui;
  const faults = session.faults.value;
  if (!faults.length) return null;
  const f = faults[faults.length - 1];
  session.windowVersion.value;
  const recovered = session.postmortemLines();
  return (
    <section class="fault-banner" data-testid="fault-banner">
      <div class="fault-head">
        <strong>{f.text}</strong>
        {f.file && (
          <span>
            {" "}
            · {f.file}:{f.line}
          </span>
        )}
        {f.ecode && <span> · {f.ecode}</span>}
        <span class="dim"> · build {f.build_id.slice(0, 12)}</span>
        {recovered !== null && (
          <span class="dim" data-testid="postmortem">
            {" "}
            · {recovered ? `${recovered} lines read from the halted core` : "the halted core's ring held nothing more"}
          </span>
        )}
        <span class="spacer" />
        <button onClick={() => ui.act({ kind: "fault", t: f.t_ns })}>show</button>
        {f.backtrace.length > 0 && (
          <button onClick={() => (open.value = !open.value)}>backtrace {open.value ? "▴" : "▾"}</button>
        )}
      </div>
      {open.value && (
        <ol class="backtrace">
          {f.backtrace.map((fr, i) => (
            <li key={i} data-testid="frame">
              <span class="fn">{fr.function ?? fr.addr}</span>
              {fr.file && (
                <span class="dim">
                  {" "}
                  {fr.file}:{fr.line}
                </span>
              )}
              {fr.function && <span class="dim"> {fr.addr}</span>}
            </li>
          ))}
        </ol>
      )}
    </section>
  );
}
