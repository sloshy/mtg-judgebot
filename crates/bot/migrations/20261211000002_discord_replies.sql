-- Replying on Discord (D48): a reply to one of the bot's messages is a reply
-- to the call that message shows.
--
-- Which stored call a public message of the bot's shows. Written when an
-- answer is posted (a `/judge` answer, a picked or retried one, a reply's),
-- read when someone replies to that message. A message shown to its asker
-- alone (`/judge-private`) cannot be replied to and is not here. Nothing but
-- the two ids is kept; `/forget` and the retention act on the call, and its
-- rows here go with it.
--
-- An answer posted before this table existed is still found: its rating
-- buttons name its call, and a reply carries the message it replies to.
CREATE TABLE discord_messages (
    message_id bigint      PRIMARY KEY,
    call_id    uuid        NOT NULL REFERENCES calls(id) ON DELETE CASCADE,
    posted_at  timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX discord_messages_call_idx ON discord_messages (call_id);

-- One row per reply message a process has taken to answer, so each is
-- answered once. With `DISCORD_INTERACTIONS=http` every process has a gateway
-- connection of its own for message events, and during a deploy the old and
-- the new one both receive each message; the first to insert its row answers.
-- No text and no user: a message id and a time. Taking a claim deletes the
-- claims older than a day.
CREATE TABLE reply_claims (
    message_id bigint      PRIMARY KEY,
    claimed_at timestamptz NOT NULL DEFAULT now()
);
