// Pages the Ralph loop (SKADI-T-0681 … T-0700) could only cover with wasm DOM
// tests, now in a live browser against the harness (SKADI-T-0713).
import { test, expect, Page, APIRequestContext } from "@playwright/test";
import * as path from "path";
import * as steps from "./steps";

const WORKDIR = process.env.SKADI_E2E_WORKDIR || path.resolve(__dirname, "..", ".tmp-e2e");
const LIBRARY = path.join(WORKDIR, "library");

/** A name no other test in the run seeds. */
const uniq = (base: string) => `${base}.${Date.now() % 100000}`;

test("System opens for the admin and is not offered to a member", async ({ page, request }) => {
  await steps.whenOpens(page, "/system");
  await expect(page.getByRole("heading", { name: "System" }).first()).toBeVisible();
  const restore = await steps.givenSignedInAs(request, page, "member");
  try {
    for (const p of ["/", "/preferences"]) {
      await steps.whenOpens(page, p);
      await expect(page.getByRole("link", { name: "System", exact: true })).toHaveCount(0);
    }
  } finally {
    await restore();
  }
});

test("Library details opens for the admin and is not offered to a member", async ({ page, request }) => {
  await steps.whenOpens(page, "/library-details");
  await expect(page.getByRole("heading", { name: "Library details" }).first()).toBeVisible();
  // The three panels: totals, the file list with its filters, the orphans.
  await expect(page.getByRole("heading", { name: "Totals" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Files", exact: true })).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Sort" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Files with no item" })).toBeVisible();
  // The piece probe is off in the harness: its panel says so and offers the credential form.
  await expect(page.getByRole("heading", { name: "Piece probe" })).toBeVisible();
  await expect(page.locator(".probe-state")).toHaveText("Off");
  await expect(page.getByRole("button", { name: "Save the credential" })).toBeVisible();
  const restore = await steps.givenSignedInAs(request, page, "member");
  try {
    for (const p of ["/", "/preferences"]) {
      await steps.whenOpens(page, p);
      await expect(page.getByRole("link", { name: "Storage", exact: true })).toHaveCount(0);
    }
    await steps.whenOpens(page, "/library-details");
    await expect(page.getByText("This page is for the household admin.")).toBeVisible();
    await expect(page.getByRole("heading", { name: "Totals" })).toHaveCount(0);
  } finally {
    await restore();
  }
});

test("Library details: the library check shows its runs, the files waiting, and its settings", async ({ page, request }) => {
  const root = await request.put(`${steps.API}/config/library.root`, { data: { value: LIBRARY } });
  expect(root.ok(), `set library.root: ${root.status()}`).toBeTruthy();
  const stray = uniq("stray-film");
  const [strayPath] = await steps.givenFilesWithNoItem(request, [`movie/${stray}/${stray}.mkv`]);

  await steps.whenOpens(page, "/library-details");
  const section = page.locator("section.library-check");
  await expect(section.getByRole("heading", { name: "Library check" })).toBeVisible();
  // A file no item holds is listed, with why it matches nothing, and no confirm.
  const row = section.locator(".check-finding-row", { hasText: strayPath });
  await expect(row).toBeVisible();
  await expect(row.locator(".check-no-match")).toHaveText("No match");
  await expect(row.getByRole("button", { name: "Confirm" })).toHaveCount(0);

  // Check now: the answer is shown, and the last runs list the run.
  await section.getByRole("button", { name: "Check now" }).click();
  await expect(section.locator(".check-note")).toContainText("Movies:");
  await expect(section.locator(".check-run-row", { hasText: "Movies" })).toBeVisible();
  await expect(section.locator(".check-run-row", { hasText: "Movies" })).toContainText("Check now");

  // A matched file offers Confirm and Confirm all; the answer is read out.
  // The harness's one film may be imported by an earlier spec, so the list
  // and the confirm are answered in the browser here.
  await page.route(`**${steps.API}/library/check/orphans`, (route) =>
    route.fulfill({
      json: {
        findings: [{
          kind: "series", path: "/library/television/pluto_(2023)/Season_01/pluto_-_004_-_episode-4.mkv",
          files: ["/library/television/pluto_(2023)/Season_01/pluto_-_004_-_episode-4.mkv"],
          sizeBytes: 1, firstSeen: "2026-11-30T01:00:00+00:00",
          matched: { acquirableRefs: ["ep4"], label: "Pluto S01E04",
            namingPath: "/library/television/pluto_(2023)/Season_01/pluto_-_S01E04_-_episode-4.mkv",
            namingDiffers: true, detail: "standard series" },
          why: null,
        }],
      },
    }),
  );
  let confirmed: unknown = null;
  await page.route(`**${steps.API}/library/check/orphans/confirm`, async (route) => {
    confirmed = route.request().postDataJSON();
    await route.fulfill({
      json: { results: [{ path: "/library/television/pluto_(2023)/Season_01/pluto_-_004_-_episode-4.mkv",
        imported: true, label: "Pluto S01E04", reason: null }] },
    });
  });
  await steps.whenOpens(page, "/library-details");
  const matched = section.locator(".check-finding-row", { hasText: "Pluto S01E04" });
  await expect(matched).toBeVisible();
  await expect(matched.locator(".check-naming")).toContainText("pluto_-_S01E04_-_episode-4.mkv");
  await expect(section.getByRole("button", { name: "Confirm all 1 matched" })).toBeVisible();
  await matched.getByRole("button", { name: "Confirm" }).click();
  await expect(section.locator(".check-note")).toHaveText("Imported 1 file where it is.");
  expect(confirmed).toEqual({
    paths: ["/library/television/pluto_(2023)/Season_01/pluto_-_004_-_episode-4.mkv"],
    all: false,
  });
  await page.unroute(`**${steps.API}/library/check/orphans`);
  await page.unroute(`**${steps.API}/library/check/orphans/confirm`);

  // The settings: saved through the config API.
  await steps.whenOpens(page, "/library-details");
  const skip = section.getByLabel("Folders to skip, under the library root, separated by commas");
  await expect(skip).toHaveValue("audiobook/_review");
  try {
    await skip.fill("audiobook/_review, movie/_tmp");
    await section.getByRole("switch").click();
    await section.getByRole("button", { name: "Save the settings" }).click();
    await expect(section.locator(".check-note")).toHaveText("Settings saved.");
    const keys = (await (await request.get(`${steps.API}/config`)).json()) as { key: string; value: string }[];
    const value = (k: string) => keys.find((c) => c.key === k)?.value;
    expect(value("library.check.skip_folders")).toBe("audiobook/_review, movie/_tmp");
    expect(value("library.check.unmonitor_gone")).toBe("false");
  } finally {
    await request.delete(`${steps.API}/config/library.check.skip_folders`);
    await request.delete(`${steps.API}/config/library.check.unmonitor_gone`);
  }

  // Not a member's.
  const restore = await steps.givenSignedInAs(request, page, "member");
  try {
    await steps.whenOpens(page, "/library-details");
    await expect(page.getByText("This page is for the household admin.")).toBeVisible();
    await expect(page.getByRole("heading", { name: "Library check" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Check now" })).toHaveCount(0);
  } finally {
    await restore();
  }
});

test("the overview shows a failing check as a warning", async ({ page, request }) => {
  // The harness runs no download worker, so the worker check fails.
  await steps.givenHealthChecksRun(request);
  await steps.whenOpens(page, "/overview");
  await steps.thenHealthBadge(page, "worker", "bad");
});

test("Downloads: chips filter, badges explain, the queue moves, bulk selects, a failed import offers a retry", async ({ page, request }) => {
  const [stalled, errored, ok, failed, first, second] = [
    uniq("Bravo"), uniq("Charlie"), uniq("Alpha"), uniq("Hotel"), uniq("Echo"), uniq("Foxtrot"),
  ];
  await steps.givenDownloads(request, [
    { name: ok, state: "downloading" },
    { name: stalled, state: "stalled" },
    { name: errored, state: "error" },
    { name: failed, state: "seeding", target: ["movie", `ed-${failed}`], import_failed: "no file matched" },
    { name: first, state: "queued" },
    { name: second, state: "queued" },
  ]);
  await steps.whenOpens(page, "/downloaders");
  const row = (name: string) => page.locator("tbody tr", { hasText: name });
  await expect(row(ok)).toBeVisible();

  // The Stalled chip shows only stalled rows; the badge says for how long.
  await page.getByRole("button", { name: /^Stalled/ }).first().click();
  await expect(row(stalled)).toBeVisible();
  await expect(row(ok)).toHaveCount(0);
  await expect(row(stalled).locator(".dl-badge")).toHaveAttribute("title", /^Stalled for /);
  await page.getByRole("button", { name: /^All/ }).first().click();
  await expect(row(errored).locator(".dl-badge")).toHaveAttribute("title", "tracker said no");

  // The second queued row moves up to first.
  await expect(row(second)).toContainText("#2");
  // A plain click also checks the button gets it: the queue moves used to
  // spill under the ETA and Added cells, which took the click (SKADI-T-0713).
  await row(second).getByRole("button", { name: "Move up the queue" }).click();
  await expect(row(second)).toContainText("#1");

  // Selecting a row opens the bulk bar.
  await row(ok).getByRole("checkbox").check();
  await expect(page.locator(".dl-bulk-count")).toHaveText("1 selected");

  // A transfer whose import failed offers a retry.
  await page.getByRole("button", { name: /Seeding \(/ }).click();
  await expect(page.getByRole("button", { name: "Retry import…" }).first()).toBeVisible();
});

test("Downloads: places per type, a set-aside row says why and comes back now, a gave-up row says why, settings per type", async ({ page, request }) => {
  // SKADI-T-0791.
  const [film, tv1, tv2, aside, gaveUp] = [
    uniq("India"), uniq("Juliet"), uniq("Kilo"), uniq("Lima"), uniq("Mike"),
  ];
  await steps.givenDownloads(request, [
    { name: aside, state: "set_aside", category: "3030" },
    { name: gaveUp, state: "gave_up", category: "5000" },
    { name: film, state: "queued", category: "2000" },
    { name: tv1, state: "queued", category: "5000" },
    { name: tv2, state: "queued", category: "5000" },
  ]);
  await steps.whenOpens(page, "/downloaders");
  const row = (name: string) => page.locator("tbody tr.dl-row", { hasText: name });

  // Each queued row shows its place in its own type's queue.
  await expect(row(tv2)).toContainText(/#\d+ TV/);
  await expect(row(film)).toContainText(/#\d+ film/);

  // The set-aside row: a badge, and why, how often and when it comes back.
  await expect(row(aside).locator(".dl-badge")).toContainText("Set aside");
  const line = page.locator(".dl-set-aside", { hasText: "No metadata or no peers" }).first();
  await expect(line).toContainText("Set aside 1 time in a row");
  await expect(line).toContainText("Back in the queue in");
  // Bring it back now.
  await row(aside).getByRole("button", { name: `Bring back now ${aside}` }).click();
  await expect(row(aside).locator(".dl-badge")).toHaveCount(0);

  // A download stopped after its tries says why.
  await expect(row(gaveUp).locator(".dl-badge")).toContainText("Gave up");
  await expect(
    page.locator(".dl-error", { hasText: "Stopped after 5 tries with no progress" }).first(),
  ).toBeVisible();

  // The settings: slots per type and their total, no single cap, and the
  // buffer shares with where each is set.
  await page.locator("details.dl-settings summary").click();
  await expect(page.getByLabel("Film slots")).toHaveValue("2");
  await expect(page.getByLabel("TV slots")).toHaveValue("4");
  await expect(page.getByTestId("dl-slots-total")).toHaveText("Total: 8 at once");
  await expect(page.getByLabel("Max active downloads")).toHaveCount(0);
  await expect(page.getByLabel("TV buffer share (GB)")).toHaveValue("50");
  await expect(page.getByTestId("dl-share-tv-set-in")).toContainText("default");
});

test("Activity lists an in-flight run with its row actions", async ({ page, request }) => {
  const name = uniq("Golf");
  await steps.givenDownloads(request, [
    { name, state: "downloading", target: ["movie", `ed-${name}`], run: true },
  ]);
  await steps.whenOpens(page, "/activity");
  for (const action of ["Pause", "Retry", "Remove", "Remove + blocklist"]) {
    await expect(page.getByRole("button", { name: action, exact: true }).first()).toBeVisible();
  }
});

test("a destructive action asks first, and Cancel keeps the item", async ({ page, request }) => {
  await steps.givenDomainEnabled(request, "movies");
  await steps.givenMovieAdded(request, 603, LIBRARY);
  await steps.whenOpens(page, "/movies");
  await steps.whenOpensFirstTile(page, "The Matrix");
  await steps.whenOpensTab(page, "Manage");
  await page.getByRole("button", { name: "Delete" }).first().click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Delete the movie?");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toHaveCount(0);
  const movies = await (await request.get(`${steps.API}/movies`)).json();
  expect(movies.length, "Cancel deleted nothing").toBeGreaterThan(0);
});

test("the library sorts and selects in bulk", async ({ page, request }) => {
  await steps.givenDomainEnabled(request, "movies");
  await steps.givenMovieAdded(request, 603, LIBRARY);
  await steps.whenOpens(page, "/movies");
  const sort = page.getByLabel("Sort by");
  await sort.selectOption({ label: "Year" });
  await expect(sort).toHaveValue(/year/i);
  await page.getByRole("button", { name: "Select", exact: true }).click();
  await expect(page.locator(".lib-toolbar-bulk .bulk-count")).toHaveText("0 selected");
  await page.getByRole("button", { name: /^Select all/ }).click();
  await expect(page.locator(".lib-toolbar-bulk .bulk-count")).toHaveText("1 selected");
  await page.getByRole("button", { name: "Done" }).click();
  await expect(page.getByRole("button", { name: "Select", exact: true })).toBeVisible();
});

test("at phone width no page scrolls sideways", async ({ page, request }) => {
  await steps.givenDomainEnabled(request, "movies");
  await page.setViewportSize({ width: 375, height: 800 });
  for (const p of ["/movies", "/activity", "/downloaders", "/indexers", "/importlists"]) {
    // Not `whenOpens`: it waits for the sidebar, which is a drawer here.
    await page.goto(p);
    await expect(page.locator(".cl-appshell")).toBeVisible();
    await page.waitForTimeout(800);
    const [scroll, client] = await page.evaluate(() => [
      document.documentElement.scrollWidth,
      document.documentElement.clientWidth,
    ]);
    expect(scroll, `${p} is ${scroll}px wide in a ${client}px window`).toBeLessThanOrEqual(client + 1);
  }
});

test("a slow load shows a skeleton; a failed one offers a Retry that works", async ({ page, request }) => {
  await steps.givenDomainEnabled(request, "movies");
  await steps.givenMovieAdded(request, 603, LIBRARY);
  const list = `**${steps.API}/movies`;
  await page.route(list, async (r) => {
    await new Promise((done) => setTimeout(done, 1500));
    await r.fallback();
  });
  await page.goto("/movies");
  await expect(page.locator(".skeleton").first()).toBeVisible();
  await expect(page.locator(".poster-tile").first()).toBeVisible();
  await page.unroute(list);

  await page.route(list, (r) => r.fulfill({ status: 500, body: "boom" }));
  await page.goto("/movies");
  await expect(page.getByText(/Load failed/)).toBeVisible();
  await page.unroute(list);
  await page.getByRole("button", { name: "Retry" }).click();
  await expect(page.locator(".poster-tile").first()).toBeVisible();
});

// SKADI-T-0818: the browser's own navigation works on the library pages.
test("a library tile is a real link, and each page has its own title", async ({ page, request, context }) => {
  await steps.givenDomainEnabled(request, "movies");
  await steps.givenMovieAdded(request, 603, LIBRARY);
  await page.goto("/movies");
  const tile = page.locator(".poster-tile").first();
  await expect(tile).toBeVisible();
  await expect(page).toHaveTitle("Movies \u2013 Skadi");

  // An anchor with the address of the detail page: hover shows it, and the
  // browser can open it in a new tab.
  expect(await tile.evaluate((el) => el.tagName)).toBe("A");
  const href = await tile.getAttribute("href");
  expect(href).toMatch(/^\/movies\/[0-9a-f-]+$/);
  const [tab] = await Promise.all([
    context.waitForEvent("page"),
    tile.click({ modifiers: [process.platform === "darwin" ? "Meta" : "Control"] }),
  ]);
  // The new tab starts on about:blank; wait for the address it was sent to.
  await tab.waitForURL((u) => u.pathname === href);
  await tab.close();
  await expect(page).toHaveURL(/\/movies$/);

  // A plain click stays in the app, and the tab takes the film's name.
  await tile.click();
  await expect(page).toHaveURL(/\/movies\/[0-9a-f-]+$/);
  await expect(page).toHaveTitle("The Matrix \u2013 Skadi");

  // In select mode a click selects the tile and does not navigate.
  await page.goto("/movies");
  await page.getByRole("button", { name: "Select", exact: true }).click();
  await page.locator(".poster-tile").first().click();
  await expect(page).toHaveURL(/\/movies$/);
  await expect(page.locator(".poster-tile").first()).toHaveAttribute("aria-checked", "true");
});

test("Activity shows its name once, and New is called New", async ({ page }) => {
  await page.goto("/activity");
  await expect(page.getByRole("heading", { name: "Running", exact: true })).toBeVisible();
  await expect(page.locator("#main").getByText("Activity", { exact: true })).toHaveCount(1);
  await expect(page).toHaveTitle("Activity \u2013 Skadi");
  await page.goto("/new");
  await expect(page.getByRole("heading", { name: "New", exact: true })).toBeVisible();
  await expect(page).toHaveTitle("New \u2013 Skadi");
});

// SKADI-T-0819: a wall comes back as you left it. The harness knows one
// film, so the list is 60 copies of it, half of them Horror.
async function givenSixtyFilms(page: Page, request: APIRequestContext) {
  await steps.givenDomainEnabled(request, "movies");
  await steps.givenMovieAdded(request, 603, LIBRARY);
  const one = ((await (await request.get(`${steps.API}/movies`)).json()) as Record<string, unknown>[])[0];
  const films = Array.from({ length: 60 }, (_, i) => ({
    ...one,
    id: `00000000-0000-4000-8000-${String(i).padStart(12, "0")}`,
    title: `Film ${String(i).padStart(2, "0")}`,
    sort_title: `film ${String(i).padStart(2, "0")}`,
    genres: [i % 2 === 0 ? "Horror" : "Comedy"],
  }));
  await page.route(`**${steps.API}/movies`, (r) =>
    r.request().method() === "GET" ? r.fulfill({ json: films }) : r.fallback(),
  );
  await page.route(new RegExp(`${steps.API}/movies/00000000-[0-9a-f-]+$`), (r) => {
    const id = new URL(r.request().url()).pathname.split("/").pop();
    return r.fulfill({ json: films.find((f) => f.id === id) });
  });
}

const scrollY = (page: Page) => page.evaluate(() => Math.round(window.scrollY));

test("Back returns a library to its filter and its scroll position", async ({ page, request }) => {
  await givenSixtyFilms(page, request);
  await page.setViewportSize({ width: 900, height: 500 });
  // Reach the wall inside the app, not by its address: the router draws a
  // page before it writes the address, and the wall must not read the
  // address of the page before (SKADI-T-0821).
  await page.goto("/");
  await steps.sidebarLink(page, "Movies").click();
  await expect(page.locator(".poster-tile")).toHaveCount(60);

  // The genre goes into the address, and replaces the history entry.
  const entries = await page.evaluate(() => history.length);
  await steps.whenPicksGenre(page, "Horror");
  await expect(page).toHaveURL(/\/movies\?genre=Horror$/);
  await expect(page.locator(".poster-tile")).toHaveCount(30);
  await page.getByRole("textbox", { name: /Filter/ }).fill("Film");
  await expect(page).toHaveURL(/genre=Horror&q=Film$/);
  expect(await page.evaluate(() => history.length)).toBe(entries);

  await page.evaluate(() => window.scrollTo(0, 400));
  await expect.poll(() => scrollY(page)).toBe(400);
  await page.waitForTimeout(200); // the scroll listener has saved it

  // Open a film, then the browser's Back.
  await page.locator(".poster-tile").nth(12).click();
  await expect(page).toHaveURL(/\/movies\/00000000-/);
  await page.goBack();
  await expect(page).toHaveURL(/\/movies\?genre=Horror&q=Film$/);
  await expect(page.locator(".poster-tile")).toHaveCount(30);
  await expect(steps.genreChip(page, "Horror")).toBeVisible();
  await expect.poll(() => scrollY(page)).toBe(400);

  // Open a film, then "← Library": back in history, not a new entry.
  await steps.thenPageChangeIsOver(page);
  await page.locator(".poster-tile").nth(12).click();
  await expect(page).toHaveURL(/\/movies\/00000000-/);
  const onDetail = await page.evaluate(() => history.length);
  await page.getByRole("link", { name: "← Library" }).click();
  await expect(page).toHaveURL(/\/movies\?genre=Horror&q=Film$/);
  await expect.poll(() => scrollY(page)).toBe(400);
  expect(await page.evaluate(() => history.length)).toBe(onDetail);
  await page.goForward();
  await expect(page).toHaveURL(/\/movies\/00000000-/);

  // A plain link to the library starts at the top, with no filter.
  await steps.sidebarLink(page, "Movies").click();
  await expect(page).toHaveURL(/\/movies$/);
  await expect(page.locator(".poster-tile")).toHaveCount(60);
  expect(await scrollY(page)).toBe(0);
});

test("a library address opens the same filtered list", async ({ page, request }) => {
  await givenSixtyFilms(page, request);
  await page.goto("/movies?genre=Comedy&q=Film%201&sort=title:desc");
  // Comedy is the odd numbers; "Film 1" keeps 11, 13, 15, 17, 19.
  await expect(page.locator(".poster-tile")).toHaveCount(5);
  await expect(steps.genreChip(page, "Comedy")).toBeVisible();
  await expect(page.getByRole("textbox", { name: /Filter/ })).toHaveValue("Film 1");
  await expect(page.locator(".poster-tile").first()).toHaveAttribute("aria-label", /^Film 19/);
  // A value the wall does not offer is ignored.
  await page.goto("/movies?status=nonsense&sort=nonsense");
  await expect(page.locator(".poster-tile")).toHaveCount(60);
  await expect(page.getByRole("button", { name: /^All/ })).toHaveAttribute("aria-pressed", "true");
});

// SKADI-T-0814: a detail page fits a phone. `main` clips what is wider, so
// the check is on the content, not on the page's scroll width.
async function thenNothingIsWiderThanTheScreen(page: Page, what: string) {
  const wide = await page.evaluate(() => {
    const vw = document.documentElement.clientWidth;
    return Array.from(document.querySelectorAll<HTMLElement>("main *"))
      .filter((el) => {
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.right > vw + 1;
      })
      .map((el) => `${el.tagName.toLowerCase()}.${el.className}`)
      .slice(0, 5);
  });
  expect(wide, `${what}: wider than the screen`).toEqual([]);
}

test("a film page and a book page fit a 412 px screen", async ({ page, request }) => {
  await steps.givenDomainEnabled(request, "movies");
  await steps.givenMovieAdded(request, 603, LIBRARY);
  await page.setViewportSize({ width: 412, height: 915 });
  await page.goto("/movies");
  await steps.whenOpensFirstTile(page, "The Matrix");
  await expect(page.locator(".detail-info .overview").first()).toBeVisible();
  await thenNothingIsWiderThanTheScreen(page, "film page");

  await steps.givenDomainEnabled(request, "audiobooks");
  const profiles = await (await request.get(`${steps.API}/settings/profiles`)).json();
  const add = await request.post(`${steps.API}/books`, {
    data: { asin: "B08G9PRS1K", profile: profiles[0].id, root: LIBRARY, search: false },
  });
  // 409: an earlier spec of this run added the book already.
  expect(add.ok() || add.status() === 409).toBeTruthy();
  await page.goto("/audiobooks");
  await steps.whenOpensFirstTile(page, "Project Hail Mary");
  await thenNothingIsWiderThanTheScreen(page, "book page");
});

test("an indexer card says when it was last tested", async ({ page, request }) => {
  const name = uniq("lasttest");
  await steps.givenTorznabIndexer(request, name);
  await steps.givenHealthChecksRun(request);
  await steps.whenOpens(page, "/indexers");
  const card = page.locator(".provider-card", { hasText: name });
  await expect(card).toContainText(/Last tested .*: failed/);
});

test("an import list is created, synced, edited and deleted; an item is excluded (SKADI-T-0733)", async ({ page }) => {
  const name = uniq("Bond");
  await steps.whenOpens(page, "/importlists");
  await expect(page.getByRole("heading", { name: "Import lists" })).toBeVisible();

  // The form says what is missing before it sends anything.
  await page.getByRole("button", { name: "Add list" }).click();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Give the list a name.")).toBeVisible();
  await page.getByLabel("Name").fill(name);
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("TMDB id is required.")).toBeVisible();
  await page.getByLabel("TMDB id").fill("645");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText(`Saved ${name}.`)).toBeVisible();
  const row = page.locator(".import-list-row", { hasText: name });
  await expect(row).toContainText("Never synced");

  // The harness registers no TMDB provider, so a sync fails and says why, on
  // the row as well as at the top.
  await row.getByRole("button", { name: "Sync now" }).click();
  await expect(row).toContainText("no import-list provider for kind");
  await expect(row).not.toContainText("Validation error");

  // An edit opens with the stored settings, and a Sonarr list asks for its server.
  await row.getByRole("button", { name: "Edit" }).click();
  await expect(page.getByLabel("TMDB id")).toHaveValue("645");
  await page.getByLabel("Provider").selectOption("sonarr");
  await expect(page.getByLabel("Server URL")).toBeVisible();
  await expect(page.getByLabel("API key")).toBeVisible();
  // An IMDb list asks for its list id and says it needs FlareSolverr.
  await page.getByLabel("Provider").selectOption("imdb_list");
  await expect(page.getByLabel("IMDb list id")).toBeVisible();
  await expect(page.getByText("Needs FlareSolverr")).toBeVisible();
  await page.getByRole("button", { name: "Cancel" }).click();

  // An excluded item is listed with its id.
  const title = uniq("The Matrix");
  await page.getByLabel("Id", { exact: true }).fill("603");
  await page.getByLabel("Title (optional)").fill(title);
  await page.getByRole("button", { name: "Exclude" }).click();
  const excl = page.locator(".import-exclusion", { hasText: title });
  await expect(excl).toContainText("tmdb:603");
  await excl.getByRole("button", { name: "Remove" }).click();
  await expect(excl).toHaveCount(0);

  // Delete asks first.
  await row.getByRole("button", { name: "Delete" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Delete" }).click();
  await expect(page.getByText(`Deleted ${name}.`)).toBeVisible();
  await expect(row).toHaveCount(0);
});

test("a movie page excludes the movie from import lists; a member is not offered it (SKADI-T-0733)", async ({ page, request }) => {
  await steps.givenDomainEnabled(request, "movies");
  await steps.givenMovieAdded(request, 603, LIBRARY);
  await steps.whenOpens(page, "/movies");
  await steps.whenOpensFirstTile(page, "The Matrix");
  await steps.whenOpensTab(page, "Manage");
  await page.getByRole("button", { name: "Exclude from lists" }).click();
  await expect(page.getByRole("button", { name: "Excluded from lists" })).toBeDisabled();
  const all = (await (await request.get(`${steps.API}/importlists/exclusions`)).json()) as {
    id: string; id_kind: string; external_id: string; title?: string;
  }[];
  const mine = all.filter((e) => e.id_kind === "tmdb" && e.external_id === "603");
  expect(mine.length, "the exclusion names the movie's TMDB id").toBeGreaterThan(0);
  expect(mine[0].title).toBe("The Matrix");
  for (const e of mine) await request.delete(`${steps.API}/importlists/exclusions/${e.id}`);

  const restore = await steps.givenSignedInAs(request, page, "member");
  try {
    await steps.whenOpens(page, "/movies");
    await steps.whenOpensFirstTile(page, "The Matrix");
    // A member has no Manage tab at all (SKADI-T-0821).
    await expect(page.getByRole("tab", { name: "About" })).toBeVisible();
    await expect(page.getByRole("tab", { name: "Manage" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Exclude from lists" })).toHaveCount(0);
  } finally {
    await restore();
  }
});
