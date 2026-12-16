// What every spec imports instead of `@playwright/test`: `test` with the
// `api` fixture, the backend the page talks to.
//
// The page has two backends, /api and /admin/api, and the suite answers both
// itself. A request no spec gave an answer for fails the test, so nothing
// reaches Vite's proxy (and a judgebot that may be running behind it).
// Everything outside the page's own origin is refused: card symbols come
// from Scryfall's CDN, and each then falls back to its literal `{W}`.

import fs from "node:fs";
import path from "node:path";
import {
  type BrowserContext,
  test as base,
  type ConsoleMessage,
  expect,
  type Page,
  type Route,
  type WebError,
} from "@playwright/test";
import { about } from "./data";
import {
  explain,
  Findings,
  footerCodeOf,
  mode,
  PAGE_ERROR,
  REPORT_NAME,
  type ReportRecord,
  refuseAllowed,
  solidCodeOf,
  unexpected,
} from "./diagnostics";

export { expect };

/** A request the page made to one of its backends. */
export interface Asked {
  method: string;
  path: string;
  query: URLSearchParams;
  /** The JSON body, or null without one. */
  body: unknown;
  headers: Record<string, string>;
}

/** What the backend answers. */
export interface Reply {
  status: number;
  body: unknown;
}

export type Handler = (asked: Asked) => Reply | Promise<Reply>;

/** A 200 with `body`. */
export function ok(body: unknown): Reply {
  return { status: 200, body };
}

/** A failure as the server words one: a status and a `message`. */
export function refusal(status: number, message: string): Reply {
  return { status, body: { message } };
}

/** The JSON object a request carried; the test fails if there was none. */
export function sent(asked: Asked | undefined): Record<string, unknown> {
  expect(asked, "the request was made").toBeDefined();
  const body = asked?.body;
  expect(typeof body === "object" && body !== null, "the request has a JSON body").toBe(true);
  return body as Record<string, unknown>;
}

/** A reply held back until the test lets it go, to order answers by hand. */
export interface Gate {
  /** Resolves once `open` is called. */
  wait: Promise<void>;
  open: () => void;
}

export function gate(): Gate {
  let open: () => void = () => {};
  const wait = new Promise<void>((resolve) => {
    open = resolve;
  });
  return { wait, open };
}

/** A path the fixture answers itself, for `settle`. */
const SETTLE_PATH = "/api/e2e-settle";

export class Api {
  /** Every request to a backend, in the order the page made them. */
  readonly asked: Asked[] = [];
  /** Requests no handler was registered for. */
  readonly unanswered: string[] = [];
  readonly #handlers = new Map<string, Handler>();
  #inFlight = 0;
  #idle: (() => void)[] = [];

  /** Answer `GET path`. A later registration for the same path replaces an
   * earlier one. */
  get(path: string, handler: Handler): void {
    this.#handlers.set(`GET ${path}`, handler);
  }

  /** Answer `POST path`. */
  post(path: string, handler: Handler): void {
    this.#handlers.set(`POST ${path}`, handler);
  }

  /** The requests made to `method path` so far. */
  requests(method: "GET" | "POST", path: string): Asked[] {
    return this.asked.filter((a) => a.method === method && a.path === path);
  }

  /** Resolves when no request is waiting for its answer. */
  idle(): Promise<void> {
    if (this.#inFlight === 0) return Promise.resolve();
    return new Promise((resolve) => this.#idle.push(resolve));
  }

  async handle(route: Route): Promise<void> {
    const request = route.request();
    const url = new URL(request.url());
    if (url.pathname === SETTLE_PATH) {
      await route.fulfill({ json: {} });
      return;
    }
    let body: unknown = null;
    try {
      body = request.postDataJSON();
    } catch {
      body = request.postData();
    }
    const asked: Asked = {
      method: request.method(),
      path: url.pathname,
      query: url.searchParams,
      body,
      headers: request.headers(),
    };
    this.asked.push(asked);
    const handler = this.#handlers.get(`${asked.method} ${asked.path}`);
    this.#inFlight += 1;
    try {
      let reply: Reply;
      if (handler === undefined) {
        this.unanswered.push(`${asked.method} ${asked.path}${url.search}`);
        reply = refusal(501, "The test gave this request no answer.");
      } else {
        reply = await handler(asked);
      }
      // A test that ended while a reply was held back has closed its page.
      await route.fulfill({ status: reply.status, json: reply.body }).catch(() => {});
    } finally {
      this.#inFlight -= 1;
      if (this.#inFlight === 0) {
        for (const resolve of this.#idle.splice(0)) resolve();
      }
    }
  }
}

function isBackend(url: URL): boolean {
  return url.pathname.startsWith("/api/") || url.pathname.startsWith("/admin/api/");
}

/** What a page sets to ask a dev build for Solid's attribution engine
 * (web/src/dev-attribution.ts names the same one). */
const ATTRIBUTION_FLAG = "__judgebotSolidAttribution";

const MODE = mode();

/** Runs in every page before its own scripts: asks for the attribution
 * engine, and gives a diagnostic the runtime could not place (no `at` line:
 * an effect's callback has no owner) a `via` line, the names of the functions
 * that were running, innermost first. The dev build is not minified, so they
 * are the source's own names. */
function preparePage(flag: string): void {
  (globalThis as Record<string, unknown>)[flag] = true;
  const frameName = /^\s*at (?:async )?([^\s(]+)/;
  // Solid's own frames around the page's code.
  const runtime =
    /^(?:(?:Object\.)?reportDiagnostic|emitFinding|devCheck|warnStrictReadUntracked|read|nodeValue|TargetShape\.\w+|Proxy\.\w+|Object\._effectFn|runEffect|runQueue|runTop|flush|GlobalQueue\.\w+|Queue\.\w+|finalizePureQueue|schedule|emitDiagnostic)$/;
  for (const method of ["warn", "error"] as const) {
    const original = console[method].bind(console);
    console[method] = (...args: unknown[]): void => {
      const [first] = args;
      if (
        typeof first === "string" &&
        /^\[[A-Z][A-Z0-9_]*\] /.test(first) &&
        !first.includes("\n  at ")
      ) {
        const names: string[] = [];
        for (const line of (new Error().stack ?? "").split("\n").slice(2)) {
          const name = frameName.exec(line)?.[1];
          if (name === undefined || runtime.test(name) || name === names[names.length - 1])
            continue;
          names.push(name);
          if (names.length === 8) break;
        }
        if (names.length > 0) args[0] = `${first}\n  via ${names.join(" ← ")}`;
      }
      original(...args);
    };
  }
}

/** Console types a Solid diagnostic arrives as. */
const REPORTED: ReadonlySet<string> = new Set(["warning", "error"]);

export interface Options {
  /** Codes this test may report: a Solid code that would fail it, or
   * `PAGE_ERROR`. For a test that provokes one on purpose. */
  allowDiagnostics: readonly string[];
}

export interface Fixtures {
  api: Api;
  /** What the test's pages have reported so far. */
  diagnostics: Findings;
}

export const test = base.extend<Options & Fixtures>({
  allowDiagnostics: [[], { option: true }],

  // Every page the test opens, in its own context or one it makes itself, is
  // watched for Solid's development diagnostics and for uncaught errors. A
  // code that is neither advisory nor allowed by the test fails it.
  diagnostics: [
    async ({ browser, context, allowDiagnostics }, use, testInfo) => {
      const refused = refuseAllowed(allowDiagnostics);
      if (refused !== undefined) throw new Error(refused);
      const findings = new Findings();
      const onConsole = (message: ConsoleMessage): void => {
        if (!REPORTED.has(message.type())) return;
        const text = message.text();
        const code = solidCodeOf(text);
        if (code !== undefined) {
          findings.add(code, text);
          return;
        }
        // A footer whose finding was never printed: thrown, and caught.
        const thrown = footerCodeOf(text);
        if (thrown !== undefined && findings.count(thrown) === 0) {
          findings.add(thrown, `[${thrown}] thrown by Solid and caught on the page`);
        }
      };
      const onError = (webError: WebError): void => {
        const error = webError.error();
        // A diagnostic the runtime throws keeps its own code.
        findings.add(solidCodeOf(error.message) ?? PAGE_ERROR, error.stack ?? error.message);
      };
      const watched = new Set<BrowserContext>();
      // A context opened mid-test gets its script asynchronously: the promise
      // is settled at teardown, a failure ignored (the context was closed).
      const preparing: Promise<unknown>[] = [];
      const watch = (opened: BrowserContext): void => {
        if (watched.has(opened)) return;
        watched.add(opened);
        opened.on("console", onConsole);
        opened.on("weberror", onError);
        if (opened !== context) preparing.push(opened.addInitScript(preparePage, ATTRIBUTION_FLAG));
      };
      await context.addInitScript(preparePage, ATTRIBUTION_FLAG);
      watch(context);
      browser.on("context", watch);
      try {
        await use(findings);
      } finally {
        browser.off("context", watch);
        await Promise.all(preparing.map((promise) => promise.catch(() => {})));
        // Console events arrive asynchronously: a round trip to each page
        // lets the ones already sent land before the listeners go.
        await Promise.all(
          [...watched]
            .flatMap((opened) => opened.pages())
            .map((page) => page.evaluate(() => 0).catch(() => {})),
        );
        for (const opened of watched) {
          opened.off("console", onConsole);
          opened.off("weberror", onError);
        }
      }
      if (testInfo.status === "skipped") return;
      const all = findings.all();
      if (MODE === "report") {
        const record: ReportRecord = {
          file: path.basename(testInfo.file),
          title: testInfo.titlePath.slice(1).join(" › "),
          allowed: allowDiagnostics,
          codes: all,
        };
        fs.mkdirSync(testInfo.project.outputDir, { recursive: true });
        fs.appendFileSync(
          path.join(testInfo.project.outputDir, REPORT_NAME),
          `${JSON.stringify(record)}\n`,
        );
        return;
      }
      const found = unexpected(all, allowDiagnostics);
      if (found.length === 0) return;
      const message = explain(found, findings);
      // A test that already failed keeps its own error first.
      if (testInfo.errors.length > 0) {
        await testInfo.attach("solid-diagnostics", { body: message, contentType: "text/plain" });
        return;
      }
      throw new Error(message);
    },
    { auto: true },
  ],

  api: [
    async ({ context, baseURL }, use) => {
      const api = new Api();
      // The public page reads this before it shows anything but the question
      // box; a spec that cares registers its own.
      api.get("/api/about", () => ok(about()));
      const own = new URL(baseURL ?? "http://127.0.0.1").origin;
      await context.route(
        (url) => url.origin !== own,
        (route) => route.abort(),
      );
      await context.route(isBackend, (route) => api.handle(route));
      await use(api);
      expect(api.unanswered, "requests the test gave no answer for").toEqual([]);
    },
    { auto: true },
  ],
});

/** Wait until every answer released so far has reached the page and the page
 * has drawn what it does with them. Call it before asserting that something
 * did *not* happen: an answer that arrives late would otherwise pass. */
export async function settle(page: Page, api: Api): Promise<void> {
  await api.idle();
  await drawn(page);
}

/** The second half of `settle`, for while a reply is still held back at a
 * `gate` (which `settle` would wait for): every answer already released has
 * reached the page, and the page has drawn. */
export async function drawn(page: Page): Promise<void> {
  await page.evaluate(async (path) => {
    // Behind every answer already on its way: the same two hops the page's
    // own clients make.
    await fetch(path).then((r) => r.json());
    await new Promise<void>((resolve) => {
      requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
    });
  }, SETTLE_PATH);
}
