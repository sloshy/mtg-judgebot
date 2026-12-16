// The admin pages' shell, token and reads: calls, one call, failures and the
// operator's dashboard. The feedback queue is in admin-feedback.spec.ts.

import type { Page } from "@playwright/test";
import { en as admin } from "../src/admin/messages";
import { en } from "../src/messages";
import {
  ADMIN_TOKEN,
  callDetail,
  callRow,
  callsPage,
  failure,
  queuePage,
  usage,
} from "./helpers/data";
import { expect, gate, ok, refusal, settle, test } from "./helpers/test";

const tabs = (page: Page) => page.getByRole("navigation", { name: admin.navLabel });
const more = (page: Page) => page.locator(".more button");
const rows = (page: Page) => page.locator("a.admin-row");
const field = (page: Page, label: string) =>
  page.locator("form.admin-filters label").filter({ hasText: label }).locator("input, select");
const stored = (page: Page) => page.evaluate(() => sessionStorage.getItem("judgebot-admin-token"));

test.describe("the token", () => {
  test("without one the pages say how to get the address, and ask nothing", async ({
    page,
    api,
  }) => {
    await page.goto("/admin");
    await expect(page.getByText(admin.noTokenTitle)).toBeVisible();
    await expect(page.getByText(admin.adminUrlCommand)).toBeVisible();
    await expect(tabs(page)).toHaveCount(0);
    await expect(page).toHaveTitle(`${admin.title} · ${en.title}`);
    await expect(page.locator('meta[name="robots"]')).toHaveAttribute("content", "noindex");
    await settle(page, api);
    expect(api.asked).toHaveLength(0);
  });

  test("it is taken from the address, removed there, and kept for the tab", async ({
    page,
    api,
  }) => {
    api.get("/admin/api/calls", () => ok(callsPage([callRow({ question: "A stored call" })])));
    await page.goto(`/admin#token=${ADMIN_TOKEN}`);
    await expect(page.getByText("A stored call")).toBeVisible();
    await expect(page).toHaveURL("/admin");
    expect(await stored(page)).toBe(ADMIN_TOKEN);
    const [first] = api.requests("GET", "/admin/api/calls");
    expect(first?.headers.authorization).toBe(`Bearer ${ADMIN_TOKEN}`);
    expect(first?.query.toString()).toBe("");
    await expect(tabs(page).getByRole("link")).toHaveText([
      admin.navCalls,
      admin.navFeedback,
      admin.navFailures,
      admin.navUsage,
    ]);
    await expect(tabs(page).getByRole("link", { name: admin.navCalls })).toHaveAttribute(
      "aria-current",
      "page",
    );

    await page.reload();
    await expect(page.getByText("A stored call")).toBeVisible();
    expect(api.requests("GET", "/admin/api/calls")[1]?.headers.authorization).toBe(
      `Bearer ${ADMIN_TOKEN}`,
    );
  });

  test("a refused token goes back to the token screen and is forgotten", async ({ page, api }) => {
    api.get("/admin/api/calls", () => refusal(401, "That token is not this instance's."));
    await page.goto(`/admin#token=${ADMIN_TOKEN}`);
    await expect(page.getByText(admin.badTokenTitle)).toBeVisible();
    await expect(page.getByText(admin.badToken)).toBeVisible();
    await expect(tabs(page)).toHaveCount(0);
    // The refusal is the token screen, not an error notice beside it.
    await expect(page.getByRole("alert")).toHaveCount(0);
    expect(await stored(page)).toBeNull();
    await page.reload();
    await expect(page.getByText(admin.noTokenTitle)).toBeVisible();
    expect(api.requests("GET", "/admin/api/calls")).toHaveLength(1);
  });

  test("a token refused later, on a page already open, does the same", async ({ page, api }) => {
    let refuse = false;
    api.get("/admin/api/calls", (asked) =>
      refuse && asked.query.get("cursor") === "c1"
        ? refusal(401, "That token is not this instance's.")
        : ok(callsPage([callRow({ question: "A stored call" })], "c1")),
    );
    await page.goto(`/admin#token=${ADMIN_TOKEN}`);
    await expect(page.getByText("A stored call")).toBeVisible();
    refuse = true;
    await more(page).click();
    await expect(page.getByText(admin.badTokenTitle)).toBeVisible();
    await expect(page.getByText("A stored call")).toHaveCount(0);
    expect(await stored(page)).toBeNull();
  });

  test("the printed address opened in a tab already here signs it in", async ({ page, api }) => {
    const old = "an-older-token-0123456789abcdef";
    api.get("/admin/api/calls", (asked) =>
      asked.headers.authorization === `Bearer ${ADMIN_TOKEN}`
        ? ok(callsPage([callRow({ question: "A stored call" })]))
        : refusal(401, "That token is not this instance's."),
    );
    await page.goto("/admin");
    await expect(page.getByText(admin.noTokenTitle)).toBeVisible();
    // Only the fragment differs, so the browser does not load the page again.
    await page.evaluate((token) => {
      window.location.hash = `token=${token}`;
    }, old);
    await expect(page.getByText(admin.badTokenTitle)).toBeVisible();
    await page.evaluate((token) => {
      window.location.hash = `token=${token}`;
    }, ADMIN_TOKEN);
    await expect(page.getByText("A stored call")).toBeVisible();
    await expect(page).toHaveURL("/admin");
    expect(await stored(page)).toBe(ADMIN_TOKEN);
  });

  test("an address under /admin that names nothing is missing", async ({ page }) => {
    await page.goto(`/admin/no/such/page#token=${ADMIN_TOKEN}`);
    await expect(page.getByText(admin.missingTitle)).toBeVisible();
    await expect(page.getByText(admin.pageMissing)).toBeVisible();
  });
});

test.describe("a browser language the pages have no catalog for", () => {
  test.use({ locale: "fr-FR" });

  test("the instance's language is asked for and never waited on", async ({ page, api }) => {
    const slow = gate();
    api.get("/admin/api/about", async () => {
      await slow.wait;
      return ok({ locale: "en" });
    });
    api.get("/admin/api/calls", () => ok(callsPage([callRow({ question: "A stored call" })])));
    await page.goto(`/admin#token=${ADMIN_TOKEN}`);
    await expect(page.getByText("A stored call")).toBeVisible();
    await expect(page.getByRole("heading", { name: admin.callsTitle })).toBeVisible();
    await expect(page.locator("html")).toHaveAttribute("lang", "en");
    slow.open();
    await settle(page, api);
    await expect(page.getByRole("heading", { name: admin.callsTitle })).toBeVisible();
    expect(api.requests("GET", "/admin/api/about")[0]?.headers.authorization).toBe(
      `Bearer ${ADMIN_TOKEN}`,
    );
  });

  test("nor when the token arrives on a page already open", async ({ page, api }) => {
    const slow = gate();
    api.get("/admin/api/about", async () => {
      await slow.wait;
      return ok({ locale: "en" });
    });
    api.get("/admin/api/calls", () => ok(callsPage([callRow({ question: "A stored call" })])));
    await page.goto("/admin");
    await expect(page.getByText(admin.noTokenTitle)).toBeVisible();
    await page.evaluate((token) => {
      window.location.hash = `token=${token}`;
    }, ADMIN_TOKEN);
    await expect(page.getByText("A stored call")).toBeVisible();
    slow.open();
    await settle(page, api);
    await expect(page.getByText("A stored call")).toBeVisible();
  });
});

test.describe("calls", () => {
  test("the filters are an address, and the form shows the one in force", async ({ page, api }) => {
    api.get("/admin/api/calls", (asked) =>
      ok(callsPage([callRow({ question: `Calls for ${asked.query.toString() || "no filter"}` })])),
    );
    await page.goto(`/admin#token=${ADMIN_TOKEN}`);
    await expect(page.getByText("Calls for no filter")).toBeVisible();

    await field(page, admin.filterSearch).fill(" lifelink ");
    await field(page, admin.filterInterface).selectOption("discord");
    await field(page, admin.filterAsker).fill("alice");
    await field(page, admin.filterModel).selectOption("model-b");
    await field(page, admin.filterVisibility).selectOption("true");
    await page.getByRole("button", { name: admin.applyFilters }).click();

    const wanted = "interface=discord&asker=alice&model=model-b&private=true&q=lifelink";
    await expect(page).toHaveURL(`/admin?${wanted}`);
    await expect(page.getByText(`Calls for ${wanted}`)).toBeVisible();
    await expect(field(page, admin.filterSearch)).toHaveValue("lifelink");
    await expect(field(page, admin.filterInterface)).toHaveValue("discord");
    await expect(field(page, admin.filterAsker)).toHaveValue("alice");
    await expect(field(page, admin.filterModel)).toHaveValue("model-b");
    await expect(field(page, admin.filterVisibility)).toHaveValue("true");

    await page.getByRole("link", { name: admin.clearFilters }).click();
    await expect(page).toHaveURL("/admin");
    await expect(page.getByText("Calls for no filter")).toBeVisible();
    await expect(field(page, admin.filterSearch)).toHaveValue("");
    await expect(field(page, admin.filterInterface)).toHaveValue("");
    await expect(field(page, admin.filterModel)).toHaveValue("");
    await expect(field(page, admin.filterVisibility)).toHaveValue("");

    await page.goBack();
    await expect(page.getByText(`Calls for ${wanted}`)).toBeVisible();
    await expect(field(page, admin.filterModel)).toHaveValue("model-b");
    await expect(field(page, admin.filterInterface)).toHaveValue("discord");
  });

  test("text typed into the filters is kept when older calls arrive", async ({ page, api }) => {
    api.get("/admin/api/calls", (asked) =>
      asked.query.get("cursor") === "c1"
        ? ok(callsPage([callRow({ id: "a2", question: "An older call" })]))
        : ok(callsPage([callRow({ id: "a1", question: "Asked anywhere" })], "c1")),
    );
    await page.goto(`/admin#token=${ADMIN_TOKEN}`);
    await field(page, admin.filterSearch).fill("lifelink");
    await field(page, admin.filterAsker).fill("alice");
    await field(page, admin.filterModel).selectOption("model-b");
    await more(page).click();
    await expect(rows(page)).toHaveCount(2);
    await expect(field(page, admin.filterSearch)).toHaveValue("lifelink");
    await expect(field(page, admin.filterAsker)).toHaveValue("alice");
    await expect(field(page, admin.filterModel)).toHaveValue("model-b");
  });

  test("a filtered address opened directly fills the form, models included", async ({
    page,
    api,
  }) => {
    const slow = gate();
    api.get("/admin/api/calls", async () => {
      await slow.wait;
      return ok(callsPage([callRow()], null, ["model-a", "model-b"]));
    });
    await page.goto(`/admin?model=model-b&interface=web&private=false#token=${ADMIN_TOKEN}`);
    // Before any page says which models exist, the one in the address is offered.
    await expect(field(page, admin.filterModel)).toHaveValue("model-b");
    await expect(field(page, admin.filterInterface)).toHaveValue("web");
    await expect(field(page, admin.filterVisibility)).toHaveValue("false");
    slow.open();
    await expect(rows(page)).toHaveCount(1);
    await expect(field(page, admin.filterModel)).toHaveValue("model-b");
    await expect(field(page, admin.filterModel).locator("option")).toHaveText([
      admin.any,
      "model-a",
      "model-b",
    ]);
  });

  test("the model filter shows the address's model, whatever the list offers", async ({
    page,
    api,
  }) => {
    let failing = false;
    api.get("/admin/api/calls", () =>
      failing ? refusal(503, "Down for an upgrade.") : ok(callsPage([callRow()])),
    );
    // A model no page of calls names: offered all the same, and kept on Back.
    await page.goto(`/admin?model=model-z#token=${ADMIN_TOKEN}`);
    await expect(rows(page)).toHaveCount(1);
    await expect(field(page, admin.filterModel)).toHaveValue("model-z");
    await page.getByRole("link", { name: admin.clearFilters }).click();
    await expect(field(page, admin.filterModel)).toHaveValue("");
    await expect(field(page, admin.filterModel).locator("option")).toHaveText([
      admin.any,
      "model-a",
      "model-b",
    ]);
    await page.goBack();
    await expect(page).toHaveURL("/admin?model=model-z");
    await expect(field(page, admin.filterModel)).toHaveValue("model-z");
    await page.goForward();
    await expect(field(page, admin.filterModel)).toHaveValue("");

    // Another model chosen and applied, then Back to the first.
    await field(page, admin.filterModel).selectOption("model-a");
    await page.getByRole("button", { name: admin.applyFilters }).click();
    await expect(page).toHaveURL("/admin?model=model-a");
    await page.goBack();
    await page.goBack();
    await expect(page).toHaveURL("/admin?model=model-z");
    await expect(field(page, admin.filterModel)).toHaveValue("model-z");

    // No page of calls could be read at all: the address's model is still shown.
    failing = true;
    await page.goto("/admin?model=model-b");
    await expect(page.getByRole("alert")).toContainText("Down for an upgrade.");
    await expect(field(page, admin.filterModel)).toHaveValue("model-b");
    await page.getByRole("link", { name: admin.clearFilters }).click();
    await expect(field(page, admin.filterModel)).toHaveValue("");
    await page.goBack();
    await expect(field(page, admin.filterModel)).toHaveValue("model-b");
  });

  test("a filter chosen while older calls load drops them and frees the button", async ({
    page,
    api,
  }) => {
    const older = gate();
    api.get("/admin/api/calls", async (asked) => {
      if (asked.query.get("interface") === "web") {
        return ok(callsPage([callRow({ id: "w1", question: "Asked on the web" })], "w-next"));
      }
      if (asked.query.get("cursor") === "c1") {
        await older.wait;
        return ok(callsPage([callRow({ id: "a2", question: "An older call" })]));
      }
      return ok(callsPage([callRow({ id: "a1", question: "Asked anywhere" })], "c1"));
    });
    await page.goto(`/admin#token=${ADMIN_TOKEN}`);
    await more(page).click();
    await expect(more(page)).toBeDisabled();
    await expect(more(page)).toHaveText(admin.loading);
    await expect(page.getByText("Asked anywhere")).toBeVisible();

    await field(page, admin.filterInterface).selectOption("web");
    await page.getByRole("button", { name: admin.applyFilters }).click();
    await expect(page.getByText("Asked on the web")).toBeVisible();
    await expect(more(page)).toBeEnabled();
    await expect(more(page)).toHaveText(admin.loadMore);

    older.open();
    await settle(page, api);
    await expect(page.getByText("An older call")).toHaveCount(0);
    await expect(rows(page)).toHaveCount(1);
  });

  test("older calls are added under the list, and a failure leaves it", async ({ page, api }) => {
    let failing = true;
    api.get("/admin/api/calls", (asked) => {
      if (asked.query.get("cursor") !== "c1") {
        return ok(callsPage([callRow({ id: "a1", question: "Asked anywhere" })], "c1"));
      }
      return failing
        ? refusal(503, "Down for an upgrade.")
        : ok(callsPage([callRow({ id: "a2", question: "An older call" })]));
    });
    await page.goto(`/admin#token=${ADMIN_TOKEN}`);
    await more(page).click();
    await expect(page.getByRole("alert")).toContainText(admin.maintenanceTitle);
    await expect(page.getByRole("alert")).toContainText("Down for an upgrade.");
    await expect(page.getByText("Asked anywhere")).toBeVisible();

    failing = false;
    await more(page).click();
    await expect(rows(page)).toHaveCount(2);
    await expect(page.getByRole("alert")).toHaveCount(0);
    await expect(more(page)).toHaveCount(0);
  });

  test("a model picked and not applied outlasts a list that lacks it", async ({ page, api }) => {
    api.get("/admin/api/calls", (asked) =>
      asked.query.get("cursor") === "c1"
        ? ok(callsPage([callRow({ id: "a2" })], null, ["model-a"]))
        : ok(callsPage([callRow({ id: "a1" })], "c1", ["model-a", "model-b"])),
    );
    await page.goto(`/admin#token=${ADMIN_TOKEN}`);
    await field(page, admin.filterModel).selectOption("model-b");
    await more(page).click();
    await expect(rows(page)).toHaveCount(2);
    await expect(field(page, admin.filterModel)).toHaveValue("model-b");
    await page.getByRole("button", { name: admin.applyFilters }).click();
    await expect(page).toHaveURL("/admin?model=model-b");
  });

  test("a list with nothing in it says so", async ({ page, api }) => {
    api.get("/admin/api/calls", () => ok(callsPage([])));
    await page.goto(`/admin#token=${ADMIN_TOKEN}`);
    await expect(page.getByText(admin.callsEmpty)).toBeVisible();
    await expect(more(page)).toHaveCount(0);
  });

  test("a page whose calls were all left out is not “no calls”", async ({ page, api }) => {
    api.get("/admin/api/calls", (asked) =>
      asked.query.get("cursor") === "c1"
        ? ok(callsPage([callRow({ question: "An older call" })]))
        : ok(callsPage([], "c1")),
    );
    await page.goto(`/admin#token=${ADMIN_TOKEN}`);
    await expect(more(page)).toBeVisible();
    await expect(page.getByText(admin.callsEmpty)).toHaveCount(0);
    await more(page).click();
    await expect(page.getByText("An older call")).toBeVisible();
    await expect(more(page)).toHaveCount(0);
  });

  test("a row leads to the call, whole", async ({ page, api }) => {
    api.get("/admin/api/calls", () =>
      ok(callsPage([callRow({ id: "a", question: "Does lifelink stack?", private: true })])),
    );
    api.get("/admin/api/calls/a", () =>
      ok(
        callDetail({
          private: true,
          reply_to: "parent",
          ratings: [
            {
              user: "1002",
              kind: "discord",
              name: null,
              score: "incorrect",
              judge: true,
              at: "2026-12-14T16:00:00Z",
              comment: "It cites the wrong rule.",
              tags: ["bad_citation"],
              tagged_by: "model",
            },
          ],
        }),
      ),
    );
    api.get("/admin/api/calls/parent", () =>
      ok(callDetail({ id: "parent", question: "The question before it" })),
    );
    await page.goto(`/admin#token=${ADMIN_TOKEN}`);
    await expect(rows(page).getByText(admin.privateTag)).toBeVisible();
    await rows(page).click();
    await expect(page).toHaveURL("/admin/calls/a");
    await expect(page.getByText("No. Multiple instances are redundant.")).toBeVisible();
    await expect(page.getByRole("heading", { name: admin.ratingsTitle(1) })).toBeVisible();
    await expect(page.getByText("It cites the wrong rule.")).toBeVisible();
    await expect(page.getByText(admin.stageName.synthesis)).toBeVisible();
    await expect(tabs(page).getByRole("link", { name: admin.navCalls })).toHaveAttribute(
      "aria-current",
      "page",
    );
    expect(api.requests("GET", "/admin/api/calls/a")[0]?.headers.authorization).toBe(
      `Bearer ${ADMIN_TOKEN}`,
    );

    // On to the call it replies to: another call on the same page.
    await page.getByRole("link", { name: admin.openParent }).click();
    await expect(page).toHaveURL("/admin/calls/parent");
    await expect(page.getByText("The question before it")).toBeVisible();
    await expect(page.getByText("It cites the wrong rule.")).toHaveCount(0);
    await expect(page.getByRole("heading", { name: admin.ratingsTitle(0) })).toBeVisible();
  });

  test("a slow call does not land on the call opened after it", async ({ page, api }) => {
    const slow = gate();
    let readsOfA = 0;
    api.get("/admin/api/calls/a", async () => {
      readsOfA += 1;
      if (readsOfA > 1) await slow.wait;
      return ok(callDetail({ id: "a", question: "The reply", reply_to: "parent" }));
    });
    api.get("/admin/api/calls/parent", () =>
      ok(callDetail({ id: "parent", question: "The question before it" })),
    );
    await page.goto(`/admin/calls/a#token=${ADMIN_TOKEN}`);
    await page.getByRole("link", { name: admin.openParent }).click();
    await expect(page.locator(".bubble-asker")).toHaveText("The question before it");

    await page.goBack();
    await expect.poll(() => api.requests("GET", "/admin/api/calls/a").length).toBe(2);
    await page.goForward();
    await expect.poll(() => api.requests("GET", "/admin/api/calls/parent").length).toBe(2);
    await expect(page.locator(".bubble-asker")).toHaveText("The question before it");
    slow.open();
    await settle(page, api);
    await expect(page.locator(".bubble-asker")).toHaveText("The question before it");
  });

  test("a call that is not there is a note, and a refused token the token screen", async ({
    page,
    api,
  }) => {
    api.get("/admin/api/calls/gone", () => refusal(404, "No such call."));
    api.get("/admin/api/calls/a", () => refusal(401, "That token is not this instance's."));
    await page.goto(`/admin/calls/gone#token=${ADMIN_TOKEN}`);
    await expect(page.getByText(admin.callMissingTitle)).toBeVisible();
    await expect(page.getByText("No such call.")).toBeVisible();
    await expect(page.getByRole("alert")).toHaveCount(0);

    await page.goto("/admin/calls/a");
    await expect(page.getByText(admin.badTokenTitle)).toBeVisible();
    expect(await stored(page)).toBeNull();
  });
});

test("the failures open onto the error and what the model sent", async ({ page, api }) => {
  api.get("/admin/api/failures", () =>
    ok({ failures: [failure(), failure({ id: 2, question: "Another", first_rejection: null })] }),
  );
  await page.goto(`/admin/failures#token=${ADMIN_TOKEN}`);
  await expect(page.locator("details.row")).toHaveCount(2);
  await expect(page.getByText("the model cited a rule that does not exist").first()).toBeHidden();
  await page.locator("details.row").nth(0).locator("summary").click();
  await expect(page.getByText("702.99z is not in the material")).toBeVisible();
  await expect(page.getByRole("heading", { name: admin.failureAttempt(2) })).toBeVisible();
  await expect(tabs(page).getByRole("link", { name: admin.navFailures })).toHaveAttribute(
    "aria-current",
    "page",
  );
  expect(api.requests("GET", "/admin/api/failures")[0]?.query.toString()).toBe("limit=100");
});

test("no failures says so, and a failed read is an error", async ({ page, api }) => {
  let broken = false;
  api.get("/admin/api/failures", () =>
    broken ? refusal(500, "The database is busy.") : ok({ failures: [] }),
  );
  await page.goto(`/admin/failures#token=${ADMIN_TOKEN}`);
  await expect(page.getByText(admin.failuresEmpty)).toBeVisible();
  broken = true;
  await page.reload();
  await expect(page.getByRole("alert")).toContainText(admin.errorTitle);
  await expect(page.getByRole("alert")).toContainText("The database is busy.");
});

test("the same address again after a failed read is another try", async ({ page, api }) => {
  let broken = true;
  const answer = (body: unknown) => (broken ? refusal(500, "The database is busy.") : ok(body));
  api.get("/admin/api/failures", () => answer({ failures: [] }));
  api.get("/admin/api/calls", () => answer(callsPage([])));
  api.get("/admin/api/queue", () => answer(queuePage([])));
  api.get("/admin/api/usage", () => answer(usage()));
  for (const [address, tab, shown] of [
    ["/admin/failures", admin.navFailures, admin.failuresEmpty],
    ["/admin", admin.navCalls, admin.callsEmpty],
    ["/admin/feedback?status=open", admin.navFeedback, admin.feedbackEmpty],
    ["/admin/usage", admin.navUsage, admin.budgetTitle],
  ] as const) {
    broken = true;
    await page.goto(`${address}#token=${ADMIN_TOKEN}`);
    await expect(page.getByRole("alert")).toContainText("The database is busy.");
    // Broken still: the failure again, not the dots for ever.
    await tabs(page).getByRole("link", { name: tab }).click();
    await settle(page, api);
    await expect(page.getByRole("alert")).toContainText("The database is busy.");
    broken = false;
    await tabs(page).getByRole("link", { name: tab }).click();
    await expect(page.getByText(shown)).toBeVisible();
    await expect(page.getByRole("alert")).toHaveCount(0);
  }
});

test.describe("the operator's dashboard", () => {
  const questions = (page: Page) =>
    page.locator(".stat-tile").filter({ hasText: admin.statQuestions }).locator("strong");
  const windows = (page: Page) => page.getByRole("navigation", { name: admin.windowLabel });

  test("a window chosen while another loads wins, whichever answers last", async ({
    page,
    api,
  }) => {
    const seven = gate();
    api.get("/admin/api/usage", async (asked) => {
      const days = Number(asked.query.get("days"));
      if (days === 7) await seven.wait;
      return ok(usage({ questions: days, days }));
    });
    await page.goto(`/admin/usage#token=${ADMIN_TOKEN}`);
    await expect(questions(page)).toHaveText("30");
    await expect(page.getByRole("heading", { name: admin.budgetTitle })).toBeVisible();

    await windows(page).getByRole("link", { name: "7 days" }).click();
    await expect(windows(page).getByRole("link", { name: "7 days" })).toHaveAttribute(
      "aria-current",
      "page",
    );
    await expect(questions(page)).toHaveText("30");
    await windows(page).getByRole("link", { name: "90 days" }).click();
    await expect(questions(page)).toHaveText("90");

    seven.open();
    await settle(page, api);
    await expect(questions(page)).toHaveText("90");
    await expect(page).toHaveURL("/admin/usage?days=90");
  });

  test("a token refused while a new window loads goes to the token screen", async ({
    page,
    api,
  }) => {
    api.get("/admin/api/usage", (asked) =>
      asked.query.get("days") === "7"
        ? refusal(401, "That token is not this instance's.")
        : ok(usage()),
    );
    await page.goto(`/admin/usage#token=${ADMIN_TOKEN}`);
    await expect(questions(page)).toHaveText("12");
    await windows(page).getByRole("link", { name: "7 days" }).click();
    await expect(page.getByText(admin.badTokenTitle)).toBeVisible();
    await expect(page.getByRole("alert")).toHaveCount(0);
    expect(await stored(page)).toBeNull();
  });

  test("the filters keep the window, and the models offered outlast a choice", async ({
    page,
    api,
  }) => {
    api.get("/admin/api/usage", (asked) => {
      const model = asked.query.get("model");
      return ok(
        usage({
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
    await page.goto(`/admin/usage?days=90#token=${ADMIN_TOKEN}`);
    await expect(questions(page)).toHaveText("12");
    await expect(field(page, admin.filterModel).locator("option")).toHaveText([
      admin.any,
      "model-a",
      "model-b",
    ]);

    await field(page, admin.filterModel).selectOption("model-a");
    await field(page, admin.filterInterface).selectOption("discord");
    await page.getByRole("button", { name: admin.applyFilters }).click();
    await expect(page).toHaveURL("/admin/usage?days=90&interface=discord&model=model-a");
    await expect(questions(page)).toHaveText("8");
    await expect(field(page, admin.filterModel)).toHaveValue("model-a");
    await expect(field(page, admin.filterInterface)).toHaveValue("discord");
    expect(api.requests("GET", "/admin/api/usage").at(-1)?.query.toString()).toBe(
      "days=90&interface=discord&model=model-a",
    );

    await page.getByRole("link", { name: admin.clearFilters }).click();
    await expect(page).toHaveURL("/admin/usage?days=90");
    await expect(questions(page)).toHaveText("12");
    await expect(field(page, admin.filterModel)).toHaveValue("");
    await expect(field(page, admin.filterModel).locator("option")).toHaveText([
      admin.any,
      "model-a",
      "model-b",
    ]);
  });

  test("an address that names a model shows it in the form", async ({ page, api }) => {
    api.get("/admin/api/usage", () =>
      ok(usage({ models: [{ model: "model-b", answered: 4, extracted: 4 }] })),
    );
    await page.goto(`/admin/usage?model=model-b&interface=web#token=${ADMIN_TOKEN}`);
    await expect(questions(page)).toHaveText("12");
    await expect(field(page, admin.filterModel)).toHaveValue("model-b");
    await expect(field(page, admin.filterInterface)).toHaveValue("web");
  });

  test("what is typed into the filters outlasts another window, and Clear empties it", async ({
    page,
    api,
  }) => {
    api.get("/admin/api/usage", (asked) =>
      ok(usage({ questions: Number(asked.query.get("days")) })),
    );
    await page.goto(`/admin/usage#token=${ADMIN_TOKEN}`);
    await expect(questions(page)).toHaveText("30");
    await field(page, admin.filterAsker).fill("alice");
    await field(page, admin.filterInterface).selectOption("web");
    await windows(page).getByRole("link", { name: "7 days" }).click();
    await expect(questions(page)).toHaveText("7");
    await expect(field(page, admin.filterAsker)).toHaveValue("alice");
    await expect(field(page, admin.filterInterface)).toHaveValue("web");
    await page.getByRole("link", { name: admin.clearFilters }).click();
    await expect(field(page, admin.filterAsker)).toHaveValue("");
    await expect(field(page, admin.filterInterface)).toHaveValue("");
  });

  test("an asker filter says why there are no runs", async ({ page, api }) => {
    api.get("/admin/api/usage", () => ok(usage({ run_stats: null })));
    await page.goto(`/admin/usage?asker=alice#token=${ADMIN_TOKEN}`);
    await expect(page.getByText(admin.runsPerAsker)).toBeVisible();
    await expect(field(page, admin.filterAsker)).toHaveValue("alice");
  });
});

test("the tabs move between the pages without a reload", async ({ page, api }) => {
  api.get("/admin/api/calls", () => ok(callsPage([callRow({ question: "A stored call" })])));
  api.get("/admin/api/queue", () => ok(queuePage([])));
  api.get("/admin/api/failures", () => ok({ failures: [] }));
  api.get("/admin/api/usage", () => ok(usage()));
  await page.goto(`/admin#token=${ADMIN_TOKEN}`);
  await page.evaluate(() => {
    (window as unknown as { marked: boolean }).marked = true;
  });
  await tabs(page).getByRole("link", { name: admin.navFeedback }).click();
  await expect(page).toHaveURL("/admin/feedback?status=open");
  await expect(page.getByText(admin.feedbackEmpty)).toBeVisible();
  await tabs(page).getByRole("link", { name: admin.navFailures }).click();
  await expect(page.getByText(admin.failuresEmpty)).toBeVisible();
  await tabs(page).getByRole("link", { name: admin.navUsage }).click();
  await expect(page.getByRole("heading", { name: admin.usageTitle })).toBeVisible();
  await page.locator(".brand a").click();
  await expect(page).toHaveURL("/admin");
  await expect(page.getByText("A stored call")).toBeVisible();
  expect(await page.evaluate(() => (window as unknown as { marked?: boolean }).marked)).toBe(true);
});
