//! The Discord surface's text, one [`Messages`] per [`Locale`]
//! (`judge_core::locale`). Every reply, button label and command description
//! the bot sends comes from here; [`super::render`] fills them in and fits
//! them to Discord's limits. A field per message, so a new locale's catalog
//! that misses one does not compile.
//!
//! The pipeline's replies (busy, out of scope, a failed answer, the spend
//! cap, an unknown card, "did you mean…?") are here too, and the HTTP API
//! sends them as its `message`s (`judge_api::shape`), so the two interfaces
//! say the same thing.
//!
//! The pieces a "did you mean…?" or a Retry message is parsed back from
//! (`asked` and `pick_*`, `retry_body`) are plain `&str`s, so the question
//! limits can be computed over every locale at compile time
//! ([`super::render::PICK_QUESTION_LIMIT`]).

use std::{fmt, time::Duration};

use super::permissions::{Answered, Needed};

use judge_core::{Confidence, Forgotten, Locale, Score, locale::Catalogs};

/// One locale's Discord text.
#[derive(Clone, Copy)]
pub struct Messages {
    // ---- the pipeline's replies, shared with the HTTP API ----
    /// Every judge slot is taken.
    pub busy: &'static str,
    /// Tournament-policy and non-rules questions.
    pub out_of_scope: &'static str,
    /// The pipeline errored or could not produce a verified answer.
    pub failed: &'static str,
    /// The operator's spend cap has been reached.
    pub spend_cap: &'static str,
    /// No card matched: the names as listed (each already bolded), joined
    /// by the caller with [`Self::or`].
    pub cards_not_found: fn(&str) -> String,
    /// Joins alternatives in a list (`A or B`).
    pub or: &'static str,
    /// The buttonless "did you mean…?" lead, given the span.
    pub did_you_mean_head: fn(&str) -> String,
    /// After the listed choices, how many more there are.
    pub did_you_mean_more: fn(usize) -> String,
    /// The buttonless "did you mean…?" closing line.
    pub did_you_mean_tail: &'static str,
    /// Any command but `/help` and `/license` while a major upgrade migrates.
    pub maintenance: &'static str,
    /// A reply where replies are off (`JUDGE_REPLY_DEPTH` is 1 or unset).
    pub replies_off: &'static str,
    /// A reply to a call that is not stored, or is not the asker's to read.
    pub reply_not_found: &'static str,
    /// A reply to a conversation already as long as the setting allows,
    /// given that length.
    pub reply_too_deep: fn(u8) -> String,
    /// Under every reply's answer: a reply is not rated, and where a wrong
    /// answer is reported instead.
    pub reply_note: &'static str,
    /// In place of a reply's citations when it adds none to the earlier
    /// answers'.
    pub reply_no_citations: &'static str,

    // ---- the restated question and the "did you mean…?" prompt ----
    /// Between the asker's mention and the question: ` asked: `.
    pub asked: &'static str,
    /// The prompt's lead, before the span.
    pub pick_head: &'static str,
    /// The prompt's lead, after the span.
    pub pick_ask: &'static str,
    /// More candidates than buttons.
    pub pick_more: &'static str,
    /// One more ambiguous name follows.
    pub pick_later_one: &'static str,
    /// Several more follow: before the count.
    pub pick_later_head: &'static str,
    /// Several more follow: after the count.
    pub pick_later_tail: &'static str,

    // ---- buttons and their replies ----
    /// A pick answered too late, or its message no longer holds the question.
    pub expired: &'static str,
    /// A second click on a pick.
    pub already_picked: &'static str,
    /// A pick that could not be checked.
    pub pick_failed: &'static str,
    /// Someone other than the asker picked.
    pub not_yours: &'static str,
    /// Someone other than the asker pressed Retry.
    pub not_your_retry: &'static str,
    /// A Retry pressed a second time.
    pub already_retried: &'static str,
    /// A retried question's message while it is answered.
    pub retrying: &'static str,
    /// A pick's message while it is judged, given the card.
    pub working: fn(&str) -> String,
    /// A button whose id did not parse.
    pub unknown_button: &'static str,
    /// A rating button's label.
    pub rating_label: fn(Score) -> &'static str,
    /// The rating's acknowledgement, given its label, whether a comment
    /// came with it, and whether it counts as a judge's.
    pub rated: fn(&str, bool, bool) -> String,
    /// The same, for a rating with a comment, when
    /// `JUDGE_PUBLIC_FEEDBACK` shows comments on the public pages.
    pub rated_public: fn(&str, bool) -> String,
    /// Add a comment, under the acknowledgement of a Correct (a button's
    /// label, at most 80 characters).
    pub comment_label: &'static str,
    /// The same button when the Correct already has a comment (at most 80
    /// characters).
    pub comment_edit_label: &'static str,
    /// The Correct form sent back empty when there was no comment: nothing
    /// was added.
    pub no_comment: &'static str,
    /// The comment on a Correct was saved; `true` when
    /// `JUDGE_PUBLIC_FEEDBACK` shows comments on the public pages.
    pub comment_saved: fn(bool) -> String,
    /// The Correct form sent back empty over a comment: it was removed.
    pub comment_removed: &'static str,
    /// A submitted form with no comment field, opened by another build
    /// (across an upgrade): nothing was recorded.
    pub form_expired: &'static str,
    /// After an *Incorrect* rating: who reads the comment, given the
    /// operator's username.
    pub report_wrong: fn(&str) -> String,
    /// After [`Self::report_wrong`]: the issue form, given its URL.
    pub report_link: fn(&str) -> String,
    /// The rating could not be stored.
    pub rate_failed: &'static str,
    /// A rating of an answer the retention deleted.
    pub call_gone: &'static str,
    /// Correct clicked again: it is already recorded.
    pub already_rated: &'static str,
    /// "You already rated this…": the earlier rating's label, whether it
    /// has a comment (which replacing it drops), and the new rating's
    /// label. The two labels are equal when only the comment would change.
    pub replace_prompt: fn(&str, bool, &str) -> String,
    /// The Reply button's label, under an answer where replies are on.
    pub reply_label: &'static str,
    /// The reply form's title.
    pub reply_form_title: &'static str,
    /// The reply form's one field.
    pub reply_form_label: &'static str,
    /// Under that field: what a reply is, and who sees it.
    pub reply_form_hint: &'static str,
    /// Between `<@replier>` and a reply restated above its answer, where
    /// the reply came through the form and no message shows it.
    pub replied: &'static str,
    /// The Reply button pressed by a member who may not send messages in
    /// the channel: the answer would post their text there.
    pub reply_no_send: &'static str,
    /// Under a note that a reply sent through the form was not run (busy,
    /// the allowance used up, a failure): above the reply, given back so it
    /// need not be written again.
    pub reply_kept: &'static str,
    /// A reply's answer could not be posted after it was worked out.
    pub reply_unsent: &'static str,
    /// The Replace button's label.
    pub replace_label: &'static str,
    /// The Keep button's label.
    pub keep_label: &'static str,
    /// After Keep: the rating on record now, given its label and whether
    /// it has a comment.
    pub on_record: fn(&str, bool) -> String,
    /// After Keep, when the rater has no rating on the answer any more.
    pub no_rating: &'static str,
    /// The rating form's title, for the verdict its comment goes with (at
    /// most 45 characters).
    pub form_title: fn(Score) -> &'static str,
    /// The comment field's label (at most 45 characters).
    pub form_comment: fn(Score) -> &'static str,
    /// Its hint (at most 100 characters).
    pub form_comment_hint: fn(Score) -> &'static str,
    /// Its hint when comments are shown publicly (at most 100 characters).
    pub form_comment_hint_public: &'static str,
    /// A form field over its limit, given the limit: nothing was recorded.
    pub form_too_long: fn(usize) -> String,
    /// A form field holding a control character: nothing was recorded.
    pub form_bad_text: &'static str,
    /// The maintenance reply's body, above its Retry button.
    pub retry_body: &'static str,
    /// The Retry button's label.
    pub retry_label: &'static str,
    /// A Retry pressed while the upgrade is still migrating.
    pub still_upgrading: &'static str,
    /// The message could not be updated with the answer.
    pub edit_failed: &'static str,

    // ---- the answer's embed ----
    /// The footer's confidence and CR line.
    pub footer_meta: fn(Confidence, &str) -> String,
    /// The footer's line naming the resolved cards, joined.
    pub cards_line: fn(&str) -> String,
    /// Above the answer when it names cards that are not out yet and the
    /// loaded CR may not cover (D42): their names, joined.
    pub unreleased_note: fn(&str) -> String,
    /// A ruling citation's label: its date (with a leading space) and card
    /// name, either possibly absent.
    pub ruling_label: fn(&str, Option<&str>) -> String,
    /// An Oracle-text citation's label: the face (from 2, when not the
    /// first) and card name.
    pub oracle_label: fn(Option<usize>, Option<&str>) -> String,
    /// A legality citation's label: the card name.
    pub legality_label: fn(Option<&str>) -> String,
    /// A prior call citation's label.
    pub prior_call_label: &'static str,
    /// Opens a citation's quote, after its label.
    pub quote_open: &'static str,
    /// Closes a citation's quote.
    pub quote_close: &'static str,

    // ---- commands ----
    /// A command this build does not have.
    pub unknown_command: &'static str,
    /// `/judge` outside a server.
    pub server_only: &'static str,
    /// Past the per-user allowance: the limit, its window, and the wait.
    pub cooling_down: fn(u32, Duration, Duration) -> String,
    /// `/help`'s fixed part.
    pub help_body: &'static str,
    /// `/help`'s paragraph on what is stored, opening its second reply.
    pub help_stored: &'static str,
    /// The last line of [`Self::help_stored`]: what Discord sends the bot,
    /// with replies off.
    pub help_receives: &'static str,
    /// The same line with replies on, when it is sent channel messages too.
    pub help_receives_replies: &'static str,
    /// `/help`'s paragraph on the public feed, shown unless `JUDGE_FEED=false`.
    pub help_feed: &'static str,
    /// `/help`'s paragraph on replying, shown where replies are on, given
    /// how many messages a conversation may hold (`JUDGE_REPLY_DEPTH`) and
    /// whether a reply sent as a message is answered where `/help` was
    /// used, beside the Reply button.
    pub help_replies: fn(u8, bool) -> String,
    /// `/help`'s paragraph in place of the one on asking by mention, where
    /// the bot could answer no message: the instance answers what is given,
    /// but in the channel `/help` was used in the bot lacks the permissions
    /// named ([`Self::reply_permission`]).
    pub help_messages_not_here: fn(Answered, &[&str]) -> String,
    /// A permission the bot needs to answer a message, as Discord's server
    /// settings name it.
    pub reply_permission: fn(Needed) -> &'static str,
    /// The line under a `/judge` answer posted where the bot could not
    /// answer a reply sent as a message: the Reply button still works.
    pub replies_not_here: &'static str,
    /// What a reply or a question by mention is told in a channel where the
    /// bot lacks the permissions named, when it may still send there; and
    /// whether replies are on, so that the Reply button is another way.
    pub messages_not_here: fn(&[&str], bool) -> String,
    /// A reply that arrived with no text, where the bot is sent a message's
    /// text only when the message mentions it: the mention was off, or there
    /// was nothing but an attachment.
    pub reply_unread: &'static str,
    /// A reply with no text, where the bot is sent every message's text.
    pub reply_empty: &'static str,
    /// A reply over the question limit, given it.
    pub reply_too_long: fn(usize) -> String,
    /// A message that names the bot and says nothing else, where questions
    /// are asked that way.
    pub mention_empty: &'static str,
    /// A question asked by mention over the question limit, given it.
    pub mention_too_long: fn(usize) -> String,
    /// `/help`'s line on asking by mention, shown where that is on.
    pub help_mentions: &'static str,
    /// `/help`'s closing paragraph: AI-generated, unofficial.
    pub help_disclaimer: &'static str,
    /// `/help`'s data section heading.
    pub data_heading: &'static str,
    /// `/help`'s data section when it could not be read.
    pub data_unknown: &'static str,
    /// Who runs the bot: the username (in a code span) and the email, if any.
    pub contact: fn(&str, Option<&str>) -> String,
    /// `/license`'s heading.
    pub license_heading: &'static str,
    /// `/license`'s offer: program, copyright, licence name, licence URL,
    /// repository and the (possibly linked) revision.
    pub license: fn(&License<'_>) -> String,
    /// `/forget`'s confirmation.
    pub forgotten: fn(Forgotten) -> String,
    /// `/forget` failed.
    pub forget_failed: &'static str,
    /// `/card` with a blank or over-long name.
    pub lookup_bad_name: &'static str,
    /// `/rule` with something that is not a rule number.
    pub lookup_bad_rule: &'static str,
    /// A lookup the database could not serve.
    pub lookup_failed: &'static str,
    /// `/card`: a face's color indicator, given the colors as mana symbols.
    pub color_indicator: fn(&str) -> String,
    /// `/card`: a planeswalker's printed loyalty.
    pub loyalty: fn(&str) -> String,
    /// `/card`: a battle's printed defense.
    pub defense: fn(&str) -> String,
    /// `/card`: the card's color identity, given the colors as mana symbols,
    /// or `None` for a colorless one.
    pub color_identity: fn(Option<&str>) -> String,
    /// `/card` for a card with no rulings.
    pub no_rulings: &'static str,
    /// `/card`'s rulings heading, given how many.
    pub rulings_heading: fn(usize) -> String,
    /// `/card` when the name could mean several cards: the lead, given the
    /// name.
    pub card_ambiguous_head: fn(&str) -> String,
    /// `/card` when the name could mean several cards: the closing line.
    pub card_ambiguous_tail: &'static str,
    /// `/card` when nothing matched, given the name.
    pub card_not_found: fn(&str) -> String,
    /// `/rule`'s title: the rule asked for, and its heading if it has one.
    pub rule_title: fn(&str, Option<&str>) -> String,
    /// `/rule`'s footer and a CR date: `CR 2026-08-19`.
    pub cr_label: fn(&str) -> String,
    /// Appended when even the first rule had to be cut.
    pub long_rule_note: &'static str,
    /// `/rule` when the number names nothing.
    pub rule_not_found: fn(&str) -> String,
    /// After a list cut to fit an embed, given how many lines were left
    /// out (the citations, `/card`'s rulings).
    pub more_lines: fn(usize) -> String,

    // ---- command registration ----
    /// The commands' descriptions, as Discord lists them.
    pub commands: Commands,
}

/// The facts `/license` states.
#[derive(Clone, Copy, Debug)]
pub struct License<'a> {
    /// The program's name.
    pub program: &'a str,
    /// The copyright line.
    pub copyright: &'a str,
    /// The licence, in words.
    pub license_name: &'a str,
    /// Where to read it.
    pub license_url: &'a str,
    /// Where the source is.
    pub repository: &'a str,
    /// The revision phrase, linked to the commit when the build knew it.
    pub revision: &'a str,
}

/// The seven commands' descriptions and their options' (Discord allows 100
/// characters each; a test holds every locale to it).
#[derive(Clone, Copy, Debug)]
pub struct Commands {
    /// `/judge`.
    pub judge: &'static str,
    /// `/judge question:` and `/judge-private question:`.
    pub judge_question: &'static str,
    /// `/judge-private`.
    pub judge_private: &'static str,
    /// `/card`.
    pub card: &'static str,
    /// `/card name:`.
    pub card_name: &'static str,
    /// `/rule`.
    pub rule: &'static str,
    /// `/rule id:`.
    pub rule_id: &'static str,
    /// `/help`.
    pub help: &'static str,
    /// `/license`.
    pub license: &'static str,
    /// `/forget`.
    pub forget: &'static str,
}

impl fmt::Debug for Messages {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("discord::catalog::Messages")
    }
}

const CATALOGS: Catalogs<Messages> = Catalogs::new(&EN, &STUB);

/// The Discord text in `locale`.
#[must_use]
pub const fn messages(locale: Locale) -> &'static Messages {
    CATALOGS.get(locale)
}

/// Each locale's Discord tags (below).
const TAGS: Catalogs<[&str]> = Catalogs::new(&[], &[]);

/// The Discord locale tags a locale's text is registered under for command
/// descriptions (`description_localizations`). Empty for the default
/// locale, whose text is the base description, and for the stub, which is
/// no language Discord knows.
#[must_use]
pub const fn discord_tags(locale: Locale) -> &'static [&'static str] {
    TAGS.get(locale)
}

/// English.
pub const EN: Messages = Messages {
    busy: "I'm answering as many questions as I can right now. Please try again in a minute.",
    out_of_scope: "I only answer Magic rules questions. For tournament policy (MTR/IPG), see the Magic \
                   Tournament Rules or ask a tournament judge.",
    failed: "Sorry, I couldn't produce a verified answer this time. Please try again, or rephrase the question.",
    spend_cap: "I've hit my spending cap for now, so I can't answer until the operator raises it.",
    cards_not_found: |listed| {
        format!(
            "I couldn't find a card called {listed}. Check the spelling, or write the full name as [[Full Card Name]]."
        )
    },
    or: " or ",
    did_you_mean_head: |span| {
        format!("I'm not sure which card you mean by **{span}**. Did you mean…?")
    },
    did_you_mean_more: |n| format!("…and {n} more."),
    did_you_mean_tail: "Ask again with the card you mean written as [[Full Card Name]].",
    maintenance: "Judgebot is being upgraded and will be back in a minute or two. \
Please try again shortly.",
    replies_off: "Replies aren't turned on for this judge. Ask a new question instead.",
    reply_not_found: "I can't find the answer you're replying to. It may have been deleted.",
    reply_too_deep: |n| {
        format!(
            "This conversation has reached its limit ({n} questions with their answers). Ask a new \
question to keep going."
        )
    },
    reply_note: "Replies can't be rated. If the original answer was wrong, rate that answer instead.",
    reply_no_citations: "No new citations: the earlier answers' citations still apply.",

    asked: " asked: ",
    replied: " replied: ",
    reply_no_send: "You can't reply here: you don't have permission to send messages in this channel.",
    reply_kept: "Your reply, to send again:",
    reply_unsent: "I worked out an answer to that reply but couldn't post it. Please reply again.",
    pick_head: "I'm not sure which card you mean by **",
    pick_ask: "**. Did you mean…?",
    pick_more: "(Showing the first five. If yours isn't here, write its full name as [[Full Card Name]].)",
    pick_later_one: "After that I'll ask about one more name.",
    pick_later_head: "After that I'll ask about ",
    pick_later_tail: " more names.",

    expired: "That choice has expired. Please ask the question again.",
    already_picked: "A card has already been picked for that question.",
    pick_failed: "Sorry, I couldn't take that pick just now. Please try again.",
    not_yours: "Only the person who asked can pick a card for that question.",
    not_your_retry: "Only the person who asked can retry that question.",
    already_retried: "That question has already been asked again.",
    retrying: "Asking again. Working on it…",
    working: |card| format!("Got it: **{card}**. Working on it…"),
    unknown_button: "That button no longer works.",
    rating_label: |score| match score {
        Score::Incorrect => "Incorrect",
        Score::Correct => "Correct",
    },
    rated: |label, commented, as_judge| {
        let who = if as_judge { " as a judge ruling" } else { "" };
        if commented {
            format!(
                "Recorded your rating{who}: {label}. The operator reads your comment beside the \
answer."
            )
        } else {
            format!("Recorded your rating{who}: {label}.")
        }
    },
    rated_public: |label, as_judge| {
        let who = if as_judge { " as a judge ruling" } else { "" };
        format!(
            "Recorded your rating{who}: {label}. The operator reads your comment beside the \
answer, and it can be shown on the answer's public web page, without your name."
        )
    },
    comment_label: "Add a comment",
    comment_edit_label: "Edit your comment",
    no_comment: "The comment was empty, so nothing was added. Your rating stands.",
    comment_saved: |public| {
        if public {
            "Saved your comment. The operator reads it beside the answer, and it can be shown on \
the answer's public web page, without your name."
                .to_owned()
        } else {
            "Saved your comment. The operator reads it beside the answer.".to_owned()
        }
    },
    comment_removed: "Removed your comment. Your rating stands.",
    form_expired: "That form was opened before an update and no longer works, so nothing was \
recorded. Please rate the answer again.",
    report_wrong: |username| format!("`@{username}` runs this bot and reads every comment given."),
    report_link: |url| format!(" You can also [report a wrong answer to the project](<{url}>)."),
    rate_failed: "Sorry, I couldn't record that rating. Please try again.",
    call_gone: "This answer is no longer stored, so it can't be rated.",
    already_rated: "You already rated this answer **Correct**. Nothing changed.",
    replace_prompt: |earlier, commented, new| match (earlier == new, commented) {
        // The verdict stays: what would change is the comment.
        (true, true) => format!(
            "You already rated this answer **{earlier}**, with a comment. Replace your comment?"
        ),
        (true, false) => {
            format!("You already rated this answer **{earlier}**. Rate it again, with a comment?")
        }
        (false, true) => format!(
            "You already rated this answer **{earlier}**, with a comment. Replace both with \
**{new}**?"
        ),
        (false, false) => {
            format!("You already rated this answer **{earlier}**. Replace it with **{new}**?")
        }
    },
    reply_label: "Reply",
    reply_form_title: "Reply to this answer",
    reply_form_label: "Your reply",
    reply_form_hint: "A follow-up question, or what the answer got wrong. Answered in the channel.",
    replace_label: "Replace",
    keep_label: "Keep",
    on_record: |label, commented| {
        let comment = if commented { ", with your comment" } else { "" };
        format!("Nothing changed. Your rating on record: **{label}**{comment}.")
    },
    no_rating: "Nothing changed. You have no rating on this answer.",
    form_title: |score| match score {
        Score::Incorrect => "Incorrect: what went wrong?",
        Score::Correct => "Correct: add a comment",
    },
    form_comment: |score| match score {
        Score::Incorrect => "What went wrong",
        Score::Correct => "Your comment",
    },
    form_comment_hint: |score| match score {
        Score::Incorrect => "Optional. What did it get wrong, and what should it have said?",
        Score::Correct => "Optional. Something the answer should also have said.",
    },
    form_comment_hint_public: "Optional. It can be shown on the public web page, without your name.",
    form_bad_text: "The comment contained a control character, so nothing was recorded. Please try \
again.",
    form_too_long: |limit| {
        format!(
            "A comment takes at most {limit} characters, so nothing was recorded. Please try again."
        )
    },
    retry_body: "Judgebot is being upgraded and will be back in a minute or two. \
Press **Retry** to ask this again.",
    retry_label: "Retry",
    still_upgrading: "Still upgrading. Press **Retry** again in a minute.",
    edit_failed: "I worked out an answer but couldn't update the message. Please ask the question again.",

    footer_meta: |confidence, cr| {
        let level = match confidence {
            Confidence::Low => "Low",
            Confidence::Medium => "Medium",
            Confidence::High => "High",
        };
        format!("Confidence: {level} · CR {cr}")
    },
    cards_line: |names| format!("Cards: {names}"),
    unreleased_note: |names| {
        format!(
            "**Note:** This question references unreleased cards. The Comprehensive Rules might not \
             have enough information to properly evaluate one or more of them ({names})."
        )
    },
    ruling_label: |date, name| match name {
        Some(name) => format!("Ruling{date} — {name}"),
        None => format!("Scryfall ruling{date}"),
    },
    oracle_label: |face, name| {
        let face_note = face.map_or_default(|n| format!(", face {n}"));
        match name {
            Some(name) => format!("Oracle text{face_note} — {name}"),
            None => format!("Oracle text{face_note}"),
        }
    },
    legality_label: |name| match name {
        Some(name) => format!("Format legality — {name}"),
        None => "Format legality".to_owned(),
    },
    prior_call_label: "prior call",
    quote_open: "“",
    quote_close: "”",

    unknown_command: "I don't recognise that command in this version. Please try again in a minute.",
    server_only: "`/judge` and `/judge-private` only work in a server.",
    cooling_down: |max, window, wait| {
        format!(
            "You've asked {max} questions in the last {}, which is this bot's limit per person. Try \
again in {}. `/card` and `/rule` lookups are not limited.",
            en_span(window),
            en_span(wait)
        )
    },
    help_body: "**MTG Judgebot** answers Magic: The Gathering rules questions. Each answer cites the \
Comprehensive Rules, an official ruling or a card's Oracle text, and each citation is checked against its \
source before it is shown.\n\n\
**Asking.**\n\
- `/judge question: <your question>` asks a question. Tournament policy and card prices are out of scope.\n\
- Nicknames work (\"bob\", \"goyf\"). `[[Full Card Name]]` matches only the card with exactly that name, \
or the one card a listed nickname stands for.\n\
- A name that could mean several cards gets a \"did you mean…?\" row. Every answer lists the cards it \
took your question to be about.\n\
- `/judge-private` shows the answer only to you. It reads no earlier questions, no later question reads \
it, and it is stored for the operator only.\n\n\
**Looking things up.**\n\
- `/card` shows a card's Oracle text and rulings.\n\
- `/rule` shows rules text by number.\n\n\
**Rating.**\n\
- The buttons under an answer say whether it was right.\n\
- *Incorrect* opens a short form for the operator, and *Correct* offers one.\n\
- Rating again asks before it replaces your earlier rating.\n\
- Ratings decide which past answers are shown as examples later. The rules always take priority over them.\n\
- A rating from a member with the server's judge role overrides the others.",
    help_stored: "**What is stored.**\n\
- Each question and answer, the channel it was asked in, and your user id and username.\n\
- Your ratings and the comments you give. A model may sort a comment by kind for the operator.\n\
- A question whose answer failed, kept for debugging.\n\
- `/forget` deletes your ratings and comments and removes your id and username from your questions. \
It also removes the text of your private and failed questions.",
    help_receives: "- The bot reads nothing else. It receives only its own commands, buttons and forms.",
    help_receives_replies: "- Discord also sends the bot the messages of channels it can see. It reads one \
only when it mentions the bot or replies to one of its answers, and stores nothing of the rest.",
    help_feed: "**The feed.** A `/judge` question may be listed with its answer on this instance's public \
web feed, with your username or as anonymous once you use `/forget`. `/judge-private` questions are never \
listed, and the channel and server are never shown.",
    help_replies: |n, by_message| {
        let by_message = if by_message {
            " You can also reply to my message: leave the @ mention on so I can read it."
        } else {
            ""
        };
        format!(
            "**Replies.** Press **Reply** under one of my answers to ask a follow-up or to challenge \
it.{by_message} Anyone can reply to anyone's question, up to {n} questions with their answers in a \
conversation. A reply is stored and listed like a `/judge` question. It can't be rated: if the original \
answer was wrong, rate that answer."
        )
    },
    help_messages_not_here: |answered, lacking| {
        let list = lacking
            .iter()
            .fold(String::new(), |list, p| list + "\n- " + p);
        let (heading, what, without) = match answered {
            Answered::Mentions => (
                "Mention",
                "a question that mentions me",
                "`/judge` does not need them.",
            ),
            Answered::Both(_) => (
                "Messages",
                "a question that mentions me or a reply sent as a message",
                "`/judge` and the **Reply** button do not need them.",
            ),
        };
        format!(
            "**{heading}.** I can't answer {what} in this channel. I'm missing these permissions \
here:{list}\nA server admin can grant them. {without}"
        )
    },
    reply_permission: Needed::name,
    replies_not_here: "To reply here, use the Reply button: I can't answer a message in this channel. \
/help says why.",
    messages_not_here: |lacking, replies| {
        let without = if replies {
            "`/judge` and the **Reply** button under an answer do not need them."
        } else {
            "`/judge` does not need them."
        };
        format!(
            "I can't answer a message in this channel. I'm missing these permissions here: {}. A server \
admin can grant them. {without}",
            lacking.join(", ")
        )
    },
    reply_unread: "I couldn't read any text in your reply. If you wrote some, Discord only shows it to me \
when the reply mentions me: leave the @ mention on (the **@ON** toggle beside the reply box) and send \
it again, or use the **Reply** button if the answer has one.",
    reply_empty: "Your reply has no text for me to answer. Reply with your question in words.",
    reply_too_long: |n| format!("That reply is too long for me. Keep it under {n} characters."),
    mention_empty: "Ask me a rules question in the same message as the mention, or use `/judge`.",
    mention_too_long: |n| {
        format!("That question is too long for me. Keep it under {n} characters.")
    },
    help_mentions: "**Mention.** In a server, mention me in a message with your question to ask it there. \
It is stored and listed like a `/judge` question.",
    help_disclaimer: "Answers are AI-generated, so verify anything important with a human judge. Unofficial \
Fan Content under the Fan Content Policy, not endorsed by Wizards of the Coast. Card data from Scryfall.",
    data_heading: "**Data.**",
    data_unknown: "**Data.** Unknown: the database did not answer.",
    contact: |username, email| {
        let email = email.map_or_default(|e| format!(" or `{e}`"));
        format!(
            "**Who runs this bot.** `@{username}` on Discord{email}. Contact them about problems with \
this bot."
        )
    },
    license_heading: "**Source and licence.**",
    license: |l| {
        format!(
            "{} — {}. Free software under the [{}](<{}>): you may run, study, \
share and modify it, and anyone offering a modified version over a network must offer its source under \
the same licence. The source code of this instance is at <{}> ({}).",
            l.program, l.copyright, l.license_name, l.license_url, l.repository, l.revision
        )
    },
    forgotten: en_forgotten,
    forget_failed: "Sorry, I couldn't forget you just now. Please try again.",
    lookup_bad_name: "Give me a card name or nickname (at most 200 characters).",
    lookup_bad_rule: "That doesn't look like a rule number. Try `702.19`, `702.19b`, or `702` for a whole section.",
    lookup_failed: "Sorry, I couldn't look that up just now. Please try again.",
    color_indicator: |colors| format!("Color indicator: {colors}"),
    loyalty: |n| format!("Loyalty: {n}"),
    defense: |n| format!("Defense: {n}"),
    color_identity: |colors| format!("Color identity: {}", colors.unwrap_or("colorless")),
    no_rulings: "No rulings.",
    rulings_heading: |n| format!("**Rulings ({n})**"),
    card_ambiguous_head: |name| format!("\"{name}\" could be several cards:"),
    card_ambiguous_tail: "Ask again with the full name.",
    card_not_found: |name| {
        format!(
            "I couldn't find a card called \"{name}\". Check the spelling, or use the full name."
        )
    },
    rule_title: |asked, heading| match heading {
        Some(heading) => format!("CR {asked} — {heading}"),
        None => format!("CR {asked}"),
    },
    cr_label: |date| format!("CR {date}"),
    long_rule_note: "\n\nThis rule is longer than Discord shows. Ask for one sub-rule (add its letter), or follow the title link.",
    rule_not_found: |id| format!("There is no rule {id} in the Comprehensive Rules I have loaded."),
    more_lines: |n| format!("… and {n} more"),

    commands: Commands {
        judge: "Ask a Magic rules question and get an answer that cites the Comprehensive Rules.",
        judge_question: "Your rules question. Use brackets like [[Full Card Name]] to avoid ambiguity.",
        judge_private: "Ask a rules question privately. Only you see the answer, and it is never shown publicly.",
        card: "Look up a card's Oracle text and rulings. This is free because no model is called.",
        card_name: "A card name or nickname.",
        rule: "Look up Comprehensive Rules text by number. This is free because no model is called.",
        rule_id: "A rule number such as 702.19, 702.19b or 702.",
        help: "What the bot does, how to ask, what it stores, and where its source is.",
        license: "Where this bot's source code is, at which commit, and under which licence.",
        forget: "Delete your ratings and anonymize your failed calls.",
    },
};

/// The stub locale's (`judge_core::locale`, tests only): each message its
/// name in `⟦…⟧`, with its values. The pieces a prompt is parsed back from
/// keep English's shape (a space each side of `asked`, the span in bold),
/// so the stub's prompts parse like English ones.
pub const STUB: Messages = Messages {
    busy: "⟦busy⟧",
    out_of_scope: "⟦out_of_scope⟧",
    failed: "⟦failed⟧",
    spend_cap: "⟦spend_cap⟧",
    cards_not_found: |listed| format!("⟦cards_not_found {listed}⟧"),
    or: " ⟦or⟧ ",
    did_you_mean_head: |span| format!("⟦did_you_mean_head **{span}**⟧"),
    did_you_mean_more: |n| format!("⟦did_you_mean_more {n}⟧"),
    did_you_mean_tail: "⟦did_you_mean_tail⟧",
    maintenance: "⟦maintenance⟧",
    replies_off: "⟦replies_off⟧",
    reply_not_found: "⟦reply_not_found⟧",
    reply_too_deep: |n| format!("⟦reply_too_deep {n}⟧"),
    reply_note: "⟦reply_note⟧",
    reply_no_citations: "⟦reply_no_citations⟧",

    asked: " ⟦asked⟧ ",
    replied: " ⟦replied⟧ ",
    reply_no_send: "⟦reply_no_send⟧",
    reply_kept: "⟦reply_kept⟧",
    reply_unsent: "⟦reply_unsent⟧",
    pick_head: "⟦pick_head⟧ **",
    pick_ask: "** ⟦pick_ask⟧",
    pick_more: "⟦pick_more⟧",
    pick_later_one: "⟦pick_later_one⟧",
    pick_later_head: "⟦pick_later_head⟧ ",
    pick_later_tail: " ⟦pick_later_tail⟧",

    expired: "⟦expired⟧",
    already_picked: "⟦already_picked⟧",
    pick_failed: "⟦pick_failed⟧",
    not_yours: "⟦not_yours⟧",
    not_your_retry: "⟦not_your_retry⟧",
    already_retried: "⟦already_retried⟧",
    retrying: "⟦retrying⟧",
    working: |card| format!("⟦working **{card}**⟧"),
    unknown_button: "⟦unknown_button⟧",
    rating_label: |score| match score {
        Score::Incorrect => "⟦rating_label incorrect⟧",
        Score::Correct => "⟦rating_label correct⟧",
    },
    rated: |label, commented, as_judge| format!("⟦rated {label} {commented} {as_judge}⟧"),
    rated_public: |label, as_judge| format!("⟦rated_public {label} {as_judge}⟧"),
    comment_label: "⟦comment_label⟧",
    comment_edit_label: "⟦comment_edit_label⟧",
    no_comment: "⟦no_comment⟧",
    comment_saved: |public| format!("⟦comment_saved {public}⟧"),
    comment_removed: "⟦comment_removed⟧",
    form_expired: "⟦form_expired⟧",
    report_wrong: |username| format!("⟦report_wrong {username}⟧"),
    report_link: |url| format!(" ⟦report_link <{url}>⟧"),
    rate_failed: "⟦rate_failed⟧",
    call_gone: "⟦call_gone⟧",
    already_rated: "⟦already_rated⟧",
    replace_prompt: |earlier, commented, new| {
        format!("⟦replace_prompt {earlier} {commented} {new}⟧")
    },
    reply_label: "⟦reply_label⟧",
    reply_form_title: "⟦reply_form_title⟧",
    reply_form_label: "⟦reply_form_label⟧",
    reply_form_hint: "⟦reply_form_hint⟧",
    replace_label: "⟦replace_label⟧",
    keep_label: "⟦keep_label⟧",
    on_record: |label, commented| format!("⟦on_record {label} {commented}⟧"),
    no_rating: "⟦no_rating⟧",
    form_title: |score| match score {
        Score::Incorrect => "⟦form_title incorrect⟧",
        Score::Correct => "⟦form_title correct⟧",
    },
    form_comment: |score| match score {
        Score::Incorrect => "⟦form_comment incorrect⟧",
        Score::Correct => "⟦form_comment correct⟧",
    },
    form_comment_hint: |score| match score {
        Score::Incorrect => "⟦form_comment_hint incorrect⟧",
        Score::Correct => "⟦form_comment_hint correct⟧",
    },
    form_comment_hint_public: "⟦form_comment_hint_public⟧",
    form_bad_text: "⟦form_bad_text⟧",
    form_too_long: |limit| format!("⟦form_too_long {limit}⟧"),
    retry_body: "⟦retry_body⟧",
    retry_label: "⟦retry_label⟧",
    still_upgrading: "⟦still_upgrading⟧",
    edit_failed: "⟦edit_failed⟧",

    footer_meta: |confidence, cr| format!("⟦footer_meta {confidence:?} {cr}⟧"),
    cards_line: |names| format!("⟦cards_line {names}⟧"),
    unreleased_note: |names| format!("⟦unreleased_note {names}⟧"),
    ruling_label: |date, name| format!("⟦ruling_label{date} {}⟧", name.unwrap_or_default()),
    oracle_label: |face, name| {
        format!(
            "⟦oracle_label {} {}⟧",
            face.unwrap_or_default(),
            name.unwrap_or_default()
        )
    },
    legality_label: |name| format!("⟦legality_label {}⟧", name.unwrap_or_default()),
    prior_call_label: "⟦prior_call_label⟧",
    quote_open: "⟦quote_open⟧",
    quote_close: "⟦quote_close⟧",

    unknown_command: "⟦unknown_command⟧",
    server_only: "⟦server_only⟧",
    cooling_down: |max, window, wait| {
        format!(
            "⟦cooling_down {max} {} {}⟧",
            window.as_secs(),
            wait.as_secs()
        )
    },
    help_body: "⟦help_body⟧",
    help_stored: "⟦help_stored⟧",
    help_receives: "⟦help_receives⟧",
    help_receives_replies: "⟦help_receives_replies⟧",
    help_feed: "⟦help_feed⟧",
    help_replies: |n, by_message| format!("⟦help_replies {n} {by_message}⟧"),
    help_messages_not_here: |answered, lacking| {
        format!(
            "⟦help_messages_not_here {} {}⟧",
            answered.replies().is_some(),
            lacking.join(" ")
        )
    },
    reply_permission: |_| "⟦reply_permission⟧",
    replies_not_here: "⟦replies_not_here⟧",
    messages_not_here: |lacking, replies| {
        format!("⟦messages_not_here {} {replies}⟧", lacking.join(" "))
    },
    reply_unread: "⟦reply_unread⟧",
    reply_empty: "⟦reply_empty⟧",
    reply_too_long: |n| format!("⟦reply_too_long {n}⟧"),
    mention_empty: "⟦mention_empty⟧",
    mention_too_long: |n| format!("⟦mention_too_long {n}⟧"),
    help_mentions: "⟦help_mentions⟧",
    help_disclaimer: "⟦help_disclaimer⟧",
    data_heading: "⟦data_heading⟧",
    data_unknown: "⟦data_unknown⟧",
    contact: |username, email| format!("⟦contact {username} {}⟧", email.unwrap_or_default()),
    license_heading: "⟦license_heading⟧",
    license: |l| {
        format!(
            "⟦license {} {} {} <{}> <{}> {}⟧",
            l.program, l.copyright, l.license_name, l.license_url, l.repository, l.revision
        )
    },
    forgotten: |f| {
        format!(
            "⟦forgotten {} {} {} {}⟧",
            f.ratings, f.feedback, f.calls, f.failures
        )
    },
    forget_failed: "⟦forget_failed⟧",
    lookup_bad_name: "⟦lookup_bad_name⟧",
    lookup_bad_rule: "⟦lookup_bad_rule⟧",
    lookup_failed: "⟦lookup_failed⟧",
    color_indicator: |colors| format!("⟦color_indicator {colors}⟧"),
    loyalty: |n| format!("⟦loyalty {n}⟧"),
    defense: |n| format!("⟦defense {n}⟧"),
    color_identity: |colors| format!("⟦color_identity {colors:?}⟧"),
    no_rulings: "⟦no_rulings⟧",
    rulings_heading: |n| format!("⟦rulings_heading {n}⟧"),
    card_ambiguous_head: |name| format!("⟦card_ambiguous_head {name}⟧"),
    card_ambiguous_tail: "⟦card_ambiguous_tail⟧",
    card_not_found: |name| format!("⟦card_not_found {name}⟧"),
    rule_title: |asked, heading| format!("⟦rule_title {asked} {}⟧", heading.unwrap_or_default()),
    cr_label: |date| format!("⟦cr_label {date}⟧"),
    long_rule_note: "\n\n⟦long_rule_note⟧",
    rule_not_found: |id| format!("⟦rule_not_found {id}⟧"),
    more_lines: |n| format!("⟦more_lines {n}⟧"),

    commands: Commands {
        judge: "⟦commands.judge⟧",
        judge_question: "⟦commands.judge_question⟧",
        judge_private: "⟦commands.judge_private⟧",
        card: "⟦commands.card⟧",
        card_name: "⟦commands.card_name⟧",
        rule: "⟦commands.rule⟧",
        rule_id: "⟦commands.rule_id⟧",
        help: "⟦commands.help⟧",
        license: "⟦commands.license⟧",
        forget: "⟦commands.forget⟧",
    },
};

/// A duration as an English reader says it: `45 seconds`, `1 minute`, `10
/// minutes`. Rounded up, so "try again in" never sends someone back too
/// early.
fn en_span(d: Duration) -> String {
    let secs = d
        .as_secs()
        .saturating_add(u64::from(d.subsec_nanos() > 0))
        .max(1);
    let (n, unit) = if secs < 60 {
        (secs, "second")
    } else {
        (secs.div_ceil(60), "minute")
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// `/forget`'s confirmation in English, naming how much there was to forget.
fn en_forgotten(f: Forgotten) -> String {
    let count = |n: u64, one: &str, many: &str| match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    };
    let mut done = Vec::new();
    if f.ratings > 0 {
        let comments = if f.feedback > 0 {
            " with their comments"
        } else {
            ""
        };
        done.push(format!(
            "deleted your {}{comments}",
            count(f.ratings, "rating", "ratings")
        ));
    }
    if f.calls > 0 {
        done.push(format!(
            "removed your id and username from {} you asked",
            count(f.calls, "question", "questions")
        ));
    }
    if f.failures > 0 {
        done.push(format!(
            "anonymized {} of yours",
            count(f.failures, "failed call", "failed calls")
        ));
    }
    let Some((last, rest)) = done.split_last() else {
        return "You had no ratings, questions or failed calls on record.".to_owned();
    };
    let joined = if rest.is_empty() {
        last.clone()
    } else {
        format!("{} and {last}", rest.join(", "))
    };
    let mut chars = joined.chars();
    let capitalized: String = chars
        .next()
        .map_or_default(|c| c.to_uppercase().chain(chars).collect());
    format!("{capitalized}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Discord's limit on a command or option description, in characters.
    const DESCRIPTION_LIMIT: usize = 100;

    /// Every locale renders every message, and its command descriptions fit.
    #[test]
    fn every_locale_renders_every_message() {
        for l in Locale::ALL {
            let m = messages(l);
            let texts = [
                m.busy.to_owned(),
                m.out_of_scope.to_owned(),
                m.failed.to_owned(),
                m.spend_cap.to_owned(),
                (m.cards_not_found)("**X**"),
                (m.did_you_mean_head)("bob"),
                (m.did_you_mean_more)(3),
                m.did_you_mean_tail.to_owned(),
                m.maintenance.to_owned(),
                m.pick_head.to_owned(),
                m.pick_ask.to_owned(),
                m.pick_more.to_owned(),
                m.pick_later_one.to_owned(),
                m.expired.to_owned(),
                m.already_picked.to_owned(),
                m.pick_failed.to_owned(),
                m.not_yours.to_owned(),
                m.not_your_retry.to_owned(),
                m.already_retried.to_owned(),
                m.retrying.to_owned(),
                (m.working)("Card"),
                m.unknown_button.to_owned(),
                (m.rating_label)(Score::Incorrect).to_owned(),
                (m.rated)("Correct", false, true),
                (m.rated)("Incorrect", true, false),
                (m.rated_public)("Incorrect", false),
                m.comment_label.to_owned(),
                m.comment_edit_label.to_owned(),
                m.no_comment.to_owned(),
                (m.comment_saved)(true),
                m.comment_removed.to_owned(),
                m.form_expired.to_owned(),
                m.already_rated.to_owned(),
                (m.replace_prompt)("Incorrect", true, "Correct"),
                m.replace_label.to_owned(),
                m.keep_label.to_owned(),
                (m.on_record)("Incorrect", true),
                m.no_rating.to_owned(),
                (m.form_too_long)(2000),
                m.form_bad_text.to_owned(),
                (m.report_wrong)("op"),
                (m.report_link)("https://example.com"),
                m.rate_failed.to_owned(),
                m.call_gone.to_owned(),
                m.retry_body.to_owned(),
                m.retry_label.to_owned(),
                m.still_upgrading.to_owned(),
                m.edit_failed.to_owned(),
                (m.footer_meta)(Confidence::High, "2026-08-19"),
                (m.cards_line)("A · B"),
                (m.unreleased_note)("A · B"),
                (m.ruling_label)(" (2018-07-13)", Some("Blood Moon")),
                (m.ruling_label)("", None),
                (m.oracle_label)(Some(2), None),
                (m.legality_label)(Some("Sol Ring")),
                m.prior_call_label.to_owned(),
                m.quote_open.to_owned(),
                m.quote_close.to_owned(),
                m.unknown_command.to_owned(),
                m.server_only.to_owned(),
                (m.cooling_down)(6, Duration::from_mins(10), Duration::from_secs(1)),
                m.help_body.to_owned(),
                m.help_stored.to_owned(),
                m.help_feed.to_owned(),
                m.help_disclaimer.to_owned(),
                m.data_heading.to_owned(),
                m.data_unknown.to_owned(),
                (m.contact)("op", Some("a@b.c")),
                m.license_heading.to_owned(),
                m.forget_failed.to_owned(),
                (m.forgotten)(Forgotten::default()),
                m.lookup_bad_name.to_owned(),
                m.lookup_bad_rule.to_owned(),
                m.lookup_failed.to_owned(),
                (m.color_indicator)("{B}"),
                (m.loyalty)("5"),
                (m.defense)("3"),
                (m.color_identity)(Some("{B}")),
                (m.color_identity)(None),
                m.no_rulings.to_owned(),
                (m.rulings_heading)(2),
                (m.card_ambiguous_head)("bob"),
                m.card_ambiguous_tail.to_owned(),
                (m.card_not_found)("bob"),
                (m.rule_title)("702", None),
                (m.cr_label)("2026-08-19"),
                m.long_rule_note.to_owned(),
                (m.rule_not_found)("999"),
                (m.more_lines)(3),
            ];
            for t in &texts {
                assert!(!t.trim().is_empty(), "{l}: an empty message");
            }
            let c = m.commands;
            for d in [
                c.judge,
                c.judge_question,
                c.judge_private,
                c.card,
                c.card_name,
                c.rule,
                c.rule_id,
                c.help,
                c.license,
                c.forget,
            ] {
                let n = d.chars().count();
                assert!(
                    (1..=DESCRIPTION_LIMIT).contains(&n),
                    "{l}: {d:?} is {n} characters"
                );
            }
        }
    }

    /// The form's pieces fit Discord's limits in every locale: a modal
    /// over one is refused whole.
    #[test]
    fn the_rating_form_fits_discords_limits() {
        let fits = |text: &str, limit: usize| {
            let n = text.chars().count();
            (1..=limit).contains(&n)
        };
        for l in Locale::ALL {
            let m = messages(l);
            for score in [Score::Correct, Score::Incorrect] {
                assert!(fits((m.form_title)(score), 45), "{l}: title");
                assert!(fits((m.form_comment)(score), 45), "{l}: label");
                assert!(fits((m.form_comment_hint)(score), 100), "{l}: hint");
            }
            assert!(fits(m.form_comment_hint_public, 100), "{l}: public hint");
            for label in [
                m.replace_label,
                m.keep_label,
                m.reply_label,
                m.comment_label,
                m.comment_edit_label,
            ] {
                assert!(fits(label, 80), "{l}: {label:?}");
            }
            // The reply form: a title and a label of 45, a description of 100.
            assert!(fits(m.reply_form_title, 45), "{l}: reply title");
            assert!(fits(m.reply_form_label, 45), "{l}: reply label");
            assert!(fits(m.reply_form_hint, 100), "{l}: reply hint");
        }
    }

    #[test]
    fn english_spans_round_up_and_count_in_whole_units() {
        assert_eq!(en_span(Duration::from_millis(1)), "1 second");
        assert_eq!(en_span(Duration::from_secs(45)), "45 seconds");
        assert_eq!(en_span(Duration::from_secs(60)), "1 minute");
        assert_eq!(en_span(Duration::from_secs(61)), "2 minutes");
    }
}
