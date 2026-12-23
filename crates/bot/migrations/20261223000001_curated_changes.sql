-- The operator's changes to a curated list, kept apart from the list (D52).
--
-- card_aliases and card_notes are now always built: the copy compiled into
-- the running binary with these changes over it. An upgrade can therefore
-- change the built-in copy freely, and an operator's entry still wins.
--
-- name is a lowercased alias, or a card name for a note. value is what the
-- operator's entry says (a card name, or a note's text), and NULL turns the
-- built-in entry of that name off.
CREATE TABLE curated_changes (
    list  text NOT NULL CHECK (list IN ('aliases', 'notes')),
    name  text NOT NULL CHECK (name <> ''),
    value text CHECK (value <> ''),
    PRIMARY KEY (list, name)
);

-- A curated_lists row now says only that the list is built this way. A list
-- loaded from the operator's file was the whole list, not changes to it, so
-- it loses its row: like a list from before the record existed, it is
-- converted by the next load or refresh, which has the built-in copies to
-- compare it with (crates/bot/src/ingest/lists.rs).
DELETE FROM curated_lists WHERE source = 'file';
ALTER TABLE curated_lists
    DROP COLUMN source,
    DROP COLUMN digest;
