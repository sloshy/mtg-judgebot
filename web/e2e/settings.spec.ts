// What a browser remembers: the colour theme, the feed's layout and whether
// the web's ratings are counted.

import type { Page } from "@playwright/test";
import { en } from "../src/messages";
import { dashboard, entry, feedPage } from "./helpers/data";
import { expect, ok, test } from "./helpers/test";

const html = (page: Page) => page.locator("html");
const theme = (page: Page) => page.getByRole("combobox", { name: en.themeLabel });

/** Change the system's colour scheme and wait until the page has been told:
 * `emulateMedia` returns before the media query's `change` event is sent. */
async function system(page: Page, scheme: "light" | "dark"): Promise<void> {
  await page.emulateMedia({ colorScheme: scheme });
  await page.evaluate(async (wanted) => {
    const query = window.matchMedia(`(prefers-color-scheme: ${wanted})`);
    while (!query.matches) await new Promise((resolve) => requestAnimationFrame(resolve));
    // The event goes out with the frame that sees the change.
    await new Promise<void>((resolve) => {
      requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
    });
  }, scheme);
}

test.describe("the theme", () => {
  test("a choice applies at once, each time", async ({ page }) => {
    await page.emulateMedia({ colorScheme: "light" });
    await page.goto("/");
    await expect(theme(page)).toHaveValue("auto");
    await expect(html(page)).toHaveAttribute("data-theme", "light");

    await theme(page).selectOption("dark");
    await expect(html(page)).toHaveAttribute("data-theme", "dark");
    await expect(theme(page)).toHaveValue("dark");
    await theme(page).selectOption("light");
    await expect(html(page)).toHaveAttribute("data-theme", "light");
    await theme(page).selectOption("dark");
    await expect(html(page)).toHaveAttribute("data-theme", "dark");
    // The system's theme is not asked while a choice stands.
    await system(page, "dark");
    await system(page, "light");
    await expect(html(page)).toHaveAttribute("data-theme", "dark");
  });

  test("a choice survives a reload, on the admin pages too", async ({ page }) => {
    await page.emulateMedia({ colorScheme: "light" });
    await page.goto("/");
    await theme(page).selectOption("dark");
    await expect(html(page)).toHaveAttribute("data-theme", "dark");

    await page.reload();
    await expect(html(page)).toHaveAttribute("data-theme", "dark");
    await expect(theme(page)).toHaveValue("dark");

    await page.goto("/admin");
    await expect(html(page)).toHaveAttribute("data-theme", "dark");
    await expect(theme(page)).toHaveValue("dark");
  });

  test("Auto follows the system while the page is open", async ({ page }) => {
    await page.emulateMedia({ colorScheme: "dark" });
    await page.goto("/");
    await expect(html(page)).toHaveAttribute("data-theme", "dark");
    await system(page, "light");
    await expect(html(page)).toHaveAttribute("data-theme", "light");

    await theme(page).selectOption("dark");
    await expect(html(page)).toHaveAttribute("data-theme", "dark");
    // Back to Auto: the system's theme again, now and when it changes.
    await theme(page).selectOption("auto");
    await expect(html(page)).toHaveAttribute("data-theme", "light");
    await system(page, "dark");
    await expect(html(page)).toHaveAttribute("data-theme", "dark");
    expect(await page.evaluate(() => localStorage.getItem("judgebot-theme"))).toBeNull();
  });
});

test("the feed's layout is chosen once and kept", async ({ page, api }) => {
  api.get("/api/feed", () =>
    ok(
      feedPage([
        entry({ id: "a", question: "First", answer: "The first answer." }),
        entry({ id: "b", question: "Second", asked_at: "2026-12-14T12:00:00Z" }),
      ]),
    ),
  );
  await page.goto("/feed");
  const layout = page.getByRole("group", { name: en.viewLabel });
  const compact = layout.getByRole("button", { name: en.viewCompact });
  const expanded = layout.getByRole("button", { name: en.viewExpanded });
  await expect(compact).toHaveAttribute("aria-pressed", "true");
  await expect(expanded).toHaveAttribute("aria-pressed", "false");
  await expect(page.locator("details.row")).toHaveCount(2);
  await expect(page.getByText("The first answer.")).toBeHidden();

  await expanded.click();
  await expect(expanded).toHaveAttribute("aria-pressed", "true");
  await expect(compact).toHaveAttribute("aria-pressed", "false");
  await expect(page.locator("article.exchange")).toHaveCount(2);
  await expect(page.locator("details.row")).toHaveCount(0);
  await expect(page.getByText("The first answer.")).toBeVisible();

  await page.reload();
  await expect(page.locator("article.exchange")).toHaveCount(2);
  await expect(expanded).toHaveAttribute("aria-pressed", "true");

  await compact.click();
  await expect(page.locator("details.row")).toHaveCount(2);
  await expect(compact).toHaveAttribute("aria-pressed", "true");
});

test("the web's ratings are counted on every page once asked for", async ({ page, api }) => {
  const ratings = {
    discord: { correct: 1, incorrect: 0 },
    web: { correct: 2, incorrect: 1 },
    judge: null,
  };
  api.get("/api/feed", () =>
    ok(
      feedPage([
        entry({ id: "a", question: "First", ratings }),
        entry({ id: "b", question: "Second", ratings }),
      ]),
    ),
  );
  api.get("/api/stats", () => ok(dashboard()));
  await page.goto("/feed");
  await page.getByRole("group", { name: en.viewLabel }).getByText(en.viewExpanded).click();
  const lines = page.locator(".ratings");
  await expect(lines).toHaveCount(2);
  await expect(lines.nth(0)).toContainText("Rated 1 correct, 0 incorrect.");
  const include = lines.nth(0).getByRole("button", { name: en.includeWebRatings(3) });
  await expect(include).toHaveAttribute("aria-pressed", "false");

  await include.click();
  await expect(lines.nth(0)).toContainText("Rated 3 correct, 1 incorrect.");
  await expect(lines.nth(1)).toContainText("Rated 3 correct, 1 incorrect.");
  const hide = lines.nth(1).getByRole("button", { name: en.hideWebRatings });
  await expect(hide).toHaveAttribute("aria-pressed", "true");

  // The dashboard's rating mix reads the same choice, and changes it.
  await page.getByRole("navigation", { name: en.navLabel }).getByText(en.navDashboard).click();
  const toggle = page.getByRole("checkbox", { name: en.includeWebToggle(2) });
  await expect(toggle).toBeChecked();
  const correct = page
    .locator("#stats-ratings")
    .locator("xpath=..")
    .locator(".bar-list li")
    .first();
  await expect(correct).toContainText("5");
  await toggle.uncheck();
  await expect(correct).toContainText("3");

  await page.reload();
  await expect(page.getByRole("checkbox", { name: en.includeWebToggle(2) })).not.toBeChecked();
  await page.getByRole("checkbox", { name: en.includeWebToggle(2) }).check();
  await page.goto("/feed");
  await expect(page.locator(".ratings").nth(0)).toContainText("Rated 3 correct, 1 incorrect.");
});
