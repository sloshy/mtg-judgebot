// Solid's development diagnostics in the browser suite: what counts as one,
// which fail a test, and how they are counted. The fixture in ./test.ts
// collects them per test.
//
// The suite runs the page on Vite's dev server, so it gets Solid's
// development build, which prints each finding to the console as
// `[CODE] message`, an `in <App> › …` owner line and an `at src/…:line:col`
// source line.

import fs from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";

/** `E2E_DIAGNOSTICS=report`: fail nothing, and write what each test saw. */
export const MODE_ENV = "E2E_DIAGNOSTICS";

/** The file a report run writes under Playwright's output directory, one
 * JSON line per test; e2e/diagnostics-report.mjs reads it. */
export const REPORT_NAME = "solid-diagnostics.ndjson";

/** The code an uncaught page error counts under, unhandled rejections included. */
export const PAGE_ERROR = "PAGE_ERROR";

export type Mode = "enforce" | "report";

export function mode(raw: string | undefined = process.env[MODE_ENV]): Mode {
  if (raw === undefined || raw === "" || raw === "enforce") return "enforce";
  if (raw === "report") return "report";
  throw new Error(`${MODE_ENV} must be "report" or "enforce", got ${JSON.stringify(raw)}`);
}

/** Every code Solid's dev runtime can report, from the installed `solid-js`. */
function loadCodes(): ReadonlySet<string> {
  const require = createRequire(import.meta.url);
  const file = path.join(
    path.dirname(require.resolve("solid-js/package.json")),
    "diagnostics.json",
  );
  const parsed: unknown = JSON.parse(fs.readFileSync(file, "utf8"));
  if (!Array.isArray(parsed)) throw new Error(`${file}: expected a list of diagnostics`);
  const codes = new Set<string>();
  for (const entry of parsed as unknown[]) {
    const code: unknown =
      typeof entry === "object" && entry !== null ? (entry as { code?: unknown }).code : undefined;
    if (typeof code !== "string") throw new Error(`${file}: an entry has no code`);
    codes.add(code);
  }
  return codes;
}

export const SOLID_CODES: ReadonlySet<string> = loadCodes();

/** The codes that never fail a test. Each is a verdict over a time threshold
 * (a hold, a flight, a fallback, a window of re-runs) or over the size of the
 * graph, so on a shared machine it comes and goes with load, and enforcing
 * it would make the suite flaky. A report run still lists them: they are a
 * worklist. Every other code says what the code *is*, and fails the test. */
export const ADVISORY_CODES: ReadonlySet<string> = new Set([
  "SILENT_HOLD",
  "LONG_HOLD",
  "UNTRACKED_ASYNC_HANDLER",
  "ABANDONED_FLIGHTS",
  "FALLBACK_FLASH",
  "STACKED_HOLDS",
  "OPTIMISTIC_REVERTED",
  "ASYNC_WATERFALL",
  "HOT_SCOPE_RERUNS",
  "HOT_SCOPE_FANOUT",
  "HOT_SCOPE_TIME",
  "HUGE_FAN_OUT",
  "HUGE_FAN_IN",
  "WIDE_SCOPE_DEPS",
  "GRAPH_GROWTH",
  "WASTED_RECOMPUTE",
]);

for (const code of ADVISORY_CODES) {
  // A renamed or retired code would otherwise quietly stop being advisory.
  if (!SOLID_CODES.has(code)) throw new Error(`ADVISORY_CODES: ${code} is not a Solid diagnostic`);
}

/** Whether the fixture can report `code` at all. */
export function isKnown(code: string): boolean {
  return code === PAGE_ERROR || SOLID_CODES.has(code);
}

/** A diagnostic's first line: printed as it is, or after `Error: ` when Solid
 * prints an error a boundary caught. */
const CODE_PREFIX = /^(?:\w*Error: )?\[([A-Z][A-Z0-9_]*)\]/;

/** The lines the runtime adds under the first report of each code: where its
 * documentation is. */
const FOOTER =
  /^\[([A-Z][A-Z0-9_]*)\] (?:what it means and how to fix it:|agent repair guide:|deeper evidence:)/;

/** The Solid code a console line or a thrown message opens with, or
 * undefined: for other text, and for a footer on its own (`footerCodeOf`). */
export function solidCodeOf(text: string): string | undefined {
  const trimmed = text.trimStart();
  if (FOOTER.test(trimmed)) return undefined;
  const code = CODE_PREFIX.exec(trimmed)?.[1];
  return code !== undefined && SOLID_CODES.has(code) ? code : undefined;
}

/** The code a footer printed on its own is about. Solid throws some codes
 * instead of printing them, and prints the footer beside: when an `<Errored>`
 * or a `catch` takes the error, that line is all the console shows. */
export function footerCodeOf(text: string): string | undefined {
  const code = FOOTER.exec(text.trimStart())?.[1];
  return code !== undefined && SOLID_CODES.has(code) ? code : undefined;
}

/** The text without the page's origin in its `at` line (the port differs
 * between runs) and without the footer, which every finding of a code shares. */
export function normalize(text: string): string {
  return text
    .replace(/\bhttps?:\/\/(?:localhost|127\.0\.0\.1):\d+\//g, "")
    .split("\n")
    .filter((line) => !FOOTER.test(line.trimStart()))
    .join("\n");
}

/** What a finding is counted under: its `at` line, else its owner path, else
 * the function names the fixture added (`via`), else its first line. */
export function locationKey(text: string): string {
  const lines = normalize(text).split("\n");
  const first = (lines[0] ?? "").slice(0, 160);
  const starting = (prefix: string) => lines.find((line) => line.trimStart().startsWith(prefix));
  const at = starting("at ");
  if (at !== undefined) return at.trim();
  const owner = starting("in ");
  if (owner !== undefined) return owner.trim();
  const via = starting("via ");
  if (via !== undefined) {
    // The innermost three: deeper callers would split one place into many.
    const frames = via.trim().slice("via ".length).split(" ← ").slice(0, 3);
    return `${first} via ${frames.join(" ← ")}`;
  }
  return first;
}

/** One place's findings within one test. */
export interface LocationCount {
  key: string;
  count: number;
  /** The first finding's text there, normalised and cut short. */
  example: string;
}

/** One code's findings within one test. */
export interface CodeFindings {
  code: string;
  /** Whether it is one of `ADVISORY_CODES`. */
  advisory: boolean;
  count: number;
  locations: LocationCount[];
}

/** One line of a report run's file: a test and what it saw. */
export interface ReportRecord {
  file: string;
  title: string;
  /** The codes the test allowed itself with `allowDiagnostics`. */
  allowed: readonly string[];
  codes: CodeFindings[];
}

/** Counts one test's findings by code and place. */
export class Findings {
  readonly #byCode = new Map<string, Map<string, LocationCount>>();
  readonly #first = new Map<string, string>();

  add(code: string, text: string): void {
    let locations = this.#byCode.get(code);
    if (locations === undefined) {
      locations = new Map();
      this.#byCode.set(code, locations);
      this.#first.set(code, text);
    }
    // A page error's stack points into the bundle: its message names it.
    const key =
      code === PAGE_ERROR
        ? (normalize(text).split("\n")[0] ?? "").slice(0, 200)
        : locationKey(text);
    const had = locations.get(key);
    if (had !== undefined) had.count += 1;
    else locations.set(key, { key, count: 1, example: normalize(text).slice(0, 1200) });
  }

  all(): CodeFindings[] {
    return [...this.#byCode].map(([code, locations]) => ({
      code,
      advisory: ADVISORY_CODES.has(code),
      count: [...locations.values()].reduce((sum, location) => sum + location.count, 0),
      locations: [...locations.values()],
    }));
  }

  /** How many findings of `code` so far. */
  count(code: string): number {
    return this.all().find((finding) => finding.code === code)?.count ?? 0;
  }

  /** The first message seen for `code`, as printed. */
  first(code: string): string | undefined {
    return this.#first.get(code);
  }
}

/** Why a test's `allowDiagnostics` cannot stand, or undefined: a code the
 * fixture never reports, or an advisory one, which needs no allowance. */
export function refuseAllowed(allowed: readonly string[]): string | undefined {
  for (const code of allowed) {
    if (!isKnown(code)) return `allowDiagnostics: ${code} is not a code this suite reports`;
    if (ADVISORY_CODES.has(code)) {
      return `allowDiagnostics: ${code} is advisory and never fails a test; drop it`;
    }
  }
  return undefined;
}

/** The findings that fail a test: neither advisory nor allowed by the test. */
export function unexpected(
  findings: readonly CodeFindings[],
  allowed: readonly string[],
): CodeFindings[] {
  return findings.filter((finding) => !finding.advisory && !allowed.includes(finding.code));
}

/** The failure a test ends with: each unexpected code, where and how often,
 * and the first message as printed. */
export function explain(found: readonly CodeFindings[], findings: Findings): string {
  const lines = [
    "The page printed Solid development diagnostics, or threw an uncaught error.",
    "Fix the cause: node_modules/solid-js/skills/reactivity-diagnostics/SKILL.md has a section per code,",
    "and web/CONVENTIONS.md says how this page is written. A test that provokes one on purpose names it:",
    "test.use({ allowDiagnostics: ['CODE'] }).",
  ];
  for (const finding of found) {
    lines.push("", `${finding.code} ×${finding.count}:`);
    for (const location of [...finding.locations].sort((a, b) => b.count - a.count)) {
      lines.push(`  ${location.count}× ${location.key}`);
    }
    lines.push("  first message:");
    for (const line of (findings.first(finding.code) ?? "").split("\n").slice(0, 12)) {
      lines.push(`    ${line}`);
    }
  }
  return lines.join("\n");
}
