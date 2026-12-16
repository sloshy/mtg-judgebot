// /dashboard: the range and the filters are the address, and a report that
// arrives late must not replace the one asked for after it.

import type { Page } from "@playwright/test";
import { en } from "../src/messages";
import { about, dashboard } from "./helpers/data";
import { drawn, expect, gate, ok, refusal, settle, test } from "./helpers/test";

const ranges = (page: Page) => page.getByRole("navigation", { name: en.rangeLabel });
const filters = (page: Page) => page.getByRole("navigation", { name: en.filtersLabel });
const models = (page: Page) => page.getByRole("navigation", { name: en.modelFilterLabel });
const tabs = (page: Page) => page.getByRole("navigation", { name: en.navLabel });
/** The headline count of questions. */
const questions = (page: Page) =>
  page.locator(".stat-tile").filter({ hasText: en.statQuestions }).locator("strong");

test("a report shows its range, its figures and where they lead", async ({ page, api }) => {
  api.get("/api/stats", () => ok(dashboard({ window_days: 90 })));
  await page.goto("/dashboard");
  await expect(page.getByRole("heading", { name: en.dashboardTitle })).toBeVisible();
  await expect(page.locator(".stats-range")).toContainText("Nov 15, 2026 to Dec 14, 2026");
  await expect(page.locator(".stats-range")).toContainText(en.windowNote(90));
  await expect(questions(page)).toHaveText("12");
  await expect(ranges(page).getByRole("link", { name: "30 days" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await expect(filters(page).getByRole("link", { name: en.feedAll })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await expect(page.getByRole("link", { name: "Blood Artist" })).toHaveAttribute(
    "href",
    "/feed?q=Blood+Artist",
  );
  await expect(page.getByRole("link", { name: "@alice" })).toHaveAttribute("href", "/users/alice");
  expect(api.requests("GET", "/api/stats")[0]?.query.toString()).toBe("days=30&locale=en");
  await expect(tabs(page).getByRole("link", { name: en.navDashboard })).toHaveAttribute(
    "aria-current",
    "page",
  );
});

test("a range chosen while another loads wins, whichever answers last", async ({ page, api }) => {
  const seven = gate();
  api.get("/api/stats", async (asked) => {
    const days = Number(asked.query.get("days"));
    if (days === 7) await seven.wait;
    return ok(dashboard({ questions: days }));
  });
  await page.goto("/dashboard");
  await expect(questions(page)).toHaveText("30");

  await ranges(page).getByRole("link", { name: "7 days" }).click();
  // The chip moves at once; the report on screen stays until the new one lands.
  await expect(ranges(page).getByRole("link", { name: "7 days" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await expect(ranges(page).getByRole("link", { name: "30 days" })).not.toHaveAttribute(
    "aria-current",
  );
  await expect(page).toHaveURL("/dashboard?days=7");
  await expect(questions(page)).toHaveText("30");
  // …and says that it is not the one asked for any more.
  await expect(page.locator(".report")).toHaveAttribute("aria-busy", "true");
  await expect(page.locator(".report")).toHaveClass(/is-pending/);

  await ranges(page).getByRole("link", { name: "90 days" }).click();
  await expect(questions(page)).toHaveText("90");
  await expect(page.locator(".report")).not.toHaveAttribute("aria-busy");
  await expect(ranges(page).getByRole("link", { name: "90 days" })).toHaveAttribute(
    "aria-current",
    "page",
  );

  seven.open();
  await settle(page, api);
  await expect(questions(page)).toHaveText("90");
  await expect(page).toHaveURL("/dashboard?days=90");
});

test("an interface filter keeps the range and moves its chip at once", async ({ page, api }) => {
  const slow = gate();
  api.get("/api/stats", async (asked) => {
    if (asked.query.get("interface") === "web") {
      await slow.wait;
      return ok(dashboard({ questions: 4 }));
    }
    return ok(dashboard({ questions: 12 }));
  });
  await page.goto("/dashboard?days=90");
  await expect(questions(page)).toHaveText("12");
  await filters(page).getByRole("link", { name: "Web" }).click();
  await expect(page).toHaveURL("/dashboard?days=90&interface=web");
  await expect(filters(page).getByRole("link", { name: "Web" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await expect(ranges(page).getByRole("link", { name: "90 days" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await expect(questions(page)).toHaveText("12");
  slow.open();
  await expect(questions(page)).toHaveText("4");
  expect(api.requests("GET", "/api/stats").at(-1)?.query.toString()).toBe(
    "days=90&interface=web&locale=en",
  );
});

test("the model chips stay when one is chosen", async ({ page, api }) => {
  api.get("/api/stats", (asked) => {
    const model = asked.query.get("model");
    return ok(
      dashboard({
        questions: model === null ? 12 : 8,
        models:
          model === null
            ? [
                { model: "model-a", answered: 8, extracted: 8 },
                { model: "model-b", answered: 4, extracted: 4 },
              ]
            : [{ model, answered: 8, extracted: 8 }],
      }),
    );
  });
  await page.goto("/dashboard");
  await expect(models(page).getByRole("link")).toHaveText([en.allModels, "model-a", "model-b"]);
  await expect(models(page).getByRole("link", { name: en.allModels })).toHaveAttribute(
    "aria-current",
    "page",
  );

  await models(page).getByRole("link", { name: "model-a" }).click();
  await expect(page).toHaveURL("/dashboard?model=model-a");
  await expect(questions(page)).toHaveText("8");
  // The chip is the same element, so the focus stays on it.
  await expect(models(page).getByRole("link", { name: "model-a" })).toBeFocused();
  // The report now names one model; the chips still offer both.
  await expect(models(page).getByRole("link")).toHaveText([en.allModels, "model-a", "model-b"]);
  await expect(models(page).getByRole("link", { name: "model-a" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  expect(api.requests("GET", "/api/stats").at(-1)?.query.get("model")).toBe("model-a");

  await models(page).getByRole("link", { name: "model-b" }).click();
  await expect(models(page).getByRole("link", { name: "model-b" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await expect(models(page).getByRole("link")).toHaveText([en.allModels, "model-a", "model-b"]);

  await models(page).getByRole("link", { name: en.allModels }).click();
  await expect(page).toHaveURL("/dashboard");
  await expect(questions(page)).toHaveText("12");
});

test("the model chips are the ones read for the range and filters on screen", async ({
  page,
  api,
}) => {
  const seven = gate();
  api.get("/api/stats", async (asked) => {
    const model = asked.query.get("model");
    const days = asked.query.get("days");
    if (days === "7" && model === null) await seven.wait;
    const names = days === "7" ? ["model-c"] : ["model-a", "model-b"];
    return ok(
      dashboard({
        models: (model === null ? names : [model]).map((name) => ({
          model: name,
          answered: 4,
          extracted: 4,
        })),
      }),
    );
  });
  await page.goto("/dashboard");
  await expect(models(page).getByRole("link")).toHaveText([en.allModels, "model-a", "model-b"]);

  // Another range, still loading: the chips on screen were read for the old
  // one, and are not offered for this one.
  await ranges(page).getByRole("link", { name: "7 days" }).click();
  await expect(ranges(page).getByRole("link", { name: "7 days" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await drawn(page);
  await expect(models(page)).toHaveCount(0);
  seven.open();
  await expect(models(page).getByRole("link")).toHaveText([en.allModels, "model-c"]);

  // A model chosen, then another range: only the chosen one is known there.
  await models(page).getByRole("link", { name: "model-c" }).click();
  await expect(models(page).getByRole("link")).toHaveText([en.allModels, "model-c"]);
  await ranges(page).getByRole("link", { name: "90 days" }).click();
  await expect(page).toHaveURL("/dashboard?days=90&model=model-c");
  await expect(models(page).getByRole("link")).toHaveText([en.allModels, "model-c"]);
  await expect(models(page).getByRole("link", { name: "model-c" })).toHaveAttribute(
    "aria-current",
    "page",
  );
});

test("an address that names a model offers it before any other is known", async ({ page, api }) => {
  api.get("/api/stats", () =>
    ok(dashboard({ models: [{ model: "model-a", answered: 8, extracted: 8 }] })),
  );
  await page.goto("/dashboard?model=model-a");
  await expect(models(page).getByRole("link")).toHaveText([en.allModels, "model-a"]);
  await expect(models(page).getByRole("link", { name: "model-a" })).toHaveAttribute(
    "aria-current",
    "page",
  );
});

test("no model chips, and no model filter sent, where models are not shown", async ({
  page,
  api,
}) => {
  api.get("/api/about", () => ok(about({ stats: { cost: false, models: false } })));
  api.get("/api/stats", () => ok(dashboard()));
  await page.goto("/dashboard?model=model-a");
  await expect(questions(page)).toHaveText("12");
  await expect(models(page)).toHaveCount(0);
  expect(api.requests("GET", "/api/stats")[0]?.query.has("model")).toBe(false);
});

test("one user's figures link to their answers and back to everyone's", async ({ page, api }) => {
  api.get("/api/stats", (asked) =>
    ok(
      asked.query.get("user") === "alice"
        ? dashboard({ questions: 4, outcomes: null, top_askers: [] })
        : dashboard(),
    ),
  );
  await page.goto("/dashboard?user=alice");
  await expect(page.getByRole("heading", { name: en.dashboardUserTitle("alice") })).toBeVisible();
  await expect(questions(page)).toHaveText("4");
  await expect(page.getByText(en.outcomesPerUser)).toBeVisible();
  await expect(page.getByRole("link", { name: en.userAnswers("alice") })).toHaveAttribute(
    "href",
    "/users/alice",
  );
  await page.getByRole("link", { name: en.everyone }).click();
  await expect(page).toHaveURL("/dashboard");
  await expect(page.getByRole("heading", { name: en.dashboardTitle })).toBeVisible();
  await expect(questions(page)).toHaveText("12");
  await page.goBack();
  await expect(page.getByRole("heading", { name: en.dashboardUserTitle("alice") })).toBeVisible();
  await expect(questions(page)).toHaveText("4");
  await page.goForward();
  await expect(page.getByRole("heading", { name: en.dashboardTitle })).toBeVisible();
  await expect(questions(page)).toHaveText("12");
});

test("an empty range says so", async ({ page, api }) => {
  api.get("/api/stats", () => ok(dashboard({ questions: 0, askers: 0 })));
  await page.goto("/dashboard");
  await expect(page.getByText(en.dashboardEmpty)).toBeVisible();
  await expect(page.locator(".stats-section")).toHaveCount(0);
});

test("maintenance, a rate limit and an error are told apart", async ({ page, api }) => {
  const replies = [
    refusal(503, "Down for an upgrade."),
    refusal(429, "Too many reads. Wait a minute."),
    refusal(500, "The database is busy."),
    ok(dashboard()),
  ];
  api.get("/api/stats", () => replies.shift() ?? ok(dashboard()));
  await page.goto("/dashboard");
  const alert = page.getByRole("alert");
  await expect(alert).toContainText(en.replyTitle.maintenance);
  await expect(alert).toContainText("Down for an upgrade.");
  await expect(alert).toHaveClass(/notice-note/);

  // The Dashboard tab clicked on the dashboard reads the report again.
  await tabs(page).getByRole("link", { name: en.navDashboard }).click();
  await expect(alert).toContainText(en.replyTitle.rate_limited);
  await expect(alert).toContainText("Too many reads. Wait a minute.");
  await expect(alert).toHaveClass(/notice-danger/);

  await tabs(page).getByRole("link", { name: en.navDashboard }).click();
  await expect(alert).toContainText(en.replyTitle.error);
  await expect(alert).toContainText("The database is busy.");

  await tabs(page).getByRole("link", { name: en.navDashboard }).click();
  await expect(questions(page)).toHaveText("12");
  await expect(alert).toHaveCount(0);
  expect(api.requests("GET", "/api/stats")).toHaveLength(4);
});

test("a report that fails after one was shown replaces it with the failure", async ({
  page,
  api,
}) => {
  api.get("/api/stats", (asked) =>
    asked.query.get("days") === "7" ? refusal(500, "The database is busy.") : ok(dashboard()),
  );
  await page.goto("/dashboard");
  await expect(questions(page)).toHaveText("12");
  await ranges(page).getByRole("link", { name: "7 days" }).click();
  await expect(page.getByRole("alert")).toContainText("The database is busy.");
  // One that fails again is another failure, not the dots for ever.
  await tabs(page).getByRole("link", { name: en.navDashboard }).click();
  await expect(questions(page)).toHaveText("12");
  await page.goBack();
  await expect(page.getByRole("alert")).toContainText("The database is busy.");
  await expect(questions(page)).toHaveCount(0);
  // The chips stay, so there is a way out.
  await ranges(page).getByRole("link", { name: "30 days" }).click();
  await expect(questions(page)).toHaveText("12");
});

test("after a failure, a slow report shows that it is loading", async ({ page, api }) => {
  const slow = gate();
  api.get("/api/stats", async (asked) => {
    const days = asked.query.get("days");
    if (days === "7") return refusal(500, "The database is busy.");
    if (days === "90") await slow.wait;
    return ok(dashboard({ questions: Number(days) }));
  });
  await page.goto("/dashboard");
  await ranges(page).getByRole("link", { name: "7 days" }).click();
  await expect(page.getByRole("alert")).toContainText("The database is busy.");
  await ranges(page).getByRole("link", { name: "90 days" }).click();
  await expect(page.getByRole("status")).toContainText(en.loading);
  await expect(page.getByRole("alert")).toHaveCount(0);
  slow.open();
  await expect(questions(page)).toHaveText("90");
  await expect(page.locator(".report")).not.toHaveAttribute("aria-busy");
});

test("a model whose report fails keeps its chip, the others and the focus", async ({
  page,
  api,
}) => {
  api.get("/api/stats", (asked) =>
    asked.query.get("model") === null
      ? ok(
          dashboard({
            models: ["model-a", "model-b"].map((model) => ({ model, answered: 4, extracted: 4 })),
          }),
        )
      : refusal(503, "Down for an upgrade."),
  );
  await page.goto("/dashboard");
  const chip = models(page).getByRole("link", { name: "model-a" });
  await chip.focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("alert")).toContainText("Down for an upgrade.");
  await expect(models(page).getByRole("link")).toHaveText([en.allModels, "model-a", "model-b"]);
  await expect(chip).toBeFocused();
});

test("the dashboard is missing where the server does not serve it", async ({ page, api }) => {
  api.get("/api/about", () => ok(about({ stats: null })));
  await page.goto("/dashboard");
  await expect(page.getByText(en.missingTitle)).toBeVisible();
  await expect(tabs(page).getByRole("link", { name: en.navDashboard })).toHaveCount(0);
  await expect(tabs(page).getByRole("link", { name: en.navFeed })).toBeVisible();
  expect(api.requests("GET", "/api/stats")).toHaveLength(0);
});

test("an info button shows what a topic covers, and Escape hides it", async ({ page, api }) => {
  api.get("/api/stats", () => ok(dashboard()));
  await page.goto("/dashboard");
  const info = page.getByRole("button", { name: en.detailOf("Combat") });
  const tip = page.getByRole("tooltip");
  await expect(tip).toBeHidden();
  await info.click();
  await expect(tip).toBeVisible();
  await expect(tip).toHaveText("Combat damage, blockers and trample");
  await page.keyboard.press("Escape");
  await expect(tip).toBeHidden();
  await info.click();
  await expect(tip).toBeVisible();
  // A press anywhere else closes it.
  await page.getByRole("heading", { name: en.dashboardTitle }).click();
  await expect(tip).toBeHidden();
});
