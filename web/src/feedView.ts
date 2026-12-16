// The feed's two layouts, remembered in this browser.

import { type Accessor, createContext, createSignal } from "solid-js";

/** A line per question that opens in place, or every exchange in full. */
export type View = "compact" | "expanded";

const KEY = "judgebot-feed-view";

function stored(): View {
  try {
    return localStorage.getItem(KEY) === "expanded" ? "expanded" : "compact";
  } catch {
    return "compact";
  }
}

export interface FeedView {
  view: Accessor<View>;
  /** Choose a layout, remembering it when storage allows. */
  choose: (v: View) => void;
}

export const FeedViewContext = createContext<FeedView>();

export function createFeedView(): FeedView {
  const [view, setView] = createSignal<View>(stored());
  const choose = (v: View): void => {
    setView(v);
    try {
      localStorage.setItem(KEY, v);
    } catch {
      // Storage blocked: the layout lasts for this page only.
    }
  };
  return { view, choose };
}
