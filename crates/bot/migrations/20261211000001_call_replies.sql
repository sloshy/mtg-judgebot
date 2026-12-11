-- Replies (D48): a call asked in answer to an earlier call.
--
-- `reply_to` is the call replied to and `depth` the call's place in its
-- chain: 1 for a question that replies to nothing, the parent's depth plus
-- one for a reply. `JUDGE_REPLY_DEPTH` bounds the depth a new reply may have;
-- the column records what each call was stored at, so lowering the setting
-- changes nothing already stored.
--
-- A reply is deleted with the call it replies to (the retention's prune
-- included): its answer leans on that call's question and citations, and
-- means little without them.
--
-- A build from before this migration neither writes nor reads the columns:
-- it stores every call at depth 1, shows a stored reply as a question of
-- its own (with rating buttons), and its retirement pass retires a reply
-- that holds no citation of its own as "no citations". This build's pass
-- restores those.
--
-- `conversation_at` is when a reply's conversation began: the `created_at` of
-- its first question, NULL on a question. The public pages show a call by
-- its age (`JUDGE_FEED_DAYS`), and a reply restates what it replies to, so a
-- reply is shown by its conversation's age: it leaves the pages with the
-- question it hangs under, not after it.
ALTER TABLE calls
    ADD COLUMN reply_to        uuid REFERENCES calls(id) ON DELETE CASCADE,
    ADD COLUMN depth           smallint NOT NULL DEFAULT 1,
    ADD COLUMN conversation_at timestamptz,
    ADD CONSTRAINT calls_reply_depth CHECK (
        depth >= 1 AND (reply_to IS NULL) = (depth = 1) AND reply_to IS DISTINCT FROM id
    ),
    ADD CONSTRAINT calls_conversation_at CHECK ((reply_to IS NULL) = (conversation_at IS NULL));

-- The replies to a call, oldest first: the call's page, and the cascade.
CREATE INDEX calls_reply_to_idx ON calls (reply_to, created_at) WHERE reply_to IS NOT NULL;

-- A reply is never rated (`CallStore::rate` refuses one) and the prior-call
-- query leaves replies out, so one is never a prior-call example. The
-- `calls_rated` view is unchanged.
