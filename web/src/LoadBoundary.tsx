// What a page shows in place of something it reads: the typing dots until it
// has landed, or why it could not be read.

import type { JSX } from "@solidjs/web";
import { createMemo, Errored, Loading, Show, useContext } from "solid-js";
import { BotMessage, Notice, Typing } from "./Chat";
import type { Messages } from "./messages";
import { LoadError } from "./request";
import { type Location, RouterContext } from "./router";

/** The words a failed read needs, from the catalog of the app it is in. */
export interface FailureWords {
  unreachable: string;
  strangeReply: (status: number) => string;
  maintenance: string;
  rateLimited: string;
  error: string;
  /** Whether a 401 has a screen of its own, the admin pages' token screen,
   * and so is not shown here. */
  refusedElsewhere: boolean;
}

export function publicWords(m: Messages): FailureWords {
  return {
    unreachable: m.unreachable,
    strangeReply: m.strangeReply,
    maintenance: m.replyTitle.maintenance,
    rateLimited: m.replyTitle.rate_limited,
    error: m.replyTitle.error,
    refusedElsewhere: false,
  };
}

interface FailureProps {
  /** The catalog of the message it comes in. */
  m: Messages;
  words: FailureWords;
  /** The title for a 404, where the address names one thing that may be gone. */
  missing?: string;
}

/** A failed read, as the judge's notice. */
export function LoadFailure(props: FailureProps & { error: unknown }) {
  const status = () => (props.error instanceof LoadError ? props.error.status : 0);
  const gone = () => status() === 404 && props.missing !== undefined;
  const title = () => {
    if (gone()) return props.missing ?? "";
    if (status() === 503) return props.words.maintenance;
    return status() === 429 ? props.words.rateLimited : props.words.error;
  };
  const text = () => {
    const e = props.error;
    // Anything else is a fault of the page's own: it has no words for it.
    if (!(e instanceof LoadError)) return undefined;
    return (
      e.said ?? (e.status === 0 ? props.words.unreachable : props.words.strangeReply(e.status))
    );
  };
  return (
    <Show when={status() !== 401 || !props.words.refusedElsewhere}>
      <BotMessage m={props.m}>
        <Notice
          tone={gone() || status() === 503 ? "note" : "danger"}
          title={title()}
          role={gone() ? undefined : "alert"}
        >
          <Show when={text()}>{(words) => <p>{words()}</p>}</Show>
        </Notice>
      </BotMessage>
    </Show>
  );
}

/** Why the read of the address on screen failed, until the visitor goes to
 * another: then the dots, because the failure is not about that one. */
function ReadFailed(props: FailureProps & { error: unknown }) {
  const router = useContext(RouterContext);
  // Where the page was when this error came.
  const failed = createMemo<{ error: unknown; at: Location }>((had) => {
    const at = router.location();
    const error = props.error;
    return had !== undefined && had.error === error ? had : { error, at };
  });
  return (
    <Show when={failed().at === router.location()} fallback={<Typing m={props.m} loading={true} />}>
      <LoadFailure m={props.m} words={props.words} missing={props.missing} error={props.error} />
    </Show>
  );
}

/** The boundary around what a read is shown in. With `on`, a change of it
 * shows the dots again, for another subject (another call, another filter),
 * also when the one before could not be read. Without it the old content
 * stays until the new has landed, and the page says so itself
 * (`Arriving`). */
export function LoadBoundary(props: FailureProps & { on?: unknown; children: JSX.Element }) {
  return (
    <Loading on={props.on} fallback={<Typing m={props.m} loading={true} />}>
      <Errored
        fallback={(error) => (
          <ReadFailed m={props.m} words={props.words} missing={props.missing} error={error()} />
        )}
      >
        {props.children}
      </Errored>
    </Loading>
  );
}

/** A report that stays, dimmed, while the address the visitor has gone to is
 * read. */
export function Arriving(props: { children: JSX.Element }) {
  const router = useContext(RouterContext);
  return (
    <div
      class={["report", { "is-pending": router.arriving() }]}
      aria-busy={router.arriving() ? "true" : undefined}
    >
      {props.children}
    </div>
  );
}
