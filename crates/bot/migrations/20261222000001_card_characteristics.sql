-- The printed characteristics of a face beyond its text and cost: power and
-- toughness, a planeswalker's loyalty, a battle's defense, and the color
-- indicator (CR 204). Text, not numbers: `*`, `1+*` and `X` are printed values.
--
-- Written by the cards step. Until it has run under this release a face reads
-- as having none, which is what every face read as before.
ALTER TABLE card_faces
    ADD COLUMN power           text,
    ADD COLUMN toughness       text,
    ADD COLUMN loyalty         text,
    ADD COLUMN defense         text,
    -- Scryfall's letters (W, U, B, R, G); empty for a face without one.
    ADD COLUMN color_indicator text[] NOT NULL DEFAULT '{}',
    -- One kind of number box or none, and never half a size
    -- (`judge_core::Stats`).
    ADD CONSTRAINT card_faces_one_kind_of_stats
        CHECK (num_nonnulls(power, loyalty, defense) <= 1
               AND (power IS NULL) = (toughness IS NULL)),
    ADD CONSTRAINT card_faces_color_indicator_is_colors
        CHECK (color_indicator <@ '{W,U,B,R,G}'::text[]);
