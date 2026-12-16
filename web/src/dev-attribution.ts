// Turns on Solid's attribution engine in a development build when the page
// asks for it. The engine is what reports the diagnostics that need to know
// why something ran (`EFFECT_RELAY_TEAR`, `UNSTABLE_LIST_IDENTITY`,
// `SILENT_HOLD`, …); without it they are never printed.
//
// index.tsx imports this first, so the engine is on before any of the page's
// signals exist. It does nothing unless the build is Vite's dev server and
// the page set the flag below before its scripts ran, which the browser
// suite does (web/e2e/helpers/test.ts). A production build resolves
// `solid-js/attribution` to Solid's inert twin and drops the call.

import { attribution } from "solid-js/attribution";

/** What a page sets to `true` to ask for the engine, and reads back as
 * `"on"` once it runs; the suite names the same one. */
const ATTRIBUTION_FLAG = "__judgebotSolidAttribution";

const page = globalThis as Record<string, unknown>;
if (import.meta.env.DEV && page[ATTRIBUTION_FLAG] === true) {
  // `log: false`: the default prints a why-chain for every re-run, which
  // would bury the findings.
  attribution.enable({ log: false });
  page[ATTRIBUTION_FLAG] = "on";
}
