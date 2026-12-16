// The feed: its pages, its filters and search, and what happens to an answer
// that arrives after the visitor has moved on.

import type { Page } from "@playwright/test";
import { en } from "../src/messages";
import { about, entry, feedPage } from "./helpers/data";
import { expect, gate, ok, refusal, settle, test } from "./helpers/test";

const filters = (page: Page) => page.getByRole("navigation", { name: en.filtersLabel });
const tabs = (page: Page) => page.getByRole("navigation", { name: en.navLabel });
const more = (page: Page) => page.locator(".more button");
const rows = (page: Page) => page.locator("details.row");
const search = (page: Page) => page.getByRole("searchbox", { name: en.searchLabel });

test("a page lists its calls by day and opens one in place", async ({ page, api }) => {
  api.get("/api/feed", () =>
    ok(
      feedPage([
        entry({ id: "a", question: "Newest question", asked_at: "2026-12-14T15:30:00Z" }),
        entry({
          id: "b",
          question: "Older question",
          answer: "The older answer.",
          asked_at: "2026-12-13T09:00:00Z",
          asker: null,
          interface: "web",
        }),
      ]),
    ),
  );
  await page.goto("/feed");
  await expect(page.getByRole("heading", { name: en.feedTitle })).toBeVisible();
  await expect(page.locator(".day-divider")).toHaveText([
    "Monday, December 14, 2026",
    "Sunday, December 13, 2026",
  ]);
  await expect(rows(page)).toHaveCount(2);
  await expect(filters(page).getByRole("link", { name: en.feedAll })).toHaveAttribute(
    "aria-current",
    "page",
  );

  await expect(page.getByText("The older answer.")).toBeHidden();
  await rows(page).nth(1).locator("summary").click();
  await expect(page.getByText("The older answer.")).toBeVisible();
  await expect(rows(page).nth(1).getByText(en.anonymous)).toBeVisible();
  await expect(rows(page).nth(1).locator("a.msg-time")).toHaveAttribute("href", "/calls/b");
});

test("an empty feed says so, but not when the server only left rows out", async ({ page, api }) => {
  let page1 = feedPage([]);
  api.get("/api/feed", () => ok(page1));
  await page.goto("/feed");
  await expect(page.getByText(en.feedEmpty)).toBeVisible();
  await expect(more(page)).toHaveCount(0);

  // Every row of the page unreadable, with older pages behind it.
  page1 = feedPage([], "c1");
  await tabs(page).getByRole("link", { name: en.navFeed }).click();
  await expect(more(page)).toBeVisible();
  await expect(page.getByText(en.feedEmpty)).toHaveCount(0);
});

test("a filter chosen while the first page is slow shows only its own calls", async ({
  page,
  api,
}) => {
  const all = gate();
  api.get("/api/feed", async (asked) => {
    if (asked.query.get("interface") === "discord") {
      return ok(feedPage([entry({ id: "d1", question: "Asked on Discord" })]));
    }
    await all.wait;
    return ok(feedPage([entry({ id: "a1", question: "Asked anywhere" })], "c1"));
  });
  await page.goto("/feed");
  await expect(page.getByRole("status")).toContainText(en.loading);

  await filters(page).getByRole("link", { name: "Discord" }).click();
  await expect(page).toHaveURL("/feed?interface=discord");
  await expect(page.getByText("Asked on Discord")).toBeVisible();
  await expect(filters(page).getByRole("link", { name: "Discord" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await expect(filters(page).getByRole("link", { name: en.feedAll })).not.toHaveAttribute(
    "aria-current",
  );

  all.open();
  await settle(page, api);
  await expect(page.getByText("Asked anywhere")).toHaveCount(0);
  await expect(page.getByText("Asked on Discord")).toBeVisible();
  // The slow page's cursor is not this filter's either.
  await expect(more(page)).toHaveCount(0);
});

test("a filter chosen while older calls load drops them and frees the button", async ({
  page,
  api,
}) => {
  const older = gate();
  api.get("/api/feed", async (asked) => {
    if (asked.query.get("interface") === "discord") {
      return ok(feedPage([entry({ id: "d1", question: "Asked on Discord" })], "d-next"));
    }
    if (asked.query.get("cursor") === "c1") {
      await older.wait;
      return ok(feedPage([entry({ id: "a2", question: "An older call" })]));
    }
    return ok(feedPage([entry({ id: "a1", question: "Asked anywhere" })], "c1"));
  });
  await page.goto("/feed");
  await expect(page.getByText("Asked anywhere")).toBeVisible();
  await more(page).click();
  await expect(more(page)).toBeDisabled();
  await expect(more(page)).toHaveText(en.loading);
  // The list stays while older calls load.
  await expect(page.getByText("Asked anywhere")).toBeVisible();

  await filters(page).getByRole("link", { name: "Discord" }).click();
  await expect(page.getByText("Asked on Discord")).toBeVisible();
  // The other filter's request is still out; this filter's button is its own.
  await expect(more(page)).toBeEnabled();
  await expect(more(page)).toHaveText(en.loadMore);

  older.open();
  await settle(page, api);
  await expect(page.getByText("An older call")).toHaveCount(0);
  await expect(page.getByText("Asked anywhere")).toHaveCount(0);
  await expect(rows(page)).toHaveCount(1);
  await expect(more(page)).toBeEnabled();
});

test("older calls that fail to load leave the list, and can be asked for again", async ({
  page,
  api,
}) => {
  let failing = true;
  api.get("/api/feed", (asked) => {
    if (asked.query.get("cursor") !== "c1") {
      return ok(feedPage([entry({ id: "a1", question: "Asked anywhere" })], "c1"));
    }
    return failing
      ? refusal(500, "The database is busy.")
      : ok(feedPage([entry({ id: "a2", question: "An older call" })]));
  });
  await page.goto("/feed");
  await more(page).click();
  await expect(page.getByRole("alert")).toContainText("The database is busy.");
  await expect(page.getByText("Asked anywhere")).toBeVisible();
  await expect(more(page)).toBeEnabled();
  await expect(more(page)).toHaveText(en.loadMore);

  failing = false;
  await more(page).click();
  await expect(page.getByText("An older call")).toBeVisible();
  await expect(page.getByText("Asked anywhere")).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(more(page)).toHaveCount(0);
});

test("a first page that fails says why", async ({ page, api }) => {
  api.get("/api/feed", () => refusal(503, "Down for an upgrade."));
  await page.goto("/feed");
  await expect(page.getByRole("alert")).toContainText(en.replyTitle.maintenance);
  await expect(page.getByRole("alert")).toContainText("Down for an upgrade.");
  await expect(page.getByText(en.feedEmpty)).toHaveCount(0);
  await expect(page.getByRole("status")).toHaveCount(0);
});

test("after a failure, the next read shows that it is loading", async ({ page, api }) => {
  const slow = gate();
  api.get("/api/feed", async (asked) => {
    if (asked.query.get("interface") !== "discord") return refusal(500, "The database is busy.");
    await slow.wait;
    return ok(feedPage([entry({ question: "Asked on Discord" })]));
  });
  await page.goto("/feed");
  await expect(page.getByRole("alert")).toContainText("The database is busy.");
  await filters(page).getByRole("link", { name: "Discord" }).click();
  await expect(page.getByRole("status")).toContainText(en.loading);
  await expect(page.getByRole("alert")).toHaveCount(0);
  slow.open();
  await expect(page.getByText("Asked on Discord")).toBeVisible();
});

test("a 401 is shown: this page has no other place for it", async ({ page, api }) => {
  // As from a proxy in front of the page that wants a sign-in.
  api.get("/api/feed", () => refusal(401, "Sign in first."));
  await page.goto("/feed");
  await expect(page.getByRole("alert")).toContainText("Sign in first.");
});

test("older calls are asked for once, however fast the button is pressed", async ({
  page,
  api,
}) => {
  api.get("/api/feed", (asked) =>
    asked.query.get("cursor") === "c1"
      ? ok(feedPage([entry({ id: "a2", question: "An older call" })]))
      : ok(feedPage([entry({ id: "a1", question: "Asked anywhere" })], "c1")),
  );
  await page.goto("/feed");
  await more(page).evaluate((button: HTMLButtonElement) => {
    button.click();
    button.click();
  });
  await expect(page.getByText("An older call")).toBeVisible();
  await settle(page, api);
  await expect(rows(page)).toHaveCount(2);
  expect(api.requests("GET", "/api/feed")).toHaveLength(2);
});

test("rows left open stay open when older calls are added", async ({ page, api }) => {
  api.get("/api/feed", (asked) =>
    asked.query.get("cursor") === "c1"
      ? ok(
          feedPage([
            entry({ id: "a3", question: "Same day, older", asked_at: "2026-12-14T08:00:00Z" }),
            entry({ id: "a4", question: "The day before", asked_at: "2026-12-13T08:00:00Z" }),
          ]),
        )
      : ok(
          feedPage(
            [
              entry({ id: "a1", question: "First", answer: "The first answer." }),
              entry({ id: "a2", question: "Second", asked_at: "2026-12-14T12:00:00Z" }),
            ],
            "c1",
          ),
        ),
  );
  await page.goto("/feed");
  await rows(page).nth(0).locator("summary").click();
  await expect(page.getByText("The first answer.")).toBeVisible();

  await more(page).click();
  await expect(page.getByText("The day before")).toBeVisible();
  await expect(rows(page)).toHaveCount(4);
  await expect(rows(page).nth(0)).toHaveAttribute("open", "");
  await expect(page.getByText("The first answer.")).toBeVisible();
  await expect(page.locator(".day-divider")).toHaveCount(2);
  expect(api.requests("GET", "/api/feed")[1]?.query.get("cursor")).toBe("c1");
});

test("a search is an address: text, or @name for one asker", async ({ page, api }) => {
  api.get("/api/feed", (asked) => {
    const q = asked.query.get("q");
    const user = asked.query.get("user");
    if (q === "zzz") return ok(feedPage([]));
    return ok(feedPage([entry({ question: `Matches ${q ?? user ?? "everything"}` })]));
  });
  await page.goto("/feed?interface=web");
  await expect(page.getByText("Matches everything")).toBeVisible();

  await search(page).fill("  lifelink ");
  await search(page).press("Enter");
  await expect(page).toHaveURL("/feed?interface=web&q=lifelink");
  await expect(page.getByText("Matches lifelink")).toBeVisible();
  await expect(search(page)).toHaveValue("lifelink");
  expect(api.requests("GET", "/api/feed").at(-1)?.query.toString()).toBe(
    "interface=web&q=lifelink&locale=en",
  );
  // The filter chips keep the search.
  await expect(filters(page).getByRole("link", { name: en.feedAll })).toHaveAttribute(
    "href",
    "/feed?q=lifelink",
  );

  await search(page).fill("@Alice");
  await page.getByRole("button", { name: en.searchButton }).click();
  await expect(page).toHaveURL("/feed?interface=web&user=alice");
  await expect(page.getByText("Matches alice")).toBeVisible();
  await expect(search(page)).toHaveValue("@alice");

  await search(page).fill("zzz");
  await search(page).press("Enter");
  await expect(page.getByText(en.searchEmpty("zzz"))).toBeVisible();

  await search(page).fill("");
  await search(page).press("Enter");
  await expect(page).toHaveURL("/feed?interface=web");
  await expect(page.getByText("Matches everything")).toBeVisible();
});

test("text typed in the search box outlasts a filter chosen beside it", async ({ page, api }) => {
  api.get("/api/feed", (asked) =>
    ok(feedPage([entry({ question: `Asked on ${asked.query.get("interface") ?? "anything"}` })])),
  );
  await page.goto("/feed?q=lifelink");
  await search(page).fill("lifelink and trample");
  await filters(page).getByRole("link", { name: "Discord" }).click();
  await expect(page.getByText("Asked on discord")).toBeVisible();
  await expect(search(page)).toHaveValue("lifelink and trample");
  await search(page).press("Enter");
  await expect(page).toHaveURL("/feed?interface=discord&q=lifelink+and+trample");
  await page.goBack();
  await expect(search(page)).toHaveValue("lifelink");
});

test("the skip link moves to the content without reading the feed again", async ({ page, api }) => {
  api.get("/api/feed", () => ok(feedPage([entry({ question: "Does lifelink stack?" })])));
  await page.goto("/feed?interface=discord");
  await expect(page.getByText("Does lifelink stack?")).toBeVisible();
  await page.getByRole("link", { name: en.skipToContent }).focus();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL("/feed?interface=discord#main");
  await settle(page, api);
  expect(api.requests("GET", "/api/feed")).toHaveLength(1);
  await expect(page.getByText("Does lifelink stack?")).toBeVisible();
});

test("the Feed tab clicked on the feed reads it again", async ({ page, api }) => {
  let reads = 0;
  api.get("/api/feed", () => {
    reads += 1;
    return ok(feedPage([entry({ id: `r${reads}`, question: `Read number ${reads}` })]));
  });
  await page.goto("/feed");
  await expect(page.getByText("Read number 1")).toBeVisible();
  await tabs(page).getByRole("link", { name: en.navFeed }).click();
  await expect(page.getByText("Read number 2")).toBeVisible();
  await expect(page.getByText("Read number 1")).toHaveCount(0);
  await expect(page).toHaveURL("/feed");
  // The same address again is not a new history entry.
  expect(await page.evaluate(() => window.history.length)).toBe(2);
});

test("Back and Forward move between filters", async ({ page, api }) => {
  api.get("/api/feed", (asked) =>
    ok(feedPage([entry({ question: `Asked on ${asked.query.get("interface") ?? "anything"}` })])),
  );
  await page.goto("/feed");
  await expect(page.getByText("Asked on anything")).toBeVisible();
  await filters(page).getByRole("link", { name: "Discord" }).click();
  await expect(page.getByText("Asked on discord")).toBeVisible();
  await filters(page).getByRole("link", { name: "Web" }).click();
  await expect(page.getByText("Asked on web")).toBeVisible();

  await page.goBack();
  await expect(page).toHaveURL("/feed?interface=discord");
  await expect(page.getByText("Asked on discord")).toBeVisible();
  await expect(filters(page).getByRole("link", { name: "Discord" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await page.goBack();
  await expect(page.getByText("Asked on anything")).toBeVisible();
  await page.goForward();
  await page.goForward();
  await expect(page).toHaveURL("/feed?interface=web");
  await expect(page.getByText("Asked on web")).toBeVisible();
  await expect(page.getByText("Asked on discord")).toHaveCount(0);
});

test("a user's page lists their calls and links to their figures", async ({ page, api }) => {
  api.get("/api/feed", () => ok(feedPage([entry({ question: "Asked by alice" })])));
  await page.goto("/users/alice");
  await expect(page.getByRole("heading", { name: en.userTitle("alice") })).toBeVisible();
  await expect(page.getByText("Asked by alice")).toBeVisible();
  expect(api.requests("GET", "/api/feed")[0]?.query.toString()).toBe("user=alice&locale=en");
  await expect(filters(page)).toHaveCount(0);
  await expect(search(page)).toHaveCount(0);
  await expect(
    page.getByRole("link", { name: en.userStatsLink, exact: true }).last(),
  ).toHaveAttribute("href", "/dashboard?user=alice");
  await expect(tabs(page).getByRole("link", { name: en.navFeed })).toHaveAttribute(
    "aria-current",
    "page",
  );
});

test("a user's page has no figures link where the dashboard is not served", async ({
  page,
  api,
}) => {
  api.get("/api/about", () => ok(about({ stats: null })));
  api.get("/api/feed", () => ok(feedPage([entry({ question: "Asked by alice" })])));
  await page.goto("/users/alice");
  await expect(page.getByText("Asked by alice")).toBeVisible();
  await expect(page.locator(".quick-links")).toHaveCount(0);
});
