// Whether the reader counts the web's ratings beside Discord's: they are
// anonymous and never shape later answers, so they are left out until asked
// for. The choice is remembered in this browser and shared by every place
// that shows ratings.

import { type Accessor, createContext, createSignal } from "solid-js";

const KEY = "judgebot-web-ratings";

function stored(): boolean {
  try {
    return localStorage.getItem(KEY) === "shown";
  } catch {
    return false;
  }
}

export interface WebRatings {
  shown: Accessor<boolean>;
  /** Count them, or leave them out again. */
  toggle: () => void;
}

export const WebRatingsContext = createContext<WebRatings>();

export function createWebRatings(): WebRatings {
  const [shown, setShown] = createSignal(stored());
  const toggle = (): void => {
    const next = setShown((had) => !had);
    try {
      localStorage.setItem(KEY, next ? "shown" : "hidden");
    } catch {
      // Storage blocked: remembered for this page only.
    }
  };
  return { shown, toggle };
}
