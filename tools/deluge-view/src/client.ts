import type { In, Out } from "./protocol";

/** The command's socket for the page at @p page: same host, `/events`, the page's own key. */
export function socketUrl(page: Pick<Location, "href" | "protocol" | "search">): URL {
  const u = new URL("/events", page.href);
  u.protocol = page.protocol === "https:" ? "wss:" : "ws:";
  u.search = new URLSearchParams({ key: new URLSearchParams(page.search).get("key") ?? "" }).toString();
  return u;
}

/** How long the page waits before opening the socket again after it closed. */
const RETRY_MS = 1000;

/** The page's one socket to the command: messages in, requests out; reopened after a drop, which @p state hears of.
 *  Requests made while it is closed wait for it to open. */
export class Link {
  private ws: WebSocket | null = null;
  private closed = false;
  private opened = false;
  private readonly queue: string[] = [];

  constructor(
    private readonly url: URL,
    private readonly receive: (m: Out) => void,
    /** Called as it opens (`again` when it had been open before) and closes. */
    private readonly state: (open: boolean, again: boolean) => void,
  ) {}

  open(): void {
    const ws = new WebSocket(this.url);
    this.ws = ws;
    ws.onopen = () => {
      this.state(true, this.opened);
      this.opened = true;
      for (const m of this.queue.splice(0)) ws.send(m);
    };
    ws.onmessage = (e) => this.receive(JSON.parse(e.data as string) as Out);
    ws.onclose = () => {
      this.state(false, false);
      if (!this.closed) setTimeout(() => this.open(), RETRY_MS);
    };
  }

  send(m: In): void {
    const s = JSON.stringify(m);
    if (this.ws?.readyState === WebSocket.OPEN) this.ws.send(s);
    else this.queue.push(s);
  }

  close(): void {
    this.closed = true;
    this.ws?.close();
  }
}
