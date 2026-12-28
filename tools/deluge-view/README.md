# deluge-view

The page `cargo deluge view` serves: a timeline and a log of a Deluge's event stream, linked by one cursor, with a
filter bar, a fault banner and a drawer of channel levels. It is Preact with `@preact/signals` for the chrome and
plain TypeScript for the protocol, the window of events, the query language and the canvas timeline. The build is
one self-contained `index.html`, written to `../cargo-deluge/src/view/page/` and built into the command.

## Work on it

Node 22 or newer.

```sh
npm ci
npm test               # unit tests (vitest)
npm run dev            # a dev server; its /events and /export go to a running command
npm run build          # type-check, then write the page the command serves
npm run test:e2e       # browser tests (Playwright) against the command replaying its fixtures
npm run format         # Prettier, as CI checks it (`npm run format:check`)
```

`npm run dev` proxies to the command on `127.0.0.1:$DELUGE_VIEW_PORT` (default 8080): start one with
`cargo deluge view --open <file.dcap> --http-port 8080 --no-open` and open the dev server's URL with the command's
`?key=`.

The built page is committed with its sources: commit `../cargo-deluge/src/view/page/index.html` whenever a source
changes. CI rebuilds it and fails on any difference, and runs both test suites.

`npm run test:e2e` builds the command with cargo first (for the host) and starts it once per fixture in
`../cargo-deluge/tests/fixtures`. Playwright's Chromium comes from `npx playwright install chromium`.

## The URL

- `key`: the command's key; the page passes it on to `/events` and the exports.
- `join_s`: how many seconds before the newest time the page asks for on joining (default 30). The browser tests
  shorten it to start with an empty log.
