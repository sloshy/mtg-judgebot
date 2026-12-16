// Rating an answer from the web: the two buttons, the comment form, the
// "you already rated this" step, and where the focus goes after each.

import type { Page } from "@playwright/test";
import { en } from "../src/messages";
import { about, answer, entry, thread } from "./helpers/data";
import { expect, gate, ok, test } from "./helpers/test";

const correct = (page: Page) =>
  page.getByRole("button", { name: en.scoreName.correct, exact: true });
const incorrect = (page: Page) =>
  page.getByRole("button", { name: en.scoreName.incorrect, exact: true });
const form = (page: Page) => page.locator("form.rate-form");
const comment = (page: Page) => form(page).locator("textarea");
const status = (page: Page) => page.locator(".rate [role=status]");

const rated = (score: "correct" | "incorrect", replaced: "correct" | "incorrect" | null = null) =>
  ok({ kind: "rated", message: `Recorded: ${score}.`, score, replaced });

test.beforeEach(async ({ api }) => {
  api.get("/api/calls/a", () => ok(thread(entry({ id: "a" }))));
});

test("Correct is recorded on the click, and a comment can follow", async ({ page, api }) => {
  const sending = gate();
  api.post("/api/calls/a/feedback", async () => {
    await sending.wait;
    return rated("correct");
  });
  await page.goto("/calls/a");
  await expect(correct(page)).not.toHaveAttribute("aria-pressed");
  await expect(incorrect(page)).toHaveAttribute("aria-pressed", "false");
  await expect(incorrect(page)).toHaveAttribute("aria-expanded", "false");

  await correct(page).click();
  await expect(status(page)).toHaveText(en.rateSending);
  await expect(correct(page)).toBeDisabled();
  await expect(incorrect(page)).toBeDisabled();

  sending.open();
  await expect(status(page)).toHaveText("Recorded: correct.");
  await expect(correct(page)).toBeEnabled();
  await expect(correct(page)).toBeFocused();
  expect(api.requests("POST", "/api/calls/a/feedback")[0]?.body).toMatchObject({
    score: "correct",
    locale: "en",
  });
  const sent = api.requests("POST", "/api/calls/a/feedback")[0]?.body as Record<string, unknown>;
  expect(sent.session_id).toMatch(/^[0-9a-f-]{36}$/);
  expect(sent.comment).toBeUndefined();
  expect(sent.replace).toBeUndefined();
  // The page's count of the web's ratings has it.
  await expect(page.getByRole("button", { name: en.includeWebRatings(1) })).toBeVisible();

  await page.getByRole("button", { name: en.rateAddComment }).click();
  await expect(form(page)).toHaveAttribute("aria-label", en.rateFormTitle("correct"));
  await expect(comment(page)).toBeFocused();
  // Only spaces: nothing is sent and the comment keeps the focus.
  await comment(page).fill("   ");
  await form(page).getByRole("button", { name: en.rateSend }).click();
  await expect(comment(page)).toBeFocused();
  expect(api.requests("POST", "/api/calls/a/feedback")).toHaveLength(1);

  await comment(page).fill("It could cite 702.15b too.");
  await form(page).getByRole("button", { name: en.rateSend }).click();
  await expect(status(page)).toHaveText("Recorded: correct.");
  await expect(form(page)).toHaveCount(0);
  await expect(correct(page)).toBeFocused();
  // With a comment on record there is nothing more to add.
  await expect(page.getByRole("button", { name: en.rateAddComment })).toHaveCount(0);
  expect(api.requests("POST", "/api/calls/a/feedback")[1]?.body).toMatchObject({
    score: "correct",
    comment: "It could cite 702.15b too.",
  });
});

test("Incorrect opens a form whose comment and name are sent with it", async ({ page, api }) => {
  api.post("/api/calls/a/feedback", () => rated("incorrect"));
  await page.goto("/calls/a");
  await incorrect(page).click();
  await expect(form(page)).toHaveAttribute("aria-label", en.rateFormTitle("incorrect"));
  await expect(comment(page)).toBeFocused();
  await expect(incorrect(page)).toHaveAttribute("aria-pressed", "true");
  await expect(incorrect(page)).toHaveAttribute("aria-expanded", "true");
  await expect(form(page).getByText(en.rateFormNote)).toBeVisible();
  expect(api.requests("POST", "/api/calls/a/feedback")).toHaveLength(0);

  await comment(page).fill("  It quotes the wrong rule. ");
  await form(page).locator("input[name=name]").fill("Carol");
  await form(page).getByRole("button", { name: en.rateSend }).click();
  await expect(status(page)).toHaveText("Recorded: incorrect.");
  await expect(form(page)).toHaveCount(0);
  await expect(incorrect(page)).toBeFocused();
  await expect(incorrect(page)).toHaveAttribute("aria-pressed", "false");
  const sent = api.requests("POST", "/api/calls/a/feedback")[0]?.body as Record<string, unknown>;
  expect(sent).toMatchObject({
    score: "incorrect",
    comment: "It quotes the wrong rule.",
    name: "Carol",
  });
});

test("an Incorrect with nothing said sends no name", async ({ page, api }) => {
  api.post("/api/calls/a/feedback", () => rated("incorrect"));
  await page.goto("/calls/a");
  await incorrect(page).click();
  await form(page).locator("input[name=name]").fill("Carol");
  await comment(page).press("Enter");
  await form(page).getByRole("button", { name: en.rateSend }).click();
  await expect(status(page)).toHaveText("Recorded: incorrect.");
  const sent = api.requests("POST", "/api/calls/a/feedback")[0]?.body as Record<string, unknown>;
  expect(sent.score).toBe("incorrect");
  expect(sent.comment).toBeUndefined();
  expect(sent.name).toBeUndefined();
});

test("Escape and Cancel close the form and return to its button", async ({ page, api }) => {
  await page.goto("/calls/a");
  await incorrect(page).click();
  await comment(page).fill("Never mind");
  await comment(page).press("Escape");
  await expect(form(page)).toHaveCount(0);
  await expect(incorrect(page)).toBeFocused();
  await expect(incorrect(page)).toHaveAttribute("aria-expanded", "false");

  await incorrect(page).click();
  // A form opened again starts empty.
  await expect(comment(page)).toHaveValue("");
  await form(page).getByRole("button", { name: en.rateCancel }).click();
  await expect(form(page)).toHaveCount(0);
  await expect(incorrect(page)).toBeFocused();
  expect(api.requests("POST", "/api/calls/a/feedback")).toHaveLength(0);
});

test("an earlier rating is replaced only after the visitor says so", async ({ page, api }) => {
  api.post("/api/calls/a/feedback", (asked) =>
    (asked.body as { replace?: boolean }).replace === true
      ? rated("incorrect", "correct")
      : {
          status: 409,
          body: {
            kind: "confirm",
            message: "You rated this Correct before. Replace it?",
            earlier: { score: "correct", commented: true },
          },
        },
  );
  // The earlier Correct is already in the web's count the page was given.
  api.get("/api/calls/a", () =>
    ok(
      thread(
        entry({
          id: "a",
          ratings: {
            discord: { correct: 0, incorrect: 0 },
            web: { correct: 1, incorrect: 0 },
            judge: null,
          },
        }),
      ),
    ),
  );
  await page.goto("/calls/a");
  await page.getByRole("button", { name: en.includeWebRatings(1) }).click();
  await expect(page.locator(".ratings")).toContainText("Rated 1 correct, 0 incorrect.");
  await incorrect(page).click();
  await comment(page).fill("On second thought, wrong.");
  await form(page).getByRole("button", { name: en.rateSend }).click();

  await expect(page.locator(".rate-confirm")).toContainText(
    "You rated this Correct before. Replace it?",
  );
  const replace = page.getByRole("button", { name: en.rateReplace });
  await expect(replace).toBeFocused();
  await replace.click();
  await expect(status(page)).toHaveText("Recorded: incorrect.");
  await expect(page.locator(".rate-confirm")).toHaveCount(0);
  await expect(incorrect(page)).toBeFocused();
  // The count moves with the rating: one taken from Correct, one added to Incorrect.
  await expect(page.locator(".ratings")).toContainText("Rated 0 correct, 1 incorrect.");
  const requests = api.requests("POST", "/api/calls/a/feedback");
  expect(requests).toHaveLength(2);
  expect(requests[1]?.body).toMatchObject({
    score: "incorrect",
    comment: "On second thought, wrong.",
    replace: true,
  });
});

test("keeping an earlier rating sends nothing more", async ({ page, api }) => {
  api.post("/api/calls/a/feedback", () => ({
    status: 409,
    body: {
      kind: "confirm",
      message: "You rated this Incorrect before. Replace it?",
      earlier: { score: "incorrect", commented: true },
    },
  }));
  await page.goto("/calls/a");
  await correct(page).click();
  await expect(page.getByRole("button", { name: en.rateReplace })).toBeFocused();
  await page.getByRole("button", { name: en.rateKeep }).click();
  await expect(status(page)).toHaveText(en.rateKept(en.scoreName.incorrect, true));
  // Keep is gone with the question: the focus goes back to the button asked with.
  await expect(correct(page)).toBeFocused();
  await expect(page.getByRole("button", { name: en.rateAddComment })).toHaveCount(0);
  expect(api.requests("POST", "/api/calls/a/feedback")).toHaveLength(1);
});

test("keeping an earlier rating from the Incorrect form returns to Incorrect", async ({
  page,
  api,
}) => {
  api.post("/api/calls/a/feedback", () => ({
    status: 409,
    body: {
      kind: "confirm",
      message: "You rated this Correct before. Replace it?",
      earlier: { score: "correct", commented: false },
    },
  }));
  await page.goto("/calls/a");
  await incorrect(page).click();
  await form(page).getByRole("button", { name: en.rateSend }).click();
  await page.getByRole("button", { name: en.rateKeep }).click();
  await expect(status(page)).toHaveText(en.rateKept(en.scoreName.correct, false));
  await expect(incorrect(page)).toBeFocused();
});

test("a refused rating is said as a caution, and the same Correct as recorded", async ({
  page,
  api,
}) => {
  const replies = [
    { status: 429, body: { kind: "rate_limited", message: "Too many ratings. Wait a while." } },
    { status: 200, body: { kind: "already_rated", message: "Already recorded as Correct." } },
  ];
  api.post("/api/calls/a/feedback", () => replies.shift() ?? rated("correct"));
  await page.goto("/calls/a");
  await correct(page).click();
  await expect(status(page)).toHaveText("Too many ratings. Wait a while.");
  await expect(status(page)).toHaveClass(/rate-status-caution/);
  await expect(page.getByRole("button", { name: en.rateAddComment })).toHaveCount(0);

  await correct(page).click();
  await expect(status(page)).toHaveText("Already recorded as Correct.");
  await expect(status(page)).toHaveClass(/rate-status-ok/);
  await expect(page.getByRole("button", { name: en.rateAddComment })).toBeVisible();
});

test("an answer just given is rated under it in the chat", async ({ page, api }) => {
  api.get("/api/about", () => ok(about({ public_feedback: true })));
  api.post("/api/judge", () => ok(answer({ call: "call-1" })));
  api.post("/api/calls/call-1/feedback", () => rated("incorrect"));
  await page.goto("/");
  await page.locator(".composer textarea").fill("Does lifelink stack?");
  await page.locator(".composer textarea").press("Enter");
  await incorrect(page).click();
  await expect(form(page)).toHaveAttribute("id", "rate-call-1-form");
  await expect(incorrect(page)).toHaveAttribute("aria-controls", "rate-call-1-form");
  // Where the operator shows comments, the form says so.
  await expect(form(page).getByText(en.rateFormNotePublic)).toBeVisible();
  await form(page).getByRole("button", { name: en.rateSend }).click();
  await expect(status(page)).toHaveText("Recorded: incorrect.");
  await expect(incorrect(page)).toBeFocused();
});

test("no rating buttons where the server serves no ratings", async ({ page, api }) => {
  api.get("/api/about", () => ok(about({ ratings: false })));
  await page.goto("/calls/a");
  await expect(page.getByText(en.ratingsLine({ correct: 0, incorrect: 0 }, null))).toBeVisible();
  await expect(page.getByRole("group", { name: en.rateAsk })).toHaveCount(0);
});
