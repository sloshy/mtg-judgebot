// The feedback queue: its list and filters, one item, and the two forms
// that write to it (tags, and resolve or dismiss).

import type { Page } from "@playwright/test";
import type { QueueItem } from "../src/admin/api";
import { en as admin } from "../src/admin/messages";
import { en } from "../src/messages";
import type { FeedbackTag } from "../src/router";
import { ADMIN_TOKEN, callDetail, itemView, queueItem, queuePage } from "./helpers/data";
import { type Api, expect, gate, ok, type Reply, refusal, settle, test } from "./helpers/test";

const more = (page: Page) => page.locator(".more button");
const rows = (page: Page) => page.locator("a.admin-row");
const field = (page: Page, label: string) =>
  page.locator("form.admin-filters label").filter({ hasText: label }).locator("input, select");
const tagBox = (page: Page, name: string) =>
  page.locator("fieldset.admin-tags").getByRole("checkbox", { name, exact: true });
const saveTags = (page: Page) => page.getByRole("button", { name: admin.tagsSave });
const note = (page: Page) => page.locator("form.admin-close textarea[name=note]");
const fixedBy = (page: Page) => page.locator("form.admin-close input[name=fixed_by]");
const resolve = (page: Page) => page.getByRole("button", { name: admin.resolve });
const dismiss = (page: Page) => page.getByRole("button", { name: admin.dismiss });
/** The item's status, in its facts. */
const statusFact = (page: Page) => page.locator(".admin-facts .tag-status").first();
/** The comment's tags, beside the rater's name (the call under it has its own header). */
const badges = (page: Page) => page.locator("article.exchange").first().locator(".msg-head .badge");
const tagsSection = (page: Page) => page.locator("section[aria-labelledby=tags-title]");
const closeSection = (page: Page) => page.locator("section[aria-labelledby=close-title]");

/** An item as the server keeps it: what a write changes, the next read gives. */
function keep(api: Api, item: QueueItem): (changes: Partial<QueueItem>) => Reply {
  let now = item;
  api.get(`/admin/api/queue/${item.id}`, () => ok(itemView(now)));
  return (changes) => {
    now = { ...now, ...changes };
    return ok(now);
  };
}

test.describe("the queue", () => {
  test("the filters are an address, and the form shows the one in force", async ({ page, api }) => {
    api.get("/admin/api/queue", (asked) =>
      ok(
        queuePage([queueItem({ question: `Items for ${asked.query.toString() || "no filter"}` })]),
      ),
    );
    await page.goto(`/admin/feedback?status=open#token=${ADMIN_TOKEN}`);
    await expect(page.getByText("Items for status=open")).toBeVisible();
    await expect(field(page, admin.filterStatus)).toHaveValue("open");
    await expect(page.getByRole("checkbox", { name: admin.filterUnwanted })).not.toBeChecked();

    await field(page, admin.filterStatus).selectOption("resolved");
    await field(page, admin.filterTag).selectOption("spam");
    await field(page, admin.filterInterface).selectOption("web");
    await field(page, admin.filterRater).selectOption("web");
    await page.getByRole("checkbox", { name: admin.filterUnwanted }).check();
    await page.getByRole("button", { name: admin.applyFilters }).click();

    const wanted = "status=resolved&tag=spam&unwanted=true&interface=web&rater=web";
    await expect(page).toHaveURL(`/admin/feedback?${wanted}`);
    await expect(page.getByText(`Items for ${wanted}`)).toBeVisible();
    await expect(field(page, admin.filterStatus)).toHaveValue("resolved");
    await expect(field(page, admin.filterTag)).toHaveValue("spam");
    await expect(page.getByRole("checkbox", { name: admin.filterUnwanted })).toBeChecked();

    await page.getByRole("link", { name: admin.clearFilters }).click();
    await expect(page).toHaveURL("/admin/feedback");
    await expect(page.getByText("Items for no filter")).toBeVisible();
    await expect(field(page, admin.filterStatus)).toHaveValue("");
    await expect(field(page, admin.filterTag)).toHaveValue("");
    await expect(page.getByRole("checkbox", { name: admin.filterUnwanted })).not.toBeChecked();

    await page.goBack();
    await expect(page.getByText(`Items for ${wanted}`)).toBeVisible();
    await expect(field(page, admin.filterStatus)).toHaveValue("resolved");
    await expect(page.getByRole("checkbox", { name: admin.filterUnwanted })).toBeChecked();
  });

  test("a filter chosen while older items load drops them and frees the button", async ({
    page,
    api,
  }) => {
    const older = gate();
    api.get("/admin/api/queue", async (asked) => {
      if (asked.query.get("status") === "resolved") {
        return ok(queuePage([queueItem({ id: "r1", question: "A resolved item" })], "r-next"));
      }
      if (asked.query.get("cursor") === "c1") {
        await older.wait;
        return ok(queuePage([queueItem({ id: "o2", question: "An older item" })]));
      }
      return ok(queuePage([queueItem({ id: "o1", question: "An open item" })], "c1"));
    });
    await page.goto(`/admin/feedback?status=open#token=${ADMIN_TOKEN}`);
    await more(page).click();
    await expect(more(page)).toBeDisabled();
    await expect(more(page)).toHaveText(admin.loading);
    await expect(page.getByText("An open item")).toBeVisible();

    await field(page, admin.filterStatus).selectOption("resolved");
    await page.getByRole("button", { name: admin.applyFilters }).click();
    await expect(page.getByText("A resolved item")).toBeVisible();
    await expect(more(page)).toBeEnabled();
    await expect(more(page)).toHaveText(admin.loadMoreFeedback);

    older.open();
    await settle(page, api);
    await expect(page.getByText("An older item")).toHaveCount(0);
    await expect(rows(page)).toHaveCount(1);
  });

  test("an empty queue says so, but not when the server only left items out", async ({
    page,
    api,
  }) => {
    let first = queuePage([]);
    api.get("/admin/api/queue", () => ok(first));
    await page.goto(`/admin/feedback#token=${ADMIN_TOKEN}`);
    await expect(page.getByText(admin.feedbackEmpty)).toBeVisible();

    first = queuePage([], "c1");
    await page.reload();
    await expect(more(page)).toBeVisible();
    await expect(page.getByText(admin.feedbackEmpty)).toHaveCount(0);
  });

  test("a row says how its comment is tagged and leads to the item", async ({ page, api }) => {
    api.get("/admin/api/queue", () =>
      ok(
        queuePage([
          queueItem({ id: "item-1", tags: ["bad_citation", "correction"] }),
          queueItem({ id: "item-2", tags: [], tag_wait: "pending" }),
          queueItem({ id: "item-3", tags: [], tag_wait: "failed" }),
        ]),
      ),
    );
    api.get("/admin/api/queue/item-1", () => ok(itemView(queueItem({ id: "item-1" }))));
    await page.goto(`/admin/feedback#token=${ADMIN_TOKEN}`);
    await expect(rows(page).nth(0).locator(".badge")).toHaveText([
      admin.tagName.bad_citation,
      admin.tagName.correction,
    ]);
    await expect(rows(page).nth(1).locator(".badge")).toHaveText([admin.tagPending]);
    await expect(rows(page).nth(2).locator(".badge")).toHaveText([admin.tagFailed]);
    await rows(page).nth(0).click();
    await expect(page).toHaveURL("/admin/feedback/item-1");
    await expect(page.getByText("It cites the wrong rule.")).toBeVisible();
    await expect(
      page.getByRole("navigation", { name: admin.navLabel }).getByText(admin.navFeedback),
    ).toHaveAttribute("aria-current", "page");
  });
});

test.describe("an item", () => {
  test("it shows the comment, its facts and the call", async ({ page, api }) => {
    api.get("/admin/api/queue/item-1", () =>
      ok(
        itemView(
          queueItem({ rater_kind: "web", rater: "web:0123456789ab", rater_name: "Carol" }),
          callDetail({ question: "Does lifelink stack?" }),
        ),
      ),
    );
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await expect(page.locator(".admin-comment")).toContainText("It cites the wrong rule.");
    await expect(badges(page)).toHaveText([admin.tagName.bad_citation]);
    await expect(page.getByText(admin.taggedBy.model)).toBeVisible();
    await expect(statusFact(page)).toHaveText(admin.statusName.open);
    await expect(page.getByText("No. Multiple instances are redundant.")).toBeVisible();
    await expect(page.getByRole("link", { name: admin.openCall })).toHaveAttribute(
      "href",
      "/admin/calls/a",
    );
    await expect(tagBox(page, admin.tagName.bad_citation)).toBeChecked();
    await expect(tagBox(page, admin.tagName.correction)).not.toBeChecked();
    await expect(note(page)).toHaveValue("");
  });

  test("an item that is not there is a note", async ({ page, api }) => {
    api.get("/admin/api/queue/gone", () => refusal(404, "No such feedback item."));
    await page.goto(`/admin/feedback/gone#token=${ADMIN_TOKEN}`);
    await expect(page.getByText(admin.itemMissingTitle)).toBeVisible();
    await expect(page.getByText("No such feedback item.")).toBeVisible();
  });

  test("a rating whose comment was withdrawn has no tag form", async ({ page, api }) => {
    api.get("/admin/api/queue/item-1", () =>
      ok(itemView(queueItem({ comment: null, commented_at: null, tags: [], tagged_by: null }))),
    );
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await expect(page.getByText(admin.commentNone)).toBeVisible();
    await expect(tagsSection(page)).toHaveCount(0);
    await expect(resolve(page)).toBeVisible();
  });

  test("saving tags sends the ticked ones for the comment shown", async ({ page, api }) => {
    const saving = gate();
    const item = queueItem();
    const save = keep(api, item);
    api.post("/admin/api/queue/item-1/tags", async (asked) => {
      await saving.wait;
      const tags = (asked.body as { tags: FeedbackTag[] }).tags;
      return save({ tags, tagged_by: "operator" });
    });
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await tagBox(page, admin.tagName.bad_citation).uncheck();
    // Ticked out of order: what is sent is in the tags' own order.
    await tagBox(page, admin.tagName.other).check();
    await tagBox(page, admin.tagName.correction).check();
    await saveTags(page).click();
    await expect(page.getByRole("button", { name: admin.saving })).toBeDisabled();
    // Locked while the save is out: its answer replaces what is ticked.
    await expect(tagBox(page, admin.tagName.junk)).toBeDisabled();

    saving.open();
    await expect(tagsSection(page).getByRole("status")).toHaveText(admin.tagsSaved);
    await expect(saveTags(page)).toBeEnabled();
    await expect(badges(page)).toHaveText([admin.tagName.correction, admin.tagName.other]);
    await expect(page.getByText(admin.taggedBy.operator)).toBeVisible();
    await expect(tagBox(page, admin.tagName.correction)).toBeChecked();
    await expect(tagBox(page, admin.tagName.other)).toBeChecked();
    await expect(tagBox(page, admin.tagName.bad_citation)).not.toBeChecked();
    const [sent] = api.requests("POST", "/admin/api/queue/item-1/tags");
    expect(sent?.body).toEqual({ tags: ["correction", "other"], seen: "2026-12-14T16:00:00Z" });
    expect(sent?.headers.authorization).toBe(`Bearer ${ADMIN_TOKEN}`);
  });

  test("no tag ticked sends nothing and says to tick one", async ({ page, api }) => {
    api.get("/admin/api/queue/item-1", () => ok(itemView(queueItem())));
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await tagBox(page, admin.tagName.bad_citation).uncheck();
    await saveTags(page).click();
    await expect(tagsSection(page).getByRole("status")).toHaveText(admin.tagsNeedOne);
    await settle(page, api);
    expect(api.requests("POST", "/admin/api/queue/item-1/tags")).toHaveLength(0);
  });

  test("a comment that changed meanwhile is refused, and the form says why", async ({
    page,
    api,
  }) => {
    api.get("/admin/api/queue/item-1", () => ok(itemView(queueItem())));
    api.post("/admin/api/queue/item-1/tags", () =>
      refusal(409, "The rater has changed the comment. Reload to see it."),
    );
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await tagBox(page, admin.tagName.correction).check();
    await saveTags(page).click();
    await expect(tagsSection(page).getByRole("alert")).toContainText(
      "The rater has changed the comment. Reload to see it.",
    );
    await expect(tagsSection(page).getByRole("status")).toHaveCount(0);
    await expect(saveTags(page)).toBeEnabled();
    await expect(badges(page)).toHaveText([admin.tagName.bad_citation]);
    // What the operator ticked is still ticked.
    await expect(tagBox(page, admin.tagName.correction)).toBeChecked();
  });

  test("a token refused on a save goes back to the token screen", async ({ page, api }) => {
    api.get("/admin/api/queue/item-1", () => ok(itemView(queueItem())));
    api.post("/admin/api/queue/item-1/tags", () =>
      refusal(401, "That token is not this instance's."),
    );
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await saveTags(page).click();
    await expect(page.getByText(admin.badTokenTitle)).toBeVisible();
    expect(await page.evaluate(() => sessionStorage.getItem("judgebot-admin-token"))).toBeNull();
  });

  test("a late refusal of an old token leaves the new one", async ({ page, api }) => {
    const saving = gate();
    api.get("/admin/api/calls", () => ok({ calls: [], next: null, models: [] }));
    api.get("/admin/api/queue/item-1", () => ok(itemView(queueItem())));
    api.post("/admin/api/queue/item-1/tags", async () => {
      await saving.wait;
      return refusal(401, "That token is not this instance's.");
    });
    await page.goto("/admin/feedback/item-1#token=an-older-token-0123456789abcdef");
    await note(page).fill("Half a note");
    await tagBox(page, admin.tagName.correction).check();
    await saveTags(page).click();
    await expect(page.getByRole("button", { name: admin.saving })).toBeDisabled();
    await page.evaluate((token) => {
      window.location.hash = `token=${token}`;
    }, ADMIN_TOKEN);
    await expect.poll(() => api.requests("GET", "/admin/api/queue/item-1").length).toBe(2);
    // The item is read again with it, and its forms stand: still locked by
    // the save that is out, with what was typed.
    await expect(note(page)).toHaveValue("Half a note");
    await expect(resolve(page)).toBeDisabled();
    saving.open();
    await settle(page, api);
    await expect(page.getByText(admin.badTokenTitle)).toHaveCount(0);
    await expect(page.locator(".admin-comment")).toBeVisible();
    // The save did not happen, and the form says so.
    await expect(tagsSection(page).getByRole("alert")).toContainText(
      "That token is not this instance's.",
    );
    await expect(page.getByText(admin.tagsSaved)).toHaveCount(0);
    await expect(tagBox(page, admin.tagName.correction)).toBeChecked();
    await expect(note(page)).toHaveValue("Half a note");
    await expect(resolve(page)).toBeEnabled();
    expect(await page.evaluate(() => sessionStorage.getItem("judgebot-admin-token"))).toBe(
      ADMIN_TOKEN,
    );
  });

  test("resolving needs a note, and sends it with what fixed it", async ({ page, api }) => {
    const saving = gate();
    const item = queueItem();
    const save = keep(api, item);
    api.post("/admin/api/queue/item-1/resolve", async (asked) => {
      await saving.wait;
      const body = asked.body as { note: string; fixed_by?: string };
      return save({
        status: "resolved",
        resolved_at: "2026-12-15T10:00:00Z",
        note: body.note,
        fixed_by: body.fixed_by ?? null,
      });
    });
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await resolve(page).click();
    await expect(note(page)).toBeFocused();
    await note(page).fill("   ");
    await resolve(page).click();
    await expect(note(page)).toBeFocused();
    await settle(page, api);
    expect(api.requests("POST", "/admin/api/queue/item-1/resolve")).toHaveLength(0);

    await note(page).fill(" The alias pointed at the wrong card. ");
    await fixedBy(page).fill("aliases.yaml");
    await resolve(page).click();
    await expect(page.getByRole("button", { name: admin.saving })).toBeDisabled();
    await expect(dismiss(page)).toBeDisabled();
    // Locked while the close is out: its answer replaces what they hold.
    await expect(note(page)).toHaveAttribute("readonly");
    await expect(fixedBy(page)).toHaveAttribute("readonly");

    saving.open();
    await expect(closeSection(page).getByRole("status")).toHaveText(admin.closed("resolved"));
    await expect(statusFact(page)).toHaveText(admin.statusName.resolved);
    await expect(resolve(page)).toBeEnabled();
    await expect(note(page)).toHaveValue("The alias pointed at the wrong card.");
    await expect(fixedBy(page)).toHaveValue("aliases.yaml");
    expect(api.requests("POST", "/admin/api/queue/item-1/resolve")[0]?.body).toEqual({
      note: "The alias pointed at the wrong card.",
      fixed_by: "aliases.yaml",
    });
  });

  test("one form's save locks the other until it is answered", async ({ page, api }) => {
    const saving = gate();
    const save = keep(api, queueItem());
    api.post("/admin/api/queue/item-1/tags", async () => {
      await saving.wait;
      return save({ tags: ["correction"], tagged_by: "operator" });
    });
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await tagBox(page, admin.tagName.correction).check();
    await saveTags(page).click();
    await expect(page.getByRole("button", { name: admin.saving })).toHaveCount(1);
    await expect(resolve(page)).toBeDisabled();
    await expect(dismiss(page)).toBeDisabled();
    await expect(note(page)).toHaveAttribute("readonly");
    // Nothing else waits for it.
    await page.getByRole("combobox", { name: en.themeLabel }).selectOption("dark");
    await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");

    saving.open();
    await expect(tagsSection(page).getByRole("status")).toHaveText(admin.tagsSaved);
    await expect(badges(page)).toHaveText([admin.tagName.correction]);
    await expect(resolve(page)).toBeEnabled();
    await expect(note(page)).not.toHaveAttribute("readonly");
    // The answer is the item: it is not read again.
    expect(api.requests("GET", "/admin/api/queue/item-1")).toHaveLength(1);
  });

  test("a save answered once the token screen is up is over quietly", async ({ page, api }) => {
    const saving = gate();
    const save = keep(api, queueItem());
    api.get("/admin/api/calls", () => refusal(401, "That token is not this instance's."));
    api.post("/admin/api/queue/item-1/resolve", async () => {
      await saving.wait;
      return save({ status: "resolved", note: "Done." });
    });
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await note(page).fill("Done.");
    await resolve(page).click();
    await page.getByRole("navigation", { name: admin.navLabel }).getByText(admin.navCalls).click();
    await expect(page.getByText(admin.badTokenTitle)).toBeVisible();
    saving.open();
    // The suite fails on an unhandled rejection.
    await settle(page, api);
    await expect(page.getByText(admin.badTokenTitle)).toBeVisible();
  });

  test("dismissing sends the note alone", async ({ page, api }) => {
    const item = queueItem();
    const save = keep(api, item);
    api.post("/admin/api/queue/item-1/dismiss", (asked) =>
      save({
        status: "dismissed",
        resolved_at: "2026-12-15T10:00:00Z",
        note: (asked.body as { note: string }).note,
      }),
    );
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await dismiss(page).click();
    await expect(note(page)).toBeFocused();
    await note(page).fill("Not about the answer.");
    await dismiss(page).click();
    await expect(closeSection(page).getByRole("status")).toHaveText(admin.closed("dismissed"));
    await expect(statusFact(page)).toHaveText(admin.statusName.dismissed);
    expect(api.requests("POST", "/admin/api/queue/item-1/dismiss")[0]?.body).toEqual({
      note: "Not about the answer.",
    });
  });

  test("a close that fails leaves the item open and says why", async ({ page, api }) => {
    api.get("/admin/api/queue/item-1", () => ok(itemView(queueItem())));
    api.post("/admin/api/queue/item-1/resolve", () => refusal(503, "Down for an upgrade."));
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await note(page).fill("Fixed the alias.");
    await resolve(page).click();
    await expect(closeSection(page).getByRole("alert")).toContainText("Down for an upgrade.");
    await expect(statusFact(page)).toHaveText(admin.statusName.open);
    await expect(resolve(page)).toBeEnabled();
    await expect(note(page)).toHaveValue("Fixed the alias.");
  });

  test("what one form holds unsent survives the other form's save", async ({ page, api }) => {
    const item = queueItem();
    const save = keep(api, item);
    api.post("/admin/api/queue/item-1/tags", (asked) =>
      save({ tags: (asked.body as { tags: FeedbackTag[] }).tags, tagged_by: "operator" }),
    );
    api.post("/admin/api/queue/item-1/resolve", (asked) =>
      save({
        tags: ["correction"],
        status: "resolved",
        note: (asked.body as { note: string }).note,
      }),
    );
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    // A note typed but not sent, then the tags saved: the note is still there.
    await note(page).fill("Half a note");
    await fixedBy(page).fill("aliases.yaml");
    await tagBox(page, admin.tagName.bad_citation).uncheck();
    await tagBox(page, admin.tagName.correction).check();
    await saveTags(page).click();
    await expect(tagsSection(page).getByRole("status")).toHaveText(admin.tagsSaved);
    await expect(badges(page)).toHaveText([admin.tagName.correction]);
    await expect(note(page)).toHaveValue("Half a note");
    await expect(fixedBy(page)).toHaveValue("aliases.yaml");

    // A tag ticked but not saved, then the item resolved: the tick is still there.
    await tagBox(page, admin.tagName.other).check();
    await resolve(page).click();
    await expect(closeSection(page).getByRole("status")).toHaveText(admin.closed("resolved"));
    await expect(tagBox(page, admin.tagName.other)).toBeChecked();
    await expect(tagBox(page, admin.tagName.correction)).toBeChecked();
    await expect(tagsSection(page).getByRole("status")).toHaveText(admin.tagsSaved);
  });

  test("the tags form shows what is stored until a box is touched", async ({ page, api }) => {
    const item = queueItem({ tags: [], tagged_by: null, tag_wait: "pending" });
    const save = keep(api, item);
    // The tagging model's tags arrive with the close's answer.
    api.post("/admin/api/queue/item-1/resolve", () =>
      save({ status: "resolved", note: "Done.", tags: ["spam"], tag_wait: "none" }),
    );
    // The server stores the tags as it sees fit, and the form shows those.
    api.post("/admin/api/queue/item-1/tags", () =>
      save({ status: "resolved", note: "Done.", tags: ["spam"], tagged_by: "operator" }),
    );
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await expect(tagBox(page, admin.tagName.spam)).not.toBeChecked();
    await note(page).fill("Done.");
    await resolve(page).click();
    await expect(closeSection(page).getByRole("status")).toHaveText(admin.closed("resolved"));
    await expect(badges(page)).toHaveText([admin.tagName.spam]);
    await expect(tagBox(page, admin.tagName.spam)).toBeChecked();

    await tagBox(page, admin.tagName.other).check();
    await saveTags(page).click();
    await expect(tagsSection(page).getByRole("status")).toHaveText(admin.tagsSaved);
    expect(api.requests("POST", "/admin/api/queue/item-1/tags")[0]?.body).toEqual({
      tags: ["spam", "other"],
      seen: "2026-12-14T16:00:00Z",
    });
    await expect(tagBox(page, admin.tagName.spam)).toBeChecked();
    await expect(tagBox(page, admin.tagName.other)).not.toBeChecked();
    await expect(tagBox(page, admin.tagName.spam)).toBeEnabled();
  });

  test("ticks made on one comment are not sent as tags for the next", async ({ page, api }) => {
    const item = queueItem();
    const save = keep(api, item);
    // The rater rewrote the comment meanwhile; the close's answer brings it.
    api.post("/admin/api/queue/item-1/resolve", () =>
      save({
        status: "resolved",
        note: "Done.",
        comment: "A different complaint.",
        commented_at: "2026-12-15T09:00:00Z",
        tags: ["junk"],
      }),
    );
    api.post("/admin/api/queue/item-1/tags", (asked) =>
      (asked.body as { seen: string }).seen === "2026-12-15T09:00:00Z"
        ? save({ tags: (asked.body as { tags: FeedbackTag[] }).tags })
        : refusal(409, "The rater has changed the comment. Reload to see it."),
    );
    await page.goto(`/admin/feedback/item-1#token=${ADMIN_TOKEN}`);
    await tagBox(page, admin.tagName.correction).check();
    await note(page).fill("Done.");
    await resolve(page).click();
    await expect(page.locator(".admin-comment")).toContainText("A different complaint.");
    // The ticks are still the operator's, made on the comment before.
    await expect(tagBox(page, admin.tagName.correction)).toBeChecked();
    await expect(tagBox(page, admin.tagName.bad_citation)).toBeChecked();
    await expect(tagBox(page, admin.tagName.junk)).not.toBeChecked();

    await saveTags(page).click();
    await expect(tagsSection(page).getByRole("alert")).toContainText(
      "The rater has changed the comment. Reload to see it.",
    );
    expect(api.requests("POST", "/admin/api/queue/item-1/tags")[0]?.body).toEqual({
      tags: ["correction", "bad_citation"],
      seen: "2026-12-14T16:00:00Z",
    });
    await expect(badges(page)).toHaveText([admin.tagName.junk]);
  });

  test("a save that answers after another item was opened does not land on it", async ({
    page,
    api,
  }) => {
    const saving = gate();
    const first = queueItem({ id: "item-1", question: "The first item's question" });
    const second = queueItem({
      id: "item-2",
      question: "The second item's question",
      comment: "A different comment.",
      tags: ["correction"],
    });
    api.get("/admin/api/queue", () => ok(queuePage([first, second])));
    api.get("/admin/api/queue/item-1", () => ok(itemView(first)));
    api.get("/admin/api/queue/item-2", () => ok(itemView(second)));
    api.post("/admin/api/queue/item-1/resolve", async () => {
      await saving.wait;
      return ok({ ...first, status: "resolved", note: "Done." });
    });
    await page.goto(`/admin/feedback#token=${ADMIN_TOKEN}`);
    await rows(page).nth(0).click();
    await note(page).fill("Done.");
    await resolve(page).click();
    await expect(page.getByRole("button", { name: admin.saving })).toBeDisabled();

    await page.locator(".back a").click();
    await rows(page).nth(1).click();
    await expect(page).toHaveURL("/admin/feedback/item-2");
    await expect(page.locator(".admin-comment")).toContainText("A different comment.");

    saving.open();
    await settle(page, api);
    await expect(statusFact(page)).toHaveText(admin.statusName.open);
    await expect(page.locator(".admin-comment")).toContainText("A different comment.");
    await expect(note(page)).toHaveValue("");
    await expect(closeSection(page).getByRole("status")).toHaveCount(0);
    await expect(resolve(page)).toBeEnabled();
    await expect(badges(page)).toHaveText([admin.tagName.correction]);
  });

  test("a jump through history to another item mid-save starts it afresh", async ({
    page,
    api,
  }) => {
    const saving = gate();
    const first = queueItem({ id: "item-1", comment: "The first comment." });
    const second = queueItem({ id: "item-2", comment: "The second comment.", tags: ["other"] });
    api.get("/admin/api/queue", () => ok(queuePage([first, second])));
    api.get("/admin/api/queue/item-1", () => ok(itemView(first)));
    api.get("/admin/api/queue/item-2", () => ok(itemView(second)));
    api.post("/admin/api/queue/item-1/resolve", async () => {
      await saving.wait;
      return ok({ ...first, status: "resolved", note: "Done." });
    });
    // The list, item 2, the list again, item 1: two steps back is item 2,
    // with no page between them, so the item's page itself stays.
    await page.goto(`/admin/feedback#token=${ADMIN_TOKEN}`);
    await rows(page).nth(1).click();
    await expect(page.locator(".admin-comment")).toContainText("The second comment.");
    await page.locator(".back a").click();
    await rows(page).nth(0).click();
    await expect(page.locator(".admin-comment")).toContainText("The first comment.");
    await note(page).fill("Done.");
    await resolve(page).click();
    await expect(page.getByRole("button", { name: admin.saving })).toBeDisabled();

    await page.evaluate(() => window.history.go(-2));
    await expect(page).toHaveURL("/admin/feedback/item-2");
    await expect(page.locator(".admin-comment")).toContainText("The second comment.");
    // Its forms are its own: nothing is being saved here, and nothing typed.
    await expect(resolve(page)).toBeEnabled();
    await expect(note(page)).toHaveValue("");

    saving.open();
    await settle(page, api);
    // Item 2 was read when first opened and on the way back, not by the save.
    expect(api.requests("GET", "/admin/api/queue/item-2")).toHaveLength(2);
    await expect(statusFact(page)).toHaveText(admin.statusName.open);
    await expect(page.locator(".admin-comment")).toContainText("The second comment.");
    await expect(closeSection(page).getByRole("status")).toHaveCount(0);
    await expect(resolve(page)).toBeEnabled();
    await expect(note(page)).toHaveValue("");
    await expect(badges(page)).toHaveText([admin.tagName.other]);
  });

  test("another item reached through history starts with fresh forms", async ({ page, api }) => {
    const first = queueItem({ id: "item-1", comment: "The first comment." });
    const second = queueItem({ id: "item-2", comment: "The second comment.", tags: ["other"] });
    api.get("/admin/api/queue", () => ok(queuePage([first, second])));
    api.get("/admin/api/queue/item-1", () => ok(itemView(first)));
    api.get("/admin/api/queue/item-2", () => ok(itemView(second)));
    api.post("/admin/api/queue/item-1/tags", (asked) =>
      ok({ ...first, tags: (asked.body as { tags: typeof first.tags }).tags }),
    );
    await page.goto(`/admin/feedback#token=${ADMIN_TOKEN}`);
    await rows(page).nth(0).click();
    await tagBox(page, admin.tagName.correction).check();
    await saveTags(page).click();
    await expect(tagsSection(page).getByRole("status")).toHaveText(admin.tagsSaved);
    await note(page).fill("A note not yet sent.");

    await page.goBack();
    await rows(page).nth(1).click();
    await expect(page.locator(".admin-comment")).toContainText("The second comment.");
    await expect(tagsSection(page).getByRole("status")).toHaveCount(0);
    await expect(tagBox(page, admin.tagName.other)).toBeChecked();
    await expect(tagBox(page, admin.tagName.correction)).not.toBeChecked();
    await expect(note(page)).toHaveValue("");
  });
});
