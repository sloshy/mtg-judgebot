// The colour theme: the visitor's choice (Auto, Dark or Light) and the theme it resolves to, set as
// `data-theme` on <html> for styles.css. Auto follows `prefers-color-scheme`
// and keeps following it while the page is open. The choice is a per-browser
// convenience in localStorage; when storage is unavailable it is Auto.

import { type Accessor, createContext, createSignal, onCleanup } from "solid-js";

export type ThemeChoice = "auto" | "dark" | "light";
export const THEME_CHOICES: readonly ThemeChoice[] = ["auto", "dark", "light"];

const KEY = "judgebot-theme";

function stored(): ThemeChoice {
  try {
    const v = localStorage.getItem(KEY);
    return THEME_CHOICES.find((c) => c === v) ?? "auto";
  } catch {
    return "auto";
  }
}

export interface Theme {
  choice: Accessor<ThemeChoice>;
  /** Choose a theme, remembering it in this browser when storage allows. */
  choose: (c: ThemeChoice) => void;
}

export const ThemeContext = createContext<Theme>();

/** The visitor's theme, shown on <html> from here on. */
export function createTheme(): Theme {
  const light = window.matchMedia("(prefers-color-scheme: light)");
  /** Show the theme `c` stands for. The choice is passed in: a signal just
   * written still reads as it was. */
  const apply = (c: ThemeChoice): void => {
    const resolved = c === "auto" ? (light.matches ? "light" : "dark") : c;
    document.documentElement.dataset.theme = resolved;
  };

  const first = stored();
  const [choice, setChoice] = createSignal<ThemeChoice>(first);
  // Now, before anything is drawn.
  apply(first);
  const onChange = () => apply(choice());
  light.addEventListener("change", onChange);
  onCleanup(() => light.removeEventListener("change", onChange));

  const choose = (c: ThemeChoice): void => {
    setChoice(c);
    try {
      if (c === "auto") localStorage.removeItem(KEY);
      else localStorage.setItem(KEY, c);
    } catch {
      // Storage blocked: the choice lasts for this page only.
    }
    apply(c);
  };
  return { choice, choose };
}
