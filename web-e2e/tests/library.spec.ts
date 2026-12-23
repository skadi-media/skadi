// The harness's seeded library (SKADI-T-0829): the three walls show the
// catalog's films, shows and audiobooks, with owned and wanted items, and a
// detail page opens for each kind.
import { test, expect } from "@playwright/test";
import * as path from "path";
import * as steps from "./steps";

const WORKDIR = process.env.SKADI_E2E_WORKDIR || path.resolve(__dirname, "..", ".tmp-e2e");
const LIBRARY = path.join(WORKDIR, "library");

// The specs share one harness: leave it as the other specs expect it.
test.afterAll(async ({ request }) => {
  await steps.givenNoLibrary(request);
});

test("the seeded library fills the three walls", async ({ page, request }) => {
  test.setTimeout(120_000);
  const lib = await steps.givenLibrary(request, LIBRARY);
  expect(lib.movies).toBeGreaterThanOrEqual(30);
  expect(lib.series).toBeGreaterThanOrEqual(8);
  expect(lib.books).toBeGreaterThanOrEqual(20);
  // A second call adds nothing.
  await steps.givenLibrary(request, LIBRARY);

  // Films. Other specs of the run can add The Matrix, so "at least".
  await page.goto("/movies");
  await expect(page.locator(".poster-tile").nth(lib.movies - 1)).toBeVisible();
  await expect(page.locator('.poster-tile[aria-label^="Amber Tide"]')).toBeVisible();
  await page.getByRole("button", { name: "Genre", exact: true }).click();
  await expect(page.getByRole("menuitem", { name: /^Horror/ })).toBeVisible();
  await page.keyboard.press("Escape");
  // The harness draws the posters itself.
  const poster = page.locator('.poster-tile[aria-label^="Amber Tide"] img');
  await expect(poster).toBeVisible();
  await expect.poll(() => poster.evaluate((i: HTMLImageElement) => i.naturalWidth)).toBeGreaterThan(0);
  // Owned and wanted.
  // Owned and wanted: the first catalog film is owned, the second is not.
  // (An earlier spec may have left The Matrix owned, so no exact count.)
  expect(lib.ownedMovies).toBeGreaterThanOrEqual(10);
  await page.getByRole("button", { name: /^Owned/ }).click();
  await expect(page.locator('.poster-tile[aria-label^="Amber Tide"]')).toBeVisible();
  await expect(page.locator('.poster-tile[aria-label^="Borrowed Light"]')).toHaveCount(0);
  await page.getByRole("button", { name: /^Wanted/ }).click();
  await expect(page.locator('.poster-tile[aria-label^="Borrowed Light"]')).toBeVisible();
  await expect(page.locator('.poster-tile[aria-label^="Amber Tide"]')).toHaveCount(0);

  // Shows.
  await page.goto("/tv");
  await expect(page.locator(".poster-tile")).toHaveCount(lib.series);
  await page.getByRole("button", { name: /^Complete/ }).click();
  await expect(page.locator(".poster-tile")).toHaveCount(lib.ownedSeries);
  await page.locator('.poster-tile[aria-label^="Ashfall"]').click();
  await expect(page.getByRole("heading", { name: /Ashfall/ }).first()).toBeVisible();
  await expect(page.getByText("Season 3")).toBeVisible();
  await expect(page.getByText("Specials")).toBeVisible();

  // Audiobooks, and their authors and series.
  await page.goto("/audiobooks");
  await expect(page.locator(".poster-tile").nth(lib.books - 1)).toBeVisible();
  await expect(page.locator('.poster-tile[aria-label^="The Reed Cutter"]')).toBeVisible();
  await page.locator('.poster-tile[aria-label^="The Reed Cutter"]').click();
  await expect(page.getByRole("heading", { name: /The Reed Cutter/ }).first()).toBeVisible();
  await expect(page.getByText("Mara Ellison").first()).toBeVisible();
});

test("the catalog answers the Add search by title", async ({ page, request }) => {
  await steps.givenDomainEnabled(request, "movies");
  await page.goto("/add");
  await page.getByRole("textbox", { name: "Search" }).fill("Harbour Lights");
  await page.keyboard.press("Enter");
  await expect(page.locator(".add-row")).toHaveCount(3, { timeout: 20_000 });
  // No match still finds The Matrix, as the older specs expect.
  await page.getByRole("textbox", { name: "Search" }).fill("zzzz");
  await page.keyboard.press("Enter");
  await expect(page.locator(".add-row")).toHaveCount(1, { timeout: 20_000 });
  await expect(page.locator(".add-row")).toContainText("The Matrix");
});

test("removing the library leaves the harness as the older specs expect it", async ({ page, request }) => {
  await steps.givenLibrary(request, LIBRARY);
  await steps.givenNoLibrary(request);
  const left = (await (await request.get(`${steps.API}/movies`)).json()) as { title: string }[];
  expect(left.filter((m) => m.title !== "The Matrix")).toEqual([]);
  expect(await (await request.get(`${steps.API}/series`)).json()).toEqual([]);
  await page.goto("/");
  await steps.thenSidebarLink(page, "TV", false);
});

// SKADI-T-0820: one toolbar row, the same on each wall, that stays in view.
test.describe("the library toolbar", () => {
  test.beforeAll(async ({ request }) => {
    await steps.givenLibrary(request, LIBRARY);
  });

  /** The toolbar's controls, left to right, by what each one is. */
  const controls = (page: import("@playwright/test").Page) =>
    page.evaluate(() => {
      const row = document.querySelector(".lib-toolbar-row")!;
      const kind = (el: Element) =>
        el.matches(".filter-chips:not(.org-chips)") ? "status"
        : el.matches(".lib-genre") ? "genre"
        : el.matches(".org-chips") ? "organize"
        : el.matches(".lib-sort") ? "sort"
        : el.matches(".lib-filter") ? "filter"
        : el.matches(".bulk-toggle") ? "select"
        : null;
      return Array.from(row.querySelectorAll(".filter-chips, .lib-genre, .lib-sort, .lib-filter, .bulk-toggle"))
        .filter((el) => (el as HTMLElement).offsetParent !== null)
        .sort((a, b) => a.getBoundingClientRect().left - b.getBoundingClientRect().left)
        .map(kind);
    });

  test("has the same order on Movies, TV and Audiobooks, in one row", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    for (const [path, expected] of [
      ["/movies", ["status", "genre", "sort", "filter", "select"]],
      ["/tv", ["status", "genre", "sort", "filter", "select"]],
      // Audiobooks carry no genres; "Organize by" takes that place.
      ["/audiobooks", ["status", "organize", "sort", "filter", "select"]],
    ] as const) {
      await page.goto(path);
      await expect(page.locator(".poster-tile").first()).toBeVisible();
      expect(await controls(page), path).toEqual(expected);
      // One row: every control is at the same height.
      const tops = await page.evaluate(() =>
        Array.from(document.querySelectorAll(".lib-toolbar-row .filter-chips, .lib-toolbar-row .lib-sort, .lib-toolbar-row .lib-filter"))
          .filter((el) => (el as HTMLElement).offsetParent !== null)
          .map((el) => { const r = el.getBoundingClientRect(); return Math.round(r.top + r.height / 2); }),
      );
      expect(Math.max(...tops) - Math.min(...tops), `${path}: one row`).toBeLessThanOrEqual(6);
    }
  });

  test("a genre is one chip that removes it", async ({ page }) => {
    await page.goto("/movies");
    await expect(page.locator(".poster-tile").first()).toBeVisible();
    const all = await page.locator(".poster-tile").count();
    await steps.whenPicksGenre(page, "Horror");
    await expect(page.locator(".lib-genre-chip")).toHaveCount(1);
    await expect.poll(() => page.locator(".poster-tile").count()).toBeLessThan(all);
    await steps.genreChip(page, "Horror").click();
    await expect(page.locator(".lib-genre-chip")).toHaveCount(0);
    await expect(page.locator(".poster-tile")).toHaveCount(all);
    await expect(page).toHaveURL(/\/movies$/);
  });

  test("stays under the header while the wall scrolls", async ({ page }) => {
    await page.setViewportSize({ width: 1000, height: 500 });
    await page.goto("/movies");
    await expect(page.locator(".poster-tile").nth(30)).toBeAttached();
    await page.evaluate(() => window.scrollTo(0, 900));
    await expect.poll(() => page.evaluate(() => window.scrollY)).toBe(900);
    const { bar, header } = await page.evaluate(() => ({
      bar: document.querySelector(".lib-toolbar")!.getBoundingClientRect().top,
      header: document.querySelector(".cl-appshell__header")!.getBoundingClientRect().bottom,
    }));
    expect(Math.abs(bar - header)).toBeLessThanOrEqual(12);
    await expect(page.getByRole("textbox", { name: /Filter/ })).toBeInViewport();
  });

  test("leaves the top third of a phone screen to the posters", async ({ page }) => {
    await page.setViewportSize({ width: 412, height: 915 });
    for (const path of ["/movies", "/tv", "/audiobooks"]) {
      await page.goto(path);
      const first = page.locator(".poster-tile").first();
      await expect(first).toBeVisible();
      const top = (await first.boundingBox())!.y;
      expect(top, `${path}: the first poster starts at ${top}px`).toBeLessThan(915 / 3);
      // And nothing runs past the screen.
      const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
      expect(wide, `${path}: sideways scroll`).toBeLessThanOrEqual(0);
      // The Genre menu is on the screen without a sideways scroll of the strip.
      if (path !== "/audiobooks") {
        await expect(page.getByRole("button", { name: "Genre", exact: true })).toBeInViewport();
      }
    }
  });

  test("Select is in the row and opens the selection bar", async ({ page }) => {
    await page.goto("/movies");
    await expect(page.locator(".poster-tile").first()).toBeVisible();
    await expect(page.locator(".lib-toolbar-bulk")).toBeHidden();
    await page.locator(".lib-toolbar-row").getByRole("button", { name: "Select", exact: true }).click();
    await expect(page.locator(".lib-toolbar-bulk .bulk-count")).toHaveText("0 selected");
    await page.getByRole("button", { name: "Done" }).click();
    await expect(page.locator(".lib-toolbar-row").getByRole("button", { name: "Select", exact: true })).toBeVisible();
  });
});
