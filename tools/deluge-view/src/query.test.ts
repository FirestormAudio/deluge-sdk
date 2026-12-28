import { parse, type Subject } from "./query";

const m = (src: string, s: Partial<Subject> & { text: string }) => {
  const q = parse(src);
  if (!q.ok) throw new Error(q.error);
  return q.match({ fields: {}, ...s });
};

test("an empty query matches everything", () => expect(m("  ", { text: "x" })).toBe(true));

test("plain words match a substring of the text, case aside", () => {
  expect(m("open", { text: "STORAGE-OPEN a.wav" })).toBe(true);
  expect(m("close", { text: "STORAGE-OPEN a.wav" })).toBe(false);
});

test("/regex/ matches the text, with its flags", () => {
  expect(m("/OPEN \\w+\\.wav/", { text: "STORAGE-OPEN a.wav" })).toBe(true);
  expect(m("/^a/", { text: "STORAGE-OPEN a.wav" })).toBe(false);
  expect(m("/storage/i", { text: "STORAGE-OPEN" })).toBe(true);
});

test("a field test compares numbers, and ~ matches a substring", () => {
  expect(m("VOICE-CAP n>30", { text: "", name: "VOICE-CAP", fields: { n: 31 } })).toBe(true);
  expect(m("VOICE-CAP n>30", { text: "", name: "VOICE-CAP", fields: { n: 30 } })).toBe(false);
  expect(m("VOICE-CAP n>30", { text: "", name: "OTHER", fields: { n: 99 } })).toBe(false);
  expect(m("STORAGE-OPEN path~SONG", { text: "", name: "STORAGE-OPEN", fields: { path: "SONGS/a.xml" } })).toBe(true);
  expect(m("n<=2", { text: "", fields: { n: 2 } })).toBe(true);
  expect(m("n>=3", { text: "", fields: { n: 2 } })).toBe(false);
  expect(m("n=2", { text: "", fields: { n: 2 } })).toBe(true);
  expect(m("n!=2", { text: "", fields: { n: 3 } })).toBe(true);
});

test("a field test on a field the line lacks matches nothing", () => {
  expect(m("n!=2", { text: "", fields: {} })).toBe(false);
});

test("a field test compares text when the value is not a number", () => {
  expect(m("mode=fast", { text: "", fields: { mode: "fast" } })).toBe(true);
  expect(m("mode=fast", { text: "", fields: { mode: "slow" } })).toBe(false);
});

test("&& binds tighter than ||", () => {
  expect(m("a && b || c", { text: "c" })).toBe(true);
  expect(m("a && b || c", { text: "a" })).toBe(false);
  expect(m("a && b || c", { text: "a b" })).toBe(true);
});

test("&& and || inside a regex are the regex's", () => {
  expect(m("/a||b/", { text: "b" })).toBe(true);
  expect(m("/x&&y/ || z", { text: "z" })).toBe(true);
});

test("a slash inside a word starts no regex", () => {
  expect(m("path~SONGS/a && x", { text: "x", fields: { path: "SONGS/a.xml" } })).toBe(true);
  expect(m("SONGS/a", { text: "load SONGS/a.xml" })).toBe(true);
});

test("a bad regex is an error, not a match", () => {
  const q = parse("/(/");
  expect(q.ok).toBe(false);
});
