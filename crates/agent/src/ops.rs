//! The operations, with their typed inputs and replies. Every MCP tool and
//! every `judge-cli` subcommand is one of these; the transports only parse
//! and print.
//!
//! Replies are data even when the news is bad: an ambiguous card, a rejected
//! verdict and a closed session are all *replies* the agent can act on, and
//! only a broken adapter is an error.

use crate::{admin::Admin, gated::Checked};
use judge_bot::{
    admin::{CallDetail, CallFilter, CallsPage, FilterText},
    db::stats::{self, Date, FailedRow, OperatorQuery, Span, Usage},
    discord::{catalog, question::pin_card, render},
    feed::{Asked, Cursor, Search},
    feedback::{QueueDetail, QueueFilter, QueueItem, QueuePage, Retag},
    reply::NotAdmitted,
    session::{
        AgentThread, Begun, Extracted, Prompt, SessionError, SessionId, Stage, SynthesisPrompt,
    },
};
use judge_core::{
    About, Ambiguous, CallId, Card, CardId, CardNote, CardRef, Citation, Close, Closing,
    Confidence, Context, Extraction, FeedbackTag, FixedBy, GlossaryEntry, JudgeError, Origin,
    Preceding, Question, QueueNote, QueueStatus, RaterKind, Rejection, Resolution, RuleChunk,
    RuleId, Ruling, Source, Tags, Unvalidated, Validated, Verdict, Visibility,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{ACQUIRE_WAIT, Toolbox};

/// The language the agent tools reply in: English, whatever `JUDGE_LOCALE`
/// says, for good. Models read them, and their prompts, notices and the
/// pipeline replies they relay are written for one (D35). `judge-cli`'s usage,
/// which a person reads, is in `judge_agent::catalog`.
pub const AGENT_LOCALE: judge_core::Locale = judge_core::Locale::En;

/// Candidate names listed for an ambiguous span.
pub const MAX_CHOICES: usize = 10;
/// Most rule chunks one search returns.
pub const MAX_SEARCH: usize = judge_bot::db::MAX_SEARCH;
/// Most pins one `judge` call takes (as the web API).
pub const MAX_PINS: usize = 8;
/// Longest card name, glossary term, pin span or pin name, in characters:
/// every one of these is a query the database runs.
pub const MAX_NAME_CHARS: usize = judge_bot::session::MAX_EXTRACTION_ITEM_CHARS;
/// Longest search query, in characters (it is embedded when Voyage is on).
pub const MAX_QUERY_CHARS: usize = judge_bot::session::MAX_QUESTION_CHARS;
/// Most rule ids one `get_rules` call takes (as a session's lookup round).
pub const MAX_RULE_IDS: usize = judge_bot::session::MAX_LOOKUP_IDS;

/// A "did you mean…?" answered up front: the span as it appears in the
/// question and the full card name meant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Pin {
    /// The span exactly as written in the question.
    pub span: String,
    /// The full Oracle name chosen.
    pub name: String,
}

/// Input of `judge` (the built-in pipeline).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct JudgeInput {
    /// The rules question. Write `[[Full Card Name]]` to match that exact card.
    pub question: String,
    /// A thread returned by an earlier reply, for follow-up history; omit
    /// for a fresh thread. Only `agent:<uuid>` ids are accepted: an agent
    /// can never name a Discord or web thread.
    #[serde(default)]
    pub thread: Option<AgentThread>,
    /// Ambiguities resolved from an earlier `ambiguous` reply.
    #[serde(default)]
    pub pins: Vec<Pin>,
    /// Store the call private: kept out of thread history (except a private
    /// question's own thread), the prior-call examples and anything public,
    /// and shown only to the instance's operator.
    #[serde(default)]
    pub private: bool,
    /// Make the question a reply to this stored call (an answer's `call`):
    /// the conversation that call ends is its context, in place of the
    /// thread's history, and the answer may rest on what that conversation
    /// already cited. Refused when the instance has replies off
    /// (`JUDGE_REPLY_DEPTH`), the conversation is as long as it may be, or
    /// the call is not this caller's to read (a private call is replied to
    /// only with `private` set, in its own `thread`).
    #[serde(default)]
    pub reply_to: Option<CallId>,
}

/// One ambiguous span and what it could mean.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AmbiguousSpan {
    /// The span as written.
    pub query: String,
    /// Candidate full names, at most [`MAX_CHOICES`].
    pub choices: Vec<String>,
    /// Whether more candidates existed.
    pub truncated: bool,
}

/// One citation of an answer, with where to read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CitationView {
    /// `702.19b`, `Ruling (2018-07-13) — Blood Moon`, …
    pub label: String,
    /// A public page for the source, when there is one.
    pub url: Option<String>,
    /// The typed citation as validated.
    pub citation: Citation,
}

/// A validated answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Answer {
    /// The answer text.
    pub answer: String,
    /// Model-reported confidence.
    pub confidence: Confidence,
    /// Rules body the answer draws on.
    pub source: Source,
    /// CR effective date the answer was validated against, `YYYYMMDD`.
    pub cr_version: String,
    /// Category id.
    pub category: String,
    /// Citations in the model's order, each checked against the material.
    pub citations: Vec<CitationView>,
    /// The cards the question's names were resolved to.
    pub cards: Vec<CardRef>,
    /// Shown above the answer when it names cards not out yet that the
    /// loaded CR may not cover (D42): relay it with the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The call this answer replies to, when the question was a reply. Its
    /// `citations` are then only what it adds to the earlier answers' in
    /// that conversation (possibly none), and no interface offers to rate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<CallId>,
}

/// Reply of `judge`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JudgeReply {
    /// Answered, and stored as a call.
    Answer {
        /// The answer.
        #[serde(flatten)]
        answer: Answer,
        /// The stored call.
        call: Option<CallId>,
        /// The thread the call was filed under (pass it back for follow-ups).
        thread: AgentThread,
    },
    /// Card spans that matched several cards; ask again with `pins`.
    Ambiguous {
        /// One entry per ambiguous span.
        spans: Vec<AmbiguousSpan>,
    },
    /// Card spans that matched nothing.
    NotFound {
        /// The spans as written.
        names: Vec<String>,
    },
    /// Tournament policy or not a rules question.
    OutOfScope {
        /// The fixed reply.
        message: String,
    },
    /// Every pipeline slot is taken.
    Busy {
        /// Explanation.
        message: String,
    },
    /// This toolbox's `judge` quota for the current window is used up.
    RateLimited {
        /// Explanation.
        message: String,
    },
    /// The built-in pipeline is not configured here; use a session.
    Unavailable {
        /// Explanation.
        message: String,
    },
    /// The pipeline failed to produce a verified answer.
    Error {
        /// Explanation.
        message: String,
    },
}

/// Input of `begin_session`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BeginInput {
    /// The rules question. Write `[[Full Card Name]]` to match that exact card.
    pub question: String,
    /// A thread returned by an earlier reply, for follow-up history; omit
    /// for a fresh thread. Only `agent:<uuid>` ids are accepted: an agent
    /// can never name a Discord or web thread.
    #[serde(default)]
    pub thread: Option<AgentThread>,
    /// Store the call private, as `judge`'s `private` does.
    #[serde(default)]
    pub private: bool,
    /// Make the question a reply to this stored call, as `judge`'s
    /// `reply_to` does: both prompts then carry that conversation.
    #[serde(default)]
    pub reply_to: Option<CallId>,
}

/// A session id on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionInput {
    /// The session.
    pub session: SessionId,
}

/// Input of `submit_extraction`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExtractionInput {
    /// The session.
    pub session: SessionId,
    /// The extraction, matching the schema the session gave.
    pub extraction: Extraction,
}

/// Reply of `submit_extraction`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExtractionReply {
    /// Cards resolved and material retrieved: synthesize.
    Ready {
        /// The synthesis prompt.
        #[serde(flatten)]
        prompt: SynthesisPrompt,
    },
    /// A span matched several cards. The session is unchanged: resubmit the
    /// extraction with the span written as `[[Full Name]]`.
    Ambiguous {
        /// One entry per ambiguous span.
        spans: Vec<AmbiguousSpan>,
    },
    /// A span matched nothing. The session is unchanged: fix the span or drop it.
    NotFound {
        /// The spans as written.
        names: Vec<String>,
    },
    /// Not a rules question; the session is closed.
    OutOfScope {
        /// The classification.
        source: Source,
        /// The reply to give the asker.
        message: String,
    },
}

/// Input of `lookup_rules`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LookupInput {
    /// The session.
    pub session: SessionId,
    /// Rule ids (`702.19`, `613.7b`) or whole subsections (`613`).
    pub ids: Vec<RuleId>,
}

/// Rule chunks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Rules {
    /// The chunks, in id order.
    pub rules: Vec<RuleChunk>,
}

/// Input of `submit_verdict`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VerdictInput {
    /// The session.
    pub session: SessionId,
    /// The verdict, matching the schema the session gave.
    pub verdict: Verdict<Unvalidated>,
    /// Store the call once accepted (feeds thread history and the prior-call
    /// examples shown to later questions).
    #[serde(default)]
    pub persist: bool,
}

/// Reply of `submit_verdict`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VerdictReply {
    /// Validated; the session is closed.
    Accepted {
        /// The answer.
        #[serde(flatten)]
        answer: Answer,
        /// The stored call, if `persist` was set and storing succeeded.
        call: Option<CallId>,
        /// Why storing failed, if `persist` was set and it did; the verdict
        /// stands and `persist_session` can be retried.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        persist_error: Option<String>,
    },
    /// Rejected; one retry remains.
    Rejected {
        /// Why, in one line.
        reason: String,
        /// The typed rejection.
        rejection: Rejection,
        /// The synthesis prompt again with the rejection notice; answer it.
        retry: SynthesisPrompt,
    },
    /// Rejected again; the session is closed.
    Exhausted {
        /// Why, in one line.
        reason: String,
        /// The typed rejection.
        rejection: Rejection,
    },
}

/// Reply of `persist_session`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Persisted {
    /// The stored call.
    pub call: CallId,
}

/// Reply of `session_status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionStatus {
    /// The session.
    pub session: SessionId,
    /// Its thread.
    pub thread: String,
    /// The question.
    pub question: String,
    /// `awaiting_extraction`, `awaiting_verdict` or `closed`.
    pub stage: String,
    /// Whether the `lookup_rules` round is still available.
    pub lookup_available: bool,
    /// Verdicts submitted so far while open; `None` once closed.
    pub attempts: Option<u8>,
    /// How it ended, if closed: `answered`, `out_of_scope`, `failed`.
    pub outcome: Option<String>,
}

/// A card name or nickname to resolve.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NameInput {
    /// As a player would write it: full name, nickname, or `[[Full Name]]`.
    pub name: String,
}

/// A card by oracle id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardInput {
    /// The oracle id (from `resolve_card`).
    pub card: CardId,
}

/// Everything stored about one card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardInfo {
    /// The card, or `None` if the id is unknown.
    pub card: Option<Card>,
    /// Scryfall rulings, newest first.
    pub rulings: Vec<Ruling>,
    /// Hand-written notes for tricky cards.
    pub notes: Vec<CardNote>,
}

/// Rule ids to fetch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdsInput {
    /// Rule ids (`702.19`, `613.7b`) or whole subsections (`613`); at most
    /// [`MAX_RULE_IDS`].
    pub ids: Vec<RuleId>,
}

/// A free-text search over the CR.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchInput {
    /// Rules vocabulary works best: "lifelink", "state-based actions", "layer 7b".
    pub query: String,
    /// At most this many chunks (default 10, max [`MAX_SEARCH`]).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Which days and calls `stats` reports on. Every filter narrows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StatsInput {
    /// UTC days ending on `to` (default 30, at most 366), when there is no
    /// `from`.
    #[serde(default)]
    pub days: Option<u32>,
    /// The first day, `YYYY-MM-DD` (UTC).
    #[serde(default)]
    pub from: Option<String>,
    /// The last day, `YYYY-MM-DD` (default today).
    #[serde(default)]
    pub to: Option<String>,
    /// Only calls and runs through this interface.
    #[serde(default)]
    pub interface: Option<Asked>,
    /// Only calls whose asker has this Discord username or user id (the run
    /// figures are then left out: runs record no asker).
    #[serde(default)]
    pub asker: Option<String>,
    /// Only calls and runs that billed this model.
    #[serde(default)]
    pub model: Option<String>,
}

/// How many failed calls `failures` lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FailuresInput {
    /// The newest this many. Default 10, at most 100.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Reply of `failures`.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct Failures {
    /// Newest first: the question, the error and what the model sent.
    pub failures: Vec<FailedRow>,
}

/// Which stored calls `admin_calls` lists. Every field narrows; private
/// calls are included unless `private` is `false`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CallsInput {
    /// The `next` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Only calls asked through this interface.
    #[serde(default)]
    pub interface: Option<Asked>,
    /// Only calls whose asker has this Discord username or user id.
    #[serde(default)]
    pub asker: Option<String>,
    /// Only calls whose run billed this model (as `models` lists them).
    #[serde(default)]
    pub model: Option<String>,
    /// `true`: only private calls; `false`: only public ones.
    #[serde(default)]
    pub private: Option<bool>,
    /// Only calls whose question, answer or asker's username contains this
    /// text (case-insensitive).
    #[serde(default)]
    pub q: Option<String>,
}

/// A stored call by id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CallInput {
    /// The call's id.
    pub call: CallId,
}

/// Reply of `admin_call`.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct CallReply {
    /// The call with its runs, charges and raters; `None` when there is no
    /// call with that id (never stored, or deleted by the retention), or it
    /// holds a value this build does not read (logged with its id).
    pub call: Option<CallDetail>,
}

/// Which feedback items `queue_list` lists. Every field but `unwanted`
/// narrows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueueInput {
    /// The `next` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Only items in this state (`open`, `resolved`, `dismissed`).
    #[serde(default)]
    pub status: Option<QueueStatus>,
    /// Only items whose comment has this tag (`correction`,
    /// `additional_context`, `bad_citation`, `wrong_card`,
    /// `misread_question`, `wrong_refusal`, `outdated`, `spam`,
    /// `harassment`, `junk`, `other`).
    #[serde(default)]
    pub tag: Option<FeedbackTag>,
    /// Also the items tagged `spam`, `harassment` or `junk`, which a page
    /// leaves out unless `tag` names one.
    #[serde(default)]
    pub unwanted: bool,
    /// Only items on calls asked through this interface.
    #[serde(default)]
    pub interface: Option<Asked>,
    /// Only items from this kind of rater (`discord`, `web`).
    #[serde(default)]
    pub rater: Option<RaterKind>,
}

/// A feedback item by id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ItemInput {
    /// The item's id, as `queue_list` gives it.
    pub item: Uuid,
}

/// How to close a feedback item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CloseInput {
    /// The item's id.
    pub item: Uuid,
    /// What was found and done (required, at most 2000 characters).
    pub note: String,
    /// What fixed it: a commit, a `data/notes.yaml` entry, an alias (at
    /// most 200 characters).
    #[serde(default)]
    pub fixed_by: Option<String>,
}

/// The tags to file a feedback item's comment under.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TagInput {
    /// The item's id.
    pub item: Uuid,
    /// One or more tags. They replace the comment's tags, the tagging
    /// model's included, and the model does not tag over them.
    pub tags: Vec<FeedbackTag>,
    /// The item's `commented_at` as you read it. When given, the tags are
    /// written only if the comment is still that one, so tags chosen for
    /// one comment are not put on the one a rater replaced it with.
    #[serde(default)]
    pub seen: Option<String>,
}

/// Reply of `queue_show`.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct ItemReply {
    /// The item with its call's full material; `None` for an id with no
    /// item (never one, or gone with its rating or call).
    pub item: Option<QueueDetail>,
}

/// Reply of `queue_resolve`, `queue_dismiss` and `queue_tag`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ClosedReply {
    /// The item as it now stands; `None` for an id with no item.
    pub item: Option<QueueItem>,
}

/// A glossary term.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TermInput {
    /// The term, or part of it.
    pub term: String,
}

/// Glossary entries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Glossary {
    /// Exact matches first.
    pub entries: Vec<GlossaryEntry>,
}

/// An operation failed for a reason the caller cannot act on beyond retrying.
pub type OpError = anyhow::Error;

impl Toolbox {
    /// The built-in pipeline on `input`.
    ///
    /// # Errors
    /// Only the call store failing to load history is swallowed (logged);
    /// pipeline failures are replies.
    pub async fn judge(&self, input: JudgeInput) -> Result<JudgeReply, OpError> {
        let db = self.db.check().await?;
        let Some(p) = db.pipeline() else {
            return Ok(JudgeReply::Unavailable {
                message: "the built-in pipeline needs a model on the server (ANTHROPIC_API_KEY, or a judge.toml); use begin_session and do the model work yourself".into(),
            });
        };
        check_question(&input.question)?;
        anyhow::ensure!(
            input.pins.len() <= MAX_PINS,
            "at most {MAX_PINS} pins are accepted"
        );
        for p in &input.pins {
            check_short(&p.span, "pin span")?;
            check_short(&p.name, "pin name")?;
        }
        let thread = input.thread.unwrap_or_default();
        let origin = self
            .transport
            .origin(Visibility::from_private(input.private));
        // Before a slot or the quota: a reply that may not be made runs nothing.
        let reply = match input.reply_to {
            None => None,
            Some(call) => match judge_bot::reply::admit(
                db.calls(),
                self.reply_depth,
                call,
                &origin,
                thread.as_str(),
            )
            .await
            {
                Ok(to) => Some(to),
                Err(NotAdmitted::Refused(refused)) => {
                    return Ok(JudgeReply::Error {
                        message: render::reply_refused(AGENT_LOCALE, refused),
                    });
                }
                Err(NotAdmitted::Store(e)) => return Err(anyhow::Error::from(*e)),
            },
        };
        // Owned: the run holds it past a request that goes away.
        let Ok(Ok(slot)) = tokio::time::timeout(
            ACQUIRE_WAIT,
            std::sync::Arc::clone(&self.permits).acquire_owned(),
        )
        .await
        else {
            return Ok(JudgeReply::Busy {
                message: catalog::messages(AGENT_LOCALE).busy.to_owned(),
            });
        };
        // Counted only once a slot is held: the quota is in pipeline runs, and
        // a `busy` reply is not one.
        if !self.allow_judge() {
            return Ok(JudgeReply::RateLimited {
                message: "this client's judge quota for the current window is used up; use a session, or wait".into(),
            });
        }
        let text = input
            .pins
            .iter()
            .fold(input.question, |t, pin| pin_card(&t, &pin.span, &pin.name));
        let q = Question {
            thread_id: thread.as_str().to_owned(),
            text,
        };
        let preceding = match reply {
            Some(to) => Preceding::Reply(to),
            None => Preceding::Thread(history(&db, &q.thread_id, &origin, self.history_len).await),
        };
        let ran = judge_bot::run::run(&p.deps, db.calls_arc(), &q, &origin, preceding, slot).await;
        tracing::info!(
            thread = %q.thread_id,
            elapsed_ms = ran.elapsed.as_millis(),
            usd = format_args!("{:.4}", ran.cost.usd()),
            worst_case = ran.cost.is_estimate(),
            llm_calls = ran.model_calls,
            outcome = %ran.outcome,
            private = origin.is_private(),
            "judge"
        );
        let judge_bot::run::Ran {
            result,
            context,
            call,
            ..
        } = ran;
        Ok(match result {
            Ok(v) => JudgeReply::Answer {
                answer: answer(&v, context.as_ref()),
                call,
                thread,
            },
            Err(e) => {
                if e.is_operator_failure() {
                    tracing::warn!(thread = %q.thread_id, error = format_args!("{e:#}"), "judge failed");
                }
                judge_error(&e)
            }
        })
    }

    /// Start a session: the extraction prompt comes back with the id.
    ///
    /// # Errors
    /// The store.
    pub async fn begin_session(&self, input: BeginInput) -> Result<Begun, OpError> {
        let db = self.db.check().await?;
        Ok(db
            .sessions()
            .begin(
                input.thread.unwrap_or_default(),
                input.question,
                Visibility::from_private(input.private),
                input.reply_to,
            )
            .await?)
    }

    /// The prompt for the session's current step.
    ///
    /// # Errors
    /// Unknown session, or closed.
    pub async fn session_prompt(&self, input: SessionInput) -> Result<Prompt, OpError> {
        let db = self.db.check().await?;
        Ok(db.sessions().prompt(input.session).await?)
    }

    /// Where a session is.
    ///
    /// # Errors
    /// Unknown session.
    pub async fn session_status(&self, input: SessionInput) -> Result<SessionStatus, OpError> {
        let db = self.db.check().await?;
        let s = db.sessions().load(input.session).await?;
        let (lookup_available, attempts, outcome) = match &s.stage {
            Stage::AwaitingExtraction { .. } => (true, Some(0), None),
            Stage::AwaitingVerdict {
                lookup_used,
                attempts,
                ..
            } => (!lookup_used, Some(*attempts), None),
            Stage::Closed(o) => (
                false,
                None,
                Some(
                    match o {
                        judge_bot::session::Outcome::Answered { .. } => "answered",
                        judge_bot::session::Outcome::OutOfScope { .. } => "out_of_scope",
                        judge_bot::session::Outcome::Failed { .. } => "failed",
                    }
                    .to_owned(),
                ),
            ),
        };
        Ok(SessionStatus {
            session: s.id,
            thread: s.question.thread_id,
            question: s.question.text,
            stage: s.stage.name().to_owned(),
            lookup_available,
            attempts,
            outcome,
        })
    }

    /// Hand in the extraction; get the synthesis prompt.
    ///
    /// # Errors
    /// Unknown session, wrong stage, or the store.
    pub async fn submit_extraction(
        &self,
        input: ExtractionInput,
    ) -> Result<ExtractionReply, OpError> {
        let db = self.db.check().await?;
        match db
            .sessions()
            .submit_extraction(input.session, input.extraction)
            .await
        {
            Ok(Extracted::Ready(prompt)) => Ok(ExtractionReply::Ready { prompt }),
            Ok(Extracted::OutOfScope { source }) => Ok(ExtractionReply::OutOfScope {
                source,
                message: catalog::messages(AGENT_LOCALE).out_of_scope.to_owned(),
            }),
            Err(SessionError::Pipeline(JudgeError::AmbiguousCards(spans))) => {
                Ok(ExtractionReply::Ambiguous {
                    spans: spans.iter().map(ambiguous_span).collect(),
                })
            }
            Err(SessionError::Pipeline(JudgeError::CardsNotFound(names))) => {
                Ok(ExtractionReply::NotFound {
                    names: names.into_iter().collect(),
                })
            }
            Err(e) => Err(e.into()),
        }
    }

    /// The session's one `lookup_rules` round.
    ///
    /// # Errors
    /// Unknown session, wrong stage, round already used, or the store.
    pub async fn lookup_rules(&self, input: LookupInput) -> Result<Rules, OpError> {
        let db = self.db.check().await?;
        Ok(Rules {
            rules: db
                .sessions()
                .lookup_rules(input.session, &input.ids)
                .await?,
        })
    }

    /// Hand in the verdict; it is validated against the session's material.
    ///
    /// # Errors
    /// Unknown session, wrong stage, or the store. A rejection is a reply.
    pub async fn submit_verdict(&self, input: VerdictInput) -> Result<VerdictReply, OpError> {
        let db = self.db.check().await?;
        match db
            .sessions()
            .submit_verdict(input.session, input.verdict)
            .await
        {
            Ok(v) => {
                // The verdict is accepted and saved whatever happens next:
                // a failed persist or reload is reported, not turned into an
                // error the agent would retry into `WrongStage`.
                let (call, persist_error) = if input.persist {
                    match db.sessions().persist(input.session).await {
                        Ok(id) => (Some(id), None),
                        Err(e) => (None, Some(format!("{e:#}"))),
                    }
                } else {
                    (None, None)
                };
                // The context is in the closed session; use it for citation labels.
                let ctx = match db.sessions().load(input.session).await {
                    Ok(s) => match s.stage {
                        Stage::Closed(judge_bot::session::Outcome::Answered { ctx, .. }) => {
                            Some(*ctx)
                        }
                        _ => None,
                    },
                    Err(e) => {
                        tracing::warn!(
                            error = format_args!("{e:#}"),
                            "accepted verdict; could not reload its context for labels"
                        );
                        None
                    }
                };
                Ok(VerdictReply::Accepted {
                    answer: answer(&v, ctx.as_ref()),
                    call,
                    persist_error,
                })
            }
            Err(SessionError::Rejected { rejection, retry }) => Ok(VerdictReply::Rejected {
                reason: rejection.to_string(),
                rejection,
                retry,
            }),
            Err(SessionError::Exhausted { rejection }) => Ok(VerdictReply::Exhausted {
                reason: rejection.to_string(),
                rejection,
            }),
            Err(e) => Err(e.into()),
        }
    }

    /// Store an accepted verdict as a call.
    ///
    /// # Errors
    /// Unknown session, not answered, or the store.
    pub async fn persist_session(&self, input: SessionInput) -> Result<Persisted, OpError> {
        let db = self.db.check().await?;
        Ok(Persisted {
            call: db.sessions().persist(input.session).await?,
        })
    }

    /// Resolve a card name the way the pipeline does. Never guesses.
    ///
    /// # Errors
    /// The store.
    pub async fn resolve_card(&self, input: NameInput) -> Result<Resolution, OpError> {
        let db = self.db.check().await?;
        check_short(&input.name, "name")?;
        Ok(db.resolver().resolve(input.name.trim()).await?)
    }

    /// A card with its rulings and notes.
    ///
    /// # Errors
    /// The store.
    pub async fn card_info(&self, input: CardInput) -> Result<CardInfo, OpError> {
        let db = self.db.check().await?;
        let (card, rulings, notes) = tokio::try_join!(
            db.library().card(input.card),
            db.library().rulings(input.card),
            db.library().notes(input.card)
        )?;
        Ok(CardInfo {
            card,
            rulings,
            notes,
        })
    }

    /// CR chunks by id.
    ///
    /// # Errors
    /// The store.
    pub async fn get_rules(&self, input: IdsInput) -> Result<Rules, OpError> {
        let db = self.db.check().await?;
        anyhow::ensure!(
            !input.ids.is_empty(),
            "get_rules needs at least one rule id"
        );
        anyhow::ensure!(
            input.ids.len() <= MAX_RULE_IDS,
            "get_rules takes at most {MAX_RULE_IDS} ids per call"
        );
        Ok(Rules {
            rules: db.retriever().lookup_rules(&input.ids).await?,
        })
    }

    /// Search the CR.
    ///
    /// # Errors
    /// The store.
    pub async fn search_rules(&self, input: SearchInput) -> Result<Rules, OpError> {
        let db = self.db.check().await?;
        let query = input.query.trim();
        anyhow::ensure!(!query.is_empty(), "query must not be empty");
        anyhow::ensure!(
            query.chars().count() <= MAX_QUERY_CHARS,
            "query must be at most {MAX_QUERY_CHARS} characters"
        );
        let limit = input.limit.unwrap_or(10).clamp(1, MAX_SEARCH);
        Ok(Rules {
            rules: db.library().search_rules(query, limit).await?,
        })
    }

    /// The source offer: where this instance's code is, at which commit,
    /// under which licence, and what its data is. The data is read from the
    /// database (cached for a minute); `freshness` is null when it does not
    /// answer, and the rest is served regardless.
    pub async fn about(&self) -> About {
        let freshness = self.db.freshness().await;
        self.offer().about(self.operator(), freshness, AGENT_LOCALE)
    }

    /// The operator's dashboard: every call counted, private ones included,
    /// by interface, outcome, rating, category, card, user and model, with
    /// the spend, the budget, the runs' cost and latency, the failed calls,
    /// the feedback queue and the data refreshes. The admin page reads the
    /// same report. An admin operation.
    ///
    /// # Errors
    /// A day that does not read, a range that is reversed or too long, a
    /// filter that is too long, or the store.
    pub async fn stats(&self, _admin: &Admin, input: StatsInput) -> Result<Usage, OpError> {
        let query = stats_query(&input)?;
        let db = self.db.check().await?;
        Ok(db.library().usage(&query).await?)
    }

    /// The newest failed calls with the question and what the model sent.
    /// An admin operation: the questions are the askers' text, private ones
    /// included, kept for troubleshooting (`failed_calls`).
    ///
    /// # Errors
    /// The store.
    pub async fn failures(
        &self,
        _admin: &Admin,
        input: FailuresInput,
    ) -> Result<Failures, OpError> {
        let db = self.db.check().await?;
        Ok(Failures {
            failures: db.library().failures(input.limit.unwrap_or(10)).await?,
        })
    }

    /// A page of every stored call, private ones included, newest first. An
    /// admin operation.
    ///
    /// # Errors
    /// A filter or cursor that does not read, or the store.
    pub async fn admin_calls(
        &self,
        _admin: &Admin,
        input: CallsInput,
    ) -> Result<CallsPage, OpError> {
        let db = self.db.check().await?;
        let (filter, after) = calls_filter(&input)?;
        Ok(db.library().admin_calls(&filter, after).await?)
    }

    /// Everything stored about one call: origin, question, answer,
    /// citations, ratings with their raters, runs with their charges. An
    /// admin operation.
    ///
    /// # Errors
    /// The store.
    pub async fn admin_call(&self, _admin: &Admin, input: CallInput) -> Result<CallReply, OpError> {
        let db = self.db.check().await?;
        Ok(CallReply {
            call: db.library().admin_call(input.call).await?,
        })
    }

    /// A page of the feedback queue: every rating given a comment, newest
    /// first, with the comment, its tags and enough of the call to
    /// recognise it. An admin operation.
    ///
    /// # Errors
    /// A cursor that does not read, or the store.
    pub async fn queue_list(
        &self,
        _admin: &Admin,
        input: QueueInput,
    ) -> Result<QueuePage, OpError> {
        let db = self.db.check().await?;
        let (filter, after) = queue_filter(&input)?;
        Ok(db.library().queue(filter, after).await?)
    }

    /// One feedback item with everything stored about its call: question,
    /// answer, citations, cards, models, retired state, every rating. An
    /// admin operation.
    ///
    /// # Errors
    /// The store.
    pub async fn queue_show(&self, _admin: &Admin, input: ItemInput) -> Result<ItemReply, OpError> {
        let db = self.db.check().await?;
        Ok(ItemReply {
            item: db.library().queue_item(input.item).await?,
        })
    }

    /// Resolve a feedback item: fixed, with a note and what fixed it. An
    /// admin operation.
    ///
    /// # Errors
    /// A blank or over-long note or "fixed by", or the store.
    pub async fn queue_resolve(
        &self,
        _admin: &Admin,
        input: CloseInput,
    ) -> Result<ClosedReply, OpError> {
        self.close_item(Closing::Resolved, input).await
    }

    /// Dismiss a feedback item: nothing to fix, with a note. An admin
    /// operation.
    ///
    /// # Errors
    /// A blank or over-long note or "fixed by", or the store.
    pub async fn queue_dismiss(
        &self,
        _admin: &Admin,
        input: CloseInput,
    ) -> Result<ClosedReply, OpError> {
        self.close_item(Closing::Dismissed, input).await
    }

    /// File a feedback item's comment under tags of the operator's
    /// choosing. An admin operation.
    ///
    /// # Errors
    /// No tag given; an item whose rating has no comment; a comment the
    /// rater has replaced since `seen`; or the store.
    pub async fn queue_tag(&self, _admin: &Admin, input: TagInput) -> Result<ClosedReply, OpError> {
        let tags = tags_input(&input)?;
        let db = self.db.check().await?;
        let seen = input
            .seen
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let item = match db.library().tag_item(input.item, &tags, seen).await? {
            Retag::Tagged(item) => Some(*item),
            Retag::Missing => None,
            Retag::NoComment => {
                return Err(anyhow::anyhow!(
                    "the item's rating has no comment to tag: nothing was tagged"
                ));
            }
            Retag::Replaced => {
                return Err(anyhow::anyhow!(
                    "the rater has replaced the comment since `seen`: nothing was tagged; read the item again"
                ));
            }
        };
        Ok(ClosedReply { item })
    }

    async fn close_item(
        &self,
        closing: Closing,
        input: CloseInput,
    ) -> Result<ClosedReply, OpError> {
        let close = close_input(closing, &input)?;
        let db = self.db.check().await?;
        Ok(ClosedReply {
            item: db.library().close_item(input.item, &close).await?,
        })
    }

    /// Glossary lookup.
    ///
    /// # Errors
    /// The store.
    pub async fn glossary(&self, input: TermInput) -> Result<Glossary, OpError> {
        let db = self.db.check().await?;
        check_short(&input.term, "term")?;
        Ok(Glossary {
            entries: db.library().glossary(&input.term).await?,
        })
    }
}

/// The thread's history `origin` may read; logged and empty when the store
/// fails.
async fn history(
    db: &Checked<'_>,
    thread: &str,
    origin: &Origin,
    len: usize,
) -> Vec<judge_core::Qa> {
    let Some(scope) = origin.history_scope() else {
        return vec![];
    };
    match db.calls().history(thread, len, scope).await {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(
                error = format_args!("{e:#}"),
                "thread history unavailable; judging without it"
            );
            vec![]
        }
    }
}

/// The operator's report `input` names.
///
/// # Errors
/// A day that is not `YYYY-MM-DD`, `days` out of range, or a filter that is
/// too long. A reversed or too long range is the report's own error.
pub fn stats_query(input: &StatsInput) -> Result<OperatorQuery, OpError> {
    let blank = |v: &Option<String>| {
        v.as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let day = |v: &Option<String>, what: &str| {
        blank(v)
            .map(|d| {
                Date::parse(&d)
                    .ok_or_else(|| anyhow::anyhow!("{what} must be a day written YYYY-MM-DD"))
            })
            .transpose()
    };
    let text = |v: &Option<String>, what: &str| {
        blank(v)
            .map(|t| {
                FilterText::parse(&t).ok_or_else(|| {
                    anyhow::anyhow!(
                        "{what} must be at most {} characters",
                        judge_bot::admin::MAX_FILTER_CHARS
                    )
                })
            })
            .transpose()
    };
    if let Some(d) = input.days {
        anyhow::ensure!(
            (1..=stats::MAX_DAYS).contains(&d),
            "days must be 1 to {}",
            stats::MAX_DAYS
        );
    }
    Ok(OperatorQuery {
        span: Span {
            from: day(&input.from, "from")?,
            to: day(&input.to, "to")?,
            days: input.days,
        },
        asked: input.interface,
        asker: text(&input.asker, "asker")?,
        model: text(&input.model, "model")?,
    })
}

/// The filter and cursor `input` names; a blank field is no filter.
///
/// # Errors
/// A cursor `admin_calls` did not write, or a filter that is too long.
pub fn calls_filter(input: &CallsInput) -> Result<(CallFilter, Option<Cursor>), OpError> {
    let blank = |v: &Option<String>| {
        v.as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let after = blank(&input.cursor)
        .map(|c| {
            c.parse::<Cursor>()
                .map_err(|()| anyhow::anyhow!("cursor must be the `next` of an earlier page"))
        })
        .transpose()?;
    let text = |v: &Option<String>, what: &str| {
        blank(v)
            .map(|t| {
                FilterText::parse(&t).ok_or_else(|| {
                    anyhow::anyhow!(
                        "{what} must be at most {} characters",
                        judge_bot::admin::MAX_FILTER_CHARS
                    )
                })
            })
            .transpose()
    };
    let search = blank(&input.q)
        .map(|t| {
            Search::parse(&t).ok_or_else(|| {
                anyhow::anyhow!(
                    "q must be at most {} characters",
                    judge_bot::feed::MAX_SEARCH_CHARS
                )
            })
        })
        .transpose()?;
    Ok((
        CallFilter {
            asked: input.interface,
            asker: text(&input.asker, "asker")?,
            model: text(&input.model, "model")?,
            private: input.private,
            search,
        },
        after,
    ))
}

/// The queue filter and cursor `input` names.
///
/// # Errors
/// A cursor `queue_list` did not write.
pub fn queue_filter(input: &QueueInput) -> Result<(QueueFilter, Option<Cursor>), OpError> {
    let after = input
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(|c| {
            c.parse::<Cursor>()
                .map_err(|()| anyhow::anyhow!("cursor must be the `next` of an earlier page"))
        })
        .transpose()?;
    Ok((
        QueueFilter {
            status: input.status,
            tag: input.tag,
            unwanted: input.unwanted,
            asked: input.interface,
            rater: input.rater,
        },
        after,
    ))
}

/// The tags `input` names, each once.
///
/// # Errors
/// No tag at all: a comment is tagged with at least one.
pub fn tags_input(input: &TagInput) -> Result<Tags, OpError> {
    Tags::new(input.tags.iter().copied())
        .ok_or_else(|| anyhow::anyhow!("tags must name at least one tag"))
}

/// The closing `input` asks for, its note and "fixed by" checked.
///
/// # Errors
/// A blank or over-long note, or an over-long "fixed by".
pub fn close_input(closing: Closing, input: &CloseInput) -> Result<Close, OpError> {
    let note = QueueNote::try_new(input.note.clone()).map_err(|_| {
        anyhow::anyhow!(
            "note must be 1 to {} characters of text, without control characters",
            judge_core::feedback::QUEUE_NOTE_MAX_CHARS
        )
    })?;
    let fixed_by = input
        .fixed_by
        .as_deref()
        .map_or(Ok(None), FixedBy::optional)
        .map_err(|e| anyhow::anyhow!("fixed_by must be {e}"))?;
    Ok(Close {
        closing,
        note,
        fixed_by,
    })
}

fn check_question(q: &str) -> Result<(), OpError> {
    anyhow::ensure!(!q.trim().is_empty(), "question must not be empty");
    anyhow::ensure!(
        q.chars().count() <= judge_bot::session::MAX_QUESTION_CHARS,
        "question must be at most {} characters",
        judge_bot::session::MAX_QUESTION_CHARS
    );
    Ok(())
}

/// A name-sized input: non-empty and at most [`MAX_NAME_CHARS`].
fn check_short(s: &str, what: &str) -> Result<(), OpError> {
    anyhow::ensure!(!s.trim().is_empty(), "{what} must not be empty");
    anyhow::ensure!(
        s.chars().count() <= MAX_NAME_CHARS,
        "{what} must be at most {MAX_NAME_CHARS} characters"
    );
    Ok(())
}

fn ambiguous_span(a: &Ambiguous) -> AmbiguousSpan {
    AmbiguousSpan {
        query: a.query.clone(),
        choices: a
            .candidates
            .iter()
            .map(|c| c.name.clone())
            .take(MAX_CHOICES)
            .collect(),
        truncated: a.candidates.len() > MAX_CHOICES,
    }
}

/// Shape a failed `judge()`. Exhaustive over `JudgeError`.
fn judge_error(e: &JudgeError) -> JudgeReply {
    match e {
        JudgeError::AmbiguousCards(spans) => JudgeReply::Ambiguous {
            spans: spans.iter().map(ambiguous_span).collect(),
        },
        JudgeError::CardsNotFound(names) => JudgeReply::NotFound {
            names: names.iter().cloned().collect(),
        },
        JudgeError::OutOfScope(_) => JudgeReply::OutOfScope {
            message: catalog::messages(AGENT_LOCALE).out_of_scope.to_owned(),
        },
        JudgeError::BadCitation(_)
        | JudgeError::MalformedCitation(_)
        | JudgeError::EmptyVerdict(_)
        | JudgeError::UncitedRules(_)
        | JudgeError::ToolMisuse(_)
        | JudgeError::LlmRefused
        | JudgeError::Upstream(_) => JudgeReply::Error {
            message: render::error(AGENT_LOCALE, e),
        },
    }
}

/// Shape a validated verdict; `ctx` supplies card names for labels.
#[must_use]
pub fn answer(v: &Verdict<Validated>, ctx: Option<&Context>) -> Answer {
    Answer {
        answer: v.answer().to_owned(),
        confidence: v.confidence(),
        source: v.source(),
        cr_version: v.cr_version().as_ref().to_owned(),
        category: v.category().id().to_owned(),
        citations: v
            .citations()
            .iter()
            .map(|c| citation_view(c, ctx))
            .collect(),
        cards: v.cards().to_vec(),
        note: render::unreleased_note(AGENT_LOCALE, v.cards()),
        reply_to: v.in_reply_to().map(|r| r.to),
    }
}

fn citation_view(c: &Citation, ctx: Option<&Context>) -> CitationView {
    let card_name = |id| ctx.and_then(|x| x.card(id)).map(|card| card.name.clone());
    let (label, url) = match c {
        Citation::Rule { id, .. } => (id.to_string(), Some(render::rule_url(id))),
        Citation::ScryfallRuling { card, ruling, .. } => {
            let date = ctx
                .and_then(|x| x.ruling(*card, ruling))
                .map_or_default(|r| format!(" ({})", r.published_at));
            let label = match card_name(*card) {
                Some(name) => format!("Ruling{date} — {name}"),
                None => format!("Ruling{date} — card {card}"),
            };
            (label, Some(render::scryfall_url(*card)))
        }
        Citation::OracleText { card, face, .. } => {
            let label = match card_name(*card) {
                Some(name) => format!("Oracle text — {name} (face {face})"),
                None => format!("Oracle text — card {card} (face {face})"),
            };
            (label, Some(render::scryfall_url(*card)))
        }
        Citation::Legality { card, .. } => {
            let label = match card_name(*card) {
                Some(name) => format!("Format legality — {name}"),
                None => format!("Format legality — card {card}"),
            };
            (label, Some(render::scryfall_url(*card)))
        }
        Citation::PriorCall { id, .. } => (format!("Prior call {id}"), None),
    };
    CitationView {
        label,
        url,
        citation: c.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use judge_core::{Category, RuleId};
    use nonempty::NonEmpty;

    fn answer_fixture() -> anyhow::Result<Answer> {
        Ok(Answer {
            answer: "No.".into(),
            confidence: Confidence::High,
            source: Source::Cr,
            cr_version: "20260819".into(),
            category: Category::Combat.id().to_owned(),
            citations: vec![CitationView {
                label: "702.15b".into(),
                url: Some("https://example".into()),
                citation: Citation::Rule {
                    id: RuleId::try_new("702.15b".to_owned()).map_err(anyhow::Error::from)?,
                    quote: judge_core::Quote::try_new("q")?,
                },
            }],
            cards: vec![CardRef {
                id: CardId::new(uuid::Uuid::from_u128(7)),
                name: "Dark Confidant".into(),
                status: judge_core::CardStatus::Released,
            }],
            note: None,
            reply_to: None,
        })
    }

    fn prompt_fixture() -> SynthesisPrompt {
        SynthesisPrompt {
            system: "s".into(),
            material: "m".into(),
            question: "q".into(),
            schema: serde_json::json!({"type": "object"}),
            lookup_available: true,
        }
    }

    fn roundtrip<T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug>(
        v: &T,
    ) -> anyhow::Result<()> {
        let j = serde_json::to_value(v)?;
        let back: T = serde_json::from_value(j.clone())?;
        anyhow::ensure!(&back == v, "round trip changed {v:?} into {back:?} via {j}");
        Ok(())
    }

    /// The `flatten`-inside-a-tagged-enum replies: `kind` must coexist with
    /// the flattened fields both ways.
    #[test]
    fn flattened_replies_round_trip_with_their_kind() -> anyhow::Result<()> {
        let thread = AgentThread::new();
        let j = JudgeReply::Answer {
            answer: answer_fixture()?,
            call: None,
            thread: thread.clone(),
        };
        roundtrip(&j)?;
        assert_eq!(
            serde_json::to_value(&j)?.get("kind"),
            Some(&serde_json::json!("answer"))
        );
        let v = VerdictReply::Accepted {
            answer: answer_fixture()?,
            call: None,
            persist_error: Some("db".into()),
        };
        roundtrip(&v)?;
        let v = VerdictReply::Rejected {
            reason: "bad".into(),
            rejection: Rejection::Empty(judge_core::EmptyVerdict::NoCitations),
            retry: prompt_fixture(),
        };
        roundtrip(&v)?;
        let e = ExtractionReply::Ready {
            prompt: prompt_fixture(),
        };
        roundtrip(&e)?;
        let ej = serde_json::to_value(&e)?;
        assert_eq!(ej.get("kind"), Some(&serde_json::json!("ready")));
        assert_eq!(ej.get("lookup_available"), Some(&serde_json::json!(true)));
        Ok(())
    }

    #[test]
    fn ambiguous_spans_are_cut_at_max_choices() {
        let cards: Vec<Card> = (0..(MAX_CHOICES + 3))
            .map(|i| Card {
                id: CardId::new(uuid::Uuid::from_u128(u128::try_from(i + 1).unwrap_or(1))),
                name: format!("Card {i}"),
                layout: judge_core::Layout::Normal,
                faces: NonEmpty::singleton(judge_core::Face {
                    name: format!("Card {i}"),
                    oracle_text: String::new(),
                    mana_cost: String::new(),
                    stats: None,
                    color_indicator: judge_core::Colors::default(),
                    type_line: String::new(),
                }),
                color_identity: None,
                release: judge_core::Release::Released,
            })
            .collect();
        let Some(candidates) = NonEmpty::from_vec(cards) else {
            return;
        };
        let span = ambiguous_span(&Ambiguous {
            query: "card".into(),
            candidates,
        });
        assert_eq!(span.choices.len(), MAX_CHOICES);
        assert!(span.truncated);
    }

    #[test]
    fn citation_labels_work_with_and_without_a_context() -> anyhow::Result<()> {
        let card = CardId::new(uuid::Uuid::from_u128(7));
        let c = Citation::OracleText {
            card,
            face: 0,
            quote: judge_core::Quote::try_new("x")?,
        };
        assert!(
            citation_view(&c, None)
                .label
                .contains("card 00000000-0000-0000-0000-000000000007")
        );
        let ctx = Context {
            cards: vec![Card {
                id: card,
                name: "Blood Moon".into(),
                layout: judge_core::Layout::Normal,
                faces: NonEmpty::singleton(judge_core::Face {
                    name: "Blood Moon".into(),
                    oracle_text: "Nonbasic lands are Mountains.".into(),
                    mana_cost: "{2}{R}".into(),
                    stats: None,
                    color_indicator: judge_core::Colors::default(),
                    type_line: "Enchantment".into(),
                }),
                color_identity: None,
                release: judge_core::Release::Released,
            }],
            ..Context::default()
        };
        assert_eq!(
            citation_view(&c, Some(&ctx)).label,
            "Oracle text — Blood Moon (face 0)"
        );
        let r = Citation::Rule {
            id: RuleId::try_new("702.15b".to_owned()).map_err(anyhow::Error::from)?,
            quote: judge_core::Quote::try_new("x")?,
        };
        assert_eq!(citation_view(&r, None).label, "702.15b");
        Ok(())
    }

    #[test]
    fn a_calls_filter_reads_blank_as_none_and_refuses_the_rest() -> anyhow::Result<()> {
        let (f, after) = calls_filter(&CallsInput {
            cursor: Some(" ".into()),
            asker: Some(" alice ".into()),
            private: Some(true),
            ..CallsInput::default()
        })?;
        assert!(after.is_none());
        assert_eq!(f.asker.as_ref().map(FilterText::as_str), Some("alice"));
        assert_eq!(f.private, Some(true));
        for bad in [
            CallsInput {
                cursor: Some("nope".into()),
                ..CallsInput::default()
            },
            CallsInput {
                model: Some("m".repeat(judge_bot::admin::MAX_FILTER_CHARS + 1)),
                ..CallsInput::default()
            },
            CallsInput {
                q: Some("q".repeat(judge_bot::feed::MAX_SEARCH_CHARS + 1)),
                ..CallsInput::default()
            },
        ] {
            assert!(calls_filter(&bad).is_err(), "{bad:?}");
        }
        Ok(())
    }

    #[test]
    fn closing_an_item_takes_a_bounded_note() -> Result<(), OpError> {
        let input = |note: &str, fixed_by: Option<&str>| CloseInput {
            item: Uuid::nil(),
            note: note.to_owned(),
            fixed_by: fixed_by.map(str::to_owned),
        };
        let close = close_input(Closing::Resolved, &input(" added a note ", Some("  ")))?;
        assert_eq!(AsRef::<str>::as_ref(&close.note), "added a note");
        assert_eq!(close.fixed_by, None, "a blank fix is none");
        for bad in [
            input("   ", None),
            input(
                &"n".repeat(judge_core::feedback::QUEUE_NOTE_MAX_CHARS + 1),
                None,
            ),
            input(
                "ok",
                Some(&"f".repeat(judge_core::feedback::FIXED_BY_MAX_CHARS + 1)),
            ),
            input("a\u{0}b", None),
            input("ok", Some("a\u{0}b")),
        ] {
            assert!(close_input(Closing::Dismissed, &bad).is_err(), "{bad:?}");
        }
        let (filter, after) = queue_filter(&QueueInput {
            cursor: Some(" ".into()),
            status: Some(QueueStatus::Open),
            ..QueueInput::default()
        })?;
        assert_eq!((filter.status, after), (Some(QueueStatus::Open), None));
        assert!(
            queue_filter(&QueueInput {
                cursor: Some("nope".into()),
                ..QueueInput::default()
            })
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn short_inputs_are_bounded() {
        assert!(check_short("Blood Moon", "name").is_ok());
        assert!(check_short("  ", "name").is_err());
        assert!(check_short(&"x".repeat(MAX_NAME_CHARS + 1), "name").is_err());
    }
}
