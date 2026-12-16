// What every spec imports instead of `@playwright/test`: `test` with the
// `api` fixture, the backend the page talks to.
//
// The page has two backends, /api and /admin/api, and the suite answers both
// itself. A request no spec gave an answer for fails the test, so nothing
// reaches Vite's proxy (and a judgebot that may be running behind it).
// Everything outside the page's own origin is refused: card symbols come
// from Scryfall's CDN, and each then falls back to its literal `{W}`.

import { test as base, expect, type Page, type Route } from "@playwright/test";
import { about } from "./data";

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

export const test = base.extend<{ api: Api }>({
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
