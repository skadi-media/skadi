// Given/When/Then helpers backing crates/skadi-web/tests/features/C31-web-ui/*.feature
// (SKADI-I-0057 pass P6). Each helper is one Gherkin step; the spec file
// (c31-web-ui.spec.ts) composes them scenario by scenario so the feature text
// stays the executable spec. Runs against the mock-provider harness started by
// playwright.config.ts (`angreal test e2e-web`).
import { expect, type APIRequestContext, type Page, type Request } from "@playwright/test";

export const API = "/api/v1";

// ---------------------------------------------------------------- Given ----

/** Given the harness daemon with the <domain> domain enabled */
export async function givenDomainEnabled(request: APIRequestContext, domain: string) {
  const r = await request.put(`${API}/domains/${domain}`, { data: { enabled: true } });
  expect(r.ok(), `enable ${domain}: ${r.status()}`).toBeTruthy();
}

/** Given a stored torznab indexer <name> (pointing at a closed port) with an api key */
export async function givenTorznabIndexer(request: APIRequestContext, name: string) {
  const r = await request.post(`${API}/settings/indexers`, {
    data: {
      kind: "torznab",
      name,
      base_url: "http://127.0.0.1:1",
      categories: [2000],
      api_key: "k",
    },
  });
  expect(r.ok(), `create indexer ${name}: ${r.status()}`).toBeTruthy();
  return (await r.json()).id as string;
}

/** One download row the harness seeds (SKADI-T-0713). */
export type SeedRow = {
  name: string;
  state: "queued" | "downloading" | "stalled" | "error" | "seeding" | "set_aside" | "gave_up";
  /** The Newznab category, which names the media queue (2000, 5000, 3030). */
  category?: string;
  target?: [string, string];
  import_failed?: string;
  run?: boolean;
};

/** Given download rows in these states. The harness's downloader is a mock
 * that writes no rows, so its harness-only `POST /e2e/downloads` writes them
 * to the store the Downloads page reads. Returns the row ids, in order given. */
export async function givenDownloads(request: APIRequestContext, rows: SeedRow[]) {
  const r = await request.post(`${API}/e2e/downloads`, { data: { rows } });
  expect(r.ok(), `seed downloads: ${r.status()}`).toBeTruthy();
  return (await r.json()) as string[];
}

/** Given these files sit in the library with no item (SKADI-T-0794). Paths
 * are under `library.root`; the harness writes each file and records it as
 * the storage pass would. Answers the absolute paths. */
export async function givenFilesWithNoItem(request: APIRequestContext, paths: string[]) {
  const r = await request.post(`${API}/e2e/orphans`, { data: paths.map((path) => ({ path })) });
  expect(r.ok(), `seed orphans: ${r.status()}`).toBeTruthy();
  return (await r.json()) as string[];
}

/** One acquisition history row for `POST /e2e/history` (SKADI-T-0745). */
export type HistorySeed = {
  kind: "movie" | "episode" | "audiobook";
  acquirable_ref: string;
  label: string;
  upgrade?: boolean;
  minutes_ago?: number;
};

/** Given these imports landed. The harness's mock downloader never completes
 * an import, so its harness-only `POST /e2e/history` writes the rows the
 * domain sinks would. */
export async function givenImports(request: APIRequestContext, rows: HistorySeed[]) {
  const r = await request.post(`${API}/e2e/history`, { data: rows });
  expect(r.ok(), `seed history: ${r.status()}`).toBeTruthy();
}

/** Given the harness's health checks have run once (SKADI-T-0722).
 *
 * The checks run on a schedule and the page reads their cache (SKADI-T-0679),
 * so a fresh daemon shows every check as "not checked yet" until the first
 * run. A spec that reads a check's status runs them first. */
export async function givenHealthChecksRun(request: APIRequestContext) {
  const r = await request.post(`${API}/health/checks/run`);
  expect(r.ok(), `run health checks: ${r.status()}`).toBeTruthy();
}

/** Given the movie <title> (tmdb <id>) is added, fresh, without an automatic search.
 *
 * The specs share one harness daemon, so an earlier spec may have added the
 * same film (the second add was a 409, SKADI-T-0722) or grabbed and imported
 * it. Any copy is deleted with its files first, and the library root is set to
 * `rootFolder`, so this step does not depend on which spec ran before it. */
export async function givenMovieAdded(
  request: APIRequestContext,
  tmdbId: number,
  rootFolder: string,
) {
  const root = await request.put(`${API}/config/library.root`, { data: { value: rootFolder } });
  expect(root.ok(), `set library.root: ${root.status()}`).toBeTruthy();
  const listed = await request.get(`${API}/movies`);
  for (const m of (await listed.json()) as { id: string; external_ids?: { tmdb?: number } }[]) {
    if (m.external_ids?.tmdb === tmdbId) {
      const del = await request.delete(`${API}/movies/${m.id}?delete_files=true`);
      expect(del.ok(), `delete the earlier copy: ${del.status()}`).toBeTruthy();
    }
  }
  const profile = await request.post(`${API}/settings/profiles`, {
    data: { name: "e2e", cutoff: "Bluray-1080p" },
  });
  expect(profile.ok()).toBeTruthy();
  const profileId = (await profile.json()).id as string;
  const r = await request.post(`${API}/movies`, {
    data: { tmdb_id: tmdbId, profile: profileId, root_folder: rootFolder, search: false },
  });
  expect(r.ok(), `add movie: ${r.status()}`).toBeTruthy();
}

/**
 * Given the harness asks for sign-in, and a household member with <role> is
 * signed in on this browser (SKADI-T-0723).
 *
 * The harness runs in open mode, where every caller is the admin. This sets
 * `api_token` (the harness applies it within a moment, as the daemon does),
 * makes the member with the admin token, and puts the member's own token where
 * the UI keeps it. The returned function puts the harness back in open mode:
 * call it in a `finally`, or every later test meets a 401.
 */
export async function givenSignedInAs(
  request: APIRequestContext,
  page: Page,
  role: "member" | "contributor" | "kid",
): Promise<() => Promise<void>> {
  return (await signInAs(request, page, role)).restore;
}

/** `givenSignedInAs`, and the admin token it set, for a spec that needs to
 * call the API as the admin while the member is signed in (SKADI-T-0639). */
export async function signInAs(
  request: APIRequestContext,
  page: Page,
  role: "member" | "contributor" | "kid",
): Promise<{ restore: () => Promise<void>; admin: string }> {
  const admin = `e2e-admin-${Date.now()}`;
  const auth = { Authorization: `Bearer ${admin}` };
  const set = await request.put(`${API}/config/api_token`, { data: { value: admin } });
  expect(set.ok(), `set api_token: ${set.status()}`).toBeTruthy();
  const restore = async () => {
    await request.delete(`${API}/config/api_token`, { headers: auth });
    await expect
      .poll(async () => (await request.get(`${API}/me`)).status(), { timeout: 10_000 })
      .toBe(200);
  };
  try {
    await expect
      .poll(async () => (await request.get(`${API}/me`)).status(), { timeout: 10_000 })
      .toBe(401);
    const made = await request.post(`${API}/members`, {
      headers: auth,
      data: { name: `Robin ${role} ${Date.now()}`, role },
    });
    expect(made.ok(), `create ${role}: ${made.status()}`).toBeTruthy();
    const token = (await made.json()).token as string;
    const me = await request.get(`${API}/me`, { headers: { Authorization: `Bearer ${token}` } });
    expect((await me.json()).role).toBe(role);
    await page.goto("/");
    await page.evaluate((t) => localStorage.setItem("skadi.token", t), token);
  } catch (e) {
    await restore();
    throw e;
  }
  return { restore, admin };
}

// ----------------------------------------------------------------- When ----

/** When the operator opens <path> — also records every API request the page makes. */
export async function whenOpens(page: Page, path: string): Promise<Request[]> {
  const seen: Request[] = [];
  page.on("request", (req) => {
    if (req.url().includes(`${API}/`)) seen.push(req);
  });
  await page.goto(path);
  await expect(page.locator(".nav")).toBeVisible();
  return seen;
}

/** When the operator clicks <label> (a button) */
export async function whenClicks(page: Page, label: string | RegExp) {
  await page.getByRole("button", { name: label }).first().click();
}

/** When the person opens their own preferences from the account menu in the
 * top bar (SKADI-T-0723; a menu since SKADI-T-0822) */
export async function whenOpensSettingsByGear(page: Page) {
  await gear(page).click();
  await page.getByRole("menuitem", { name: "Preferences" }).click();
  await expect(page).toHaveURL(/\/preferences$/);
  await expect(page.getByRole("heading", { name: "Appearance" })).toBeVisible();
}

/** When the person picks the theme <label> on their own settings page (SKADI-T-0720) */
export async function whenPicksTheme(page: Page, label: string) {
  await themeToggle(page).getByRole("button", { name: label, exact: true }).click();
}

// ----------------------------------------------------------------- Then ----

/** Then the sidebar shows a link <name> */
export async function thenSidebarLink(page: Page, name: string, visible = true) {
  const link = sidebarLink(page, name);
  if (visible) await expect(link).toBeVisible();
  else await expect(link).toHaveCount(0);
}

/** The sidebar link <name>. A library link carries its item count ("Movies 3"),
 * so the accessible name is the label and an optional number (SKADI-T-0722). */
export function sidebarLink(page: Page, name: string) {
  const label = name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  return page.locator(".nav").getByRole("link", { name: new RegExp(`^${label}\\s*\\d*$`) });
}

/** When the person opens the first library tile: its detail page, which
 * replaced the drawer. */
export async function whenOpensFirstTile(page: Page, title: string) {
  await expect(page.locator(".poster-tile").first()).toBeVisible();
  await page.locator(".poster-tile").first().click();
  await expect(page.getByRole("heading", { name: title }).first()).toBeVisible();
}

/** When the person searches releases on a detail page and grabs the first
 * result whose title contains <release>. */
export async function whenGrabsFirstRelease(page: Page, release: string) {
  await whenOpensTab(page, "Manage");
  await page.getByRole("button", { name: /Search releases/ }).click();
  const row = page.locator(".releases-table tbody tr").first();
  await expect(row.locator(".release-title")).toContainText(release);
  await row.getByRole("button", { name: /^Grab / }).click();
  await expect(page.locator(".releases-note")).toContainText(/grab started/i);
}

/** Then every request the page made to /api/v1/ carried an Authorization header */
export function thenAllRequestsAuthed(seen: Request[]) {
  expect(seen.length, "the page made at least one API call").toBeGreaterThan(0);
  for (const req of seen) {
    const auth = req.headers()["authorization"];
    expect(auth, `${req.method()} ${req.url()} had no Authorization header`).toMatch(/^Bearer /);
  }
}

/** Then a health badge named <name> shows status <status> */
export async function thenHealthBadge(page: Page, name: string, status: "ok" | "warn" | "fail") {
  const chip = page.locator(".health-chip", { has: page.locator(".health-chip-name", { hasText: name }) });
  await expect(chip.first()).toBeVisible();
  await expect(chip.first().locator(".health-dot")).toHaveClass(new RegExp(`\\b${status}\\b`));
}

/** Then the page does not show an error dialog */
export async function thenNoErrorDialog(page: Page) {
  await expect(page.getByRole("alertdialog")).toHaveCount(0);
}

/** The account menu's button in the top bar (SKADI-T-0822): the gear that
 * went to your own settings (SKADI-T-0723) opens a menu now. */
export function gear(page: Page) {
  return page.locator(".cl-appshell__header").getByRole("button", { name: "Account", exact: true });
}

/** Then the top bar shows the gear, and Tab reaches it */
export async function thenGearShown(page: Page) {
  await expect(gear(page)).toBeVisible();
  // From the top of the page, Tab gets there: the skip link, the brand and
  // the bar's own controls come first.
  await page.locator("body").focus();
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  let reached = false;
  for (let i = 0; i < 12 && !reached; i++) {
    await page.keyboard.press("Tab");
    reached = await gear(page).evaluate((el) => el === document.activeElement);
  }
  expect(reached, "Tab reaches the gear").toBeTruthy();
}

/** Aurora's theme toggle on your own settings page (SKADI-T-0720). */
export function themeToggle(page: Page) {
  return page.getByRole("group", { name: "Theme" });
}

/** Then the theme toggle offers <labels>, in order, and marks <marked> only */
export async function thenThemeToggle(page: Page, labels: string[], marked: string) {
  const buttons = themeToggle(page).getByRole("button");
  await expect(buttons).toHaveText(labels);
  for (const label of labels) {
    await expect(themeToggle(page).getByRole("button", { name: label, exact: true })).toHaveAttribute(
      "aria-pressed",
      label === marked ? "true" : "false",
    );
  }
}

/** Then <html> carries data-theme <theme>, or none for null (System) */
export async function thenDataTheme(page: Page, theme: string | null) {
  const html = page.locator("html");
  if (theme === null) await expect(html).not.toHaveAttribute("data-theme", /.*/);
  else await expect(html).toHaveAttribute("data-theme", theme);
}

/** The page background now, as the browser computes it */
export async function pageBackground(page: Page): Promise<string> {
  return page.evaluate(() => getComputedStyle(document.body).backgroundColor);
}

/** What `givenLibrary` added: the counts a spec can assert on. */
export type SeededLibrary = {
  movies: number;
  series: number;
  books: number;
  ownedMovies: number;
  ownedSeries: number;
  ownedBooks: number;
};

/**
 * Given the harness's whole catalog in the library (SKADI-T-0829): its films,
 * shows and audiobooks, added through the public API with no search, and some
 * of each marked as on disk. All names are invented.
 *
 * Safe to call again in one run: an item that is there is not added twice.
 * A third of the films, half of the shows and a third of the books are owned;
 * the rest are wanted.
 */
export async function givenLibrary(
  request: APIRequestContext,
  rootFolder: string,
): Promise<SeededLibrary> {
  for (const d of ["movies", "television", "audiobooks"]) await givenDomainEnabled(request, d);
  const root = await request.put(`${API}/config/library.root`, { data: { value: rootFolder } });
  expect(root.ok(), `set library.root: ${root.status()}`).toBeTruthy();

  type Profile = { id: string; body?: { name?: string }; name?: string };
  const profiles = (await (await request.get(`${API}/settings/profiles`)).json()) as Profile[];
  let profileId = profiles[0]?.id;
  if (!profileId) {
    const made = await request.post(`${API}/settings/profiles`, {
      data: { name: "e2e-library", cutoff: "Bluray-1080p" },
    });
    expect(made.ok(), `create a profile: ${made.status()}`).toBeTruthy();
    profileId = (await made.json()).id as string;
  }

  const catalog = (await (await request.get(`${API}/e2e/catalog`)).json()) as {
    movies: number[];
    series: number[];
    books: string[];
  };
  type Ids = { tmdb?: number; tvdb?: number; asin?: string };
  const listed = async <T extends { external_ids?: Ids }>(path: string) =>
    (await (await request.get(`${API}${path}`)).json()) as T[];

  const haveMovies = new Set((await listed("/movies")).map((m) => m.external_ids?.tmdb));
  for (const tmdb of catalog.movies.filter((id) => !haveMovies.has(id))) {
    const r = await request.post(`${API}/movies`, {
      data: { tmdb_id: tmdb, profile: profileId, root_folder: rootFolder, search: false },
    });
    expect(r.ok(), `add film ${tmdb}: ${r.status()}`).toBeTruthy();
  }
  const haveSeries = new Set((await listed("/series")).map((s) => s.external_ids?.tvdb));
  for (const tvdb of catalog.series.filter((id) => !haveSeries.has(id))) {
    const r = await request.post(`${API}/series`, {
      data: { tvdb_id: tvdb, profile: profileId, monitor: "none" },
    });
    expect(r.ok(), `add show ${tvdb}: ${r.status()}`).toBeTruthy();
  }
  const haveBooks = new Set((await listed("/books")).map((b) => b.external_ids?.asin));
  for (const asin of catalog.books.filter((id) => !haveBooks.has(id))) {
    const r = await request.post(`${API}/books`, {
      data: { asin, profile: profileId, root: rootFolder, search: false },
    });
    expect(r.ok(), `add book ${asin}: ${r.status()}`).toBeTruthy();
  }

  // Mark some of each as on disk, in catalog order so the split is the same
  // on every run.
  type Movie = { external_ids?: Ids; editions: { id: string }[] };
  type Series = { external_ids?: Ids; episodes: { id: string }[] };
  type Book = { external_ids?: Ids; files: { id: string }[] };
  const pick = <T extends { external_ids?: Ids }>(
    rows: T[],
    order: (number | string)[],
    key: keyof Ids,
    every: number,
  ) => order.filter((_, i) => i % every === 0).map((id) => rows.find((r) => r.external_ids?.[key] === id)!);

  const ownedMovies = pick(await listed<Movie>("/movies"), catalog.movies, "tmdb", 3);
  const ownedSeries = pick(await listed<Series>("/series"), catalog.series, "tvdb", 2);
  const ownedBooks = pick(await listed<Book>("/books"), catalog.books, "asin", 3);
  const owned = [
    ...ownedMovies.flatMap((m) => m.editions.map((e) => ({ kind: "movie", acquirable_ref: e.id }))),
    ...ownedSeries.flatMap((s) => s.episodes.map((e) => ({ kind: "episode", acquirable_ref: e.id }))),
    ...ownedBooks.flatMap((b) => b.files.map((f) => ({ kind: "audiobook", acquirable_ref: f.id }))),
  ];
  const marked = await request.post(`${API}/e2e/owned`, { data: owned });
  expect(marked.ok(), `mark owned: ${marked.status()}`).toBeTruthy();

  return {
    movies: catalog.movies.length,
    series: catalog.series.length,
    books: catalog.books.length,
    ownedMovies: ownedMovies.length,
    ownedSeries: ownedSeries.length,
    ownedBooks: ownedBooks.length,
  };
}

/**
 * Given the catalog is not in the library (SKADI-T-0829): the reverse of
 * `givenLibrary`. The specs share one harness, and many open "the first
 * tile" and expect The Matrix, so a spec that seeds the library removes it
 * when it is done (`test.afterAll`). The Matrix and Project Hail Mary are not
 * catalog items and stay. Television is turned off again: no other spec uses it.
 */
export async function givenNoLibrary(request: APIRequestContext) {
  const catalog = (await (await request.get(`${API}/e2e/catalog`)).json()) as {
    movies: number[];
    series: number[];
    books: string[];
  };
  type Row = { id: string; external_ids?: { tmdb?: number; tvdb?: number; asin?: string } };
  const drop = async (path: string, mine: (r: Row) => boolean) => {
    for (const row of ((await (await request.get(`${API}${path}`)).json()) as Row[]).filter(mine)) {
      const r = await request.delete(`${API}${path}/${row.id}`);
      expect(r.ok(), `remove ${path}/${row.id}: ${r.status()}`).toBeTruthy();
    }
  };
  await drop("/movies", (r) => catalog.movies.includes(r.external_ids?.tmdb ?? -1));
  await drop("/series", (r) => catalog.series.includes(r.external_ids?.tvdb ?? -1));
  await drop("/books", (r) => catalog.books.includes(r.external_ids?.asin ?? ""));
  const off = await request.put(`${API}/domains/television`, { data: { enabled: false } });
  expect(off.ok(), `disable television: ${off.status()}`).toBeTruthy();
}

/** When the person picks <genre> from a library's Genre menu (SKADI-T-0820). */
export async function whenPicksGenre(page: Page, genre: string) {
  await page.getByRole("button", { name: "Genre", exact: true }).click();
  await page.getByRole("menuitem", { name: new RegExp(`^${genre}`) }).click();
}

/** The chip of the picked genre; a click on it removes the genre filter. */
export function genreChip(page: Page, genre: string) {
  return page.getByRole("button", { name: new RegExp(`^${genre}: remove`) });
}

/** When the person opens the <name> tab of a detail page (SKADI-T-0821):
 * About, Files, History or Manage. */
export async function whenOpensTab(page: Page, name: string) {
  await page.getByRole("tab", { name, exact: true }).click();
  await expect(page.getByRole("tab", { name, exact: true })).toHaveAttribute("aria-selected", "true");
}

/** Then the page change is over (SKADI-T-0826): the router changes the page
 * inside a view transition, and while it runs the page is a picture that
 * takes no click. A step that presses something right after a page change
 * waits for this first. */
export async function thenPageChangeIsOver(page: Page) {
  await page.waitForFunction(
    () =>
      !document
        .getAnimations()
        .some((a) => (a.effect as KeyframeEffect | null)?.pseudoElement?.startsWith("::view-transition")),
  );
}
