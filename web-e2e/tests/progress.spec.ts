// Playback progress with the server (SKADI-T-0816): the web player reports
// where the member is and resumes from where another device left off.
import { test, expect, Page, APIRequestContext } from "@playwright/test";
import * as path from "path";
import * as steps from "./steps";

const WORKDIR = process.env.SKADI_E2E_WORKDIR || path.resolve(__dirname, "..", ".tmp-e2e");
const LIBRARY = path.join(WORKDIR, "library");

test.beforeAll(async ({ request }) => {
  await steps.givenLibrary(request, LIBRARY);
});
// The specs share one harness: leave it as the other specs expect it.
test.afterAll(async ({ request }) => {
  await steps.givenNoLibrary(request);
});

type Film = { id: string; title: string; editions: { id: string }[] };
/** The progress key of a catalog film, and where its player is. */
async function film(request: APIRequestContext, title: string) {
  const films = (await (await request.get(`${steps.API}/movies`)).json()) as Film[];
  const f = films.find((m) => m.title === title)!;
  return { key: `movie:${f.id}:${f.editions[0].id}`, watch: `/watch/movie/${f.id}/${f.editions[0].id}`, id: f.id };
}
type Row = { key: string; position_ms: number; duration_ms: number; finished: boolean; hidden: boolean; played_at: string; title: string };
const serverRow = async (request: APIRequestContext, key: string) =>
  ((await (await request.get(`${steps.API}/progress`)).json()) as Row[]).find((r) => r.key === key);
const localPlace = (page: Page, key: string) => page.evaluate((k) => localStorage.getItem(`skadi.watch.${k}`), key);

/** The harness has no video file to play. Give the player's element a place
 * and a length, and fire the event a real play would. */
async function play(page: Page, at: number, event: "timeupdate" | "pause" | "ended") {
  await page.locator("video").evaluate(
    (v: HTMLVideoElement, [at, event]) => {
      Object.defineProperty(v, "currentTime", { configurable: true, get: () => at, set: () => {} });
      Object.defineProperty(v, "duration", { configurable: true, get: () => 6000 });
      Object.defineProperty(v, "ended", { configurable: true, get: () => event === "ended" });
      v.dispatchEvent(new Event(event as string));
    },
    [at, event] as const,
  );
}

test("a place saved on another device resumes in the browser", async ({ page, request }) => {
  const f = await film(request, "Glass Orchard");
  // Another device played to 41:10 a moment ago.
  const put = await request.put(`${steps.API}/progress/${f.key}`, {
    data: { position_ms: 2_470_000, duration_ms: 6_000_000, title: "Glass Orchard" },
  });
  expect(put.ok()).toBeTruthy();

  await page.goto("/movies");
  // The browser's copy takes the server's place when the app starts.
  await expect.poll(() => localPlace(page, f.key)).toBe("2470.0");
  // A browser new to the server sends back nothing it just read: the row
  // keeps its length.
  await expect
    .poll(() => page.evaluate(() => localStorage.getItem("skadi.progress.uploaded")))
    .toBe("1");
  expect((await serverRow(request, f.key))?.duration_ms).toBe(6_000_000);
  await page.locator('.poster-tile[aria-label^="Glass Orchard"]').click();
  await expect(page.locator(".detail-primary")).toHaveText("▶ Resume at 41:10");

  // A later play in this browser is not undone by the server's older row.
  await page.evaluate((k) => {
    localStorage.setItem(`skadi.watch.${k}`, "3000.0");
    localStorage.setItem(`skadi.watch.${k}.at`, String(Date.now() + 60_000));
  }, f.key);
  await page.reload();
  await expect(page.locator(".detail-primary")).toHaveText("▶ Resume at 50:00");
  expect(await localPlace(page, f.key)).toBe("3000.0");
});

test("the player reports while it plays, at a pause and at the end", async ({ page, request }) => {
  const f = await film(request, "Kite Season");
  await page.goto(f.watch);
  await expect(page.locator("video")).toBeAttached();

  await play(page, 600, "timeupdate");
  await expect.poll(async () => (await serverRow(request, f.key))?.position_ms).toBe(600_000);
  const row = (await serverRow(request, f.key))!;
  expect(row.title).toBe("Kite Season");
  expect(row.finished).toBe(false);
  expect(await localPlace(page, f.key)).toBe("600.0");

  // Within the report interval a tick is kept here and not sent; a pause sends it.
  await play(page, 700, "timeupdate");
  expect(await localPlace(page, f.key)).toBe("700.0");
  await page.waitForTimeout(400);
  expect((await serverRow(request, f.key))?.position_ms).toBe(600_000);
  await play(page, 705, "pause");
  await expect.poll(async () => (await serverRow(request, f.key))?.position_ms).toBe(705_000);

  // The end: finished on the server, and no place held here.
  await play(page, 6000, "ended");
  await expect.poll(async () => (await serverRow(request, f.key))?.finished).toBe(true);
  expect(await localPlace(page, f.key)).toBeNull();
});

test("leaving the player reports the place", async ({ page, request }) => {
  const f = await film(request, "Nine Lanterns");
  await page.goto(f.watch);
  await expect(page.locator("video")).toBeAttached();
  await play(page, 100, "timeupdate");
  await expect.poll(async () => (await serverRow(request, f.key))?.position_ms).toBe(100_000);
  await play(page, 240, "timeupdate"); // kept here, inside the interval
  // The player's own way back, not the sidebar's "Movies".
  await page.locator("main").getByRole("link", { name: /Movie/ }).first().click();
  await expect(page).toHaveURL(new RegExp(`/movies/${f.id}$`));
  await expect.poll(async () => (await serverRow(request, f.key))?.position_ms).toBe(240_000);
});

test("what the browser held before is sent once, with an old play time", async ({ page, request }) => {
  const f = await film(request, "Quiet Engines");
  // A place from before the browser kept the time of a play.
  await page.goto("/preferences");
  await page.evaluate((k) => {
    for (const key of Object.keys(localStorage)) if (key.startsWith("skadi.progress.uploaded")) localStorage.removeItem(key);
    localStorage.setItem(`skadi.watch.${k}`, "120.0");
  }, f.key);
  await page.reload();
  await expect.poll(async () => (await serverRow(request, f.key))?.position_ms).toBe(120_000);
  const row = (await serverRow(request, f.key))!;
  expect(row.title).toBe("Quiet Engines");
  expect(row.played_at.startsWith("2020-01-01")).toBe(true);
  await expect
    .poll(() => page.evaluate(() => Object.keys(localStorage).some((k) => k.startsWith("skadi.progress.uploaded"))))
    .toBe(true);

  // Not sent again: a later play on the server is not undone at the next start.
  await request.put(`${steps.API}/progress/${f.key}`, { data: { position_ms: 900_000, title: "Quiet Engines" } });
  await page.reload();
  await expect.poll(() => localPlace(page, f.key)).toBe("900.0");
  expect((await serverRow(request, f.key))?.position_ms).toBe(900_000);
});

test("with the server out of reach, the browser's place still resumes", async ({ page, request }) => {
  const f = await film(request, "Paper Satellites");
  await page.route(`**${steps.API}/progress**`, (r) => r.abort());
  await page.goto("/movies");
  await page.evaluate((k) => {
    localStorage.setItem(`skadi.watch.${k}`, "615.0");
    localStorage.setItem(`skadi.watch.${k}.at`, String(Date.now()));
  }, f.key);
  await page.locator('.poster-tile[aria-label^="Paper Satellites"]').click();
  await expect(page.locator(".detail-primary")).toHaveText("▶ Resume at 10:15");
  await page.goto(f.watch);
  await expect(page.locator("video")).toBeAttached();
  await play(page, 800, "timeupdate");
  expect(await localPlace(page, f.key)).toBe("800.0");
  await steps.thenNoErrorDialog(page);
});

test("signing out clears the places held in the browser", async ({ page, request }) => {
  // The places are a member's: the next member to use the browser must not
  // resume from them, nor have them reported as their own.
  const f = await film(request, "Red Clay");
  const restore = await steps.givenSignedInAs(request, page, "member");
  try {
    await page.goto("/movies");
    await expect(page.locator(".poster-tile").first()).toBeVisible();
    await page.evaluate((k) => {
      localStorage.setItem(`skadi.watch.${k}`, "615.0");
      localStorage.setItem(`skadi.watch.${k}.at`, String(Date.now()));
      localStorage.setItem("skadi.watch.subtitles", "forced");
    }, f.key);
    await steps.gear(page).click();
    await page.getByRole("menuitem", { name: "Sign out" }).click();
    await expect(page.locator("#login-pass")).toBeVisible();
    expect(await localPlace(page, f.key)).toBeNull();
    expect(await page.evaluate((k) => localStorage.getItem(`skadi.watch.${k}.at`), f.key)).toBeNull();
    // A preference is not a place: it stays.
    expect(await page.evaluate(() => localStorage.getItem("skadi.watch.subtitles"))).toBe("forced");
  } finally {
    await restore();
  }
});
