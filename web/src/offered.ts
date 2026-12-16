// The models a dashboard offers as a filter, on the public page and the
// admin one. A report with a model chosen names only that model, so choosing
// one would hide the rest: what is offered is what a report with none chosen
// named, for the same range and the same other filters.

import { createSignal } from "solid-js";

/** `names`, and whatever is chosen that they lack: a model applied, or only
 * picked so far, stays in its list whatever the server names next. */
export function withChosen(
  names: readonly string[],
  chosen: readonly (string | undefined)[],
): readonly string[] {
  const missing = chosen.filter((c): c is string => c !== undefined && c !== "");
  return [...new Set([...names, ...missing])];
}

export interface OfferedModels {
  /** The models to offer for `scope`, the one `chosen` among them. */
  names: (scope: string, chosen: string | undefined) => readonly string[];
  /** A report with no model chosen named these. */
  learn: (scope: string, names: readonly string[]) => void;
}

/** Told by whoever reads the reports, where one lands, and not derived from
 * the report on screen: the filter must stand, with the focus or the text in
 * it, while a report is read and when it cannot be. */
export function createOfferedModels(): OfferedModels {
  const [known, setKnown] = createSignal<Record<string, readonly string[]>>({});
  return {
    names: (scope, chosen) => withChosen(known()[scope] ?? [], [chosen]),
    learn: (scope, names) => {
      setKnown((had) => ({ ...had, [scope]: names }));
    },
  };
}
