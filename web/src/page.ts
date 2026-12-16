// What every part of the public page reads: what the server said about
// itself, the language the page is in, and who this tab is to the server.

import { type Accessor, createContext, createMemo } from "solid-js";
import { type About, fetchAbout, sessionId } from "./api";
import { isLocale, type Locale, type Messages, messages, pickLocale } from "./messages";

/** GET /api/about as it stands. The page is whole in every state: the
 * question box works before the server has answered, and when it never does. */
export type AboutState =
  | { state: "asking" }
  | { state: "unanswered" }
  | {
      state: "answered";
      about: About;
      /** When it answered (`Date.now()`), for the age of what it says. */
      at: number;
    };

/** Where ratings go from this page. */
export interface Rater {
  /** The tab's rater id: the session its questions share history under. */
  session: string;
  locale: Locale | undefined;
  /** Whether the operator shows comments on the public pages. */
  publicComments: boolean;
}

export interface Page {
  /** The session id this tab's questions share history under. */
  session: string;
  /** The visitor's first browser language the page has a catalog for. Only
   * this is sent with a request: without one the server answers in its own
   * default, also before /api/about has said which that is. */
  browserLocale: Locale | undefined;
  about: Accessor<AboutState>;
  /** The server's answer, or null while there is none. */
  instance: Accessor<About | null>;
  /** The language the page is in: the browser's, else the instance's. */
  locale: Accessor<Locale>;
  m: Accessor<Messages>;
  /** Null unless the server says answers are rated here. */
  rater: Accessor<Rater | null>;
}

export const PageContext = createContext<Page>();

export function createPage(): Page {
  const session = sessionId();
  const browserLocale = pickLocale(navigator.languages, undefined);
  // With a first value, so nothing that reads it ever waits for it.
  const about = createMemo<AboutState>(
    async () => {
      const a = await fetchAbout();
      return a === null ? { state: "unanswered" } : { state: "answered", about: a, at: Date.now() };
    },
    { loadingValue: { state: "asking" } },
  );
  const instance = createMemo(() => {
    const a = about();
    return a.state === "answered" ? a.about : null;
  });
  const locale = createMemo<Locale>(() => {
    const own = instance()?.locale;
    return browserLocale ?? (isLocale(own) ? own : "en");
  });
  const m = createMemo(() => messages(locale()));
  const rater = createMemo<Rater | null>(() => {
    const a = instance();
    return a?.ratings === true
      ? { session, locale: browserLocale, publicComments: a.public_feedback === true }
      : null;
  });
  return { session, browserLocale, about, instance, locale, m, rater };
}
