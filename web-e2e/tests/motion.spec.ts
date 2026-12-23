// Page changes show what opened from where (SKADI-T-0826): the router
// changes the page inside a view transition, and the poster of the tile
// that was pressed is the poster of its page.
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

type Change = {
  /** Elements that carry the poster's transition name, before the change and after it. */
  namedBefore: number;
  namedAfter: number;
  /** Right after the router drew the new page: is it a skeleton, and has it a poster? */
  skeleton: boolean;
  poster: boolean;
  path: string;
};

/** Record each view transition the page starts, and the page on each side of it. */
async function recordChanges(page: Page) {
  await page.addInitScript(() => {
    const w = window as unknown as { __changes: unknown[] };
    w.__changes = [];
    const named = () =>
      Array.from(document.querySelectorAll<HTMLElement>("main *")).filter(
        (el) => getComputedStyle(el).viewTransitionName === "detail-poster",
      ).length;
    const orig = document.startViewTransition?.bind(document);
    if (!orig) return;
    document.startViewTransition = ((update: () => void) => {
      const namedBefore = named();
      return orig(() => {
        update();
        // The browser looks at the new page at its next frame. The router's
        // page is in the document by then; look in that frame, before it.
        requestAnimationFrame(() =>
          w.__changes.push({
            namedBefore,
            namedAfter: named(),
            skeleton: !!document.querySelector(".sk-detail"),
            poster: !!document.querySelector(".detail-poster"),
            path: location.pathname,
          }),
        );
      });
    }) as typeof document.startViewTransition;
  });
}
const changes = (page: Page) => page.evaluate(() => (window as unknown as { __changes: Change[] }).__changes);

test("a tile's poster grows into its page, and shrinks back on return", async ({ page }) => {
  await recordChanges(page);
  await page.goto("/movies");
  const tile = page.locator('.poster-tile[aria-label^="Glass Orchard"]');
  await expect(tile).toBeVisible();
  await expect(page.locator(".vt-poster")).toHaveCount(0);

  await tile.click();
  await expect(page.getByRole("heading", { name: "Glass Orchard" })).toBeVisible();
  await steps.thenPageChangeIsOver(page);
  let seen = await changes(page);
  expect(seen).toHaveLength(1);
  // One poster on each side of the change: the tile's, then the page's.
  expect(seen[0].namedBefore).toBe(1);
  expect(seen[0].namedAfter).toBe(1);
  // The page is drawn from the list the wall held: no skeleton, and its
  // poster is there when the transition looks for it.
  expect(seen[0].skeleton).toBe(false);
  expect(seen[0].poster).toBe(true);

  await page.goBack();
  await expect(tile).toBeVisible();
  await steps.thenPageChangeIsOver(page);
  seen = await changes(page);
  expect(seen).toHaveLength(2);
  expect(seen[1].namedBefore).toBe(1);
  expect(seen[1].namedAfter).toBe(1);
  // The poster that carries the name on the wall is the tile that was opened.
  await expect(page.locator(".vt-poster")).toHaveCount(1);
  await expect(tile.locator(".vt-poster")).toHaveCount(1);

  // Another tile takes the name; the first gives it up.
  await page.locator('.poster-tile[aria-label^="Amber Tide"]').click();
  await expect(page.getByRole("heading", { name: "Amber Tide" })).toBeVisible();
  await steps.thenPageChangeIsOver(page);
  seen = await changes(page);
  expect(seen[2].namedBefore).toBe(1);
  expect(seen[2].namedAfter).toBe(1);
});

test("a filter does not start a page change; a change of page does", async ({ page }) => {
  await recordChanges(page);
  await page.goto("/movies");
  await expect(page.locator(".poster-tile").first()).toBeVisible();
  await page.getByRole("textbox", { name: /Filter/ }).fill("harbour");
  await expect(page).toHaveURL(/q=harbour/);
  await steps.whenPicksGenre(page, "Action");
  await expect(page).toHaveURL(/genre=Action/);
  expect(await changes(page)).toHaveLength(0);
  await steps.sidebarLink(page, "TV").click();
  await expect(page).toHaveURL(/\/tv$/);
  expect(await changes(page)).toHaveLength(1);
});

test("with reduced motion set, a page changes with no animation", async ({ page }) => {
  const animating = () =>
    page.evaluate(
      () => document.getAnimations().filter((a) => (a.effect as KeyframeEffect | null)?.pseudoElement?.startsWith("::view-transition")).length,
    );
  await page.goto("/movies");
  const tile = page.locator('.poster-tile[aria-label^="Glass Orchard"]');
  await tile.click();
  // With motion allowed, the change animates.
  await expect.poll(animating, { intervals: [10, 10, 20, 20, 40] }).toBeGreaterThan(0);
  await expect(page.getByRole("heading", { name: "Glass Orchard" })).toBeVisible();

  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.goto("/movies");
  await expect(tile).toBeVisible();
  const during: number[] = [];
  await tile.click();
  for (let i = 0; i < 8; i++) {
    during.push(await animating());
    await page.waitForTimeout(20);
  }
  await expect(page.getByRole("heading", { name: "Glass Orchard" })).toBeVisible();
  expect(Math.max(...during), `animations seen: ${during}`).toBe(0);
});

test("a browser with no view transitions changes pages as before", async ({ page }) => {
  await page.addInitScript(() => {
    // @ts-expect-error: take the API away, as an older browser.
    delete Document.prototype.startViewTransition;
  });
  await page.goto("/movies");
  expect(await page.evaluate(() => "startViewTransition" in document)).toBe(false);
  await page.locator('.poster-tile[aria-label^="Glass Orchard"]').click();
  await expect(page.getByRole("heading", { name: "Glass Orchard" })).toBeVisible();
  await page.goBack();
  await expect(page.locator('.poster-tile[aria-label^="Glass Orchard"]')).toBeVisible();
});

test("a detail page opened by its address shows its own shape while it loads", async ({ page, request }) => {
  const films = (await (await request.get(`${steps.API}/movies`)).json()) as { id: string; title: string }[];
  const film = films.find((f) => f.title === "Glass Orchard")!;
  const one = `**${steps.API}/movies/${film.id}`;
  await page.route(one, async (r) => {
    await new Promise((done) => setTimeout(done, 1500));
    await r.fallback();
  });
  await page.goto(`/movies/${film.id}`);
  await expect(page.locator(".sk-detail")).toBeVisible();
  await expect(page.getByRole("status", { name: "Loading" })).toBeVisible();
  // Where the poster will be, the skeleton has a block of the same size.
  const before = (await page.locator(".sk-detail .detail-poster").boundingBox())!;
  await expect(page.getByRole("heading", { name: "Glass Orchard" })).toBeVisible();
  await expect(page.locator(".sk-detail")).toHaveCount(0);
  const after = (await page.locator(".detail-poster").boundingBox())!;
  expect(Math.abs(after.width - before.width)).toBeLessThanOrEqual(2);
  expect(Math.abs(after.x - before.x)).toBeLessThanOrEqual(2);
});
