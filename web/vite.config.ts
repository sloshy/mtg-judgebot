import solid from "@solidjs/vite-plugin";
import { defineConfig } from "vite";

// Set by the browser suite for the server it starts (playwright.config.ts).
const e2e = process.env.E2E_SERVER === "1";

export default defineConfig({
  plugins: [solid()],
  server: {
    // The suite's server serves the tree as it stood when the run began: a
    // file saved meanwhile would reload the page under a test.
    // Nor does it print the page's errors: some specs throw on purpose.
    ...(e2e ? { hmr: false, watch: null, forwardConsole: false } : {}),
    fs: {
      // Vite's own list, less `**/.git/**`. The git hooks check a tree in a
      // worktree under .git/ (scripts/check.sh --at), where that pattern
      // refuses every file of the page and the browser suite gets a 403. The
      // repository's .git stays out of reach without it: `strict` (the
      // default) serves nothing above web/.
      deny: [".env", ".env.*", "*.{crt,pem}"],
    },
    // `npm run dev` proxies API calls to a locally running `cargo run -p judgebot -- --api --web`
    // (and the admin pages' to its `--admin` listener).
    proxy: { "/api": "http://localhost:8787", "/admin/api": "http://localhost:8789" },
  },
});
