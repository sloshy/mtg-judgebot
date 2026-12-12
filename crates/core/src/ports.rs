//! Port traits. Adapters live in `crates/bot` and `crates/anthropic`.

use async_trait::async_trait;

use crate::{
    CallId, Card, Chain, Context, Earlier, Extraction, FailedCall, FailedCallId, Forgotten,
    HistoryScope, JudgeError, Origin, Preceding, Qa, Question, Rater, RaterId, Rating,
    RejectedAttempt, Resolution, RuleChunk, RuleId, RunRecord, Tally, Validated, Verdict,
    verdict::Unvalidated,
};

/// Pipeline steps 1 + 3: entity extraction and classification (one LLM call).
#[async_trait]
pub trait Extractor: Send + Sync {
    /// Split `q` into card-name spans and rules concepts, and classify it,
    /// billing the model call to `tally`. `preceding` is what it is read in
    /// the light of: its thread's recent calls, or the chain it replies to.
    async fn extract(
        &self,
        q: &Question,
        preceding: &Preceding,
        tally: &Tally,
    ) -> Result<Extraction, JudgeError>;
}

/// Pipeline step 2: resolve one card-name span. Never guesses.
#[async_trait]
pub trait Resolver: Send + Sync {
    /// Resolve a single span through the alias → bracket → printed-name → fuzzy resolution order.
    async fn resolve(&self, span: &str) -> Result<Resolution, JudgeError>;
}

/// Pipeline step 4: build Context; also serves the synthesizer's `lookup_rules` tool.
#[async_trait]
pub trait Retriever: Send + Sync {
    /// Build the Context for `q`, billing the query's embedding to `tally`.
    /// Thread history is filled in by `judge()`.
    async fn retrieve(
        &self,
        q: &Question,
        cards: &[Card],
        e: &Extraction,
        tally: &Tally,
    ) -> Result<Context, JudgeError>;
    /// Fetch full rule chunks by id (expands a subsection id to all rules under it).
    async fn lookup_rules(&self, ids: &[RuleId]) -> Result<Vec<RuleChunk>, JudgeError>;
}

/// Pipeline step 5: produce an unvalidated verdict from Context.
///
/// The synthesizer may extend `ctx` with chunks fetched during its single
/// `lookup_rules` round, so that validation sees them.
#[async_trait]
pub trait Synthesizer: Send + Sync {
    /// Answer `q` from `ctx`. `rejected` is the previous attempt that failed
    /// validation (why, and what it answered), so the model can correct it on
    /// the retry. Every model call is billed to `tally`.
    async fn answer(
        &self,
        q: &Question,
        ctx: &mut Context,
        rejected: Option<&RejectedAttempt>,
        tally: &Tally,
    ) -> Result<Verdict<Unvalidated>, JudgeError>;
}

/// What became of a rating ([`CallStore::rate`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rated {
    /// Stored, or replaced the rater's earlier one.
    Recorded,
    /// The call is no longer stored, so there is nothing to rate.
    CallGone,
}

/// What became of a rating written only if the rater had none
/// ([`CallStore::rate_if_new`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RatedNew {
    /// Stored: the rater had no rating on the call.
    Recorded,
    /// Not written: the rater's rating already on the call.
    Taken(Earlier),
    /// The call is no longer stored.
    CallGone,
}

/// What became of a comment written onto a rating as it stands
/// ([`CallStore::comment`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Commented {
    /// The comment is on the rating now, in place of any it had.
    Set,
    /// The rating had a comment and has none now.
    Removed,
    /// No comment was given and the rating had none: nothing changed.
    Unchanged,
    /// Not written: the rater's rating of the call is not the one the
    /// comment was for, or has another comment that nothing confirmed
    /// replacing (it comes back), or they have no rating (`None`; the call
    /// may be gone too).
    Refused(Option<Earlier>),
}

/// What an embedding will be used for; retrieval quality depends on telling
/// the provider which side of the search a text is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputKind {
    /// Text being indexed (rule chunks, glossary, prior calls).
    Document,
    /// A search query (the user's question / extracted concepts).
    Query,
}

/// Text embeddings (Voyage today; the trait exists so this can change).
#[async_trait]
pub trait Embedder: Send + Sync {
    /// Embed `texts` in order, billing the request to `tally`.
    /// Implementations reject an empty slice.
    async fn embed(
        &self,
        texts: &[&str],
        kind: InputKind,
        tally: &Tally,
    ) -> Result<Vec<Vec<f32>>, JudgeError>;
    /// Vector width produced by `embed`.
    fn dimensions(&self) -> usize;
}

/// Pipeline step 6: persist calls and ratings. Only validated verdicts type-check.
#[async_trait]
pub trait CallStore: Send + Sync {
    /// Store the question, verdict and the ids of the context it was
    /// answered from, with where it came from. A private call is stored too:
    /// [`Self::history`] and the prior-call examples leave it out. The
    /// call's embedding is billed to `tally`. A reply
    /// ([`Verdict::in_reply_to`]) is stored under the call it replies to,
    /// and is never embedded: it is not a prior-call example.
    async fn persist(
        &self,
        q: &Question,
        origin: &Origin,
        v: &Verdict<Validated>,
        ctx: &Context,
        tally: &Tally,
    ) -> Result<CallId, JudgeError>;
    /// Record (or replace) one rater's rating of a call, with its comment
    /// when they wrote one, or say the call is no longer stored (the
    /// retention deleted it). A reply is never rated: to a rater it is a
    /// call that is not there. A comment opens the rating's feedback-queue
    /// item, or reopens it; a rating without one closes nothing but drops
    /// an item the operator has not written on. Each write also clears web raters'
    /// addresses older than `FEEDBACK_IP_DAYS`.
    async fn rate(&self, call: CallId, rater: &Rater, rating: &Rating)
    -> Result<Rated, JudgeError>;
    /// Record one rater's rating of a call only if they have none on it
    /// yet: atomically, so two requests racing from one rater cannot
    /// replace each other unasked. With a rating already there nothing is
    /// written and it comes back ([`RatedNew::Taken`]). Otherwise as
    /// [`Self::rate`].
    async fn rate_if_new(
        &self,
        call: CallId,
        rater: &Rater,
        rating: &Rating,
    ) -> Result<RatedNew, JudgeError>;
    /// Set, replace or (with `None`) remove the comment on the rater's
    /// rating of a call, only while that rating is still `score`: the
    /// verdict, when it was given and whether it counts as a judge's are
    /// left as they are, so a comment added later never changes what
    /// retrieval reads. A rating that is no longer `score`, or is gone, is
    /// left alone and comes back ([`Commented::Refused`]). So is one that
    /// already has another comment, unless `replace` says the rater has
    /// seen or confirmed that: without it a comment is only ever added, so
    /// two requests racing from one rater cannot replace each other's
    /// words unasked. A comment set
    /// opens the rating's feedback-queue item or reopens it, as
    /// [`Self::rate`] does; one removed drops an item the operator has not
    /// written on. A web rater's name is stored with a comment set.
    async fn comment(
        &self,
        call: CallId,
        rater: &Rater,
        score: crate::Score,
        comment: Option<&crate::FeedbackText>,
        replace: bool,
    ) -> Result<Commented, JudgeError>;
    /// The rater's current rating of a call, if they have one. One indexed
    /// read: a Discord click must be answered within 3 s of arriving.
    async fn earlier_rating(
        &self,
        call: CallId,
        rater: RaterId,
    ) -> Result<Option<Earlier>, JudgeError>;
    /// The last `n` question/answer pairs persisted in `thread_id` that
    /// `scope` admits, replies left out (a reply is read with its
    /// conversation, [`Self::chain`]), oldest first: the shape [`crate::judge`] takes as
    /// thread history ([`Origin::history_scope`] says which scope a question
    /// gets). `n == 0` yields nothing.
    async fn history(
        &self,
        thread_id: &str,
        n: usize,
        scope: HistoryScope,
    ) -> Result<Vec<Qa>, JudgeError>;
    /// The chain that ends at `call`, for a reply to it: the first question
    /// first, `call` last, each with the citations it was stored with, and
    /// the cards `call` was answered from. `None` when `call` is not stored.
    /// Whether the asker may reply to it is [`crate::ReplyDepth::admit`]'s
    /// to say, not the store's.
    async fn chain(&self, call: CallId) -> Result<Option<Chain>, JudgeError>;
    /// "Forget me" for the Discord user `user_id`: delete their ratings
    /// with their comments and feedback-queue items, remove their id and username from the calls they asked (and, on a
    /// private call, its question and answer), and anonymize the failed calls
    /// they asked, returning how many of each.
    async fn forget_user(&self, user_id: &str) -> Result<Forgotten, JudgeError>;
    /// Keep a failed call for troubleshooting, returning its id. The store
    /// bounds the size of every field and the number of rows it keeps.
    async fn record_failure(&self, failed: &FailedCall) -> Result<FailedCallId, JudgeError>;
    /// Record one run of the pipeline (`judge_runs`), whatever its outcome.
    async fn record_run(&self, run: &RunRecord) -> Result<(), JudgeError>;
}
