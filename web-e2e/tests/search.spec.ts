// One search for the whole library, in the top bar (SKADI-T-0823).
import { test, expect, Page } from "@playwright/test";
import * as path from "path";
import * as steps from "./steps";

const WORKDIR = process.env.SKADI_E2E_WORKDIR || path.resolve(__dirname, "..", ".tmp-e2e");
const LIBRARY = path.join(WORKDIR, "library");

test.beforeAll(async ({ request }) => {
  await steps.givenLibrary(request, LIBRARY);
  // The Matrix is the catalog's answer to a search with no match; for these
  // tests it is not in the library.
  type Row = { id: string; title: string };
  for (const m of (await (await request.get(`${steps.API}/movies`)).json()) as Row[]) {
    if (m.title === "The Matrix") await request.delete(`${steps.API}/movies/${m.id}`);
  }
});
// The specs share one harness: leave it as the other specs expect it.
test.afterAll(async ({ request }) => {
  await steps.givenNoLibrary(request);
});

const field = (page: Page) => page.getByRole("combobox", { name: "Search the library" });
const hits = (page: Page) => page.getByRole("listbox", { name: "Results" }).getByRole("option");
const titles = async (page: Page) => hits(page).locator(".gsearch-title").allTextContents();

test("the search is on every page and finds films, shows and books in one list", async ({ page }) => {
  for (const p of ["/", "/movies", "/activity", "/indexers", "/preferences"]) {
    await page.goto(p);
    await expect(field(page)).toBeVisible();
  }
  await page.goto("/activity");
  await field(page).fill("ash");
  await expect(hits(page).filter({ hasText: "Ashfall" })).toContainText("TV");
  // A book answers to its author and to its series.
  await field(page).fill("ellison");
  await expect(hits(page).first()).toContainText("Book");
  await expect(hits(page).filter({ hasText: "The Reed Cutter" })).toBeVisible();
  await field(page).fill("lantern");
  await expect(hits(page).filter({ hasText: "Arrivals Board" })).toBeVisible();
  // Titles on disk come first: of the Harbour films, the catalog marks every
  // third as owned.
  await field(page).fill("harbour");
  await expect(hits(page).first()).toBeVisible();
  const states = await hits(page).locator(".gsearch-state").allTextContents();
  const firstWanted = states.indexOf("Wanted");
  const lastOwned = states.lastIndexOf("In the library");
  expect(states.length).toBeGreaterThanOrEqual(4);
  if (firstWanted >= 0 && lastOwned >= 0) expect(lastOwned).toBeLessThan(firstWanted);
});

test("the keys: slash and Ctrl K focus it, arrows move, Enter opens, Esc empties", async ({ page }) => {
  await page.goto("/movies");
  await expect(page.locator(".poster-tile").first()).toBeVisible();
  await page.locator("main").focus();
  await page.keyboard.press("/");
  await expect(field(page)).toBeFocused();
  await page.keyboard.type("amber");
  await expect(hits(page).first()).toContainText("Amber Tide");
  await expect(hits(page).first()).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/movies\/[0-9a-f-]+$/);
  await expect(page.getByRole("heading", { name: "Amber Tide" })).toBeVisible();
  await expect(field(page)).toHaveValue("");

  // Ctrl K, from inside another text field.
  await page.goto("/movies");
  await page.getByRole("textbox", { name: /Filter/ }).click();
  await page.keyboard.press("Control+k");
  await expect(field(page)).toBeFocused();
  await page.keyboard.type("harbour lights");
  await expect(hits(page)).toHaveCount(3);
  const list = await titles(page);
  await page.keyboard.press("ArrowDown");
  await expect(hits(page).nth(1)).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("Enter");
  await expect(page.getByRole("heading", { name: list[1], exact: true })).toBeVisible();

  await field(page).fill("zinc");
  await expect(hits(page).first()).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(field(page)).toHaveValue("");
  await expect(page.getByRole("listbox", { name: "Results" })).toBeHidden();
});

test("for a role that may add, what the catalog has follows, and leads to Add", async ({ page }) => {
  await page.goto("/");
  await field(page).fill("matr");
  const add = hits(page).filter({ hasText: "The Matrix" });
  await expect(add).toBeVisible({ timeout: 10_000 });
  await expect(add.locator(".gsearch-state")).toHaveText("Add");
  await expect(page.locator(".gsearch-sep")).toHaveText("Not in the library");
  await add.click();
  await expect(page).toHaveURL(/\/add\?kind=movie&q=The%20Matrix$/);
  await expect(page.getByRole("textbox", { name: "Search" })).toHaveValue("The Matrix");
  await expect(page.getByRole("button", { name: /^Add The Matrix/ })).toBeVisible({ timeout: 20_000 });
  // "Add media" is an icon in the bar now.
  const addMedia = page.locator(".cl-appshell__header").getByRole("button", { name: "Add media" });
  await expect(addMedia).toHaveText("+");
});

test("a member finds the library and is offered nothing to add", async ({ page, request }) => {
  const restore = await steps.givenSignedInAs(request, page, "member");
  try {
    const denied: string[] = [];
    page.on("response", (r) => {
      if (r.url().includes(`${steps.API}/`) && (r.status() === 401 || r.status() === 403)) {
        denied.push(`${r.status()} ${r.request().method()} ${r.url()}`);
      }
    });
    await page.goto("/");
    await field(page).fill("amber");
    await expect(hits(page).first()).toContainText("Amber Tide");
    await field(page).fill("matr");
    await page.waitForTimeout(1200); // past the pause after which the catalog is asked
    await expect(hits(page)).toHaveCount(0);
    await expect(page.locator(".gsearch-none")).toHaveText("Nothing in the library matches.");
    await expect(page.locator(".cl-appshell__header").getByRole("button", { name: "Add media" })).toHaveCount(0);
    expect(denied, "the search asked for nothing a member may not have").toEqual([]);
  } finally {
    await restore();
  }
});

test("on a phone the search is in the bar, with no drawer to open", async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 740 });
  await page.goto("/movies");
  await expect(field(page)).toBeVisible();
  await expect(field(page)).toBeInViewport();
  await field(page).fill("amber");
  await expect(hits(page).first()).toBeInViewport();
  const box = (await page.getByRole("listbox", { name: "Results" }).boundingBox())!;
  expect(box.x).toBeGreaterThanOrEqual(0);
  expect(box.x + box.width).toBeLessThanOrEqual(375);
  expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0);
});
