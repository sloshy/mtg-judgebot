# Web page conventions

How the page under `web/src` is written. It is Solid 2 (`solid-js` 2.x, `@solidjs/web`,
compiled by `@solidjs/vite-plugin`), which is not Solid 1 and not React. Code written
from memory of either is the main source of bugs here.

## References

In the order to trust them:

1. The files that ship with the installed version:
   - `node_modules/solid-js/skills/solid-2.0/SKILL.md`: the primer. Read it before
     writing or reviewing Solid code.
   - `node_modules/solid-js/CHEATSHEET.md`: every API on one page.
   - `node_modules/solid-js/skills/reactivity-diagnostics/SKILL.md`: one section per
     development diagnostic, with its repair.
2. <https://docs.solidjs.com> (each page has a `.md` twin).
3. This file, for the choices that are this page's own.

## Checks

- **Lint.** `npm run lint` runs Biome, then oxlint with `eslint-plugin-solid`'s Solid 2
  preset over `src`, every rule an error (`.oxlintrc.json`, held to the preset by
  `oxlint-preset.check.mjs`, which also refuses a comment that turns a rule off).
- **Diagnostics.** The browser suite runs the page on Solid's development build, which
  prints `[CODE] message` to the console. A test fails when its pages print a code or
  throw an uncaught error (`e2e/helpers/test.ts`). Codes that judge timing or graph size
  are advisory and listed only (`ADVISORY_CODES` in `e2e/helpers/diagnostics.ts`).
  `npm run e2e:report` fails nothing and counts what the suite printed. Fix the cause of
  a diagnostic. Never quiet one with `untrack`, `ownedWrite`, `queueMicrotask`,
  `setTimeout` or a deferred write.
- **Behaviour.** A change to how the page behaves gets a spec in `e2e/` that covers the
  change of state: a slow answer landing late, a failed load, where the focus goes.

## State

Ask in this order and stop at the first yes.

| Question                                | Where it lives                                        |
| --------------------------------------- | ----------------------------------------------------- |
| Should a link or a reload reproduce it? | The address (`router.ts`)                             |
| Does the server own it?                 | An async memo. The page holds a view, not a copy      |
| Does one component read and write it?   | A signal in that component                            |
| Do nearby components need it?           | Their common parent, passed down as props             |
| Does the whole page need it?            | A store created in a provider, read with `useContext` |

- Module scope holds constants and `createContext` calls. No `createSignal`,
  `createStore`, `createMemo` or `createEffect` runs while a module loads.
- A state module exports a type, a `createX(inputs)` factory and a context with no
  default. The factory never calls `useContext`: what it needs is an argument. One
  providers file per app calls each factory once: `src/providers.tsx` for the public
  page, `src/admin/providers.tsx` for the admin pages.
- A missing provider throws. Do not wrap `useContext` in a hook that checks again.

## Derivations

Before writing `createEffect`, take the first of these that fits:

1. A plain function, when the value is cheap and read in one place.
2. `createMemo`, when it is shared, costly, or must not notify on an equal value.
3. An async memo, when the value comes from a request.
4. A writable derivation, `createSignal(() => source())`, when local state starts
   from, or resets with, something else.
5. The handler that causes the change, for "this happened, so also do that".
6. `onSettled`, for setup that starts after the first render. Return the teardown.
7. `createEffect`, only where the apply drives something Solid does not own: storage,
   `document`, a timer, focus, scroll.

An effect whose apply writes a signal is a copy that lags its source by one update
(`EFFECT_RELAY_TEAR`). The effects this page keeps:

| Effect                    | Drives                                                  |
| ------------------------- | ------------------------------------------------------- |
| `<html lang>` (both apps) | `document.documentElement`                              |
| The admin pages' title    | `document.title`                                        |
| Focus when a reply starts | The question box                                        |
| The box's height          | Its `style.height`, where CSS `field-sizing` is missing |

## Props and JSX

- Read `props.x` where it is used: JSX, a memo, an effect's compute, a handler. Never
  destructure props, and never read a prop or a signal at the top of a component or of a
  `<For>`, `<Show>` or `<Match>` callback (`STRICT_READ_UNTRACKED`).
- JSX props take values (`<Row count={count()} />`). A hook takes accessors and is never
  called conditionally.
- Classes are arrays and objects, one class per entry:
  `class={["chip", `rate-${score}`, { active: on() }]}`. No class built with a template,
  `+` or `.join`.
- A handler binds once. `onClick={cond() ? a : b}` never changes: decide inside it.
- Attributes are lowercase. A boolean attribute is present or absent, so ARIA and
  `data-*` states take the strings `"true"` and `"false"`.
- A list read again from the server is keyed: `<For each={rows} keyed={(row) => row.id}>`
  (`UNSTABLE_LIST_IDENTITY`). Under a key function the row is an accessor.
- A field the visitor types in holds a draft signal written from `onInput`
  (`src/draft.ts` for a filter). A `value` bound to something else is written over the
  typed text whenever the template updates (`UNCOMMITTED_INPUT_OVERWRITTEN`).
- Every read depends on `router.location().visit`, and its `on` is the location: the same
  address again is another try. A read that ignored it would leave the dots up.
- A `<select>` is bound by `value` alone, with its options from one keyed list. No
  `selected` on an option.
- Setup with its teardown is `onSettled(() => { …; return teardown })`. Teardown alone,
  or anything that must exist before the first render settles (the router's listeners),
  is `onCleanup` in the body: the one exception to the cheatsheet's advice to
  keep `onCleanup` for computations.

## Reading data

A request is a derivation: `createMemo(() => fetchFeed(query()))`, read under a boundary.

- **Fetchers throw.** A failed read throws a `LoadError` (`src/request.ts`) that carries
  the status and the server's message, and `LoadBoundary` (`src/LoadBoundary.tsx`) words
  it: a 404 is a note, a 503 is maintenance, a 429 is a rate limit. The admin client
  reports a 401 to the session itself, which goes back to the token screen unless a newer
  token has come since.
  Three do not throw, because a failure there is something to show or to live with:
  `askJudge` and `rateCall` return the refusal as their reply, and `GET /api/about`
  failing is one of its states (on the admin pages, the language they already have).
- **No request state by hand.** No `loading` or `failed` signal, no request counter, no
  refresh key. Solid drops the answer to a superseded read.
- Read every reactive input before the first `await`. Never put `try`/`catch` around a
  reactive read: a pending read throws on purpose.
- **`GET /api/about` never blocks the page.** The question box must work before it
  answers and when it never does, so it is an async memo with a typed first value
  (`createMemo(fn, { loadingValue })`: asking, then unanswered or answered). The locale
  and the catalog are derived from it and never pend.
- `<Loading on={key()}>` takes a value, not an accessor, and what it waits for is not
  read outside it (`LOADING_ON_OUTSIDE_HOLD`).
- After its first value a read holds the screen until its replacement is ready. Each
  read says what the visitor sees meanwhile:

  | Read                                            | While it reloads                                                             |
  | ----------------------------------------------- | ---------------------------------------------------------------------------- |
  | Feed, admin calls, admin feedback: a new filter | The typing dots: `<Loading on={key}>`                                        |
  | The same: older pages                           | The list stays, the button says loading, a failure shows under the list      |
  | One call, one feedback item                     | A placeholder for the new one                                                |
  | Dashboard, admin usage: a new range or filter   | The chips move at once (`latest`), the old report stays, dimmed (`Arriving`) |

- `LoadBoundary` is `<Loading>` around `<Errored>`, in that order: with `<Errored>`
  outside, a failure stays on screen while the next address is read.
- What a form or a filter needs from a read (the models to offer) is told to a signal
  where the read lands (`src/offered.ts`), so the form never waits for it or is rebuilt.
- **Older pages of a list are loaded by a plain `async` handler** (`src/pages.ts`),
  stored under the first page they continue. An action would hold a filter chosen meanwhile until the older page
  arrived.
- A `<Show>` or `<Match>` whose condition reads ahead (`latest`) takes no function child.
  Its value can be gone while the child still draws, and that error halts the page
  (`REACTIVITY_HALTED`). Read the value again inside, with a default.
- The repeated click that reads a page again (the Feed tab on the feed) is part of the
  router's location value, not a refresh counter beside it.

## Changing data

- A write to the server is an `action` over a generator, called from a handler. `yield`
  each promise (`src/action.ts`). Hand it what it needs: its form may be gone by the time
  the server answers, and a prop read after a `yield` then throws.
- The admin writes are answered with the item as it now stands, which is put in place of
  the one on screen. Nothing is read again, so a saved change cannot turn into a failed
  read. A write that is not answered that way reads its views again with `refresh`.
- "Saving…" is a `createOptimistic(false)` flag set in the action. Not `isPending`, and
  not a signal in `try`/`finally`.
- Lock what started a save until it answers (the admin feedback forms). Inside an action
  a signal the action has written reads as it was, and a later write to it waits for the
  action, so the action cannot check what the visitor did to it meanwhile.
- A failed action does not reach `<Errored>`. Catch it and show it.
- **Asking a question is a plain `async` handler, not an action.** An answer takes up
  to a minute. An action would hold its own writes and the ones made with it until then:
  the new exchange, the emptied box, and whatever is typed into it next.

## Writes

Writes are applied at the next microtask: `setX(1); x()` still answers the old value.

- A handler that computes a value passes it on. Nothing writes a signal and then reads
  it back in the same turn. `theme.ts` once did, and the theme lagged one choice behind.
- The updater form (`setX((had) => …)`) sees earlier writes of the same turn.
- No writes in a component body, a memo or an effect's compute.
- `flush()` only in a handler, right before DOM work that needs the write applied:
  `ask()` flushes before it gives the focus back to a box that was disabled. It throws in
  an action.
- A store setter changes the draft's leaves (`entry.pins.push(pin)`). It does not swap in
  a rebuilt array or object (`IMMUTABLE_UPDATE_IN_STORE`).

## Text

Every string a visitor reads is in a catalog (`src/messages.ts`, `src/admin/messages.ts`).
What the server words (a reply's `message`) is shown as it comes.
