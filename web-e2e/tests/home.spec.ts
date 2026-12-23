// Home is the resume page (SKADI-T-0815): Continue watching, Next episode and
// New this week, from the member's own progress on the server. The admin's
// dashboard is the Overview, under Activity.
import { test, expect, Page, APIRequestContext } from "@playwright/test";
import * as path from "path";
import * as steps from "./steps";

const WORKDIR = process.env.SKADI_E2E_WORKDIR || path.resolve(__dirname, "..", ".tmp-e2e");
const LIBRARY = path.join(WORKDIR, "library");

// The films these tests play. The catalog marks a third of its films as on
// disk; these are marked too, so each has a card.
const FILMS = ["Glass Orchard", "Kite Season", "Nine Lanterns", "Red Clay"];

test.beforeAll(async ({ request }) => {
  await steps.givenLibrary(request, LIBRARY);
  const films = (await (await request.get(`${steps.API}/movies`)).json()) as Film[];
  const owned = films
    .filter((m) => FILMS.includes(m.title))
    .map((m) => ({ kind: "movie", acquirable_ref: m.editions[0].id }));
  expect(owned.length).toBe(FILMS.length);
  expect((await request.post(`${steps.API}/e2e/owned`, { data: owned })).ok()).toBeTruthy();
});
// The specs share one harness: leave it as the other specs expect it.
test.afterAll(async ({ request }) => {
  await clearProgress(request);
  await steps.givenNoLibrary(request);
});
test.beforeEach(async ({ request }) => {
  await clearProgress(request);
});

type Headers = Record<string, string>;
type Row = { key: string; position_ms: number; finished: boolean; hidden: boolean };
const rows = async (request: APIRequestContext, headers: Headers = {}) =>
  (await (await request.get(`${steps.API}/progress`, { headers })).json()) as Row[];
/** Take every item off Home. The server keeps no way to delete a row, and a
 * hidden row gives no card. */
async function clearProgress(request: APIRequestContext) {
  for (const r of (await rows(request)).filter((r) => !r.hidden)) {
    await request.delete(`${steps.API}/progress/${r.key}`);
  }
}

type Film = { id: string; title: string; editions: { id: string }[] };
async function film(request: APIRequestContext, title: string) {
  const films = (await (await request.get(`${steps.API}/movies`)).json()) as Film[];
  const f = films.find((m) => m.title === title)!;
  return { key: `movie:${f.id}:${f.editions[0].id}`, watch: `/watch/movie/${f.id}/${f.editions[0].id}` };
}
type Episode = { id: string; season: number; number: number; title?: string };
/** A catalog show and a way to name its episodes. */
async function show(request: APIRequestContext, title: string) {
  const list = (await (await request.get(`${steps.API}/series`)).json()) as { id: string; title: string }[];
  const id = list.find((s) => s.title === title)!.id;
  const full = (await (await request.get(`${steps.API}/series/${id}`)).json()) as { episodes: Episode[] };
  const episode = (season: number, number: number) => {
    const e = full.episodes.find((e) => e.season === season && e.number === number)!;
    return { key: `episode:${id}:${e.id}`, watch: `/watch/tv/${id}/${e.id}`, season, number };
  };
  return { id, title, episode };
}
/** A play from another device, a moment ago. */
async function played(
  request: APIRequestContext,
  key: string,
  data: Record<string, unknown>,
  headers: Headers = {},
) {
  const r = await request.put(`${steps.API}/progress/${key}`, {
    headers,
    data: { duration_ms: 6_000_000, ...data },
  });
  expect(r.ok(), `report ${key}: ${r.status()}`).toBeTruthy();
}
const shelf = (page: Page, name: string) => page.getByRole("list", { name });
const card = (page: Page, list: string, title: string) =>
  shelf(page, list).getByRole("listitem").filter({ hasText: title });
async function pick(page: Page, list: string, title: string, item: string) {
  await card(page, list, title).getByRole("button", { name: `More for ${title}` }).click();
  await page.getByRole("menuitem", { name: item }).click();
}

test("Home shows what is in progress, the next episode and what is new, in that order", async ({
  page,
  request,
}) => {
  const glass = await film(request, "Glass Orchard");
  const ashfall = await show(request, "Ashfall");
  const evenfall = await show(request, "Evenfall");
  const brightwater = await show(request, "Brightwater");
  await played(request, glass.key, { position_ms: 2_470_000, title: "Glass Orchard" });
  // Ashfall: S01E02 is finished. Evenfall: part-way through S01E01.
  const done = ashfall.episode(1, 2);
  await played(request, done.key, {
    position_ms: 6_000_000, finished: true, title: "Ashfall", subtitle: "S01E02", season: 1, number: 2,
  });
  const part = evenfall.episode(1, 1);
  await played(request, part.key, {
    position_ms: 1_500_000, title: "Evenfall", subtitle: "S01E01", season: 1, number: 1,
  });
  // Brightwater is in the library with no file: a finished episode of it
  // has no next one to offer.
  const nofile = brightwater.episode(1, 1);
  await played(request, nofile.key, {
    position_ms: 6_000_000, finished: true, title: "Brightwater", season: 1, number: 1,
  });
  await steps.givenImports(request, [
    { kind: "movie", acquirable_ref: glass.key.split(":")[2], label: "Glass Orchard", minutes_ago: 3 },
  ]);

  await page.goto("/");
  await expect(page).toHaveTitle(/^Home/);
  await expect(page.getByRole("heading", { name: "Home" })).toBeVisible();
  await expect(card(page, "Continue watching", "Glass Orchard")).toContainText("58 min left");
  await expect(card(page, "Continue watching", "Evenfall")).toContainText("S01E01");
  await expect(card(page, "Next episode", "Ashfall")).toContainText("S01E03");
  await expect(shelf(page, "Next episode").getByRole("listitem")).toHaveCount(1);
  await expect(shelf(page, "Continue watching").getByRole("listitem")).toHaveCount(2);
  await expect(shelf(page, "New this week")).toContainText("Glass Orchard");
  // No listening shelf: audiobook progress stays on the device.
  await expect(page.getByRole("heading", { name: /listening/i })).toHaveCount(0);

  const headings = await page.locator(".home-shelf-head h3").allTextContents();
  expect(headings).toEqual(["Continue watching", "Next episode", "New this week"]);

  // A card opens the player, which resumes from the place the other device saved.
  await card(page, "Continue watching", "Glass Orchard").getByRole("link").click();
  await expect(page).toHaveURL(new RegExp(`${glass.watch}$`));
  expect(await page.evaluate((k) => localStorage.getItem(`skadi.watch.${k}`), glass.key)).toBe("2470.0");
});

test("Mark watched moves a show on, past the specials; Remove from Home takes it off", async ({
  page,
  request,
}) => {
  const ashfall = await show(request, "Ashfall");
  const done = ashfall.episode(1, 3);
  await played(request, done.key, {
    position_ms: 6_000_000, finished: true, title: "Ashfall", subtitle: "S01E03", season: 1, number: 3,
  });
  const kite = await film(request, "Kite Season");
  await played(request, kite.key, { position_ms: 900_000, title: "Kite Season" });

  await page.goto("/");
  // The last episode of season 1 is next; after it, season 2 (not a special).
  await expect(card(page, "Next episode", "Ashfall")).toContainText("S01E04");
  await pick(page, "Next episode", "Ashfall", "Mark watched");
  await expect(card(page, "Next episode", "Ashfall")).toContainText("S02E01");
  const s1e4 = ashfall.episode(1, 4);
  expect((await rows(request)).find((r) => r.key === s1e4.key)?.finished).toBe(true);

  await pick(page, "Next episode", "Ashfall", "Remove from Home");
  await expect(shelf(page, "Next episode")).toHaveCount(0);
  expect((await rows(request)).find((r) => r.key === s1e4.key)?.hidden).toBe(true);

  // A film: marked watched, it leaves Continue watching and is finished.
  await pick(page, "Continue watching", "Kite Season", "Mark watched");
  await expect(shelf(page, "Continue watching")).toHaveCount(0);
  expect((await rows(request)).find((r) => r.key === kite.key)?.finished).toBe(true);
  // Nothing is in progress now.
  await expect(page.getByText("Nothing in progress.")).toBeVisible();
  await expect(page.locator(".home-empty").getByRole("link", { name: "Movies" })).toBeVisible();
});

test("an admin has one status line that opens the Overview under Activity", async ({ page }) => {
  await page.goto("/");
  const status = page.locator(".home-status");
  await expect(status).toContainText(/downloading/i);
  await status.click();
  await expect(page).toHaveURL(/\/overview$/);
  await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();
  await expect(page).toHaveTitle(/^Overview/);
  // It is a page of the Activity strip.
  const strip = page.getByRole("tablist", { name: "Activity" });
  await expect(strip.getByRole("tab", { name: "Overview" })).toHaveAttribute("aria-selected", "true");
  await expect(strip.getByRole("tab", { name: "Running" })).toBeVisible();
});

for (const role of ["member", "contributor", "kid"] as const) {
  test(`a ${role} sees their own progress, no status line and no Overview`, async ({ page, request }) => {
    // The admin is part-way through a film.
    const glass = await film(request, "Glass Orchard");
    await played(request, glass.key, { position_ms: 2_470_000, title: "Glass Orchard" });
    const { restore, admin } = await steps.signInAs(request, page, role);
    const asAdmin = { Authorization: `Bearer ${admin}` };
    try {
      const token = await page.evaluate(() => localStorage.getItem("skadi.token"));
      const mine = { Authorization: `Bearer ${token}` };
      const refused: string[] = [];
      page.on("response", (r) => {
        if (r.url().includes("/api/v1/") && r.status() === 403) refused.push(r.url());
      });

      await page.goto("/");
      await expect(page.getByText("Nothing in progress.")).toBeVisible();
      await expect(shelf(page, "Continue watching")).toHaveCount(0);
      await expect(page.locator(".home-status")).toHaveCount(0);
      await expect(page.locator("main").getByRole("link", { name: "Overview" })).toHaveCount(0);
      await steps.thenSidebarLink(page, "Home");

      // Their own play shows, when the film is one they may see.
      const films = (await (await request.get(`${steps.API}/movies`, { headers: mine })).json()) as Film[];
      const theirs = films.find((m) => m.title === "The Matrix") ?? films[0];
      if (theirs) {
        const key = `movie:${theirs.id}:${theirs.editions[0].id}`;
        await played(request, key, { position_ms: 600_000, title: theirs.title }, mine);
        await page.reload();
        await expect(card(page, "Continue watching", theirs.title)).toBeVisible();
        await expect(shelf(page, "Continue watching").getByRole("listitem")).toHaveCount(1);
        // The admin's list does not have it.
        expect((await rows(request, asAdmin)).some((r) => r.key === key && !r.hidden)).toBe(false);
      }

      // The address of the Overview gives them no dashboard.
      await page.goto("/overview");
      await expect(page.getByText("The Overview is for admins.")).toBeVisible();
      expect(refused, "no request the server refuses").toEqual([]);
    } finally {
      await restore();
    }
  });
}

test("Home fits a 412 px screen with no sideways scroll", async ({ page, request }) => {
  for (const title of FILMS) {
    const f = await film(request, title);
    await played(request, f.key, { position_ms: 1_200_000, title });
  }
  const ashfall = await show(request, "Ashfall");
  await played(request, ashfall.episode(1, 1).key, {
    position_ms: 6_000_000, finished: true, title: "Ashfall", season: 1, number: 1,
  });
  await page.setViewportSize({ width: 412, height: 900 });
  await page.goto("/");
  await expect(shelf(page, "Continue watching").getByRole("listitem")).toHaveCount(4);
  await expect(card(page, "Next episode", "Ashfall")).toBeVisible();
  const over = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  expect(over).toBeLessThanOrEqual(0);
  // The shelf scrolls inside itself, and a card's menu is in reach.
  const row = shelf(page, "Continue watching");
  expect(await row.evaluate((el) => el.scrollWidth > el.clientWidth)).toBe(true);
  await card(page, "Continue watching", "Glass Orchard").getByRole("button", { name: /More for/ }).click();
  const item = page.getByRole("menuitem", { name: "Remove from Home" });
  await expect(item).toBeVisible();
  // The shelf clips what leaves it: the menu must be inside it.
  const box = (await item.boundingBox())!;
  const within = (await row.boundingBox())!;
  expect(box.x).toBeGreaterThanOrEqual(within.x);
  expect(box.x + box.width).toBeLessThanOrEqual(within.x + within.width);
  expect(box.y + box.height).toBeLessThanOrEqual(within.y + within.height);
});
