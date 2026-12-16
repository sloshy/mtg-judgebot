// The suite's own guard: every test fails if its pages print a Solid
// development diagnostic or throw an uncaught error (helpers/test.ts). These
// tests provoke both, to show that the guard sees them.

import { locationKey, mode, PAGE_ERROR, refuseAllowed, solidCodeOf } from "./helpers/diagnostics";
import { expect, test } from "./helpers/test";

const STRUCTURAL = "STRICT_READ_UNTRACKED";

/** Print a line as Solid's dev build does. */
const warn = (code: string) =>
  `console.warn("[${code}] provoked by the suite\\n  at src/Nowhere.tsx:1:1")`;

test.describe("a diagnostic the test allows itself", () => {
  test.use({ allowDiagnostics: [STRUCTURAL, PAGE_ERROR] });

  test("is counted on the page, in a popup and in another context", async ({
    page,
    browser,
    diagnostics,
  }) => {
    await page.goto("/");
    await page.evaluate(warn(STRUCTURAL));
    await expect.poll(() => diagnostics.count(STRUCTURAL)).toBe(1);

    const [popup] = await Promise.all([
      page.waitForEvent("popup"),
      page.evaluate(() => {
        window.open("about:blank");
      }),
    ]);
    await popup.evaluate(warn(STRUCTURAL));
    await expect.poll(() => diagnostics.count(STRUCTURAL)).toBe(2);

    const other = await browser.newContext();
    const elsewhere = await other.newPage();
    await elsewhere.evaluate(warn(STRUCTURAL));
    await expect.poll(() => diagnostics.count(STRUCTURAL)).toBe(3);
    await other.close();
  });

  test("an uncaught error and an unhandled rejection count as page errors", async ({
    page,
    diagnostics,
  }) => {
    await page.goto("/");
    await page.evaluate(() => {
      setTimeout(() => {
        throw new Error("thrown by the suite");
      });
      void Promise.reject(new Error("rejected by the suite"));
    });
    await expect.poll(() => diagnostics.count(PAGE_ERROR)).toBe(2);
  });

  test("the documentation footer under a diagnostic is not a second one", async ({
    page,
    diagnostics,
  }) => {
    await page.goto("/");
    await page.evaluate(warn(STRUCTURAL));
    await page.evaluate(
      `console.warn("[${STRUCTURAL}] what it means and how to fix it: https://docs.example.test")`,
    );
    await page.evaluate(`console.warn("[NOT_A_SOLID_CODE] something else")`);
    await page.evaluate(`console.log("[${STRUCTURAL}] a log line is not a report")`);
    await expect.poll(() => diagnostics.count(STRUCTURAL)).toBe(1);
  });
});

test.describe("a diagnostic Solid throws and the page catches", () => {
  const THROWN = "REACTIVE_WRITE_IN_OWNED_SCOPE";
  test.use({ allowDiagnostics: [THROWN] });

  // e2e/pages/caught.tsx, for real: the console shows the footer alone, or
  // the error Solid prints when the boundary's fallback is an element.
  for (const fallback of ["function", "element"]) {
    test(`is counted with the boundary's fallback as ${fallback === "element" ? "an element" : "a function"}`, async ({
      page,
      diagnostics,
    }) => {
      await page.goto(`/e2e/pages/caught.html?fallback=${fallback}`);
      await expect(page.getByText("caught")).toBeVisible();
      await expect.poll(() => diagnostics.count(THROWN)).toBeGreaterThan(0);
    });
  }
});

test("a diagnostic no test allowed fails the test", async ({ page }) => {
  // Expected to fail: the guard throws when the test ends. A report run
  // fails nothing, so there it has nothing to show.
  test.skip(mode() === "report");
  test.fail();
  await page.goto("/");
  await page.evaluate(warn(STRUCTURAL));
});

test("an uncaught error fails the test", async ({ page }) => {
  test.skip(mode() === "report");
  test.fail();
  await page.goto("/");
  await page.evaluate(() => {
    setTimeout(() => {
      throw new Error("thrown by the suite");
    });
  });
  await page.waitForTimeout(50);
});

test("an advisory code is counted and fails nothing", async ({ page, diagnostics }) => {
  // Not in a report, where it would read as the app's.
  test.skip(mode() === "report");
  await page.goto("/");
  await page.evaluate(warn("SILENT_HOLD"));
  await expect.poll(() => diagnostics.count("SILENT_HOLD")).toBe(1);
});

test("the page runs Solid's dev build with the attribution engine on", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator(".composer textarea")).toBeVisible();
  expect(
    await page.evaluate(() => (globalThis as Record<string, unknown>).__judgebotSolidAttribution),
  ).toBe("on");
});

test("an allowance for a code that cannot fail a test is refused", () => {
  expect(refuseAllowed([STRUCTURAL, PAGE_ERROR])).toBeUndefined();
  expect(refuseAllowed(["SILENT_HOLD"])).toContain("advisory");
  expect(refuseAllowed(["NOT_A_SOLID_CODE"])).toContain("not a code");
});

test("a finding is counted under where it happened, whatever the port", () => {
  const text = `[${STRUCTURAL}] a read\n  in <App> › <Feed>\n  at http://127.0.0.1:5183/src/Feed.tsx:12:3`;
  expect(solidCodeOf(text)).toBe(STRUCTURAL);
  expect(locationKey(text)).toBe("at src/Feed.tsx:12:3");
  expect(locationKey(`[${STRUCTURAL}] a read\n  in <App> › <Feed>`)).toBe("in <App> › <Feed>");
  expect(locationKey(`[${STRUCTURAL}] a read\n  via load ← FeedPage ← a ← b`)).toBe(
    `[${STRUCTURAL}] a read via load ← FeedPage ← a`,
  );
});
