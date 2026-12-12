//! The HTTP API's text, one [`Messages`] per [`Locale`]: the `message` of
//! each reply that has one, and the citations' display `label`s. Clients
//! branch on the reply's `kind`, which is never translated.
//!
//! The pipeline's replies are the Discord catalog's
//! (`judge_bot::discord::catalog`), so both interfaces say the same thing;
//! an API catalog names them rather than copying them.

use std::fmt;

use judge_bot::discord::catalog as discord;
use judge_core::{Locale, Score, locale::Catalogs};

/// One locale's API text.
#[derive(Clone, Copy)]
pub struct Messages {
    /// Every judge slot is taken.
    pub busy: &'static str,
    /// The caller's address used up its request window.
    pub rate_limited: &'static str,
    /// The instance is migrating for a major upgrade; nothing was asked.
    pub maintenance: &'static str,
    /// A request whose body or query could not be read (not JSON, an
    /// unknown field, a wrong type), given the parser's own account of it,
    /// which is English.
    pub unreadable: fn(&str) -> String,
    /// A request with a blank question.
    pub question_empty: &'static str,
    /// A question over the limit, given it.
    pub question_too_long: fn(usize) -> String,
    /// More pins than allowed, given the most.
    pub too_many_pins: fn(usize) -> String,
    /// A pin with a blank span or name.
    pub pin_empty: &'static str,
    /// A pin span or name over the limit, given it.
    pub pin_too_long: fn(usize) -> String,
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
    /// An `/api/` path this listener does not serve.
    pub not_routed: &'static str,
    /// A feed `cursor` that is not one the feed wrote.
    pub bad_cursor: &'static str,
    /// A feed `interface` that is none, given the ones there are.
    pub bad_interface: fn(&str) -> String,
    /// A feed `user` that is not a Discord username.
    pub bad_user: &'static str,
    /// A feed `q` over the limit, given it.
    pub bad_search: fn(usize) -> String,
    /// No public call has that id (or it is older than the feed shows).
    pub call_not_found: &'static str,
    /// The feed could not be read.
    pub feed_failed: &'static str,
    /// A dashboard `from` or `to` that is not a `YYYY-MM-DD` day, given the
    /// parameter's name.
    pub bad_date: fn(&str) -> String,
    /// A dashboard range that is reversed or too long, given the most days.
    pub bad_range: fn(u32) -> String,
    /// A public dashboard's `model` filter where models are not shown.
    pub model_not_public: &'static str,
    /// The dashboard could not be read.
    pub stats_failed: &'static str,
    /// Every dashboard slot stayed taken.
    pub stats_busy: &'static str,
    /// A dashboard query ran past its statement timeout.
    pub stats_too_slow: &'static str,
    /// A public dashboard range that ends before the window, given the
    /// window's days (`JUDGE_FEED_DAYS`).
    pub before_window: fn(u16) -> String,
    /// An admin request without the admin token, or with another.
    pub admin_unauthorized: &'static str,
    /// An admin `private` filter that is not `true` or `false`.
    pub bad_private: &'static str,
    /// An admin filter over its limit, given its name and the limit.
    pub bad_filter: fn(&str, usize) -> String,
    /// No stored call has that id, or the one that has holds a value this
    /// build does not read (the log names it).
    pub admin_call_not_found: &'static str,
    /// An admin read failed.
    pub admin_failed: &'static str,
    /// A queue filter naming no value it takes: the filter's name and the
    /// values, joined.
    pub bad_choice: fn(&str, &str) -> String,
    /// A feedback item id that names no item.
    pub admin_item_not_found: &'static str,
    /// A closing's note blank, over its limit or holding a control
    /// character, given the limit.
    pub bad_note: fn(usize) -> String,
    /// A closing's "fixed by" over its limit or holding a control character,
    /// given the limit.
    pub bad_fixed_by: fn(usize) -> String,
    /// A closing's body that is not the JSON it takes.
    pub bad_body: &'static str,
    /// A tagging whose body is not `{"tags": […]}` with at least one known
    /// tag, given the tags there are.
    pub bad_tags: fn(&str) -> String,
    /// A tagging of an item whose rating has no comment (any more).
    pub tag_no_comment: &'static str,
    /// A tagging of a comment the rater has replaced since it was read.
    pub tag_replaced: &'static str,

    // ---- rating from the web (`POST /api/calls/{id}/feedback`) ----
    /// A rating's name, as the buttons say it.
    pub rating_label: fn(Score) -> &'static str,
    /// The rating was stored: its label, and whether a comment came with
    /// it.
    pub rated: fn(&str, bool) -> String,
    /// The same, with a comment, when `JUDGE_PUBLIC_FEEDBACK` shows
    /// comments on the public pages.
    pub rated_public: fn(&str) -> String,
    /// Correct again, when Correct is on record: nothing changed.
    pub already_rated: &'static str,
    /// A comment was written onto the Correct on record; `true` when
    /// `JUDGE_PUBLIC_FEEDBACK` shows comments on the public pages.
    pub comment_saved: fn(bool) -> String,
    /// The comment on the Correct on record was taken off.
    pub comment_removed: &'static str,
    /// "You already rated this…": the earlier rating's label, whether it
    /// has a comment (which replacing it drops), and the new rating's. The
    /// two labels are equal when only the comment would change.
    pub confirm_replace: fn(&str, bool, &str) -> String,
    /// The caller's address rated too many answers in its window.
    pub feedback_rate_limited: &'static str,
    /// A name sent without a comment for it to sign.
    pub name_needs_comment: &'static str,
    /// A text over its limit or holding a control character: the field's
    /// name and the limit.
    pub bad_feedback_text: fn(&str, usize) -> String,
    /// The rating could not be stored.
    pub feedback_failed: &'static str,
}

impl fmt::Debug for Messages {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("api::catalog::Messages")
    }
}

const CATALOGS: Catalogs<Messages> = Catalogs::new(&EN, &STUB);

/// The API text in `locale`.
#[must_use]
pub const fn messages(locale: Locale) -> &'static Messages {
    CATALOGS.get(locale)
}

/// English.
pub const EN: Messages = Messages {
    busy: discord::EN.busy,
    rate_limited: "You've asked several questions in a short time. Please wait a few minutes and ask again.",
    maintenance: "Judgebot is being upgraded and will be back in a minute or two. \
Your question was not answered, so please try again shortly.",
    unreadable: str::to_owned,
    question_empty: "question must not be empty",
    question_too_long: |n| format!("question must be at most {n} characters"),
    too_many_pins: |n| format!("at most {n} pins are accepted"),
    pin_empty: "pins must have a non-empty span and name",
    pin_too_long: |n| format!("pin spans and names must be at most {n} characters"),
    ruling_label: discord::EN.ruling_label,
    oracle_label: discord::EN.oracle_label,
    legality_label: discord::EN.legality_label,
    prior_call_label: "Prior call",
    not_routed: "Nothing is served at this path.",
    bad_cursor: "cursor must be the `next` of an earlier page",
    bad_interface: |all| format!("interface must be one of: {all}"),
    bad_user: "user must be a Discord username",
    bad_search: |n| format!("q must be at most {n} characters"),
    call_not_found: "There is no public call with that id.",
    feed_failed: "Sorry, the feed couldn't be read just now. Please try again.",
    bad_date: |name| format!("{name} must be a day written YYYY-MM-DD, from 2000 on"),
    bad_range: |n| format!("from must not be after to, and a range covers 1 to {n} days"),
    model_not_public: "This instance does not show which models answered, so it cannot filter by model.",
    stats_failed: "Sorry, the dashboard couldn't be read just now. Please try again.",
    stats_busy: "The dashboard is busy just now. Please try again in a few seconds.",
    stats_too_slow: "That report took too long to count. Try a shorter range or a filter.",
    before_window: |n| {
        format!("This instance shows only the last {n} days, so the range must end within them.")
    },
    admin_unauthorized: "This needs the admin token. Open the address `judge-cli admin-url` prints.",
    bad_private: "private must be true or false",
    bad_filter: |name, n| format!("{name} must be at most {n} characters"),
    admin_call_not_found: "There is no call with that id, or it holds a value this version cannot read (the log names it).",
    admin_failed: "The database could not be read just now. Please try again.",
    bad_choice: |name, all| format!("{name} must be one of: {all}"),
    admin_item_not_found: "There is no feedback item with that id.",
    bad_note: |n| format!("note must be 1 to {n} characters of text, without control characters"),
    bad_fixed_by: |n| {
        format!("fixed_by must be at most {n} characters of text, without control characters")
    },
    bad_body: "The body must be JSON: {\"note\": \"…\", \"fixed_by\": \"…\"} (fixed_by optional).",
    bad_tags: |all| {
        format!("The body must be JSON: {{\"tags\": […]}}, with at least one of: {all}")
    },
    tag_no_comment: "This rating has no comment to tag. Nothing was tagged.",
    tag_replaced: "The rater has replaced this comment since the page loaded it. Nothing was \
tagged: reload to read the new one.",

    rating_label: discord::EN.rating_label,
    rated: |label, commented| {
        if commented {
            format!(
                "Recorded your rating: {label}. The operator reads your comment beside the answer."
            )
        } else {
            format!("Recorded your rating: {label}.")
        }
    },
    rated_public: |label| {
        format!(
            "Recorded your rating: {label}. The operator reads your comment beside the answer, and \
it can be shown on this answer's public page, without your name."
        )
    },
    already_rated: "You already rated this answer Correct. Nothing changed.",
    comment_saved: |public| {
        if public {
            "Saved your comment. The operator reads it beside the answer, and it can be shown on \
this answer's public page, without your name."
                .to_owned()
        } else {
            "Saved your comment. The operator reads it beside the answer.".to_owned()
        }
    },
    comment_removed: "Removed your comment. Your rating stands.",
    confirm_replace: |earlier, commented, new| match (earlier == new, commented) {
        // The verdict stays: what would change is the comment.
        (true, true) => {
            format!(
                "You already rated this answer {earlier}, with a comment. Replace your comment?"
            )
        }
        (true, false) => format!("You already rated this answer {earlier}. Rate it again?"),
        (false, true) => format!(
            "You already rated this answer {earlier}, with a comment. Replace both with {new}?"
        ),
        (false, false) => {
            format!("You already rated this answer {earlier}. Replace it with {new}?")
        }
    },
    feedback_rate_limited: "You've rated many answers in a short time. Please wait a few minutes.",
    name_needs_comment: "A name signs a comment, so send one with it.",
    bad_feedback_text: |field, n| {
        format!("{field} must be at most {n} characters of text, without control characters")
    },
    feedback_failed: "Sorry, your rating couldn't be recorded just now. Please try again.",
};

/// The stub locale's (`judge_core::locale`, tests only): each message its
/// name in `⟦…⟧`, with its values; the pipeline's replies are the Discord
/// stub's, as English's are Discord's English.
pub const STUB: Messages = Messages {
    busy: discord::STUB.busy,
    rate_limited: "⟦rate_limited⟧",
    maintenance: "⟦maintenance⟧",
    unreadable: |detail| format!("⟦unreadable {detail}⟧"),
    question_empty: "⟦question_empty⟧",
    question_too_long: |n| format!("⟦question_too_long {n}⟧"),
    too_many_pins: |n| format!("⟦too_many_pins {n}⟧"),
    pin_empty: "⟦pin_empty⟧",
    pin_too_long: |n| format!("⟦pin_too_long {n}⟧"),
    ruling_label: discord::STUB.ruling_label,
    oracle_label: discord::STUB.oracle_label,
    legality_label: discord::STUB.legality_label,
    prior_call_label: "⟦prior_call_label⟧",
    not_routed: "⟦not_routed⟧",
    bad_cursor: "⟦bad_cursor⟧",
    bad_interface: |all| format!("⟦bad_interface {all}⟧"),
    bad_user: "⟦bad_user⟧",
    bad_search: |n| format!("⟦bad_search {n}⟧"),
    call_not_found: "⟦call_not_found⟧",
    feed_failed: "⟦feed_failed⟧",
    bad_date: |name| format!("⟦bad_date {name}⟧"),
    bad_range: |n| format!("⟦bad_range {n}⟧"),
    model_not_public: "⟦model_not_public⟧",
    stats_failed: "⟦stats_failed⟧",
    stats_busy: "⟦stats_busy⟧",
    stats_too_slow: "⟦stats_too_slow⟧",
    before_window: |n| format!("⟦before_window {n}⟧"),
    admin_unauthorized: "⟦admin_unauthorized⟧",
    bad_private: "⟦bad_private⟧",
    bad_filter: |name, n| format!("⟦bad_filter {name} {n}⟧"),
    admin_call_not_found: "⟦admin_call_not_found⟧",
    admin_failed: "⟦admin_failed⟧",
    bad_choice: |name, all| format!("⟦bad_choice {name} {all}⟧"),
    admin_item_not_found: "⟦admin_item_not_found⟧",
    bad_note: |n| format!("⟦bad_note {n}⟧"),
    bad_fixed_by: |n| format!("⟦bad_fixed_by {n}⟧"),
    bad_body: "⟦bad_body⟧",
    bad_tags: |all| format!("⟦bad_tags {all}⟧"),
    tag_no_comment: "⟦tag_no_comment⟧",
    tag_replaced: "⟦tag_replaced⟧",

    rating_label: discord::STUB.rating_label,
    rated: |label, commented| format!("⟦rated {label} {commented}⟧"),
    rated_public: |label| format!("⟦rated_public {label}⟧"),
    already_rated: "⟦already_rated⟧",
    comment_saved: |public| format!("⟦comment_saved {public}⟧"),
    comment_removed: "⟦comment_removed⟧",
    confirm_replace: |earlier, commented, new| {
        format!("⟦confirm_replace {earlier} {commented} {new}⟧")
    },
    feedback_rate_limited: "⟦feedback_rate_limited⟧",
    name_needs_comment: "⟦name_needs_comment⟧",
    bad_feedback_text: |field, n| format!("⟦bad_feedback_text {field} {n}⟧"),
    feedback_failed: "⟦feedback_failed⟧",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_locale_renders_every_message() {
        for l in Locale::ALL {
            let m = messages(l);
            for t in [
                m.busy.to_owned(),
                m.rate_limited.to_owned(),
                m.maintenance.to_owned(),
                (m.unreadable)("Failed to parse the request body as JSON"),
                m.question_empty.to_owned(),
                (m.question_too_long)(10),
                (m.too_many_pins)(8),
                m.pin_empty.to_owned(),
                (m.pin_too_long)(200),
                (m.ruling_label)("", Some("Blood Moon")),
                (m.oracle_label)(None, None),
                (m.legality_label)(None),
                m.prior_call_label.to_owned(),
                m.not_routed.to_owned(),
                m.bad_cursor.to_owned(),
                (m.bad_interface)("web"),
                m.bad_user.to_owned(),
                (m.bad_search)(100),
                m.call_not_found.to_owned(),
                m.feed_failed.to_owned(),
                (m.bad_date)("from"),
                (m.bad_range)(366),
                m.model_not_public.to_owned(),
                m.stats_failed.to_owned(),
                m.stats_busy.to_owned(),
                m.stats_too_slow.to_owned(),
                (m.before_window)(90),
                m.admin_unauthorized.to_owned(),
                m.bad_private.to_owned(),
                (m.bad_filter)("asker", 100),
                m.admin_call_not_found.to_owned(),
                m.admin_failed.to_owned(),
                (m.bad_choice)("status", "open, resolved, dismissed"),
                m.admin_item_not_found.to_owned(),
                (m.bad_note)(2000),
                (m.bad_fixed_by)(200),
                m.bad_body.to_owned(),
                (m.bad_tags)("spam, other"),
                m.tag_no_comment.to_owned(),
                m.tag_replaced.to_owned(),
                (m.rated)("Incorrect", true),
                (m.rated)("Correct", false),
                (m.rated_public)("Incorrect"),
                m.already_rated.to_owned(),
                (m.comment_saved)(true),
                m.comment_removed.to_owned(),
                (m.confirm_replace)("Incorrect", true, "Correct"),
                m.feedback_rate_limited.to_owned(),
                m.name_needs_comment.to_owned(),
                (m.bad_feedback_text)("comment", 2000),
                m.feedback_failed.to_owned(),
            ] {
                assert!(!t.trim().is_empty(), "{l}");
            }
        }
    }

    /// The web app shows this reply as the maintenance notice: it must stay
    /// the message `judge_bot::maintenance` documents for the other surfaces.
    #[test]
    fn the_english_maintenance_reply_is_the_instance_wide_one() {
        assert_eq!(EN.maintenance, judge_bot::maintenance::MESSAGE);
    }
}
