// The question box: asking, a "did you mean…?" pick, a retry, replies, and
// what the page does while GET /api/about is slow or never answers.

import type { Page } from "@playwright/test";
import { en } from "../src/messages";
import { about, answer, entry, feedPage } from "./helpers/data";
import { expect, gate, ok, refusal, sent, settle, test } from "./helpers/test";

const box = (page: Page) => page.locator(".composer textarea");
const send = (page: Page) => page.locator(".composer .send");
const exchanges = (page: Page) => page.locator(".ask-view .exchange");
const tabs = (page: Page) => page.getByRole("navigation", { name: en.navLabel });

async function ask(page: Page, question: string): Promise<void> {
  await box(page).fill(question);
  await box(page).press("Enter");
}

test("an answer lands under its question and the box takes the focus back", async ({
  page,
  api,
}) => {
  const judging = gate();
  api.post("/api/judge", async () => {
    await judging.wait;
    return ok(answer({ answer: "Yes, it does." }));
  });
  await page.goto("/");
  await expect(page.locator("html")).toHaveAttribute("lang", "en");

  await ask(page, "Does lifelink stack?");
  await expect(box(page)).toBeDisabled();
  await expect(box(page)).toHaveValue("");
  await expect(send(page)).toBeDisabled();
  await expect(send(page)).toContainText(en.judging);
  await expect(exchanges(page).getByRole("status")).toContainText(en.thinking);

  judging.open();
  await expect(exchanges(page).getByText("Yes, it does.")).toBeVisible();
  await expect(exchanges(page).getByRole("status")).toHaveCount(0);
  await expect(box(page)).toBeEnabled();
  await expect(box(page)).toBeFocused();
  await expect(send(page)).toContainText(en.ask);

  const [asked] = api.requests("POST", "/api/judge");
  expect(asked?.body).toMatchObject({ question: "Does lifelink stack?", pins: [], locale: "en" });
  expect(sent(asked).session_id).toMatch(/^[0-9a-f-]{36}$/);
});

test("Shift+Enter adds a line and a blank question is not sent", async ({ page, api }) => {
  api.post("/api/judge", () => ok(answer()));
  await page.goto("/");
  await expect(send(page)).toBeDisabled();
  await box(page).fill("   ");
  await box(page).press("Enter");
  await box(page).fill("First line");
  await box(page).press("Shift+Enter");
  await box(page).pressSequentially("second line");
  await expect(box(page)).toHaveValue("First line\nsecond line");
  await settle(page, api);
  expect(api.requests("POST", "/api/judge")).toHaveLength(0);
});

test("an example fills the box and waits to be sent", async ({ page, api }) => {
  await page.goto("/");
  const example = en.examples[0] ?? "";
  await page.getByRole("button", { name: example }).click();
  await expect(box(page)).toHaveValue(example);
  await expect(box(page)).toBeFocused();

  // One example may replace another, but never what the visitor typed.
  const other = en.examples[3] ?? "";
  await page.getByRole("button", { name: other }).click();
  await expect(box(page)).toHaveValue(other);
  await box(page).fill("My own question");
  await page.getByRole("button", { name: example }).click();
  await expect(box(page)).toHaveValue("My own question");
  await settle(page, api);
  expect(api.requests("POST", "/api/judge")).toHaveLength(0);
});

test("a “did you mean…?” pick asks the same entry again with the span pinned", async ({
  page,
  api,
}) => {
  const second = gate();
  api.post("/api/judge", async (asked) => {
    const pins = (asked.body as { pins: unknown[] }).pins;
    if (pins.length === 0) {
      return ok({
        kind: "ambiguous",
        spans: [
          { query: "bob", choices: ["Dark Confidant", "Bob, Able Builder"], truncated: false },
        ],
      });
    }
    await second.wait;
    return ok(answer({ answer: "He loses two life." }));
  });
  await page.goto("/");
  await ask(page, "How much life does bob cost?");

  const choice = page.getByRole("button", { name: "Dark Confidant" });
  await expect(choice).toBeVisible();
  await expect(box(page)).toBeFocused();
  await choice.click();
  await expect(exchanges(page).getByText(en.pinned("bob", "Dark Confidant"))).toBeVisible();
  await expect(exchanges(page).getByRole("status")).toContainText(en.thinking);
  await expect(box(page)).toBeDisabled();

  second.open();
  await expect(exchanges(page).getByText("He loses two life.")).toBeVisible();
  await expect(exchanges(page)).toHaveCount(1);
  // The entry is the same one: its question stays over the new answer.
  await expect(exchanges(page).locator(".bubble-user")).toContainText(
    "How much life does bob cost?",
  );
  await expect(box(page)).toBeEnabled();
  await expect(box(page)).toBeFocused();

  const requests = api.requests("POST", "/api/judge");
  expect(requests).toHaveLength(2);
  expect(requests[1]?.body).toMatchObject({
    question: "How much life does bob cost?",
    pins: [{ span: "bob", name: "Dark Confidant" }],
  });
});

test("each pick is added to the ones before it, and a reply stays a reply", async ({
  page,
  api,
}) => {
  api.post("/api/judge", (asked) => {
    const body = sent(asked);
    if (body.reply_to === undefined) return ok(answer({ call: "call-1", depth: 1 }));
    const pins = body.pins as { span: string }[];
    if (pins.length === 0) {
      return ok({
        kind: "ambiguous",
        spans: [
          { query: "bob", choices: ["Dark Confidant"], truncated: false },
          { query: "goyf", choices: ["Tarmogoyf"], truncated: true },
        ],
      });
    }
    if (pins.length === 1) {
      return ok({
        kind: "ambiguous",
        spans: [{ query: "goyf", choices: ["Tarmogoyf"], truncated: true }],
      });
    }
    return ok(answer({ answer: "Two life.", call: "call-2", depth: 2, reply_to: "call-1" }));
  });
  await page.goto("/");
  await ask(page, "Does lifelink stack?");
  await exchanges(page).nth(0).getByRole("button", { name: en.reply }).click();
  await ask(page, "What if bob flips a goyf?");

  const reply = exchanges(page).nth(1);
  await expect(reply.getByText(en.askAfter(["goyf"]))).toBeVisible();
  await reply.getByRole("button", { name: "Dark Confidant" }).click();
  await expect(reply.getByText(en.choicesTruncated)).toBeVisible();
  await reply.getByRole("button", { name: "Tarmogoyf" }).click();
  await expect(reply.getByText("Two life.")).toBeVisible();
  await expect(reply.locator(".pin")).toHaveText([
    en.pinned("bob", "Dark Confidant"),
    en.pinned("goyf", "Tarmogoyf"),
  ]);
  await expect(reply.locator(".bubble-user")).toContainText("What if bob flips a goyf?");
  await expect(reply.locator(".reply-context")).toContainText("Does lifelink stack?");
  await expect(exchanges(page)).toHaveCount(2);
  // A pick keeps the reply: the box did not take it back.
  await expect(page.locator("#replying-to")).toHaveCount(0);

  const requests = api.requests("POST", "/api/judge");
  expect(requests).toHaveLength(4);
  expect(requests[2]?.body).toMatchObject({
    question: "What if bob flips a goyf?",
    reply_to: "call-1",
    pins: [{ span: "bob", name: "Dark Confidant" }],
  });
  expect(requests[3]?.body).toMatchObject({
    question: "What if bob flips a goyf?",
    reply_to: "call-1",
    pins: [
      { span: "bob", name: "Dark Confidant" },
      { span: "goyf", name: "Tarmogoyf" },
    ],
  });
});

test("a maintenance reply offers a retry that asks the entry again", async ({ page, api }) => {
  let closed = true;
  api.post("/api/judge", () =>
    closed
      ? {
          status: 503,
          body: { kind: "maintenance", message: "Upgrading. Back soon.", retry_after_secs: 30 },
        }
      : ok(answer({ answer: "Open again." })),
  );
  await page.goto("/");
  await ask(page, "Does lifelink stack?");
  await expect(exchanges(page).getByText(en.replyTitle.maintenance)).toBeVisible();
  await expect(exchanges(page).getByText("Upgrading. Back soon.")).toBeVisible();

  closed = false;
  await page.getByRole("button", { name: en.tryAgain }).click();
  await expect(exchanges(page).getByText("Open again.")).toBeVisible();
  await expect(exchanges(page)).toHaveCount(1);
  await expect(exchanges(page).locator(".bubble-user")).toContainText("Does lifelink stack?");
  await expect(box(page)).toBeFocused();
  const requests = api.requests("POST", "/api/judge");
  expect(requests).toHaveLength(2);
  expect(requests[1]?.body).toMatchObject({ question: "Does lifelink stack?", pins: [] });
});

test("a reply the server cannot take yet is retried as the same reply", async ({ page, api }) => {
  let closed = false;
  api.post("/api/judge", (asked) => {
    if (sent(asked).reply_to === undefined) return ok(answer({ call: "call-1", depth: 1 }));
    return closed
      ? {
          status: 503,
          body: { kind: "maintenance", message: "Upgrading. Back soon.", retry_after_secs: 30 },
        }
      : ok(answer({ answer: "Still once.", call: "call-2", depth: 2, reply_to: "call-1" }));
  });
  await page.goto("/");
  await ask(page, "Does lifelink stack?");
  await exchanges(page).nth(0).getByRole("button", { name: en.reply }).click();
  closed = true;
  await ask(page, "Even with two sources?");
  const reply = exchanges(page).nth(1);
  await expect(reply.getByText("Upgrading. Back soon.")).toBeVisible();
  // It has its own way to be sent again, so the box does not take it back.
  await expect(page.locator("#replying-to")).toHaveCount(0);
  await expect(box(page)).toHaveValue("");

  closed = false;
  await reply.getByRole("button", { name: en.tryAgain }).click();
  await expect(reply.getByText("Still once.")).toBeVisible();
  await expect(reply.locator(".reply-context")).toContainText("Does lifelink stack?");
  expect(api.requests("POST", "/api/judge")[2]?.body).toMatchObject({
    question: "Even with two sources?",
    reply_to: "call-1",
  });
});

test("a refusal, a missing card and an unreadable reply are each a notice", async ({
  page,
  api,
}) => {
  const replies = [
    { status: 429, body: { kind: "rate_limited", message: "Six questions per ten minutes." } },
    { status: 200, body: { kind: "not_found", names: ["Blood Artits"] } },
    { status: 502, body: "<html>bad gateway</html>" },
  ];
  api.post("/api/judge", () => replies.shift() ?? refusal(500, "no more replies"));
  await page.goto("/");

  await ask(page, "First");
  await expect(exchanges(page).nth(0).getByText(en.replyTitle.rate_limited)).toBeVisible();
  await expect(exchanges(page).nth(0).getByText("Six questions per ten minutes.")).toBeVisible();

  await ask(page, "Second");
  await expect(exchanges(page).nth(1).getByText(en.replyTitle.not_found)).toBeVisible();
  await expect(
    exchanges(page)
      .nth(1)
      .getByText(en.notFound(["Blood Artits"])),
  ).toBeVisible();

  await ask(page, "Third");
  await expect(exchanges(page).nth(2).getByText(en.replyTitle.error)).toBeVisible();
  await expect(exchanges(page).nth(2).getByText(en.strangeReply(502))).toBeVisible();
  await expect(box(page)).toBeFocused();
});

test.describe("replies", () => {
  test("a reply is sent with the call it replies to and is not rated", async ({ page, api }) => {
    api.post("/api/judge", (asked) => {
      const body = asked.body as { reply_to?: string };
      return body.reply_to === undefined
        ? ok(answer({ answer: "Each instance is redundant.", call: "call-1", depth: 1 }))
        : ok(
            answer({
              answer: "Still once.",
              call: "call-2",
              depth: 2,
              reply_to: "call-1",
              citations: [],
            }),
          );
    });
    await page.goto("/");
    await ask(page, "Does lifelink stack?");
    await expect(exchanges(page).getByText("Each instance is redundant.")).toBeVisible();

    await exchanges(page).nth(0).getByRole("button", { name: en.reply }).click();
    await expect(page.locator("#replying-to")).toContainText(en.replyingTo("Does lifelink stack?"));
    await expect(box(page)).toBeFocused();
    await expect(box(page)).toHaveAttribute("placeholder", en.replyPlaceholder);
    await expect(box(page)).toHaveAttribute("aria-describedby", "replying-to");
    await expect(send(page)).toContainText(en.sendReply);

    await ask(page, "Even with two sources?");
    const reply = exchanges(page).nth(1);
    await expect(reply.getByText("Still once.")).toBeVisible();
    await expect(page.locator("#replying-to")).toHaveCount(0);
    await expect(box(page)).toHaveAttribute("placeholder", en.placeholder);
    await expect(reply.locator(".reply-context")).toContainText(en.inReplyTo);
    await expect(reply.locator(".reply-context a")).toHaveAttribute("href", "/calls/call-1");
    await expect(reply.getByText(en.replyNotRated)).toBeVisible();
    await expect(reply.getByText(en.replyNoCitations)).toBeVisible();
    await expect(reply.getByRole("group", { name: en.rateAsk })).toHaveCount(0);
    // Depth 2 of 3: this one can be replied to as well.
    await expect(reply.getByRole("button", { name: en.reply })).toBeVisible();

    const requests = api.requests("POST", "/api/judge");
    expect(requests[1]?.body).toMatchObject({
      question: "Even with two sources?",
      reply_to: "call-1",
    });
  });

  test("a reply that is refused goes back to the box, still a reply", async ({ page, api }) => {
    api.post("/api/judge", (asked) => {
      const body = asked.body as { reply_to?: string };
      return body.reply_to === undefined
        ? ok(answer({ call: "call-1", depth: 1 }))
        : { status: 429, body: { kind: "rate_limited", message: "Wait a minute." } };
    });
    await page.goto("/");
    await ask(page, "Does lifelink stack?");
    await exchanges(page).nth(0).getByRole("button", { name: en.reply }).click();
    await ask(page, "Even with two sources?");

    await expect(exchanges(page).nth(1).getByText("Wait a minute.")).toBeVisible();
    await expect(page.locator("#replying-to")).toContainText(en.replyingTo("Does lifelink stack?"));
    await expect(box(page)).toHaveValue("Even with two sources?");
    await expect(box(page)).toBeEnabled();
    await expect(box(page)).toBeFocused();
    await expect(send(page)).toContainText(en.sendReply);
  });

  test("cancelling a reply gives the box back to a question", async ({ page, api }) => {
    api.post("/api/judge", () => ok(answer({ call: "call-1", depth: 1 })));
    await page.goto("/");
    await ask(page, "Does lifelink stack?");
    await exchanges(page).nth(0).getByRole("button", { name: en.reply }).click();
    await page.getByRole("button", { name: en.cancelReply }).click();
    await expect(page.locator("#replying-to")).toHaveCount(0);
    await expect(box(page)).toBeFocused();
    await expect(send(page)).toContainText(en.ask);

    await ask(page, "A new question");
    await expect(exchanges(page)).toHaveCount(2);
    const requests = api.requests("POST", "/api/judge");
    expect(sent(requests[1]).reply_to).toBeUndefined();
  });

  test("the reply moves from one answer to another, symbols and all", async ({ page, api }) => {
    let calls = 0;
    api.post("/api/judge", () => {
      calls += 1;
      return ok(
        answer({ answer: "Pay **{2}{W}** for `702.15b`.", call: `call-${calls}`, depth: 1 }),
      );
    });
    await page.goto("/");
    await ask(page, "Is {W}{U} two mana or {2}?");
    await expect(exchanges(page).nth(0).locator(".answer-text strong")).toHaveText("{2}{W}");
    await expect(exchanges(page).nth(0).locator(".answer-text code")).toHaveText("702.15b");
    await ask(page, "{T}: add {G}, or {R}?");
    await expect(exchanges(page).nth(1).locator(".answer-text strong")).toHaveText("{2}{W}");

    const strip = page.locator(".composer-reply-text");
    await exchanges(page).nth(0).getByRole("button", { name: en.reply }).click();
    await expect(strip).toHaveText(en.replyingTo("Is {W}{U} two mana or {2}?"));
    await exchanges(page).nth(1).getByRole("button", { name: en.reply }).click();
    await expect(strip).toHaveText(en.replyingTo("{T}: add {G}, or {R}?"));
    await exchanges(page).nth(0).getByRole("button", { name: en.reply }).click();
    await expect(strip).toHaveText(en.replyingTo("Is {W}{U} two mana or {2}?"));
  });

  test("a reply started on the feed moves to the question box", async ({ page, api }) => {
    api.get("/api/feed", () =>
      ok(feedPage([entry({ id: "a", question: "Does lifelink stack?" })])),
    );
    api.post("/api/judge", () =>
      ok(answer({ answer: "Still once.", call: "call-2", depth: 2, reply_to: "a" })),
    );
    await page.goto("/feed");
    await page.locator("details.row summary").click();
    await page.getByRole("button", { name: en.reply }).click();

    await expect(page).toHaveURL("/");
    await expect(page.locator("#replying-to")).toContainText(en.replyingTo("Does lifelink stack?"));
    await expect(box(page)).toBeFocused();
    await ask(page, "Even with two sources?");
    await expect(exchanges(page).getByText("Still once.")).toBeVisible();
    expect(api.requests("POST", "/api/judge")[0]?.body).toMatchObject({ reply_to: "a" });
  });

  test("no reply button where replies are off or the conversation is full", async ({
    page,
    api,
  }) => {
    api.get("/api/about", () => ok(about({ reply_depth: 2 })));
    api.post("/api/judge", (asked) => {
      const body = asked.body as { reply_to?: string };
      return body.reply_to === undefined
        ? ok(answer({ answer: "First answer.", call: "call-1", depth: 1 }))
        : ok(answer({ answer: "Second answer.", call: "call-2", depth: 2, reply_to: "call-1" }));
    });
    await page.goto("/");
    await ask(page, "Does lifelink stack?");
    await exchanges(page).nth(0).getByRole("button", { name: en.reply }).click();
    await ask(page, "Even with two sources?");
    await expect(exchanges(page).nth(1).getByText("Second answer.")).toBeVisible();
    await expect(exchanges(page).nth(0).getByRole("button", { name: en.reply })).toBeVisible();
    await expect(exchanges(page).nth(1).getByRole("button", { name: en.reply })).toHaveCount(0);
  });
});

test.describe("GET /api/about", () => {
  test("a question asked before it answers is answered", async ({ page, api }) => {
    const slow = gate();
    api.get("/api/about", async () => {
      await slow.wait;
      return ok(about());
    });
    api.post("/api/judge", () => ok(answer({ answer: "Yes, it does.", call: "call-1" })));
    await page.goto("/");

    await expect(box(page)).toBeEnabled();
    await expect(page.locator(".source-offer")).toContainText("has not answered");
    await expect(page.locator(".footer-fresh")).toHaveCount(0);
    await expect(tabs(page)).toHaveCount(0);

    await ask(page, "Does lifelink stack?");
    const first = exchanges(page).nth(0);
    await expect(first.getByText("Yes, it does.")).toBeVisible();
    await expect(box(page)).toBeFocused();
    expect(api.requests("POST", "/api/judge")[0]?.body).toMatchObject({ locale: "en" });
    // Ratings and replies wait for the server to say they are served here.
    await expect(first.getByRole("group", { name: en.rateAsk })).toHaveCount(0);
    await expect(first.getByRole("button", { name: en.reply })).toHaveCount(0);

    slow.open();
    await expect(page.locator(".source-offer")).toContainText("Source code of this instance");
    await expect(page.locator(".source-offer")).toContainText("operator@example.test");
    await expect(page.locator(".footer-fresh")).toHaveText(
      "Comprehensive Rules 2026-11-01 · refreshed 2 hours ago.",
    );
    await expect(tabs(page).getByRole("link", { name: en.navFeed })).toBeVisible();
    await expect(tabs(page).getByRole("link", { name: en.navDashboard })).toBeVisible();
    await expect(first.getByRole("group", { name: en.rateAsk })).toBeVisible();
    await expect(first.getByRole("button", { name: en.reply })).toBeVisible();
    await expect(first.getByText("Yes, it does.")).toBeVisible();
  });

  test("the question box works when it never answers", async ({ page, api }) => {
    api.get("/api/about", () => refusal(500, "The database is down."));
    api.post("/api/judge", () => ok(answer({ answer: "Yes, it does." })));
    await page.goto("/");
    await ask(page, "Does lifelink stack?");
    await expect(exchanges(page).getByText("Yes, it does.")).toBeVisible();
    await expect(page.locator(".source-offer")).toContainText("has not answered");
    await expect(tabs(page)).toHaveCount(0);
    await expect(page.locator(".composer-hint")).not.toContainText(en.askIsPublic);
  });

  test("a page it does not serve is missing, once it has answered", async ({ page, api }) => {
    const slow = gate();
    api.get("/api/about", async () => {
      await slow.wait;
      return ok(about({ feed: false, stats: null }));
    });
    await page.goto("/feed");
    // Not "missing" yet: the server has not said whether the feed is served.
    await expect(page.getByRole("status")).toContainText(en.loading);
    await expect(page.getByText(en.missingTitle)).toHaveCount(0);

    slow.open();
    await expect(page.getByText(en.missingTitle)).toBeVisible();
    await page.getByRole("link", { name: en.backToAsk }).click();
    await expect(page).toHaveURL("/");
    await expect(box(page)).toBeVisible();
    expect(api.requests("GET", "/api/feed")).toHaveLength(0);
  });

  test("a feed address waits for it, then shows the feed", async ({ page, api }) => {
    const slow = gate();
    api.get("/api/about", async () => {
      await slow.wait;
      return ok(about());
    });
    api.get("/api/feed", () => ok(feedPage([entry({ question: "Does lifelink stack?" })])));
    await page.goto("/feed");
    await expect(page.getByRole("status")).toContainText(en.loading);
    slow.open();
    await expect(page.getByRole("heading", { name: en.feedTitle })).toBeVisible();
    await expect(page.getByText("Does lifelink stack?")).toBeVisible();
  });

  test("an address that names nothing is missing", async ({ page }) => {
    await page.goto("/no/such/page");
    await expect(page.getByText(en.missingTitle)).toBeVisible();
    await expect(page.getByText(en.pageMissing)).toBeVisible();
  });

  test("the refresh's age in the footer grows while the page is open", async ({ page }) => {
    await page.clock.install({ time: new Date("2026-12-15T12:00:00Z") });
    await page.goto("/");
    await expect(page.locator(".footer-fresh")).toHaveText(
      "Comprehensive Rules 2026-11-01 · refreshed 2 hours ago.",
    );
    await page.clock.fastForward("01:00:30");
    await expect(page.locator(".footer-fresh")).toHaveText(
      "Comprehensive Rules 2026-11-01 · refreshed 3 hours ago.",
    );
  });
});

test.describe("a browser language the page has no catalog for", () => {
  test.use({ locale: "fr-FR" });

  test("the page is in the instance's language and questions name none", async ({ page, api }) => {
    const slow = gate();
    api.get("/api/about", async () => {
      await slow.wait;
      return ok(about({ locale: "en" }));
    });
    api.post("/api/judge", () => ok(answer({ answer: "Yes, it does." })));
    await page.goto("/");
    await expect(page.locator("html")).toHaveAttribute("lang", "en");
    await ask(page, "Does lifelink stack?");
    await expect(exchanges(page).getByText("Yes, it does.")).toBeVisible();
    // Only a browser match is sent: the server then answers in its default.
    expect(sent(api.requests("POST", "/api/judge")[0]).locale).toBeUndefined();
    slow.open();
    await expect(page.locator(".source-offer")).toContainText("Source code of this instance");
    await expect(page.locator("html")).toHaveAttribute("lang", "en");
  });
});

test("text the browser puts back in the box after Back is the draft", async ({ page, api }) => {
  api.post("/api/judge", () => ok(answer({ answer: "Yes, it does." })));
  api.get("/api/feed", () => ok(feedPage([entry()])));
  api.get("/api/calls/a", () => ok(entry({ id: "a" })));
  await page.goto("/");
  await box(page).fill("Does lifelink stack?");
  // Away by a full load and back: the browser restores the field itself,
  // with no input event.
  await page.goto("/calls/a");
  await page.goBack();
  await expect(box(page)).toHaveValue("Does lifelink stack?");
  await expect(send(page)).toBeEnabled();

  // It is still there after the page has drawn the box again.
  await tabs(page).getByRole("link", { name: en.navFeed }).click();
  await tabs(page).getByRole("link", { name: en.navAsk }).click();
  await expect(box(page)).toHaveValue("Does lifelink stack?");
  await box(page).press("Enter");
  await expect(exchanges(page).getByText("Yes, it does.")).toBeVisible();
  expect(api.requests("POST", "/api/judge")[0]?.body).toMatchObject({
    question: "Does lifelink stack?",
  });
});

test("restored text is the draft before a slow page has finished loading", async ({
  page,
  api,
}) => {
  api.get("/api/feed", () => ok(feedPage([entry()])));
  api.get("/api/calls/a", () => ok(entry({ id: "a" })));
  await page.goto("/");
  await box(page).fill("Does lifelink stack?");
  await page.goto("/calls/a");
  // The page's icon is held back, so `load` and `pageshow` wait for it.
  const icon = gate();
  await page.route("**/favicon.png", async (route) => {
    await icon.wait;
    await route.continue().catch(() => {});
  });
  await page.goBack({ waitUntil: "commit" });
  await expect(box(page)).toHaveValue("Does lifelink stack?");
  await expect(send(page)).toBeEnabled();
  await tabs(page).getByRole("link", { name: en.navFeed }).click();
  await tabs(page).getByRole("link", { name: en.navAsk }).click();
  await expect(box(page)).toHaveValue("Does lifelink stack?");
  expect(await page.evaluate(() => document.readyState)).not.toBe("complete");
  icon.open();
  await expect.poll(() => page.evaluate(() => document.readyState)).toBe("complete");
  await expect(box(page)).toHaveValue("Does lifelink stack?");
  await expect(send(page)).toBeEnabled();
});

test("the conversation and the draft survive a visit to the feed", async ({ page, api }) => {
  api.post("/api/judge", () => ok(answer({ answer: "Yes, it does." })));
  api.get("/api/feed", () => ok(feedPage([entry({ question: "A question on the feed" })])));
  await page.goto("/");
  await ask(page, "Does lifelink stack?");
  await expect(exchanges(page).getByText("Yes, it does.")).toBeVisible();
  await exchanges(page).locator("details.attachments summary").click();
  await box(page).fill("Half a thought");

  await tabs(page).getByRole("link", { name: en.navFeed }).click();
  await expect(page).toHaveURL("/feed");
  await expect(page.getByText("A question on the feed")).toBeVisible();
  await expect(page.locator(".ask-view")).toBeHidden();
  await expect(tabs(page).getByRole("link", { name: en.navFeed })).toHaveAttribute(
    "aria-current",
    "page",
  );

  await tabs(page).getByRole("link", { name: en.navAsk }).click();
  await expect(page).toHaveURL("/");
  await expect(exchanges(page).getByText("Yes, it does.")).toBeVisible();
  await expect(exchanges(page).locator("details.attachments")).toHaveAttribute("open", "");
  await expect(box(page)).toHaveValue("Half a thought");
  expect(api.requests("POST", "/api/judge")).toHaveLength(1);
});
