import { render } from "preact";
import { Link, socketUrl } from "./client";
import { JOIN_SPAN_NS, Session } from "./session";
import { App } from "./ui/App";
import "./style.css";

// `?join_s=` sets how far back the page reaches when it joins (the browser tests reach back less than a fixture).
const joinS = Number(new URLSearchParams(location.search).get("join_s"));
const joinSpanNs = joinS > 0 ? joinS * 1e9 : JOIN_SPAN_NS;

let link: Link | null = null;
const session = new Session((m) => link?.send(m), undefined, joinSpanNs);
link = new Link(
  socketUrl(location),
  (m) => session.receive(m),
  (open, again) => (open ? session.linkUp(again) : session.linkDown()),
);
link.open();

render(<App session={session} />, document.getElementById("app")!);
