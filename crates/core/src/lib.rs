//! MTG Judge Bot — domain core.
//!
//! This crate holds the language-neutral domain model from
//! `docs/ARCHITECTURE.md` §5, the port traits, citation validation and the
//! `judge()` pipeline. It deliberately has **no** tokio/reqwest/sqlx
//! dependency: any I/O here is a build failure by dependency graph.

pub mod category;
pub mod characteristics;
pub mod domain;
pub mod error;
pub mod feedback;
pub mod freshness;
pub mod judge;
pub mod legality;
pub mod locale;
pub mod operator;
pub mod origin;
pub mod ports;
pub mod preview;
pub mod quote;
pub mod release;
pub mod reply;
pub mod run;
pub mod source;
pub mod symbol;
pub mod taxonomy;
pub mod usage;
pub mod verdict;

pub use category::{Category, UnknownCategory};
pub use characteristics::{Color, Colors, MixedStats, Stats};
pub use domain::*;
pub use error::JudgeError;
pub use feedback::{
    Close, Closing, Earlier, FeedbackTag, FeedbackText, FixedBy, Next, QueueNote, QueueStatus,
    Rater, RaterId, RaterKind, Rating, TaggedBy, Tags, UserAgent, WebName,
};
pub use freshness::Freshness;
pub use judge::{
    Deps, MAX_CHAIN_CARDS, MAX_CHAIN_RULES, Traced, continue_chain, judge, judge_traced,
    with_chain_cards,
};
pub use legality::{CardLegality, FormatStanding, Standing};
pub use locale::Locale;
pub use operator::{
    DiscordOperator, DiscordUsername, MissingContact, NetworkOperator, Operator, SupportEmail,
};
pub use origin::{Asker, HistoryScope, Interface, Origin, Visibility};
pub use ports::{
    CallStore, Commented, Embedder, Extractor, InputKind, Rated, RatedNew, Resolver, Retriever,
    Synthesizer,
};
pub use preview::{CardStatus, Coverage, Gap, Release, Upcoming};
pub use reply::{
    BadReplyDepth, Chain, Depth, Preceding, REPLY_DEPTH_ENV, Replied, ReplyDepth, ReplyRefused,
    ReplyTo, Turn,
};
pub use run::{FailedCallId, Left, Outcome, OutcomeGroup, RunRecord};
pub use source::{About, Commit, CommitHash, RepositoryUrl, SourceOffer};
pub use usage::{Bill, Charge, Cost, Stage, Tally, Tokens};
pub use verdict::{
    LabelPart, MAX_ANSWER_CHARS, MIN_ANSWER_CHARS, State, Unvalidated, Validated, Verdict,
    citation_supported, covers, misfiled_oracle_text, quote_from_another_rule, quotes_face_label,
    quotes_nothing,
};
