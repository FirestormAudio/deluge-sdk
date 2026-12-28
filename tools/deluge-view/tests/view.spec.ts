import { readFileSync } from "node:fs";
import { expect, test, type Page } from "@playwright/test";

const url = (name: string, query = "") => (JSON.parse(process.env.VIEW_URLS!)[name] as string) + query;

/** The JSON messages the page sends, as they go. */
function sent(page: Page): string[] {
  const out: string[] = [];
  page.on("websocket", (ws) => ws.on("framesent", (f) => out.push(String(f.payload))));
  return out;
}

test("a log click freezes the view and puts the cursor on the line", async ({ page }) => {
  await page.goto(url("tasks-trace"));
  await expect(page.getByTestId("live-state")).toHaveText(/live/);
  const row = page.getByTestId("log-row").nth(3);
  const time = await row.getByTestId("log-time").innerText();
  await row.click();
  await expect(page.getByTestId("live-state")).toHaveText(/frozen/);
  await expect(page.getByTestId("cursor-time")).toHaveText(time);
});

test("back to live follows again", async ({ page }) => {
  await page.goto(url("tasks-trace"));
  await page.getByTestId("log-row").first().click();
  await expect(page.getByTestId("live-state")).toHaveText(/frozen/);
  await page.getByRole("button", { name: "back to live" }).click();
  await expect(page.getByTestId("live-state")).toHaveText(/live/);
});

test("a fault shows its banner and its backtrace, and freezes there", async ({ page }) => {
  await page.goto(url("failed-check"));
  const banner = page.getByTestId("fault-banner");
  await expect(banner).toContainText("forced check");
  // the capture's post-mortem read found the ring empty: the stream had brought every line already
  await expect(banner.getByTestId("postmortem")).toContainText("held nothing more");
  await banner.getByRole("button", { name: /backtrace/ }).click();
  await expect(banner.getByTestId("frame").first()).toContainText("deluge_contract_violated");
  await expect(page.getByTestId("live-state")).toHaveText(/frozen/);
});

test("a level menu sends set_level, and a replay's refusal shows", async ({ page }) => {
  const out = sent(page);
  await page.goto(url("audio-spans"));
  await page.getByTestId("drawer-toggle").click();
  await page.getByTestId("level-audio").selectOption("trace");
  await expect.poll(() => out.some((s) => s.includes('"set_level"') && s.includes('"audio"'))).toBe(true);
  await expect(page.getByTestId("errors")).toContainText("replay");
});

test("reaching back before the window asks for a range", async ({ page }) => {
  const out = sent(page);
  const ranges = () => out.filter((s) => s.includes('"range"')).length;
  await page.goto(url("tasks-trace", "&join_s=0.001"));
  await expect.poll(ranges).toBeGreaterThan(0);
  const joined = ranges();
  await expect(page.getByTestId("log-row")).toHaveCount(0);
  await page.getByTestId("earlier").click();
  await expect.poll(ranges).toBeGreaterThan(joined);
  await expect(page.getByTestId("log-row").first()).toBeVisible();
});

test("the Perfetto export downloads a trace", async ({ page }) => {
  await page.goto(url("audio-spans"));
  await expect(page.getByTestId("live-state")).toBeVisible();
  const [download] = await Promise.all([page.waitForEvent("download"), page.getByTestId("export-perfetto").click()]);
  expect(new URL(download.url()).pathname).toBe("/export/perfetto");
  const trace = readFileSync((await download.path())!);
  expect(trace.length).toBeGreaterThan(0);
  // A trace is protobuf: the page itself, downloaded by a broken link, is not.
  expect(trace.subarray(0, 15).toString("latin1")).not.toMatch(/^\s*</);
});

test("after a shift-click exports the whole capture, a plain click exports the view again", async ({ page }) => {
  await page.goto(url("audio-spans"));
  await expect(page.getByTestId("live-state")).toBeVisible();
  const link = page.getByTestId("export-perfetto");
  const [whole] = await Promise.all([page.waitForEvent("download"), link.click({ modifiers: ["Shift"] })]);
  expect(new URL(whole.url()).searchParams.has("t0")).toBe(false);
  const [view] = await Promise.all([page.waitForEvent("download"), link.click()]);
  expect(new URL(view.url()).searchParams.has("t0")).toBe(true);
});

test("scrolling the log away from the newest line freezes the view", async ({ page }) => {
  await page.goto(url("tasks-trace"));
  await expect(page.getByTestId("log-row").first()).toBeVisible();
  await expect(page.getByTestId("live-state")).toHaveText(/live/);
  await page.getByTestId("log").evaluate((el) => (el.scrollTop = el.scrollHeight / 2));
  await expect(page.getByTestId("live-state")).toHaveText(/frozen/);
});
