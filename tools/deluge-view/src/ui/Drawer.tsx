import { LEVELS, type Level } from "../protocol";
import { counterTotal, windowStats } from "../stats";
import type { Ui } from "./state";

const num = (v: number) => (Math.abs(v) >= 100 || Number.isInteger(v) ? v.toFixed(0) : v.toPrecision(3));

/** The drawer: each channel's level on the device, with a menu that asks for another (shown pending until the device
 *  confirms it); and the counters' and stats' samples over the visible time. */
export function Drawer({ ui }: { ui: Ui }) {
  if (!ui.drawerOpen.value) return null;
  const { session } = ui;
  const pending = session.pending.value;
  const view = ui.view.value;
  session.windowVersion.value;
  const counters = session.tracks.value.filter((t) => t.kind === "counter");
  return (
    <aside class="drawer" data-testid="drawer">
      <h3>channels</h3>
      <table>
        <tbody>
          {session.channels.value.map((c) => (
            <tr key={c.channel}>
              <td>{c.channel}</td>
              <td>
                <select
                  data-testid={`level-${c.channel}`}
                  value={c.level}
                  onChange={(e) => session.setLevel(c.channel, e.currentTarget.value as Level)}
                >
                  {LEVELS.map((l) => (
                    <option key={l} value={l}>
                      {l}
                    </option>
                  ))}
                </select>
              </td>
              <td class="dim">{pending.has(c.channel) ? `→ ${pending.get(c.channel)}…` : ""}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <h3>in view</h3>
      <table>
        <thead>
          <tr class="dim">
            <td />
            <td>n</td>
            <td>mean</td>
            <td>max</td>
            <td>last</td>
            <td title="its change over the view">Δ</td>
          </tr>
        </thead>
        <tbody>
          {counters.map((t) => {
            const samples = session.window.samplesOf(t.id);
            const s = windowStats(samples, view.t0, view.t1);
            const total = counterTotal(samples, view.t0, view.t1);
            return (
              <tr key={t.id}>
                <td>{t.name}</td>
                <td>{s ? s.n : "–"}</td>
                <td>{s ? num(s.mean) : ""}</td>
                <td>{s ? num(s.max) : ""}</td>
                <td>{s ? num(s.last) : ""}</td>
                <td>{total === null ? "" : num(total)}</td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </aside>
  );
}
