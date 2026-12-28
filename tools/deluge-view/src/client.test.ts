import { socketUrl } from "./client";

test("the socket is the page's host's /events with the page's key", () => {
  const u = socketUrl({ href: "http://127.0.0.1:4321/?key=abc&x=1", protocol: "http:", search: "?key=abc&x=1" });
  expect(u.toString()).toBe("ws://127.0.0.1:4321/events?key=abc");
});
