//! Replies: a question asked in answer to an earlier call.
//!
//! A reply continues a *chain*: the first question, then each reply to the
//! call before it. [`ReplyDepth`] (`JUDGE_REPLY_DEPTH`) bounds how long a
//! chain may grow, and `1`, the default, means no replies at all.
//!
//! A reply is judged like any question, with three differences that all
//! follow from the chain being part of what it is answered from:
//!
//! * the chain's questions, answers and citations are shown to the model in
//!   place of the thread's history, with the cards those calls were about;
//! * a citation an earlier call of the chain was admitted with, and that
//!   today's material still supports, is *inherited*: it covers a rule
//!   number the reply names, and a citation of the reply's that restates it
//!   is not stored or shown a second time. A reply still cites, like any
//!   answer; one that rests on what was already cited cites that again,
//!   and so ends up holding no citation of its own
//!   ([`crate::Verdict::validate`]);
//! * a reply cannot be rated. A rating says whether an answer to a question
//!   was right, and a reply answers a remark about one.
//!
//! A reply's verdict records which calls of its chain it *rests on*: those
//! whose citations it restated, or that cover a rule its prose names
//! ([`crate::Verdict::rests_on`]). Those citations are not stored with the
//! reply, so the retirement pass retires it when one of those calls is
//! retired, and judges it on its own citations otherwise.
//!
//! Only an *admitted* chain reaches the pipeline: [`Preceding::Reply`] holds
//! a [`ReplyTo`], and [`ReplyDepth::admit`] is the one way to make it. What
//! admission checked about the asker (a private call is replied to only
//! privately, in its own thread) is checked again where the question is
//! run and where its call is stored ([`ReplyTo::open_to`]), so an interface
//! that admits for one asker and runs for another is refused, not trusted.

use std::{borrow::Cow, fmt, num::NonZeroU8};

use nonempty::NonEmpty;
use serde::{Deserialize, Serialize};

use crate::{CallId, Card, Citation, HistoryScope, Origin, Qa, RuleId};

/// The environment variable [`ReplyDepth`] is read from.
pub const REPLY_DEPTH_ENV: &str = "JUDGE_REPLY_DEPTH";

/// Where a call sits in its chain: the first question is 1, a reply to it 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Depth(NonZeroU8);

impl Depth {
    /// A question that replies to nothing.
    pub const ROOT: Self = Self(NonZeroU8::MIN);

    /// The depth `n`, if it is one (`calls.depth`).
    #[must_use]
    pub fn new(n: i16) -> Option<Self> {
        u8::try_from(n).ok().and_then(NonZeroU8::new).map(Self)
    }

    /// As a number.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0.get()
    }

    /// The depth of a reply to a call at this depth.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    /// Whether this is a reply's depth.
    #[must_use]
    pub const fn is_reply(self) -> bool {
        self.0.get() > 1
    }
}

impl fmt::Display for Depth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// How long a chain may be (`JUDGE_REPLY_DEPTH`), the first question
/// counted: `1` is a question alone, so replies are off; `3` allows a reply
/// to a question and a reply to that reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ReplyDepth(NonZeroU8);

/// A `JUDGE_REPLY_DEPTH` that is not a whole number from 1 to
/// [`ReplyDepth::MAX`]. Holds the value as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadReplyDepth(pub String);

impl Default for ReplyDepth {
    fn default() -> Self {
        Self::OFF
    }
}

impl ReplyDepth {
    /// No replies: the default.
    pub const OFF: Self = Self(NonZeroU8::MIN);

    /// The longest chain an operator can allow. Each call of a chain is
    /// shown to the model with its citations, so the bound is also a bound
    /// on the prompt.
    pub const MAX: u8 = 10;

    /// Parse the setting: blank or unset is [`Self::OFF`].
    ///
    /// # Errors
    /// [`BadReplyDepth`] for anything but a whole number from 1 to
    /// [`Self::MAX`].
    pub fn parse(raw: Option<&str>) -> Result<Self, BadReplyDepth> {
        let raw = raw.map_or_default(str::trim);
        if raw.is_empty() {
            return Ok(Self::OFF);
        }
        raw.parse::<u8>()
            .ok()
            .filter(|n| *n <= Self::MAX)
            .and_then(NonZeroU8::new)
            .map(Self)
            .ok_or_else(|| BadReplyDepth(raw.to_owned()))
    }

    /// The longest chain, in calls.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0.get()
    }

    /// Whether any call can be replied to.
    #[must_use]
    pub const fn enabled(self) -> bool {
        self.0.get() > 1
    }

    /// Whether a call at `depth` can be replied to.
    #[must_use]
    pub const fn open_at(self, depth: Depth) -> bool {
        depth.get() < self.0.get()
    }

    /// Admit a reply from `origin`, asked in thread `thread_id`, to the last
    /// call of `chain`.
    ///
    /// A public call can be replied to from anywhere. A private one only by
    /// a private question in the same thread, on an interface whose threads
    /// belong to one caller ([`Origin::history_scope`]): a reply restates
    /// what it replies to, so a private call must not reach an answer
    /// anyone else can read. A chain's private calls are therefore its tail,
    /// all in one thread, and checking the last one covers them.
    ///
    /// # Errors
    /// [`ReplyRefused`]. A private call the origin may not read is
    /// [`ReplyRefused::NotFound`], as a call that does not exist is.
    pub fn admit(
        self,
        chain: Chain,
        origin: &Origin,
        thread_id: &str,
    ) -> Result<ReplyTo, ReplyRefused> {
        if !self.enabled() {
            return Err(ReplyRefused::Off);
        }
        if !chain.open_to(origin, thread_id) {
            return Err(ReplyRefused::NotFound);
        }
        if !self.open_at(chain.depth()) {
            return Err(ReplyRefused::TooDeep { max: self });
        }
        Ok(ReplyTo(Box::new(chain)))
    }
}

impl fmt::Display for ReplyDepth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Why a reply was not admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyRefused {
    /// Replies are off (`JUDGE_REPLY_DEPTH` is 1 or unset).
    Off,
    /// The call replied to is not stored, or is not this asker's to read.
    NotFound,
    /// The chain is already as long as the setting allows.
    TooDeep {
        /// The setting.
        max: ReplyDepth,
    },
}

impl fmt::Display for ReplyRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => f.write_str("replies are off"),
            Self::NotFound => f.write_str("the call replied to was not found"),
            Self::TooDeep { max } => write!(f, "the conversation is at its limit of {max} calls"),
        }
    }
}

impl std::error::Error for ReplyRefused {}

/// One earlier call of a chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    /// The stored call.
    pub call: CallId,
    /// Its question (for a reply, the reply's text).
    pub question: String,
    /// Its answer.
    pub answer: String,
    /// The citations it was admitted with: its own, not the ones it
    /// inherited in turn (those are on the earlier turns).
    pub citations: Vec<Citation>,
}

/// The calls a reply would continue, as the store read them: the first
/// question first, the call replied to last.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chain {
    turns: NonEmpty<Turn>,
    /// The cards the call replied to was answered from, its own chain's
    /// included.
    cards: Vec<Card>,
    /// Whether the call replied to is private.
    private: bool,
    /// The thread the call replied to is in.
    thread_id: String,
}

impl Chain {
    /// A chain of `turns`, oldest first, whose last call is in `thread_id`,
    /// is `private` or not, and was answered from `cards`.
    #[must_use]
    pub const fn new(
        turns: NonEmpty<Turn>,
        cards: Vec<Card>,
        private: bool,
        thread_id: String,
    ) -> Self {
        Self {
            turns,
            cards,
            private,
            thread_id,
        }
    }

    /// The call replied to.
    #[must_use]
    pub fn parent(&self) -> &Turn {
        self.turns.last()
    }

    /// The first question of the chain.
    #[must_use]
    pub const fn root(&self) -> &Turn {
        &self.turns.head
    }

    /// The depth of the call replied to: the chain's length.
    #[must_use]
    pub fn depth(&self) -> Depth {
        let len = u8::try_from(self.turns.len()).unwrap_or(u8::MAX);
        NonZeroU8::new(len).map_or(Depth::ROOT, Depth)
    }

    /// The calls, oldest first.
    pub fn turns(&self) -> impl Iterator<Item = &Turn> {
        self.turns.iter()
    }

    /// The cards the call replied to was answered from.
    #[must_use]
    pub fn cards(&self) -> &[Card] {
        &self.cards
    }

    /// Whether the call replied to is private.
    #[must_use]
    pub const fn is_private(&self) -> bool {
        self.private
    }

    /// Whether a question from `origin` in thread `thread_id` may read
    /// this chain: always when its last call is public; when it is private,
    /// only a private question in that call's own thread, on an interface
    /// whose threads belong to one caller ([`Origin::history_scope`]).
    #[must_use]
    pub fn open_to(&self, origin: &Origin, thread_id: &str) -> bool {
        !self.private
            || (origin.history_scope() == Some(HistoryScope::WithPrivate)
                && self.thread_id == thread_id)
    }

    /// The ids of the calls, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<CallId> {
        self.turns.iter().map(|t| t.call).collect()
    }
}

/// A chain a reply was admitted to ([`ReplyDepth::admit`]).
///
/// It deserializes because an agent session stores the material it is
/// answered from between steps; what is stored was admitted when the
/// session began.
///
/// Boxed: it rides in every [`crate::Context`], and all but a few are not
/// replies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReplyTo(Box<Chain>);

impl ReplyTo {
    /// The call replied to.
    #[must_use]
    pub fn parent(&self) -> CallId {
        self.0.parent().call
    }

    /// The depth the reply itself has.
    #[must_use]
    pub fn depth(&self) -> Depth {
        self.0.depth().next()
    }

    /// Whether a question from `origin` in thread `thread_id` is the one
    /// this chain was admitted for, as far as that matters: the rule
    /// [`ReplyDepth::admit`] applied ([`Chain::open_to`]), asked again of
    /// the origin the question is run and stored under.
    #[must_use]
    pub fn open_to(&self, origin: &Origin, thread_id: &str) -> bool {
        self.0.open_to(origin, thread_id)
    }

    /// The calls of the chain, oldest first.
    pub fn turns(&self) -> impl Iterator<Item = &Turn> {
        self.0.turns()
    }

    /// The ids of the chain's calls, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<CallId> {
        self.0.calls()
    }

    /// The first question of the chain.
    #[must_use]
    pub fn root(&self) -> &Turn {
        self.0.root()
    }

    /// The cards the chain was answered from, which a reply is answered
    /// from too: "what if it had flying?" names none.
    #[must_use]
    pub fn cards(&self) -> &[Card] {
        self.0.cards()
    }

    /// Every citation of the chain, oldest call first.
    pub fn citations(&self) -> impl Iterator<Item = &Citation> {
        self.0.turns.iter().flat_map(|t| t.citations.iter())
    }

    /// Every citation of the chain with the call that made it, oldest call
    /// first.
    pub fn cited(&self) -> impl Iterator<Item = (CallId, &Citation)> {
        self.0
            .turns
            .iter()
            .flat_map(|t| t.citations.iter().map(|c| (t.call, c)))
    }

    /// The rules the chain cites, each once, the call replied to first and
    /// the first question last: what the reply's material must hold for
    /// those citations to be inherited, nearest first.
    #[must_use]
    pub fn rule_ids(&self) -> Vec<RuleId> {
        let mut ids: Vec<RuleId> = Vec::new();
        let turns: Vec<&Turn> = self.0.turns.iter().collect();
        for c in turns.iter().rev().flat_map(|t| t.citations.iter()) {
            if let Citation::Rule { id, .. } = c
                && !ids.contains(id)
            {
                ids.push(id.clone());
            }
        }
        ids
    }

    /// The chain as question/answer pairs, oldest first.
    #[must_use]
    pub fn history(&self) -> Vec<Qa> {
        self.0
            .turns
            .iter()
            .map(|t| Qa {
                question: t.question.clone(),
                answer: t.answer.clone(),
            })
            .collect()
    }
}

/// What a question follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Preceding {
    /// A question of its own. `history` is its thread's recent calls, read
    /// as context for a follow-up.
    Thread(Vec<Qa>),
    /// A reply to the last call of an admitted chain. The chain is its
    /// context; the thread's other calls are not read.
    Reply(ReplyTo),
}

impl Preceding {
    /// A question with no history.
    #[must_use]
    pub const fn none() -> Self {
        Self::Thread(Vec::new())
    }

    /// The earlier questions and answers a question is read in the light
    /// of, oldest first.
    #[must_use]
    pub fn history(&self) -> Cow<'_, [Qa]> {
        match self {
            Self::Thread(history) => Cow::Borrowed(history),
            Self::Reply(to) => Cow::Owned(to.history()),
        }
    }

    /// The chain, for a reply.
    #[must_use]
    pub const fn reply(&self) -> Option<&ReplyTo> {
        match self {
            Self::Thread(_) => None,
            Self::Reply(to) => Some(to),
        }
    }
}

/// What a validated verdict says about the call it replies to
/// ([`crate::Verdict::in_reply_to`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Replied {
    /// The call replied to.
    pub to: CallId,
    /// The reply's own depth, 2 or more.
    pub depth: Depth,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Asker, Quote, Visibility};
    use uuid::Uuid;

    fn turn(n: u128) -> Turn {
        Turn {
            call: CallId::new(Uuid::from_u128(n)),
            question: format!("q{n}"),
            answer: format!("a{n}"),
            citations: vec![],
        }
    }

    fn chain(len: u128, private: bool) -> Chain {
        let mut turns = NonEmpty::new(turn(1));
        for n in 2..=len {
            turns.push(turn(n));
        }
        Chain::new(turns, vec![], private, "agent:t".into())
    }

    fn depth(n: &str) -> Result<ReplyDepth, BadReplyDepth> {
        ReplyDepth::parse(Some(n))
    }

    #[test]
    fn the_setting_is_a_whole_number_from_one_to_the_maximum() {
        assert_eq!(ReplyDepth::parse(None), Ok(ReplyDepth::OFF));
        assert_eq!(depth("  "), Ok(ReplyDepth::OFF));
        assert_eq!(depth("1"), Ok(ReplyDepth::OFF));
        assert_eq!(depth(" 3 ").map(ReplyDepth::get), Ok(3));
        assert_eq!(depth("10").map(ReplyDepth::get), Ok(ReplyDepth::MAX));
        for bad in ["0", "11", "-1", "2.5", "two", "256"] {
            assert_eq!(depth(bad), Err(BadReplyDepth(bad.to_owned())), "{bad}");
        }
        assert!(!ReplyDepth::OFF.enabled());
    }

    #[test]
    fn off_admits_nothing() {
        let r = ReplyDepth::OFF.admit(chain(1, false), &Origin::Web, "web:t");
        assert_eq!(r, Err(ReplyRefused::Off));
    }

    #[test]
    fn a_chain_grows_to_the_setting_and_no_further() -> Result<(), Box<dyn std::error::Error>> {
        let three = depth("3").map_err(|e| e.0)?;
        let first = three.admit(chain(1, false), &Origin::Web, "web:t")?;
        assert_eq!(first.depth().get(), 2);
        assert_eq!(first.parent(), CallId::new(Uuid::from_u128(1)));
        let second = three.admit(chain(2, false), &Origin::Web, "web:t")?;
        assert_eq!(second.depth().get(), 3);
        assert_eq!(second.parent(), CallId::new(Uuid::from_u128(2)));
        assert_eq!(
            three.admit(chain(3, false), &Origin::Web, "web:t"),
            Err(ReplyRefused::TooDeep { max: three })
        );
        Ok(())
    }

    #[test]
    fn a_private_call_is_replied_to_only_privately_in_its_own_thread() {
        let two = ReplyDepth(NonZeroU8::MIN.saturating_add(1));
        let discord = |visibility| Origin::Discord {
            asker: Asker::new(std::num::NonZeroU64::MIN, "urza"),
            visibility,
        };
        // Anyone else, on any interface, is told it does not exist.
        for origin in [
            Origin::Web,
            discord(Visibility::Public),
            discord(Visibility::Private),
            Origin::Mcp(Visibility::Public),
            Origin::Cli(Visibility::Public),
            Origin::AgentSession(Visibility::Public),
        ] {
            assert_eq!(
                two.admit(chain(1, true), &origin, "agent:t"),
                Err(ReplyRefused::NotFound),
                "{origin:?}"
            );
        }
        for origin in [
            Origin::Mcp(Visibility::Private),
            Origin::Cli(Visibility::Private),
            Origin::AgentSession(Visibility::Private),
        ] {
            assert!(two.admit(chain(1, true), &origin, "agent:t").is_ok());
            // Another thread's private call is not this caller's.
            assert_eq!(
                two.admit(chain(1, true), &origin, "agent:other"),
                Err(ReplyRefused::NotFound)
            );
        }
        // Not found comes before too deep: the limit says nothing about a
        // call the asker cannot read.
        assert_eq!(
            two.admit(chain(2, true), &Origin::Web, "agent:t"),
            Err(ReplyRefused::NotFound)
        );
    }

    #[test]
    fn a_public_call_is_replied_to_from_anywhere() {
        let two = ReplyDepth(NonZeroU8::MIN.saturating_add(1));
        for origin in [
            Origin::Web,
            Origin::Mcp(Visibility::Private),
            Origin::Cli(Visibility::Public),
        ] {
            assert!(two.admit(chain(1, false), &origin, "elsewhere").is_ok());
        }
    }

    #[test]
    fn the_chain_is_the_history_of_a_reply_and_names_each_cited_rule_once()
    -> Result<(), Box<dyn std::error::Error>> {
        let rule = |id: &str, quote: &str| -> Result<Citation, Box<dyn std::error::Error>> {
            Ok(Citation::Rule {
                id: RuleId::try_new(id.to_owned())?,
                quote: Quote::try_new(quote)?,
            })
        };
        let mut first = turn(1);
        first.citations = vec![rule("702.15b", "gain that much life")?];
        let mut second = turn(2);
        second.citations = vec![
            rule("702.15b", "that much life")?,
            rule("510.2", "combat damage")?,
        ];
        let chain = Chain::new(
            NonEmpty::from((first, vec![second])),
            vec![],
            false,
            "t".into(),
        );
        let to = ReplyDepth(NonZeroU8::MIN.saturating_add(2))
            .admit(chain, &Origin::Web, "t")
            .map_err(|e| e.to_string())?;
        let ids: Vec<String> = to.rule_ids().iter().map(ToString::to_string).collect();
        assert_eq!(ids, ["702.15b", "510.2"], "the call replied to first");
        assert_eq!(to.citations().count(), 3);
        let preceding = Preceding::Reply(to);
        let history = preceding.history();
        assert_eq!(history.len(), 2);
        assert_eq!(history.first().map(|h| h.question.as_str()), Some("q1"));
        assert!(preceding.reply().is_some());
        assert!(Preceding::none().reply().is_none());
        Ok(())
    }
}
