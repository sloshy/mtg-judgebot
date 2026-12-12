-- Comments tagged by a model (D50). The tagging itself is `judge_bot::tagging`.
--
-- A comment written while tagging is on is `tag_pending` until a model (or
-- the operator) has tagged it. Pending, it is in the operator's queue as
-- untagged and is not shown on the public pages: a comment is held back
-- until something has looked at it. `tag_tried_at` is the claim a process
-- takes before it sends a comment to the model, so two processes do not pay
-- for the same one, and `tag_attempts` counts the calls that came back
-- unusable, after a few of which the comment is left for the operator.
--
-- Nothing is pending after the migration that made comments: every comment
-- from before 3.0 came with a category, which is its tag.
ALTER TABLE ratings
    ADD COLUMN tag_pending boolean NOT NULL DEFAULT false,
    ADD COLUMN tag_attempts smallint NOT NULL DEFAULT 0 CHECK (tag_attempts >= 0),
    ADD COLUMN tag_tried_at timestamptz,
    -- Pending is a comment with no tags yet.
    ADD CONSTRAINT ratings_pending_is_an_untagged_comment
        CHECK (NOT tag_pending OR (comment IS NOT NULL AND tags IS NULL));

-- The sweep's read: the oldest pending comment.
CREATE INDEX ratings_tag_pending_idx ON ratings (commented_at) WHERE tag_pending;

-- One row per comment sent to the tagging model, kept for an hour: what the
-- hourly limits count (a rater's, and the instance's). A row is a time and
-- whose comment it was, nothing of the comment. `/forget` takes the rater's
-- id off their rows (NULL) and leaves the rows, so the instance's count
-- still has them.
CREATE TABLE tag_sends (
    user_id text,
    sent_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX tag_sends_sent_at_idx ON tag_sends (sent_at);
CREATE INDEX tag_sends_user_idx ON tag_sends (user_id, sent_at);

-- A tagging call is a stage of its own (judge_core::Stage::Tagging). Nothing
-- stores a charge with it yet: it belongs to no run. The check takes it so
-- that every stage the code names can be stored.
ALTER TABLE judge_run_charges
    DROP CONSTRAINT judge_run_charges_stage_check,
    ADD CONSTRAINT judge_run_charges_stage_check
        CHECK (stage IN ('extraction', 'synthesis', 'tool_round', 'embedding', 'tagging'));
