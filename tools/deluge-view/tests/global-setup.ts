import { execFileSync, spawn, type ChildProcess } from "node:child_process";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const command = join(here, "../../cargo-deluge");
const fixtures = join(command, "tests/fixtures");
const FIXTURES = ["audio-spans", "failed-check", "tasks-trace"];

/** Builds the command for the host and returns its executable, as cargo reports it. */
function build(): string {
  const host = execFileSync("rustc", ["-vV"], { encoding: "utf8" }).match(/^host: (.+)$/m)![1];
  const out = execFileSync("cargo", ["build", "--target", host, "--message-format=json"], {
    cwd: command,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "inherit"],
    maxBuffer: 1 << 28,
  });
  for (const line of out.split("\n").reverse()) {
    if (!line.startsWith("{")) continue;
    const m = JSON.parse(line);
    if (m.reason === "compiler-artifact" && m.target?.name === "cargo-deluge" && m.executable) return m.executable;
  }
  throw new Error("cargo built no cargo-deluge executable");
}

/** Starts the command replaying @p name and resolves with the URL it prints. */
function serve(bin: string, name: string, children: ChildProcess[]): Promise<string> {
  const child = spawn(
    bin,
    ["deluge", "view", "--open", join(fixtures, `${name}.dcap`), "--elf", join(fixtures, `${name}.elf`), "--no-open"],
    { stdio: ["ignore", "pipe", "inherit"] },
  );
  children.push(child);
  return new Promise((resolve, reject) => {
    child.once("exit", (code) => reject(new Error(`view ${name} exited (${code}) before serving`)));
    createInterface({ input: child.stdout! }).on("line", (line) => {
      const url = /^debug view: (http:\/\/\S+)$/.exec(line)?.[1];
      if (url) resolve(url);
    });
  });
}

export default async function setup(): Promise<() => void> {
  const bin = build();
  const children: ChildProcess[] = [];
  const urls = await Promise.all(FIXTURES.map((n) => serve(bin, n, children)));
  process.env.VIEW_URLS = JSON.stringify(Object.fromEntries(FIXTURES.map((n, i) => [n, urls[i]])));
  return () => {
    for (const c of children) c.kill();
  };
}
