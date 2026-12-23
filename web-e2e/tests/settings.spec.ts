// Settings in five groups, and one account menu (SKADI-T-0822).
import { test, expect } from "@playwright/test";
import * as steps from "./steps";

const GROUPS: [string, [string, string][]][] = [
  ["Sources", [["/indexers", "Indexers"], ["/importlists", "Lists"]]],
  ["Downloads", [["/downloaders", "Downloads"]]],
  ["Library", [["/config", "Library"], ["/naming", "Naming"], ["/movies/config", "Movies"], ["/audiobooks/config", "Audiobooks"], ["/library-details", "Storage"]]],
  ["People and devices", [["/household", "Household"], ["/players", "Players"], ["/listen", "Device"]]],
  ["System", [["/system", "System"]]],
];

test("Settings shows five groups, and each page is in one of them", async ({ page }) => {
  await steps.whenOpens(page, "/indexers");
  const groups = page.getByRole("tablist", { name: "Settings groups" });
  await expect(groups.getByRole("tab")).toHaveText(GROUPS.map(([g]) => g));

  for (const [group, pages] of GROUPS) {
    for (const [href, label] of pages) {
      // Every address of before still opens its page.
      await steps.whenOpens(page, href);
      await expect(groups.getByRole("tab", { name: group, exact: true })).toHaveAttribute("aria-selected", "true");
      const row = page.getByRole("tablist", { name: group, exact: true });
      if (pages.length > 1) {
        await expect(row.getByRole("tab")).toHaveText(pages.map(([, l]) => l));
        await expect(row.getByRole("tab", { name: label, exact: true })).toHaveAttribute("aria-selected", "true");
      } else {
        // A group of one page has no second row.
        await expect(row).toHaveCount(0);
      }
    }
  }

  // A group opens its first page.
  await groups.getByRole("tab", { name: "Library", exact: true }).click();
  await expect(page).toHaveURL(/\/config$/);
  await groups.getByRole("tab", { name: "People and devices", exact: true }).click();
  await expect(page).toHaveURL(/\/household$/);
});

test("on a phone, no part of the Settings strip is off the screen", async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 800 });
  for (const href of ["/indexers", "/config", "/household", "/system"]) {
    // Not `whenOpens`: on a phone the sidebar is a closed drawer.
    await page.goto(href);
    await expect(page.locator(".subnav [role=tab]").first()).toBeVisible();
    const off = await page.evaluate(() => {
      const vw = document.documentElement.clientWidth;
      return Array.from(document.querySelectorAll<HTMLElement>(".subnav [role=tab]"))
        .filter((t) => { const r = t.getBoundingClientRect(); return r.right > vw + 1 || r.left < -1; })
        .map((t) => t.textContent?.trim());
    });
    expect(off, `${href}: tabs off the screen`).toEqual([]);
    expect(await page.locator(".subnav [role=tab]").count()).toBeGreaterThanOrEqual(5);
  }
});

test("the account menu holds the name, Preferences, the password and Sign out", async ({ page, request }) => {
  // Open mode: no credential to change or drop.
  await steps.whenOpens(page, "/");
  await steps.gear(page).click();
  await expect(page.getByRole("menuitem")).toHaveText(["Preferences"]);
  await page.keyboard.press("Escape");
  // The sidebar's footer is disk usage only.
  await expect(page.locator(".nav-footer")).not.toContainText(/Sign out|Password/);

  const restore = await steps.givenSignedInAs(request, page, "member");
  try {
    await steps.whenOpens(page, "/");
    await expect(page.locator(".nav-footer")).not.toContainText(/Sign out|Password/);
    await steps.gear(page).click();
    await expect(page.locator(".account-role")).toHaveText("member");
    await expect(page.getByRole("menuitem")).toHaveText(["Preferences", "Change password", "Sign out"]);
    await page.getByRole("menuitem", { name: "Change password" }).click();
    await expect(page.getByRole("dialog")).toContainText("Change password");
    await page.getByRole("dialog").getByRole("button", { name: "Cancel" }).click();
    await steps.gear(page).click();
    await page.getByRole("menuitem", { name: "Sign out" }).click();
    await expect(page.locator("#login-pass")).toBeVisible();
    await expect(page.locator(".nav")).toHaveCount(0);
  } finally {
    await restore();
  }
});

test("the personal page is Preferences, not a second Settings", async ({ page }) => {
  await steps.whenOpens(page, "/");
  await steps.whenOpensSettingsByGear(page);
  await expect(page.getByRole("heading", { name: "Preferences", exact: true })).toBeVisible();
  await expect(page).toHaveTitle("Preferences \u2013 Skadi");
  await expect(page.getByRole("heading", { name: "Settings", exact: true })).toHaveCount(0);
});
