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
  await expect(page.getByRole("button", { name: /^Horror/ })).toBeVisible();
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
