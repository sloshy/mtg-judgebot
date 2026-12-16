// /calls/<id>: one public call with its conversation.

import type { Page } from "@playwright/test";
import { en } from "../src/messages";
import { entry, feedPage, thread } from "./helpers/data";
import { expect, gate, ok, refusal, settle, test } from "./helpers/test";

const question = entry({ id: "a", question: "Does lifelink stack?", replies: 1 });
const reply = entry({
  id: "b",
  question: "Even with two sources?",
  answer: "Still once per source.",
  asked_at: "2026-12-14T15:40:00Z",
  depth: 2,
  reply_to: { id: "a", question: "Does lifelink stack?" },
});
const threadA = thread({ ...question, later: [reply] });
const threadB = thread({ ...reply, earlier: [question] });

const current = (page: Page) => page.locator(".thread-current");
const timeLink = (page: Page, id: string) => page.locator(`a.msg-time[href="/calls/${id}"]`);
const correct = (page: Page) =>
  page.getByRole("button", { name: en.scoreName.correct, exact: true });

test("a call is shown with the rest of its conversation", async ({ page, api }) => {
  api.get("/api/calls/b", () => ok(threadB));
  await page.goto("/calls/b");
  await expect(page.locator("article.exchange")).toHaveCount(2);
  await expect(current(page)).toContainText("Even with two sources?");
  await expect(current(page)).toContainText("Still once per source.");
  // Directly under what it replies to: it does not say so again.
  await expect(page.locator(".reply-context")).toHaveCount(0);
  await expect(current(page).getByText(en.replyNotRated)).toBeVisible();
  await expect(
    page.locator("article.exchange").nth(0).getByRole("group", { name: en.rateAsk }),
  ).toBeVisible();
  await expect(page.locator(".back a")).toHaveAttribute("href", "/feed");
  expect(api.requests("GET", "/api/calls/b")[0]?.query.toString()).toBe("locale=en");
});

test("a call with no conversation stands alone", async ({ page, api }) => {
  api.get("/api/calls/a", () => ok(thread({ ...question, replies: 0 })));
  await page.goto("/calls/a");
  await expect(page.locator("article.exchange")).toHaveCount(1);
  await expect(current(page)).toHaveCount(0);
  await expect(page.getByText("Does lifelink stack?")).toBeVisible();
});

test("a call that is not there is a note; another failure is an error", async ({ page, api }) => {
  api.get("/api/calls/gone", () => refusal(404, "No such answer, or it is no longer public."));
  api.get("/api/calls/broken", () => refusal(500, "The database is busy."));
  await page.goto("/calls/gone");
  await expect(page.getByText(en.callMissingTitle)).toBeVisible();
  await expect(page.getByText("No such answer, or it is no longer public.")).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);

  await page.goto("/calls/broken");
  await expect(page.getByRole("alert")).toContainText(en.replyTitle.error);
  await expect(page.getByRole("alert")).toContainText("The database is busy.");
});

test("a slow call does not land on the call opened after it", async ({ page, api }) => {
  const slow = gate();
  let readsOfB = 0;
  api.get("/api/calls/a", () => ok(threadA));
  api.get("/api/calls/b", async () => {
    readsOfB += 1;
    if (readsOfB > 1) await slow.wait;
    return ok(threadB);
  });
  await page.goto("/calls/b");
  await expect(current(page)).toContainText("Even with two sources?");
  await timeLink(page, "a").click();
  await expect(page).toHaveURL("/calls/a");
  await expect(current(page)).toContainText("Does lifelink stack?");

  // Back to b, whose answer is now held, then forward to a before it lands.
  await page.goBack();
  await expect(page).toHaveURL("/calls/b");
  await expect.poll(() => api.requests("GET", "/api/calls/b").length).toBe(2);
  // Another call: the one before is not shown under this address meanwhile.
  await expect(page.getByRole("status")).toContainText(en.loading);
  await expect(current(page)).toHaveCount(0);
  await page.goForward();
  await expect(page).toHaveURL("/calls/a");
  await expect.poll(() => api.requests("GET", "/api/calls/a").length).toBe(2);
  await expect(current(page)).toContainText("Does lifelink stack?");

  slow.open();
  await settle(page, api);
  await expect(current(page)).toContainText("Does lifelink stack?");
  await expect(page).toHaveURL("/calls/a");
});

test("after a missing call, the next shows that it is loading", async ({ page, api }) => {
  const slow = gate();
  api.get("/api/calls/a", async () => {
    if (api.requests("GET", "/api/calls/a").length > 1) await slow.wait;
    return ok(threadA);
  });
  api.get("/api/calls/b", () => refusal(404, "No such answer."));
  await page.goto("/calls/a");
  await timeLink(page, "b").click();
  await expect(page.getByText(en.callMissingTitle)).toBeVisible();
  await page.goBack();
  await expect(page.getByRole("status")).toContainText(en.loading);
  await expect(page.getByText(en.callMissingTitle)).toHaveCount(0);
  slow.open();
  await expect(current(page)).toContainText("Does lifelink stack?");
});

test("a rating's state starts afresh on another call's page", async ({ page, api }) => {
  api.get("/api/calls/a", () => ok(threadA));
  api.get("/api/calls/b", () => ok(threadB));
  api.post("/api/calls/a/feedback", () =>
    ok({ kind: "rated", message: "Thanks, recorded.", score: "correct", replaced: null }),
  );
  await page.goto("/calls/a");
  await correct(page).click();
  await expect(page.getByText("Thanks, recorded.")).toBeVisible();

  await timeLink(page, "b").click();
  await expect(current(page)).toContainText("Even with two sources?");
  await expect(page.getByText("Thanks, recorded.")).toHaveCount(0);
  await expect(correct(page)).toBeEnabled();
  await expect(page.getByRole("button", { name: en.rateAddComment })).toHaveCount(0);
});

test("the feed's link to a call opens it, and Back returns to the feed", async ({ page, api }) => {
  api.get("/api/feed", () => ok(feedPage([question])));
  api.get("/api/calls/a", () => ok(threadA));
  await page.goto("/feed");
  await page.locator("details.row summary").click();
  await page.getByRole("link", { name: en.replyCount(1) }).click();
  await expect(page).toHaveURL("/calls/a");
  await expect(current(page)).toContainText("Does lifelink stack?");
  await expect(page.locator("article.exchange")).toHaveCount(2);

  await page.goBack();
  await expect(page).toHaveURL("/feed");
  await expect(page.locator("details.row")).toHaveCount(1);
});
