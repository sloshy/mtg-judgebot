import { defineConfig, devices } from "@playwright/test";

// The browser suite (web/e2e): the page as Vite's dev server builds it, with
// every /api and /admin/api call answered by the test (e2e/helpers/test.ts),
// so it needs no judgebot and no database.

// Its own port, so a `npm run dev` on Vite's default does not get in the way.
const port = Number(process.env.E2E_PORT ?? 5183);
const origin = `http://127.0.0.1:${port}`;

export default defineConfig({
  testDir: "e2e",
  fullyParallel: true,
  forbidOnly: process.env.CI !== undefined,
  reporter: process.env.CI !== undefined ? [["github"], ["list"]] : "list",
  use: {
    baseURL: origin,
    // The page reads all three: its catalog from the browser's languages, an
    // entry's day from the local time zone, and how to scroll to an answer.
    locale: "en-US",
    timezoneId: "UTC",
    contextOptions: { reducedMotion: "reduce" },
    trace: "retain-on-failure",
  },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
  webServer: {
    command: `npm run dev -- --host 127.0.0.1 --port ${port} --strictPort`,
    url: origin,
    // No hot reload, and no watching for saved files (vite.config.ts).
    env: { E2E_SERVER: "1" },
    // Never another checkout's server: the suite tests this tree.
    reuseExistingServer: false,
  },
});
