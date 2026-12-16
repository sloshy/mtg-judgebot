// What a visitor has typed or picked in a filter and not yet applied.

import { type Accessor, createMemo, createSignal } from "solid-js";

/** A field's text: `applied` until the visitor changes it, and again when
 * another value is applied. A change of the address that leaves this one
 * alone (a chip beside the form) does not touch what is typed. */
export function createDraft(applied: () => string): [Accessor<string>, (text: string) => void] {
  // A memo in front: only another value starts the draft over.
  const value = createMemo(applied);
  const [draft, setDraft] = createSignal(() => value());
  return [
    draft,
    (text) => {
      setDraft(text);
    },
  ];
}
