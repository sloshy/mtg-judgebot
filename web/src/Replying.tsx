// The button that starts a reply to an answer.

import { Show, useContext } from "solid-js";
import type { Messages } from "./messages";
import { RepliesContext } from "./replies";

/** The button under an answer that starts a reply to it; nothing where the
 * conversation is already as long as it may be, or replies are off. */
export function ReplyButton(props: { m: Messages; call: string; depth: number; question: string }) {
  const replies = useContext(RepliesContext);
  return (
    <Show when={replies.canReply(props.depth)}>
      <p class="reply-action">
        <button
          type="button"
          class="chip"
          onClick={() => replies.start({ call: props.call, question: props.question })}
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
