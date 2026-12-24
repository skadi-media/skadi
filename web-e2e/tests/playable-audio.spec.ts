// The admin's pass that adds a playable sound track to the files already in
// the library (SKADI-T-0836): the section on Library details, and the button
// on a film's Manage tab. No worker runs in the harness, so a queued file
// stays queued until the spec stops the pass.
import { test, expect, type APIRequestContext } from "@playwright/test";
import * as path from "path";
import * as steps from "./steps";

const WORKDIR = process.env.SKADI_E2E_WORKDIR || path.resolve(__dirname, "..", ".tmp-e2e");
const LIBRARY = path.join(WORKDIR, "library");
// The films Home's spec plays: this spec takes two others.
const TAKEN = ["Glass Orchard", "Kite Season", "Nine Lanterns", "Red Clay"];
type Film = { id: string; title: string; editions: { id: string }[] };
const GB = 1024 * 1024 * 1024;

let films: Film[] = [];

const seed = (request: APIRequestContext, rows: unknown[]) =>
  request.post(`${steps.API}/e2e/sound-tracks`, { data: rows });

test.describe.configure({ mode: "serial" });

test.beforeAll(async ({ request }) => {
  await steps.givenLibrary(request, LIBRARY);
  const all = (await (await request.get(`${steps.API}/movies`)).json()) as Film[];
  films = all.filter((m) => !TAKEN.includes(m.title) && m.editions.length > 0).slice(0, 2);
  expect(films.length, "two films with an edition").toBe(2);
});
test.beforeEach(async ({ request }) => {
  await request.post(`${steps.API}/library/audio-tracks/stop`);
  // One film of 18 GB and one of 30 GB, each with a DTS main track.
  const res = await seed(request, [
    { acquirable_ref: films[0].editions[0].id, codec: "dts", size_bytes: 18 * GB },
    { acquirable_ref: films[1].editions[0].id, codec: "dts", size_bytes: 30 * GB },
  ]);
  expect(res.ok(), `seed sound tracks: ${res.status()}`).toBeTruthy();
});
// The specs share one harness: leave it as the other specs expect it.
test.afterAll(async ({ request }) => {
  await request.post(`${steps.API}/library/audio-tracks/stop`);
  await seed(request, films.map((f) => ({ acquirable_ref: f.editions[0].id, codec: null })));
  await steps.givenNoLibrary(request);
});

test("Library details: an admin sees what needs the track, starts the pass and stops it", async ({ page }) => {
  await steps.whenOpens(page, "/library-details");
  const section = page.locator("section.audio-tracks");
  await expect(section.getByRole("heading", { name: "Playable sound track" })).toBeVisible();
  await expect(section.locator(".audio-needs")).toHaveText(
    "2 films may need it (48.0 GB together). Each one is read and written one time.",
  );
  await expect(section.locator(".audio-queue")).toHaveCount(0);
  await expect(section.getByRole("button", { name: "Stop" })).toHaveCount(0);

  await section.getByRole("button", { name: "Add the track to 2 files" }).click();
  await expect(section.locator(".check-note")).toHaveText(
    "2 files queued (48.0 GB). They are changed one at a time, and show in Activity.",
  );
  // Queued files are not offered again.
  await expect(section.locator(".audio-needs")).toHaveText("No file in the library needs it now.");
  await expect(section.locator(".audio-queue")).toHaveText("So far: 2 wait.");
  await expect(section.getByRole("button", { name: /Add the track/ })).toHaveCount(0);

  await section.getByRole("button", { name: "Stop" }).click();
  await expect(section.locator(".check-note")).toContainText("2 waiting files were taken off the queue");
  await expect(section.locator(".audio-needs")).toContainText("2 films may need it");
  await expect(section.getByRole("button", { name: "Stop" })).toHaveCount(0);
});

test("a film's Manage tab queues that film only", async ({ page, request }) => {
  await steps.whenOpens(page, `/movies/${films[0].id}`);
  await steps.whenOpensTab(page, "Manage");
  await page.getByRole("button", { name: "Add a playable sound track" }).click();
  await expect(page.locator(".audio-track-said")).toHaveText(
    "1 file queued (18.0 GB). It shows in Activity while it runs.",
  );
  const overview = await (await request.get(`${steps.API}/library/audio-tracks`)).json();
  expect(overview.queued).toBe(1);
  expect(overview.needs.find((n: { kind: string }) => n.kind === "movie").files).toBe(1);

  // A second click has nothing to add.
  await page.getByRole("button", { name: "Add a playable sound track" }).click();
  await expect(page.locator(".audio-track-said")).toHaveText("No file needs the track.");
});

test("a member has neither the section nor the button, and the server refuses the call", async ({ page, request }) => {
  const restore = await steps.givenSignedInAs(request, page, "member");
  try {
    await steps.whenOpens(page, "/library-details");
    await expect(page.getByText("This page is for the household admin.")).toBeVisible();
    await expect(page.getByRole("heading", { name: "Playable sound track" })).toHaveCount(0);

    await steps.whenOpens(page, `/movies/${films[0].id}`);
    await expect(page.getByRole("heading", { name: films[0].title })).toBeVisible();
    await expect(page.getByRole("button", { name: "Add a playable sound track" })).toHaveCount(0);

    const token = await page.evaluate(() => localStorage.getItem("skadi.token"));
    for (const [method, path] of [
      ["GET", "/library/audio-tracks"],
      ["POST", "/library/audio-tracks/run"],
      ["POST", "/library/audio-tracks/stop"],
    ]) {
      const res = await request.fetch(`${steps.API}${path}`, {
        method,
        headers: token ? { Authorization: `Bearer ${token}` } : {},
      });
      expect(res.status(), `${method} ${path} as a member`).toBe(403);
    }
  } finally {
    await restore();
  }
});
