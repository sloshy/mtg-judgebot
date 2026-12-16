// The admin token this tab holds, and what the pages know of the instance
// through it.

import {
  type Accessor,
  createContext,
  createDeferred,
  createMemo,
  createSignal,
  onCleanup,
} from "solid-js";
import { isLocale, type Locale, pickLocale } from "../messages";
import { fetchInstanceLocale, forgetToken, takeToken } from "./api";

export interface AdminSession {
  /** The token, or null: none was given, or the server refused it. */
  token: Accessor<string | null>;
  /** Whether the server refused the last one. */
  refused: Accessor<boolean>;
  /** The server refused `token`: forget it and ask for another, unless a
   * newer one has taken its place since it was sent. */
  refuse: (token: string) => void;
  /** The language the pages are in: the browser's, else the instance's
   * (`JUDGE_LOCALE`), else English, the order the server's replies follow. */
  locale: Accessor<Locale>;
}

export const AdminSessionContext = createContext<AdminSession>();

export function createAdminSession(): AdminSession {
  const [token, setToken] = createSignal(takeToken());
  const [refused, setRefused] = createSignal(false);

  // The address `judge-cli admin-url` prints, opened in a tab already here,
  // changes only the fragment: the browser does not load the page again.
  const onHashChange = () => {
    const given = takeToken();
    if (given === null) return;
    setToken(given);
    setRefused(false);
  };
  window.addEventListener("hashchange", onHashChange);
  onCleanup(() => window.removeEventListener("hashchange", onHashChange));

  const browserLocale = pickLocale(navigator.languages, undefined);
  // Nothing waits for it, at first or when the token changes.
  const instance = createDeferred<Locale | null>(
    async (had) => {
      const t = token();
      if (browserLocale !== undefined || t === null) return had ?? null;
      // Null when it could not be read: the pages keep the language they have.
      const l = await fetchInstanceLocale(t);
      return isLocale(l) ? l : (had ?? null);
    },
    { loadingValue: null },
  );
  const locale = createMemo<Locale>(() => browserLocale ?? instance() ?? "en");

  return {
    token,
    refused,
    refuse: (sent) => {
      // Still held when another token has come since.
      if (setToken((had) => (had === sent ? null : had)) !== null) return;
      forgetToken();
      setRefused(true);
    },
    locale,
  };
}
