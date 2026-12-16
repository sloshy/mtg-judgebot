// Port scaffolding (#59), deleted in the rework: the reads still have the
// shape `createResource` gave them in Solid 1 (a value that stays while its
// replacement loads, and a `loading` flag), kept by an effect so that the
// move to Solid 2 changes no timing. Each use becomes an async memo under a
// boundary.

import { createEffect, createMemo, createSignal } from "solid-js";

export interface Load<T> {
  /** The latest value read; the one before it while another loads. */
  (): T | undefined;
  /** Whether a read is out. */
  readonly loading: boolean;
  /** Replace the value, as a write the server answered with. */
  set: (value: T) => void;
}

/** Read `fetcher(source())` now and whenever `source` changes. An answer to
 * anything but the latest read is dropped. `fetcher` runs outside any
 * tracking, so `source` hands it everything reactive it needs. */
export function createLoad<S, T>(source: () => S, fetcher: (source: S) => Promise<T>): Load<T> {
  // One object per change of `source`, to tell one read from the next.
  const asked = createMemo(() => ({ source: source() }));
  const [value, setValue] = createSignal<T | undefined>(undefined);
  // The read `value` answers. `loading` is derived from it, not written when
  // a read starts, so it turns true in the same update as the change of
  // `source`, for every reader at once (as `createResource`'s did).
  const [answered, setAnswered] = createSignal<object | undefined>(undefined);
  const loading = createMemo(() => asked() !== answered());
  let latest: object | undefined;
  createEffect(asked, (read) => {
    latest = read;
    void fetcher(read.source).then((v) => {
      if (latest !== read) return;
      setValue(() => v);
      setAnswered(read);
    });
  });
  // The signal's own accessor, with the two extras hung on it.
  const read = value as unknown as Load<T>;
  Object.defineProperty(read, "loading", { get: () => loading() });
  read.set = (v) => {
    setValue(() => v);
  };
  return read;
}
