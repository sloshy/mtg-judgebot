// A list read a page at a time: the first page is a read like any other, and
// older ones are added under it on request.

import { createMemo, createSignal } from "solid-js";

export interface Batch<T> {
  items: T[];
  /** The cursor of the page after this one, or null. */
  next: string | null;
}

/** The pages read after `of`, the first page they continue. */
interface Older<T> extends Batch<T> {
  of: Batch<T>;
  /** Why the latest of them could not be read. */
  failure: unknown;
}

export interface Pages<T> {
  items: () => T[];
  /** Whether there is an older page. */
  hasMore: () => boolean;
  /** Whether an older page of this list is being read. */
  loading: () => boolean;
  /** Why the last older page could not be read, or null. The list stays. */
  failure: () => unknown;
  /** Read the next older page. For a handler. */
  more: () => void;
}

/** `first` reads the first page, tracking what it depends on: when that
 * changes the list starts over. `older` reads the page at a cursor, asked the
 * same way as the first page it continues.
 *
 * Older pages are kept under the first page's own object. A first page read
 * again is another object, so they are gone with it, and an answer that comes
 * late for a list no longer shown finds its place taken. Reading one is a
 * plain `async` function: an action would hold a filter chosen meanwhile
 * until the older page had landed. */
export function createPages<Q, T>(
  query: () => Q,
  read: (query: Q, cursor?: string) => Promise<Batch<T>>,
): Pages<T> {
  const first = createMemo(async () => {
    const asked = query();
    const batch = await read(asked);
    return { ...batch, asked };
  });
  const [older, setOlder] = createSignal<Older<T> | null>(null);
  const [busy, setBusy] = createSignal<Batch<T> | null>(null);
  const added = () => {
    const o = older();
    return o !== null && o.of === first() ? o : null;
  };

  async function load(of: Batch<T> & { asked: Q }, cursor: string): Promise<void> {
    const change = (to: (had: Older<T>) => Older<T>) =>
      setOlder((had) => (had === null || had.of !== of ? had : to(had)));
    try {
      const batch = await read(of.asked, cursor);
      change((had) => ({
        of,
        items: [...had.items, ...batch.items],
        next: batch.next,
        failure: null,
      }));
    } catch (failure) {
      change((had) => ({ ...had, failure }));
    }
    setBusy((had) => (had === of ? null : had));
  }

  return {
    items: () => [...first().items, ...(added()?.items ?? [])],
    hasMore: () => (added() ?? first()).next !== null,
    loading: () => busy() === first(),
    failure: () => added()?.failure ?? null,
    more: () => {
      const of = first();
      const cursor = (added() ?? of).next;
      if (cursor === null) return;
      // Decided in the updater, which sees a click of the same turn.
      let reading = true;
      setBusy((had) => {
        reading = had === of;
        return of;
      });
      if (reading) return;
      setOlder((had) =>
        had !== null && had.of === of
          ? { ...had, failure: null }
          : { of, items: [], next: of.next, failure: null },
      );
      void load(of, cursor);
    },
  };
}
