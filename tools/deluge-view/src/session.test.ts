import { Session } from "./session";
import { LINK_HALTED, type In, type Out } from "./protocol";

const hello = (build_id: string): Out => ({
  type: "hello", build_id, elf: "a.elf", elf_matches: true, transport: "replay", live: false, tick_hz: 1e6,
  capture_start_ms: 0,
});
const status = (now_ns: number | null): Out => ({
  type: "status", bytes_per_s: 0, frames_per_s: 0, drops: 0, capture_bytes: 0, link: "up", now_ns,
});
const recorder = () => {
  const sent: In[] = [];
  return { sent, session: new Session((m) => sent.push(m)) };
};

test("the first status with a time asks for the window behind it, once", () => {
  const { sent, session } = recorder();
  session.receive(hello("aa"));
  session.receive(status(null));
  session.receive(status(50e9));
  session.receive(status(51e9));
  expect(sent).toEqual([{ type: "range", t0: 20e9, t1: 50e9 }]);
});

test("after the socket comes back, the window is asked for again", () => {
  const { sent, session } = recorder();
  session.receive(status(50e9));
  session.reconnected();
  session.receive(status(60e9));
  expect(sent.map((m) => m.type === "range" && m.t1)).toEqual([50e9, 60e9]);
});

test("a second image clears the window and marks where it began", () => {
  const { session } = recorder();
  session.receive(hello("aa"));
  session.receive({ type: "batch", events: [[5, null, "x", {}]], spans: [], samples: [], drops: [] });
  session.receive(hello("bb"));
  expect(session.window.events).toHaveLength(0);
  expect(session.images.value.map((i) => i.build_id)).toEqual(["aa", "bb"]);
});

test("the same image said again changes nothing", () => {
  const { session } = recorder();
  session.receive(hello("aa"));
  session.receive({ type: "batch", events: [[5, null, "x", {}]], spans: [], samples: [], drops: [] });
  session.receive(hello("aa"));
  expect(session.window.events).toHaveLength(1);
  expect(session.images.value).toHaveLength(1);
});

test("a level asked is pending until the channels message confirms it", () => {
  const { sent, session } = recorder();
  session.setLevel("audio", "trace");
  expect(sent).toEqual([{ type: "set_level", channel: "audio", level: "trace" }]);
  expect(session.pending.value.get("audio")).toBe("trace");
  session.receive({ type: "channels", channels: [{ channel: "audio", hash: "e0613999", level: "trace" }] });
  expect(session.pending.value.has("audio")).toBe(false);
});

test("an error clears what was pending and is kept to show", () => {
  const { session } = recorder();
  session.setLevel("audio", "trace");
  session.receive({ type: "error", message: "a replay has no device to set a level on" });
  expect(session.pending.value.size).toBe(0);
  expect(session.errors.value).toEqual(["a replay has no device to set a level on"]);
});

test("tracks accumulate and keep the command's order", () => {
  const { session } = recorder();
  const t = (id: number, order: number) => ({ id, kind: "tier" as const, name: `t${id}`, parent: null, order, context: id });
  session.receive({ type: "tracks", tracks: [t(1, 1)] });
  session.receive({ type: "tracks", tracks: [t(0, 0)] });
  expect(session.tracks.value.map((x) => x.id)).toEqual([0, 1]);
});

test("a post-mortem batch is marked where it begins", () => {
  const { session } = recorder();
  session.receive({ type: "batch", events: [[9, null, "late", {}]], spans: [], samples: [], drops: [], postmortem: true });
  session.receive({ type: "batch", events: [[12, null, "later", {}]], spans: [], samples: [], drops: [], postmortem: true });
  expect(session.postmortemFrom.value).toBe(9);
});

test("a batch moves the window version the views watch", () => {
  const { session } = recorder();
  const before = session.windowVersion.value;
  session.receive({ type: "batch", events: [[1, null, "x", {}]], spans: [], samples: [], drops: [] });
  expect(session.windowVersion.value).toBeGreaterThan(before);
});

test("the status's newest time is the window's newest, so a page that joined late follows it", () => {
  const { session } = recorder();
  const before = session.windowVersion.value;
  session.receive(status(50e9));
  expect(session.window.newest).toBe(50e9);
  expect(session.windowVersion.value).toBeGreaterThan(before);
});

test("the halted core's lines are counted once the core is halted, none when its ring held nothing", () => {
  const { session } = recorder();
  const halted: Out = { ...status(10), link: LINK_HALTED } as Out;
  expect(session.postmortemLines()).toBeNull();
  session.receive(halted);
  expect(session.postmortemLines()).toBe(0);
  session.receive({ type: "batch", events: [[5, null, "before", {}]], spans: [], samples: [], drops: [] });
  session.receive({ type: "batch", events: [[9, null, "a", {}], [12, null, "b", {}]], spans: [], samples: [], drops: [], postmortem: true });
  expect(session.postmortemLines()).toBe(2);
});
