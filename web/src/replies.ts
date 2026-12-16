// Which call the question box is replying to. A reply is a question sent
// with the call it replies to (`reply_to`); the server judges it from that
// conversation (crates/core/src/reply.rs).

import { type Accessor, createContext, createSignal } from "solid-js";
import { href, type Router } from "./router";

/** The call a reply is being written to, and its question, to show which. */
export interface ReplyTarget {
  call: string;
  question: string;
}

export interface Replies {
  /** The call the question box is replying to, or null. */
  target: Accessor<ReplyTarget | null>;
  /** Start a reply to `to`: the question box takes it, on its own page. */
  start: (to: ReplyTarget) => void;
  /** Stop replying; the box asks a question of its own again. */
  cancel: () => void;
  /** Whether a call at `depth` (1 for a question) can be replied to here. */
  canReply: (depth: number) => boolean;
}

export const RepliesContext = createContext<Replies>();

/** `maxDepth`: how many calls a conversation may hold here, 1 for no replies. */
export function createReplies(maxDepth: Accessor<number>, router: Router): Replies {
  const [target, setTarget] = createSignal<ReplyTarget | null>(null);
  return {
    target,
    start: (to) => {
      setTarget(to);
      if (router.route().page !== "ask") router.navigate(href({ page: "ask" }));
    },
    cancel: () => {
      setTarget(null);
    },
    canReply: (depth) => depth < maxDepth(),
  };
}
