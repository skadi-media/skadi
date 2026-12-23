// The detail page (SKADI-T-0821): the title, one line of facts, one primary
// action, then tabs. Server controls are under Manage, for a role that has it.
import { test, expect, Page } from "@playwright/test";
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

async function openTile(page: Page, wall: string, title: string) {
  await page.goto(wall);
  await page.locator(`.poster-tile[aria-label^="${title}"]`).click();
  await expect(page.getByRole("heading", { name: title }).first()).toBeVisible();
}

const primary = (page: Page) => page.locator(".detail-actions .detail-primary");

test("a film on disk leads with Play, and its facts are one line", async ({ page }) => {
  await openTile(page, "/movies", "Amber Tide");
  await expect(primary(page)).toHaveText("▶ Play");
  await expect(primary(page)).toHaveAttribute("href", /^\/watch\/movie\//);
  await expect(page.locator(".detail-meta")).toHaveText("1974 · PG · 1 h 52 min · Drama");
  // One primary action; no server control in view.
  await expect(primary(page)).toHaveCount(1);
  for (const name of ["Unmonitor", "Delete", "Search releases", "Acquire"]) {
    await expect(page.getByRole("button", { name, exact: true })).toBeHidden();
  }
  // The backdrop shows at full strength.
  const hero = page.locator(".detail-hero");
  await expect(hero).toBeVisible();
  expect(await hero.evaluate((el) => getComputedStyle(el).opacity)).toBe("1");
});

test("the tabs hold the rest, and the tab is in the address", async ({ page }) => {
  await openTile(page, "/movies", "Amber Tide");
  await expect(page.getByRole("tab")).toHaveText(["About", "Files", "History", "Manage"]);
  await expect(page.locator(".detail-panel:visible .overview")).toContainText("Amber Tide");

  await steps.whenOpensTab(page, "Files");
  await expect(page.locator(".detail-panel:visible")).toContainText("cutoff");
  await expect(page.locator(".detail-panel:visible").getByRole("link", { name: /Watch/ })).toBeVisible();

  await steps.whenOpensTab(page, "Manage");
  await expect(page).toHaveURL(/\?tab=manage$/);
  const manage = page.locator(".detail-panel:visible");
  for (const name of ["Unmonitor", "Delete", "Exclude from lists", "Search releases"]) {
    await expect(manage.getByRole("button", { name, exact: true })).toBeVisible();
  }
  // A link to the tab opens it.
  await page.reload();
  await expect(page.getByRole("tab", { name: "Manage" })).toHaveAttribute("aria-selected", "true");
  await expect(page.getByRole("button", { name: "Search releases" })).toBeVisible();
  // The tab did not add history entries: Back leaves the film.
  await steps.whenOpensTab(page, "About");
  await expect(page).not.toHaveURL(/tab=/);
});

test("a film that is not on disk leads with Get it", async ({ page }) => {
  await openTile(page, "/movies", "Borrowed Light");
  await expect(primary(page)).toHaveText("Get it");
  await expect(page.locator(".detail-actions a")).toHaveCount(0);
});

test("Play says where it resumes", async ({ page }) => {
  await openTile(page, "/movies", "Amber Tide");
  const href = (await primary(page).getAttribute("href"))!;
  const [, , , movie, edition] = href.split("/");
  await page.evaluate(([m, e]) => localStorage.setItem(`skadi.watch.movie:${m}:${e}`, "2470.0"), [movie, edition]);
  await page.reload();
  await expect(primary(page)).toHaveText("▶ Resume at 41:10");
});

test("a series leads with its first episode on disk, and lists its seasons", async ({ page }) => {
  await openTile(page, "/tv", "Ashfall");
  await expect(primary(page)).toHaveText("▶ Play S01E01");
  await expect(primary(page)).toHaveAttribute("href", /^\/watch\/tv\//);
  await expect(page.getByRole("tab")).toHaveText(["About", "Manage"]);
  await expect(page.locator(".detail-panel:visible")).toContainText("Season 1");
  await steps.whenOpensTab(page, "Manage");
  await expect(page.locator(".detail-panel:visible").getByRole("button", { name: /^(Monitor|Unmonitor) series$/ })).toBeVisible();
  // A show with nothing on disk says so.
  await openTile(page, "/tv", "Brightwater");
  await expect(page.locator(".detail-state")).toHaveText("No episode on disk yet.");
});

test("a book leads with Listen", async ({ page }) => {
  await openTile(page, "/audiobooks", "The Reed Cutter");
  await expect(primary(page)).toHaveText("▶ Listen");
  await expect(primary(page)).toHaveAttribute("href", /^\/listen\//);
  await expect(page.locator(".detail-meta")).toContainText("Mara Ellison");
  await expect(page.getByRole("tab")).toHaveText(["About", "Files", "History", "Manage"]);
});

test("a member has no Manage tab, and a link to it lands on About", async ({ page, request }) => {
  const restore = await steps.givenSignedInAs(request, page, "member");
  try {
    for (const [wall, title] of [["/movies", "Amber Tide"], ["/tv", "Ashfall"], ["/audiobooks", "The Reed Cutter"]]) {
      await openTile(page, wall, title);
      await expect(page.getByRole("tab", { name: "About" })).toBeVisible();
      await expect(page.getByRole("tab", { name: "Manage" })).toHaveCount(0);
      await expect(primary(page)).toBeVisible();
    }
    await openTile(page, "/movies", "Amber Tide");
    await page.goto(page.url() + "?tab=manage");
    await expect(page.getByRole("tab", { name: "About" })).toHaveAttribute("aria-selected", "true");
    await expect(page.locator(".detail-panel:visible .overview")).toBeVisible();
    await expect(page).not.toHaveURL(/tab=/);
    // Nothing to get for a member: no button, a plain line.
    await openTile(page, "/movies", "Borrowed Light");
    await expect(primary(page)).toHaveCount(0);
    await expect(page.locator(".detail-state")).toHaveText("Not in the library yet.");
  } finally {
    await restore();
  }
});

test("the three pages fit a 412 px screen", async ({ page }) => {
  await page.setViewportSize({ width: 412, height: 915 });
  for (const [wall, title] of [["/movies", "Amber Tide"], ["/tv", "Ashfall"], ["/audiobooks", "The Reed Cutter"]]) {
    await openTile(page, wall, title);
    for (const tab of await page.getByRole("tab").allTextContents()) {
      await steps.whenOpensTab(page, tab);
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
      expect(wide, `${title}, ${tab}: wider than the screen`).toEqual([]);
    }
  }
});
