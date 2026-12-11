// Replying to an answer: which call the question box is replying to, and
// the button that starts a reply. A reply is a question sent with the call
// it replies to (`reply_to`); the server judges it from that conversation
// (crates/core/src/reply.rs).

import { createSignal, Show } from "solid-js";
import type { Messages } from "./messages";
import { href, navigate, route } from "./router";

/** The call a reply is being written to, and its question, to show which. */
export interface ReplyTarget {
  call: string;
  question: string;
}

// How long a conversation may be here (`/api/about`'s `reply_depth`); 1
// until the server says otherwise, which is replies off.
const [maxDepth, setMaxDepth] = createSignal(1);

/** Let the page reply, in conversations up to `depth` calls long. */
export function enableReplies(depth: number): void {
  setMaxDepth(depth);
}

/** Whether a call at `depth` (1 for a question) can be replied to here. */
export function canReply(depth: number): boolean {
  return depth < maxDepth();
}

const [target, setTarget] = createSignal<ReplyTarget | null>(null);

/** The call the question box is replying to, or null. */
export const replying = target;

/** Stop replying; the box asks a question of its own again. */
export function cancelReply(): void {
  setTarget(null);
}

/** Start a reply to `to`: the question box takes it, on its own page. */
export function replyTo(to: ReplyTarget): void {
  setTarget(to);
  if (route().page !== "ask") navigate(href({ page: "ask" }));
}

/** The button under an answer that starts a reply to it; nothing where the
 * conversation is already as long as it may be, or replies are off. */
export function ReplyButton(props: { m: Messages; call: string; depth: number; question: string }) {
  return (
    <Show when={canReply(props.depth)}>
      <p class="reply-action">
        <button
          type="button"
          class="chip"
          onClick={() => replyTo({ call: props.call, question: props.question })}
        >
          <svg viewBox="0 0 20 20" width="14" height="14" aria-hidden="true">
            <path
              d="M8 5 3.5 9.5 8 14M4 9.5h8a4.5 4.5 0 0 1 4.5 4.5v1"
              fill="none"
              stroke="currentColor"
              stroke-width="1.8"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
          {props.m.reply}
        </button>
      </p>
    </Show>
  );
}
