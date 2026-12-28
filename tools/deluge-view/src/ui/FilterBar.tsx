import { contextChoices } from "../filter";
import { LEVELS, type Level } from "../protocol";
import type { Ui } from "./state";

/** The filter bar, between the timeline and the log: channel chips, the finest level shown, a context (which dims
 *  the timeline's other spans), and the query with its hit count. Display only: device levels are the drawer's. */
export function FilterBar({ ui }: { ui: Ui }) {
  ui.logVersion.value;
  const hits = ui.log.rows().length;
  const f = ui.filter.value;
  const set = (patch: Partial<typeof f>) => (ui.filter.value = { ...f, ...patch });
  const toggle = (channel: string) => {
    const on = new Set(f.channels ?? ui.session.channels.value.map((c) => c.channel));
    if (on.has(channel)) on.delete(channel);
    else on.add(channel);
    set({ channels: on.size === ui.session.channels.value.length ? null : on });
  };
  const contexts = contextChoices(ui.session.tracks.value);
  return (
    <section class="filter-bar" data-testid="filter-bar">
      <div class="chips">
        <button class={f.channels === null ? "chip on" : "chip"} onClick={() => set({ channels: null })}>
          all
        </button>
        {ui.session.channels.value.map((c) => (
          <button
            key={c.channel}
            class={f.channels === null || f.channels.has(c.channel) ? "chip on" : "chip"}
            data-testid={`chip-${c.channel}`}
            onClick={() => toggle(c.channel)}
          >
            {c.channel}
          </button>
        ))}
      </div>
      <label>
        level ≤{" "}
        <select value={f.minLevel} onChange={(e) => set({ minLevel: e.currentTarget.value as Level })}>
          {LEVELS.filter((l) => l !== "off").map((l) => (
            <option key={l} value={l}>
              {l}
            </option>
          ))}
        </select>
      </label>
      <label>
        spans of{" "}
        <select
          value={f.context === null ? "" : String(f.context)}
          onChange={(e) => set({ context: e.currentTarget.value === "" ? null : Number(e.currentTarget.value) })}
        >
          <option value="">every context</option>
          {contexts.map((c) => (
            <option key={c.context} value={String(c.context)}>
              {c.name}
            </option>
          ))}
        </select>
      </label>
      <input
        class={ui.queryError.value ? "query bad" : "query"}
        data-testid="query"
        placeholder="text, /regex/, VOICE-CAP n>30, path~SONG, && ||"
        onInput={(e) => ui.setQuery(e.currentTarget.value)}
        title={ui.queryError.value ?? ""}
      />
      {ui.queryError.value && <span class="bad-text">{ui.queryError.value}</span>}
      <span class="dim" data-testid="hit-count">
        {hits} lines
      </span>
    </section>
  );
}
