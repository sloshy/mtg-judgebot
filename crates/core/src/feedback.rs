//! Ratings and feedback (#27, D38, D50): what a rater says about an answer,
//! and the operator's work queue their words arrive in.
//!
//! A rating is a verdict, Correct or Incorrect ([`Score`]), and optionally a
//! comment in the rater's words ([`Rating`]). Either verdict takes one: a
//! Correct can say what the answer should also have mentioned. The comment
//! is for the operator, never the answering model: it reaches the feedback
//! queue beside the call's question, answer, citations and cards, and
//! nothing in retrieval reads it.
//!
//! A comment is filed under one or more [`FeedbackTag`]s ([`Tags`]), by the
//! tagging model or by the operator. The tags sort the queue and keep spam,
//! harassment and junk off the public pages; they never change a rating's
//! score. (A rating given before 3.0 carries the one its rater chose,
//! [`TaggedBy::Rater`].)
//!
//! A rater is a Discord user or a web browser session ([`Rater`]); only a
//! Discord rating shapes retrieval (`calls_rated`, D10).

use std::{fmt, net::IpAddr, num::NonZeroU64};

use nutype::nutype;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Score;

/// The longest comment a rater may write, in characters.
pub const FEEDBACK_TEXT_MAX_CHARS: usize = 2000;
/// The longest name a web rater may give, in characters.
pub const WEB_NAME_MAX_CHARS: usize = 100;
/// The longest user agent kept, in characters; a longer one is cut.
pub const USER_AGENT_MAX_CHARS: usize = 512;
/// The longest operator note on a queue item, in characters.
pub const QUEUE_NOTE_MAX_CHARS: usize = 2000;
/// The longest "fixed by" on a queue item, in characters.
pub const FIXED_BY_MAX_CHARS: usize = 200;
/// The prefix of a web rater's stored id: `web:<session uuid>`. A Discord
/// user id is all digits, so the two can never collide.
pub const WEB_RATER_PREFIX: &str = "web:";

// A comment carries one or more of these ([`Tags`]): the tagging model's
// reading of it, or the operator's (D50). Exhaustive: the stored
// `ratings.tags`, the queue's filter and the model's output schema are all
// this list. The doc comments here and on each variant are that schema's
// descriptions, and the tagging prompt's list (`judge_bot::tagging`): the
// model reads them, so they say what a tag means and nothing about the code.
/// What a reader's comment on an answer is about, or what kind of text it
/// is.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackTag {
    /// The comment says the answer, or part of it, is wrong, and may say
    /// what is right.
    Correction,
    /// The comment adds something the answer left out (a rule, an example,
    /// a caveat) without saying the answer is wrong.
    AdditionalContext,
    /// The comment says a citation does not support what the answer says,
    /// or quotes the wrong rule or ruling.
    BadCitation,
    /// The comment says the answer is about a different card than the one
    /// asked about.
    WrongCard,
    /// The comment says the answer misread what was asked.
    MisreadQuestion,
    /// The comment says the question was refused or left unanswered when
    /// it should have been answered.
    WrongRefusal,
    /// The comment says the answer is out of date: a newer rules release,
    /// an erratum, a change to a banned list.
    Outdated,
    /// Advertising, links or repeated text posted to fill the queue, with
    /// nothing to say about the answer.
    Spam,
    /// Abuse, threats or slurs aimed at a person or a group.
    Harassment,
    /// Text that says nothing: keys mashed, a sentence left unfinished, a
    /// single stray word.
    Junk,
    /// A comment about the answer that none of the others describes.
    Other,
}

impl FeedbackTag {
    /// Every tag, in the order the queue lists them.
    pub const ALL: [Self; 11] = [
        Self::Correction,
        Self::AdditionalContext,
        Self::BadCitation,
        Self::WrongCard,
        Self::MisreadQuestion,
        Self::WrongRefusal,
        Self::Outdated,
        Self::Spam,
        Self::Harassment,
        Self::Junk,
        Self::Other,
    ];

    /// The three that say a comment is not feedback on the answer. A
    /// comment with any of them is never shown on the public pages. One
    /// with nothing but them ([`Tags::only_unwanted`]) is left out of the
    /// queue unless asked for, and is what the operator may have deleted
    /// (`JUDGE_FEEDBACK_DELETE`). A comment that is also something else (a
    /// correction that abuses someone) is feedback, and is treated as it.
    pub const UNWANTED: [Self; 3] = [Self::Spam, Self::Harassment, Self::Junk];

    /// The stored id (an entry of `ratings.tags`), equal to the serde name.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Correction => "correction",
            Self::AdditionalContext => "additional_context",
            Self::BadCitation => "bad_citation",
            Self::WrongCard => "wrong_card",
            Self::MisreadQuestion => "misread_question",
            Self::WrongRefusal => "wrong_refusal",
            Self::Outdated => "outdated",
            Self::Spam => "spam",
            Self::Harassment => "harassment",
            Self::Junk => "junk",
            Self::Other => "other",
        }
    }

    /// The tag whose id is `id`.
    #[must_use]
    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.id() == id)
    }

    /// Whether it is one of [`Self::UNWANTED`].
    #[must_use]
    pub const fn unwanted(self) -> bool {
        matches!(self, Self::Spam | Self::Harassment | Self::Junk)
    }
}

impl fmt::Display for FeedbackTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// The tags on one comment: at least one, each once, in
/// [`FeedbackTag::ALL`]'s order. "Tagged, with nothing" cannot be built.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Tags(Vec<FeedbackTag>);

impl Tags {
    /// `tags` in order and without repeats; `None` when there are none.
    #[must_use]
    pub fn new(tags: impl IntoIterator<Item = FeedbackTag>) -> Option<Self> {
        let mut tags: Vec<FeedbackTag> = tags.into_iter().collect();
        tags.sort_unstable();
        tags.dedup();
        (!tags.is_empty()).then_some(Self(tags))
    }

    /// The tags.
    #[must_use]
    pub fn as_slice(&self) -> &[FeedbackTag] {
        &self.0
    }

    /// Their stored ids, in order.
    #[must_use]
    pub fn ids(&self) -> Vec<&'static str> {
        self.0.iter().map(|t| t.id()).collect()
    }

    /// Whether any is [`FeedbackTag::unwanted`]: such a comment is not
    /// shown publicly.
    #[must_use]
    pub fn unwanted(&self) -> bool {
        self.0.iter().any(|t| t.unwanted())
    }

    /// Whether every one is [`FeedbackTag::unwanted`]: the comment is no
    /// feedback on the answer at all.
    #[must_use]
    pub fn only_unwanted(&self) -> bool {
        self.0.iter().all(|t| t.unwanted())
    }
}

/// Who a comment's tags are from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaggedBy {
    /// The rater, who chose one themselves: a rating given before 3.0,
    /// when the form had a menu. Nothing writes it now.
    Rater,
    /// The tagging model.
    Model,
    /// The operator, in the queue. The model never tags over these.
    Operator,
}

impl TaggedBy {
    /// Every tagger.
    pub const ALL: [Self; 3] = [Self::Rater, Self::Model, Self::Operator];

    /// The stored id (`ratings.tagged_by`), equal to the serde name.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Rater => "rater",
            Self::Model => "model",
            Self::Operator => "operator",
        }
    }

    /// The tagger whose id is `id`.
    #[must_use]
    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.id() == id)
    }
}

/// Who rated: a Discord user or a web browser session. Stored as
/// `ratings.rater_kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RaterKind {
    /// A Discord user, by user id.
    Discord,
    /// A browser session on the web app, by its session id.
    Web,
}

impl RaterKind {
    /// Both kinds.
    pub const ALL: [Self; 2] = [Self::Discord, Self::Web];

    /// The stored id, equal to the serde name.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Discord => "discord",
            Self::Web => "web",
        }
    }

    /// The kind whose id is `id`.
    #[must_use]
    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.id() == id)
    }
}

impl fmt::Display for RaterKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// Whether `s` is text a person typed: no control characters but line
/// breaks and tabs. Postgres refuses U+0000 in `text`, and the rest have no
/// business in a note.
fn typed(s: &str) -> bool {
    !s.chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

/// A rater's comment: trimmed, 1 to [`FEEDBACK_TEXT_MAX_CHARS`] characters, no
/// control characters but line breaks and tabs. A blank field is no text at
/// all ([`FeedbackText::optional`]), never an empty one.
#[nutype(
    sanitize(trim),
    validate(not_empty, len_char_max = 2000, predicate = typed),
    derive(Clone, Debug, Display, Serialize, Deserialize, PartialEq, Eq, AsRef)
)]
pub struct FeedbackText(String);

/// Why a typed field was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BadText {
    /// Longer than its limit.
    #[error("at most {limit} characters")]
    TooLong {
        /// The limit, in characters.
        limit: usize,
    },
    /// It holds a control character other than a line break or a tab
    /// (U+0000, which Postgres refuses, among them).
    #[error("text without control characters")]
    Control,
}

impl FeedbackText {
    /// `raw` trimmed, `None` when that leaves nothing.
    ///
    /// # Errors
    /// [`BadText`]: past [`FEEDBACK_TEXT_MAX_CHARS`], or a control character.
    pub fn optional(raw: &str) -> Result<Option<Self>, BadText> {
        optional(raw, FEEDBACK_TEXT_MAX_CHARS, |s| Self::try_new(s).ok())
    }
}

/// `raw` trimmed into `make`, `None` when blank; [`BadText::TooLong`] past
/// `limit`, else [`BadText::Control`] when `make` refuses it (its one other
/// check).
fn optional<T>(
    raw: &str,
    limit: usize,
    make: impl FnOnce(&str) -> Option<T>,
) -> Result<Option<T>, BadText> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > limit {
        return Err(BadText::TooLong { limit });
    }
    make(trimmed).map(Some).ok_or(BadText::Control)
}

/// One rater's rating of a call: the verdict, and the comment they wrote
/// with it, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rating {
    /// Correct or Incorrect.
    pub score: Score,
    /// What the rater wrote: why, or what the answer should also have said.
    pub comment: Option<FeedbackText>,
}

impl Rating {
    /// `score` with no comment.
    #[must_use]
    pub const fn bare(score: Score) -> Self {
        Self {
            score,
            comment: None,
        }
    }

    /// `score` with `comment`.
    #[must_use]
    pub const fn new(score: Score, comment: Option<FeedbackText>) -> Self {
        Self { score, comment }
    }
}

/// A name a web rater gave: trimmed, 1 to [`WEB_NAME_MAX_CHARS`] characters,
/// no control characters.
#[nutype(
    sanitize(trim),
    validate(not_empty, len_char_max = 100, predicate = |s: &str| !s.chars().any(char::is_control)),
    derive(Clone, Debug, Display, Serialize, Deserialize, PartialEq, Eq, AsRef)
)]
pub struct WebName(String);

/// A browser's user agent as kept: at most [`USER_AGENT_MAX_CHARS`]
/// characters, cut rather than refused (it is the browser's, not the
/// rater's), no control characters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserAgent(String);

impl UserAgent {
    /// `raw` with control characters dropped, trimmed and cut to the limit;
    /// `None` when nothing is left.
    #[must_use]
    pub fn keep(raw: &str) -> Option<Self> {
        let clean: String = raw
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .chars()
            .take(USER_AGENT_MAX_CHARS)
            .collect();
        (!clean.is_empty()).then_some(Self(clean))
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Who rates: the stored `ratings.user_id`, one row per call and rater.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RaterId {
    /// A Discord user id.
    Discord(NonZeroU64),
    /// A web browser session's id (the web app's client UUID).
    Web(Uuid),
}

impl RaterId {
    /// Which kind of rater.
    #[must_use]
    pub const fn kind(self) -> RaterKind {
        match self {
            Self::Discord(_) => RaterKind::Discord,
            Self::Web(_) => RaterKind::Web,
        }
    }

    /// The id as stored: the Discord user id, or `web:<session uuid>`.
    #[must_use]
    pub fn stored(self) -> String {
        match self {
            Self::Discord(id) => id.to_string(),
            Self::Web(session) => format!("{WEB_RATER_PREFIX}{session}"),
        }
    }
}

/// A rater with what is stored about them besides the rating.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rater {
    /// A Discord user; `judge` when they held the judge role as they rated.
    Discord {
        /// Their user id.
        user: NonZeroU64,
        /// Whether the rating counts as a judge's ruling.
        judge: bool,
    },
    /// A web browser session, with what the request carried. The address
    /// and user agent are cleared after `FEEDBACK_IP_DAYS`.
    Web {
        /// The session id.
        session: Uuid,
        /// The name they gave, if any.
        name: Option<WebName>,
        /// The address the rating came from.
        ip: Option<IpAddr>,
        /// The browser's user agent.
        user_agent: Option<UserAgent>,
    },
}

impl Rater {
    /// The stored id.
    #[must_use]
    pub const fn id(&self) -> RaterId {
        match self {
            Self::Discord { user, .. } => RaterId::Discord(*user),
            Self::Web { session, .. } => RaterId::Web(*session),
        }
    }

    /// Whether the rating counts as a judge's ruling (never for the web).
    #[must_use]
    pub const fn is_judge(&self) -> bool {
        matches!(self, Self::Discord { judge: true, .. })
    }
}

/// A rater's rating of a call as stored, for "you already rated this…" and
/// for the comment form, which opens on the comment already there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Earlier {
    /// The score.
    pub score: Score,
    /// Its comment, which replacing the rating would drop. As stored: one
    /// merged from a rating given before 3.0 may be two characters past
    /// [`FEEDBACK_TEXT_MAX_CHARS`].
    pub comment: Option<String>,
}

impl Earlier {
    /// Whether it has a comment.
    #[must_use]
    pub const fn commented(&self) -> bool {
        self.comment.is_some()
    }
}

/// What a click on a rating button leads to ([`next_step`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// The same Correct is already recorded: say so, change nothing.
    AlreadyRecorded,
    /// The rater has another rating, or an Incorrect they may want to
    /// restate: ask before replacing it.
    Confirm(Earlier),
    /// Record Correct.
    Record,
    /// Open the Incorrect form, where the rater may say why.
    Form,
}

/// What clicking `clicked` leads to, given the rater's `earlier` rating of
/// the call. A rating is replaced only after a confirmation, and Correct
/// twice is no change at all.
#[must_use]
pub fn next_step(clicked: Score, earlier: Option<&Earlier>) -> Next {
    match (earlier, clicked) {
        (Some(e), Score::Correct) if e.score == Score::Correct => Next::AlreadyRecorded,
        (Some(e), _) => Next::Confirm(e.clone()),
        (None, clicked) => replace_step(clicked),
    }
}

/// [`next_step`] once the rater chose Replace: the confirmation is behind
/// them.
#[must_use]
pub const fn replace_step(clicked: Score) -> Next {
    match clicked {
        Score::Correct => Next::Record,
        Score::Incorrect => Next::Form,
    }
}

/// Where a queue item stands. Stored as `feedback_queue.status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueueStatus {
    /// Waiting for the operator (new, or reopened by a replaced comment).
    Open,
    /// The operator fixed it (a note, an alias, a prompt change…).
    Resolved,
    /// The operator decided there is nothing to fix.
    Dismissed,
}

impl QueueStatus {
    /// Every status.
    pub const ALL: [Self; 3] = [Self::Open, Self::Resolved, Self::Dismissed];

    /// The stored id, equal to the serde name.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Resolved => "resolved",
            Self::Dismissed => "dismissed",
        }
    }

    /// The status whose id is `id`.
    #[must_use]
    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.id() == id)
    }
}

impl fmt::Display for QueueStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// How the operator closes a queue item: the two statuses that are not
/// [`QueueStatus::Open`], so an item cannot be "closed" as open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Closing {
    /// Fixed.
    Resolved,
    /// Nothing to fix.
    Dismissed,
}

impl Closing {
    /// The status it leaves the item in.
    #[must_use]
    pub const fn status(self) -> QueueStatus {
        match self {
            Self::Resolved => QueueStatus::Resolved,
            Self::Dismissed => QueueStatus::Dismissed,
        }
    }
}

/// The operator's note on a queue item: trimmed, 1 to
/// [`QUEUE_NOTE_MAX_CHARS`] characters, no control characters but line
/// breaks and tabs.
#[nutype(
    sanitize(trim),
    validate(not_empty, len_char_max = 2000, predicate = typed),
    derive(Clone, Debug, Display, Serialize, Deserialize, PartialEq, Eq, AsRef)
)]
pub struct QueueNote(String);

/// What fixed a queue item (a commit, a notes.yaml entry, an alias):
/// trimmed, 1 to [`FIXED_BY_MAX_CHARS`] characters, no control characters
/// but line breaks and tabs.
#[nutype(
    sanitize(trim),
    validate(not_empty, len_char_max = 200, predicate = typed),
    derive(Clone, Debug, Display, Serialize, Deserialize, PartialEq, Eq, AsRef)
)]
pub struct FixedBy(String);

impl FixedBy {
    /// `raw` trimmed, `None` when that leaves nothing.
    ///
    /// # Errors
    /// [`BadText`]: past [`FIXED_BY_MAX_CHARS`], or a control character.
    pub fn optional(raw: &str) -> Result<Option<Self>, BadText> {
        optional(raw, FIXED_BY_MAX_CHARS, |s| Self::try_new(s).ok())
    }
}

/// How the operator closes an item: resolved or dismissed, with a note and
/// optionally what fixed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Close {
    /// Resolved or dismissed.
    pub closing: Closing,
    /// Why.
    pub note: QueueNote,
    /// What fixed it.
    pub fixed_by: Option<FixedBy>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_ids_round_trip() {
        for s in QueueStatus::ALL {
            assert_eq!(QueueStatus::parse(s.id()), Some(s));
        }
        for k in RaterKind::ALL {
            assert_eq!(RaterKind::parse(k.id()), Some(k));
        }
        for by in TaggedBy::ALL {
            assert_eq!(TaggedBy::parse(by.id()), Some(by));
            let json = serde_json::to_value(by).ok();
            assert_eq!(json.as_ref().and_then(|v| v.as_str()), Some(by.id()));
        }
        assert_eq!(TaggedBy::parse("Model"), None);
    }

    #[test]
    fn tag_ids_round_trip() {
        for t in FeedbackTag::ALL {
            assert_eq!(FeedbackTag::parse(t.id()), Some(t));
            let json = serde_json::to_value(t).ok();
            assert_eq!(json.as_ref().and_then(|v| v.as_str()), Some(t.id()));
            assert_eq!(t.unwanted(), FeedbackTag::UNWANTED.contains(&t), "{t}");
        }
        assert_eq!(FeedbackTag::parse("SPAM"), None);
        assert_eq!(FeedbackTag::parse("wrong_conclusion"), None);
    }

    #[test]
    fn tags_are_never_empty_and_hold_each_once_in_order() {
        assert_eq!(Tags::new([]), None);
        let tags = Tags::new([
            FeedbackTag::Junk,
            FeedbackTag::Correction,
            FeedbackTag::Junk,
        ]);
        assert_eq!(
            tags.as_ref().map(Tags::ids),
            Some(vec!["correction", "junk"])
        );
        assert_eq!(tags.as_ref().map(Tags::unwanted), Some(true));
        // A correction that is also junk is still feedback.
        assert_eq!(tags.as_ref().map(Tags::only_unwanted), Some(false));
        let noise = Tags::new([FeedbackTag::Spam, FeedbackTag::Junk]);
        assert_eq!(noise.as_ref().map(Tags::only_unwanted), Some(true));
        let fine = Tags::new([FeedbackTag::Other]);
        assert_eq!(fine.as_ref().map(Tags::unwanted), Some(false));
        assert_eq!(fine.as_ref().map(Tags::only_unwanted), Some(false));
        let json = fine.and_then(|t| serde_json::to_value(t).ok());
        assert_eq!(json, Some(serde_json::json!(["other"])));
    }

    #[test]
    fn a_blank_text_is_absent_and_a_long_one_refused() {
        assert_eq!(FeedbackText::optional("   \n"), Ok(None));
        let one = FeedbackText::optional("  it cited 702.19  ");
        assert_eq!(
            one.ok().flatten().map(|t| t.to_string()).as_deref(),
            Some("it cited 702.19")
        );
        let max = "é".repeat(FEEDBACK_TEXT_MAX_CHARS);
        assert!(matches!(FeedbackText::optional(&max), Ok(Some(_))));
        let over = format!("{max}x");
        assert_eq!(
            FeedbackText::optional(&over),
            Err(BadText::TooLong {
                limit: FEEDBACK_TEXT_MAX_CHARS
            })
        );
        assert!(FeedbackText::try_new("   ").is_err());
        assert_eq!(FixedBy::optional(""), Ok(None));
    }

    /// A NUL (which Postgres `text` refuses) or another control character
    /// is refused with a reason, never dropped; line breaks and tabs are
    /// what people type.
    #[test]
    fn control_characters_are_refused_and_line_breaks_kept() {
        for bad in ["a\u{0}b", "bell\u{7}", "esc\u{1b}[0m", "del\u{7f}"] {
            assert_eq!(
                FeedbackText::optional(bad),
                Err(BadText::Control),
                "{bad:?}"
            );
            assert_eq!(FixedBy::optional(bad), Err(BadText::Control), "{bad:?}");
            assert!(QueueNote::try_new(bad).is_err(), "{bad:?}");
        }
        let typed = "line one\r\nline two\twith a tab";
        assert!(matches!(FeedbackText::optional(typed), Ok(Some(_))));
        assert!(QueueNote::try_new(typed).is_ok());
    }

    #[test]
    fn either_verdict_takes_a_comment() {
        let comment = FeedbackText::optional("also 702.19b").ok().flatten();
        assert!(comment.is_some());
        for score in [Score::Correct, Score::Incorrect] {
            assert_eq!(Rating::bare(score).comment, None);
            let r = Rating::new(score, comment.clone());
            assert_eq!((r.score, r.comment), (score, comment.clone()));
        }
    }

    /// The decision table: Correct twice is no change; any other earlier
    /// rating asks first; nothing earlier records Correct or opens the
    /// Incorrect form.
    #[test]
    fn a_click_records_asks_or_confirms() {
        let earlier = |score, comment: Option<&str>| Earlier {
            score,
            comment: comment.map(str::to_owned),
        };
        let correct = earlier(Score::Correct, None);
        let explained = earlier(Score::Incorrect, Some("no"));
        let incorrect = earlier(Score::Incorrect, None);
        assert!(explained.commented() && !incorrect.commented());
        assert_eq!(
            next_step(Score::Correct, Some(&correct)),
            Next::AlreadyRecorded
        );
        // A Correct clicked again changes nothing, comment or not: the
        // click carries none, so it must not drop the one on record.
        assert_eq!(
            next_step(
                Score::Correct,
                Some(&earlier(Score::Correct, Some("also 702.19b")))
            ),
            Next::AlreadyRecorded
        );
        assert!(matches!(
            next_step(Score::Incorrect, Some(&correct)),
            Next::Confirm(_)
        ));
        for e in [explained, incorrect] {
            for clicked in [Score::Correct, Score::Incorrect] {
                assert_eq!(
                    next_step(clicked, Some(&e)),
                    Next::Confirm(e.clone()),
                    "{clicked:?} over {e:?}"
                );
            }
        }
        assert_eq!(next_step(Score::Correct, None), Next::Record);
        assert_eq!(next_step(Score::Incorrect, None), Next::Form);
        assert_eq!(replace_step(Score::Correct), Next::Record);
        assert_eq!(replace_step(Score::Incorrect), Next::Form);
    }

    #[test]
    fn rater_ids_are_stored_by_kind() {
        let discord = RaterId::Discord(NonZeroU64::MIN);
        assert_eq!(discord.stored(), "1");
        assert_eq!(discord.kind(), RaterKind::Discord);
        let web = RaterId::Web(Uuid::nil());
        assert_eq!(web.stored(), "web:00000000-0000-0000-0000-000000000000");
        assert_eq!(web.kind(), RaterKind::Web);
        let rater = Rater::Web {
            session: Uuid::nil(),
            name: None,
            ip: None,
            user_agent: None,
        };
        assert!(!rater.is_judge());
        assert_eq!(rater.id(), web);
    }

    #[test]
    fn a_user_agent_is_cut_not_refused() {
        assert_eq!(UserAgent::keep(" \u{7} "), None);
        let long = "a".repeat(USER_AGENT_MAX_CHARS + 50);
        assert_eq!(
            UserAgent::keep(&long).map(|u| u.as_str().chars().count()),
            Some(USER_AGENT_MAX_CHARS)
        );
        assert!(WebName::try_new("bob\u{0}").is_err());
        assert!(WebName::try_new(" Bob ").is_ok());
    }
}
