-- Two verdicts, a comment and its tags (D50). A 3.0 migration: it rewrites
-- rows and drops columns, which only a major may do.
--
-- A rating is Correct (3) or Incorrect (1). Either may carry a comment in
-- the rater's words, and a comment is filed under one or more tags
-- (judge_core::FeedbackTag) by the tagging model or the operator, never by
-- its rater. Before 3.0 a rating could also be Partially correct (2), and a
-- rating that found fault carried a category its rater chose and two texts,
-- "what is wrong" and "the right answer".

-- Partially correct is Incorrect now: an answer that is not fully right is
-- not kept as an example (D10). The scale keeps its ends, so the crowd's
-- mean and its prior of 2.0 mean what they did.
UPDATE ratings SET score = 1 WHERE score = 2;
ALTER TABLE ratings
    DROP CONSTRAINT ratings_score_check,
    ADD CONSTRAINT ratings_score_check CHECK (score IN (1, 3));

ALTER TABLE ratings
    ADD COLUMN comment text,
    -- When the comment was written or last changed: what tells one comment
    -- from the one that replaced it. The rating's own `ts` is when the
    -- verdict was given, which a comment added later does not change.
    ADD COLUMN commented_at timestamptz,
    ADD COLUMN tags text[],
    ADD COLUMN tagged_by text,
    ADD COLUMN tagged_at timestamptz;

-- The two texts become the one comment, a blank line between them, whole.
UPDATE ratings
SET comment = concat_ws(E'\n\n', what_wrong, right_answer),
    commented_at = ts
WHERE what_wrong IS NOT NULL OR right_answer IS NOT NULL;

-- The category a rater chose becomes the rating's tag, marked as theirs.
UPDATE ratings
SET tags = ARRAY[CASE category
                     WHEN 'wrong_conclusion' THEN 'correction'
                     WHEN 'missed_part' THEN 'additional_context'
                     ELSE category
                 END],
    tagged_by = 'rater',
    tagged_at = ts
WHERE category IS NOT NULL;

ALTER TABLE ratings
    DROP CONSTRAINT ratings_reason_needs_a_fault,
    DROP CONSTRAINT ratings_texts_need_a_category,
    DROP COLUMN category,
    DROP COLUMN what_wrong,
    DROP COLUMN right_answer,
    -- A rater may write 2000 characters (judge_core::FEEDBACK_TEXT_MAX_CHARS).
    -- The two more are for a comment merged above from two texts of 1000.
    ADD CONSTRAINT ratings_comment_check CHECK (char_length(comment) BETWEEN 1 AND 2002),
    ADD CONSTRAINT ratings_comment_has_its_time
        CHECK ((comment IS NULL) = (commented_at IS NULL)),
    -- Tagged means at least one tag, each a known one.
    ADD CONSTRAINT ratings_tags_check
        CHECK (cardinality(tags) > 0
               AND tags <@ ARRAY['correction', 'additional_context', 'bad_citation', 'wrong_card',
                                 'misread_question', 'wrong_refusal', 'outdated', 'spam',
                                 'harassment', 'junk', 'other']::text[]),
    ADD CONSTRAINT ratings_tagged_by_check CHECK (tagged_by IN ('rater', 'model', 'operator')),
    -- Tags, who gave them and when go together.
    ADD CONSTRAINT ratings_tags_have_a_tagger
        CHECK ((tags IS NULL) = (tagged_by IS NULL) AND (tags IS NULL) = (tagged_at IS NULL));
