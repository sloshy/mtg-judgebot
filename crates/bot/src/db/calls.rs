//! [`PgCallStore`]: pipeline step 6 — persist validated verdicts and ratings.

use std::{fmt, sync::Arc};

use async_trait::async_trait;
use judge_core::{
    CallId, CallStore, Chain, Citation, Commented, Context, Earlier, FailedCall, FailedCallId,
    Forgotten, HistoryScope, InputKind, JudgeError, Left, Origin, Qa, Question, Rated, RatedNew,
    Rater, RaterId, Rating, RunRecord, Score, Tally, Turn, Validated, Verdict, oracle_fingerprint,
};
use nonempty::NonEmpty;
use pgvector::Vector;
use sqlx::PgPool;
use uuid::Uuid;

use super::{CALLS_REWRITE_LOCK, Vectors, bad_row, bad_row_from, cards, upstream};
use crate::{
    feedback::{self, IpDays},
    session::{PersistCall, SessionId},
    tagging::Tagger,
};

/// A stored rating's score and comment.
fn earlier(score: i16, comment: Option<String>) -> Result<Earlier, JudgeError> {
    let score = Score::stored(score).ok_or_else(|| bad_row(format!("ratings.score {score}")))?;
    Ok(Earlier { score, comment })
}

/// Calls + ratings. Only `Verdict<Validated>` can be persisted (invariant I3).
#[derive(Clone)]
pub struct PgCallStore {
    pool: PgPool,
    vectors: Option<Arc<Vectors>>,
    /// How long a web rating keeps its address (`FEEDBACK_IP_DAYS`): every
    /// rating written sweeps the older ones.
    ip_days: IpDays,
    /// What tags a comment once it is written (`JUDGE_FEEDBACK_TAGGING`).
    /// With one, a new comment is stored pending and queued for it; without,
    /// a comment is stored untagged and nothing waits for a model.
    tagger: Option<Arc<Tagger>>,
}

impl fmt::Debug for PgCallStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgCallStore")
            .field("vectors", &self.vectors.as_ref().map(|v| v.space()))
            .finish_non_exhaustive()
    }
}

impl PgCallStore {
    /// A store that leaves `calls.embedding` NULL (no embedder), sweeping
    /// web raters' addresses after the environment's `FEEDBACK_IP_DAYS`.
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            vectors: None,
            ip_days: IpDays::from_env(),
            tagger: None,
        }
    }

    /// The same store, with every comment it writes tagged by `tagger`: the
    /// one write is where a comment is queued, so no interface that takes
    /// ratings can leave one out.
    #[must_use]
    pub fn with_tagger(mut self, tagger: Arc<Tagger>) -> Self {
        self.tagger = Some(tagger);
        self
    }

    /// Queue the comment `user_id` now has on `call` for tagging, after
    /// the write that stored it pending has committed.
    fn tag_soon(&self, call: CallId, user_id: String) {
        if let Some(tagger) = &self.tagger {
            tagger.tag_soon(call, user_id);
        }
    }

    /// The same store, sweeping web raters' addresses after `days`.
    #[must_use]
    pub const fn with_ip_days(mut self, days: IpDays) -> Self {
        self.ip_days = days;
        self
    }

    /// The rater's rating of `call`, read in `tx` and locked there, so
    /// what the transaction then decides about its comment stays true
    /// until it commits.
    async fn earlier_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        call: CallId,
        rater: RaterId,
    ) -> Result<Option<Earlier>, JudgeError> {
        let Some(row) = sqlx::query!(
            "SELECT score, comment FROM ratings WHERE call_id = $1 AND user_id = $2 FOR UPDATE",
            call.into_inner(),
            rater.stored(),
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(upstream("read a rating"))?
        else {
            return Ok(None);
        };
        earlier(row.score, row.comment).map(Some)
    }

    /// The feedback-queue item of a rating whose comment is now `comment`,
    /// in `tx`, after the rating row was written (the lock order
    /// `forget_user` takes them in; the sweep skips rows it cannot lock).
    /// A comment that `changed` is new work: its item is opened, or
    /// reopened with the operator's earlier note kept for reference. The
    /// same words sent again reopen nothing, whatever the verdict beside
    /// them, so an item the operator dismissed stays dismissed (and its
    /// comment off the public pages). No comment: nothing left to read, but
    /// the operator's own writing on an item is never deleted by a rater.
    async fn queue_item(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        call: CallId,
        user_id: &str,
        comment: Option<&str>,
        changed: bool,
    ) -> Result<(), JudgeError> {
        match (comment, changed) {
            (Some(_), true) => sqlx::query!(
                r#"
                INSERT INTO feedback_queue (call_id, user_id) VALUES ($1, $2)
                ON CONFLICT (call_id, user_id)
                DO UPDATE SET status = 'open', resolved_at = NULL, opened_at = now()
                "#,
                call.into_inner(),
                user_id,
            )
            .execute(&mut **tx)
            .await
            .map_err(upstream("open a queue item")),
            (Some(_), false) => sqlx::query!(
                r#"
                INSERT INTO feedback_queue (call_id, user_id) VALUES ($1, $2)
                ON CONFLICT (call_id, user_id) DO NOTHING
                "#,
                call.into_inner(),
                user_id,
            )
            .execute(&mut **tx)
            .await
            .map_err(upstream("keep a queue item")),
            (None, _) => sqlx::query!(
                r#"
                DELETE FROM feedback_queue
                WHERE call_id = $1 AND user_id = $2 AND note IS NULL AND fixed_by IS NULL
                "#,
                call.into_inner(),
                user_id,
            )
            .execute(&mut **tx)
            .await
            .map_err(upstream("drop a queue item")),
        }
        .map(|_| ())
    }

    /// [`CallStore::rate`] (`replace`) or [`CallStore::rate_if_new`]: the
    /// one write, in one transaction with its queue item and the sweep.
    async fn write(
        &self,
        call: CallId,
        rater: &Rater,
        rating: &Rating,
        replace: bool,
    ) -> Result<RatedNew, JudgeError> {
        let id = rater.id();
        let user_id = id.stored();
        let (name, ip, user_agent) = match rater {
            Rater::Discord { .. } => (None, None, None),
            Rater::Web {
                name,
                ip,
                user_agent,
                ..
            } => (
                name.as_ref().map(|n| AsRef::<str>::as_ref(n).to_owned()),
                ip.map(|i| i.to_string()),
                user_agent.as_ref().map(|u| u.as_str().to_owned()),
            ),
        };
        let comment = rating.comment.as_ref().map(AsRef::<str>::as_ref);
        let mut tx = self.pool.begin().await.map_err(upstream("begin rating"))?;
        // The rating as it stands, locked: whether the comment changes is
        // decided against it.
        let before = self.earlier_in(&mut tx, call, id).await?;
        if let (false, Some(taken)) = (replace, &before) {
            return Ok(RatedNew::Taken(taken.clone()));
        }
        let changed = before.as_ref().and_then(|e| e.comment.as_deref()) != comment;
        // A comment waits for its tags only where something will tag it.
        let pending = self.tagger.is_some() && comment.is_some();
        // No row when the call is gone (the retention deleted it) or is a
        // reply, which is never rated; a call deleted between the check and
        // the insert fails the foreign key. Every field is written, so a
        // replaced rating keeps nothing of the name or address it replaces.
        // Of the comment's tags and time it keeps what belongs to the same
        // words: sent again unchanged they stay as they were, and any other
        // comment starts untagged. A rating with no comment keeps none (a
        // rating from before 3.0 could hold a tag with no words). When the
        // comment was last sent to the tagging model (`tag_tried_at`) is
        // kept through every rewrite: it is what spaces the sends out.
        let written = if replace {
            sqlx::query!(
                r#"
                INSERT INTO ratings (call_id, user_id, score, is_judge, rater_kind, comment,
                                     commented_at, tag_pending, web_name, ip, user_agent)
                SELECT $1, $2, $3, $4, $5, $6, CASE WHEN $6::text IS NOT NULL THEN now() END,
                       $10, $7, $8::text::inet, $9
                WHERE EXISTS (SELECT 1 FROM calls WHERE id = $1 AND reply_to IS NULL)
                ON CONFLICT (call_id, user_id)
                DO UPDATE SET score = EXCLUDED.score, is_judge = EXCLUDED.is_judge,
                              rater_kind = EXCLUDED.rater_kind, comment = EXCLUDED.comment,
                              commented_at = CASE
                                  WHEN EXCLUDED.comment IS NULL
                                    OR ratings.comment IS DISTINCT FROM EXCLUDED.comment
                                  THEN EXCLUDED.commented_at ELSE ratings.commented_at END,
                              tags = CASE
                                  WHEN EXCLUDED.comment IS NULL
                                    OR ratings.comment IS DISTINCT FROM EXCLUDED.comment
                                  THEN NULL ELSE ratings.tags END,
                              tagged_by = CASE
                                  WHEN EXCLUDED.comment IS NULL
                                    OR ratings.comment IS DISTINCT FROM EXCLUDED.comment
                                  THEN NULL ELSE ratings.tagged_by END,
                              tagged_at = CASE
                                  WHEN EXCLUDED.comment IS NULL
                                    OR ratings.comment IS DISTINCT FROM EXCLUDED.comment
                                  THEN NULL ELSE ratings.tagged_at END,
                              tag_pending = CASE
                                  WHEN EXCLUDED.comment IS NULL
                                    OR ratings.comment IS DISTINCT FROM EXCLUDED.comment
                                  THEN EXCLUDED.tag_pending ELSE ratings.tag_pending END,
                              tag_attempts = CASE
                                  WHEN EXCLUDED.comment IS NULL
                                    OR ratings.comment IS DISTINCT FROM EXCLUDED.comment
                                  THEN 0 ELSE ratings.tag_attempts END,
                              web_name = EXCLUDED.web_name, ip = EXCLUDED.ip,
                              user_agent = EXCLUDED.user_agent, ts = now()
                "#,
                call.into_inner(),
                user_id,
                rating.score.as_stored(),
                rater.is_judge(),
                id.kind().id(),
                comment,
                name,
                ip,
                user_agent,
                pending,
            )
            .execute(&mut *tx)
            .await
        } else {
            // Only a first rating: a rater's earlier one stays, and is read
            // back below to say so.
            sqlx::query!(
                r#"
                INSERT INTO ratings (call_id, user_id, score, is_judge, rater_kind, comment,
                                     commented_at, tag_pending, web_name, ip, user_agent)
                SELECT $1, $2, $3, $4, $5, $6, CASE WHEN $6::text IS NOT NULL THEN now() END,
                       $10, $7, $8::text::inet, $9
                WHERE EXISTS (SELECT 1 FROM calls WHERE id = $1 AND reply_to IS NULL)
                ON CONFLICT (call_id, user_id) DO NOTHING
                "#,
                call.into_inner(),
                user_id,
                rating.score.as_stored(),
                rater.is_judge(),
                id.kind().id(),
                comment,
                name,
                ip,
                user_agent,
                pending,
            )
            .execute(&mut *tx)
            .await
        };
        match written {
            Ok(done) if done.rows_affected() == 0 => {
                // No row: the call is gone or is a reply, or (insert-only)
                // the rater already has a rating on it.
                let earlier = self.earlier_in(&mut tx, call, id).await?;
                return Ok(earlier.map_or(RatedNew::CallGone, RatedNew::Taken));
            }
            Ok(_) => {}
            Err(sqlx::Error::Database(e)) if e.is_foreign_key_violation() => {
                return Ok(RatedNew::CallGone);
            }
            Err(e) => return Err(upstream("write rating")(e)),
        }
        Self::queue_item(&mut tx, call, &user_id, comment, changed).await?;
        feedback::sweep(&mut *tx, self.ip_days)
            .await
            .map_err(upstream("sweep raters' addresses"))?;
        tx.commit().await.map_err(upstream("commit rating"))?;
        if pending && changed {
            self.tag_soon(call, user_id);
        }
        Ok(RatedNew::Recorded)
    }

    /// [`CallStore::comment`]: the comment alone, on the rating as it
    /// stands, in one transaction with its queue item.
    async fn write_comment(
        &self,
        call: CallId,
        rater: &Rater,
        score: Score,
        comment: Option<&judge_core::FeedbackText>,
        replace: bool,
    ) -> Result<Commented, JudgeError> {
        let id = rater.id();
        let user_id = id.stored();
        let comment = comment.map(AsRef::<str>::as_ref);
        let name = match rater {
            Rater::Discord { .. } => None,
            Rater::Web { name, .. } => name.as_ref().map(|n| AsRef::<str>::as_ref(n).to_owned()),
        };
        let mut tx = self.pool.begin().await.map_err(upstream("begin comment"))?;
        let before = match self.earlier_in(&mut tx, call, id).await? {
            Some(e) if e.score == score => e,
            other => return Ok(Commented::Refused(other)),
        };
        let done = match (before.comment.as_deref(), comment) {
            (None, None) => return Ok(Commented::Unchanged),
            // The same words again: their tags and time stay. Confirmed,
            // the name they are signed with is the request's (a web rater
            // may sign again under another); unconfirmed, nothing is written.
            (Some(old), Some(new)) if old == new => {
                if replace && matches!(rater, Rater::Web { .. }) {
                    sqlx::query!(
                        "UPDATE ratings SET web_name = $3 WHERE call_id = $1 AND user_id = $2",
                        call.into_inner(),
                        user_id,
                        name,
                    )
                    .execute(&mut *tx)
                    .await
                    .map_err(upstream("sign a comment"))?;
                    tx.commit().await.map_err(upstream("commit comment"))?;
                }
                return Ok(Commented::Set);
            }
            // Other words are on it, and nobody confirmed replacing them.
            (Some(_), _) if !replace => return Ok(Commented::Refused(Some(before))),
            (_, Some(_)) => Commented::Set,
            (Some(_), None) => Commented::Removed,
        };
        let pending = self.tagger.is_some() && comment.is_some();
        // Only the comment, with the time and tags that go with it, and the
        // name a web rater signs it with (none given, none kept): the score,
        // `ts` and `is_judge` are the verdict's, which this is not.
        sqlx::query!(
            r#"
            UPDATE ratings
            SET comment = $3, commented_at = CASE WHEN $3::text IS NOT NULL THEN now() END,
                tags = NULL, tagged_by = NULL, tagged_at = NULL,
                tag_pending = $5, tag_attempts = 0,
                web_name = $4
            WHERE call_id = $1 AND user_id = $2
            "#,
            call.into_inner(),
            user_id,
            comment,
            name,
            pending,
        )
        .execute(&mut *tx)
        .await
        .map_err(upstream("write a comment"))?;
        Self::queue_item(&mut tx, call, &user_id, comment, true).await?;
        tx.commit().await.map_err(upstream("commit comment"))?;
        if pending {
            self.tag_soon(call, user_id);
        }
        Ok(done)
    }

    /// Embed each persisted public question so later calls can be found by
    /// similarity (a private call is never a prior-call example, so it is
    /// not embedded), subject to the space check in [`Vectors`]: a call is
    /// stored without a vector rather than with one of another space
    /// (`ingest embed` fills it in later).
    #[must_use]
    pub fn with_vectors(mut self, vectors: Arc<Vectors>) -> Self {
        self.vectors = Some(vectors);
        self
    }

    async fn embed(&self, text: &str, tally: &Tally) -> Option<Vector> {
        self.vectors
            .as_ref()?
            .embed(text, InputKind::Document, tally)
            .await
    }
}

/// Characters kept of a failed call's question, of each attempt's answer and
/// of the error text, and how long and how many rows `failed_calls` holds.
const FAILED_QUESTION_CHARS: usize = 2_000;
const FAILED_ATTEMPT_CHARS: usize = 8_000;
const FAILED_ERROR_CHARS: usize = 4_000;
const FAILED_KEEP_DAYS: i32 = 30;
const FAILED_KEEP_ROWS: i64 = 500;

/// USD as whole micro-dollars (the spend ledger's unit), rounded, never negative.
fn micro_usd(usd: f64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "rounded and clamped first; a run's cost is far below i64::MAX micro-dollars"
    )]
    let micro = (usd * 1_000_000.0).round().clamp(0.0, 9.0e15) as i64;
    micro
}

/// `s` cut to `max` characters, marked when cut.
fn cut(s: &str, max: usize) -> String {
    // Postgres `text` cannot hold a NUL, and a model's text may.
    let mut out: String = s.chars().filter(|&c| c != '\0').take(max).collect();
    if s.chars().filter(|&c| c != '\0').count() > max {
        out.push('…');
    }
    out
}

/// The serde name of a unit-variant enum (`Source::Cr` → `cr`).
fn enum_id<T: serde::Serialize>(v: &T) -> Result<String, JudgeError> {
    match serde_json::to_value(v).map_err(|e| bad_row_from(e, "serialize enum"))? {
        serde_json::Value::String(s) => Ok(s),
        other => Err(bad_row(format!(
            "enum did not serialize to a string: {other}"
        ))),
    }
}

impl PgCallStore {
    /// The `INSERT` behind both [`CallStore::persist`] and
    /// [`PersistCall::persist_call`]. With a `session`, the row is keyed by it
    /// and a second insert for the same session returns the existing row (the
    /// partial unique index `calls_session_id_idx`), which is what makes an
    /// agent session's persist step idempotent in the database. The
    /// question's embedding is billed to `tally`.
    async fn insert(
        &self,
        q: &Question,
        origin: &Origin,
        v: &Verdict<Validated>,
        ctx: &Context,
        session: Option<SessionId>,
        tally: &Tally,
    ) -> Result<CallId, JudgeError> {
        let citations = serde_json::to_value(v.citations())
            .map_err(|e| bad_row_from(e, "serialize citations"))?;
        let context_ids = serde_json::json!({
            "cards": ctx.cards.iter().map(|c| c.id).collect::<Vec<_>>(),
            "rules": ctx.rules.iter().map(|r| &r.id).collect::<Vec<_>>(),
            // `[[card, "<key>"]]`; rows written before migration 20260902000001 hold
            // `[[card, idx]]`. Nothing reads this member, it is a record of what the
            // model was shown.
            "rulings": ctx.rulings.iter().map(|r| (r.card, r.key)).collect::<Vec<_>>(),
            "prior": ctx.prior.iter().map(|p| p.id).collect::<Vec<_>>(),
            // `{ "<card uuid>": "<fingerprint>" }`: what each context card's Oracle
            // text was when this was answered. The retirement pass retires the
            // call when any of them has changed since (retire.rs); rows written
            // before this member existed carry no card dependency.
            "card_text": ctx.cards.iter().map(|c| (c.id.to_string(), oracle_fingerprint(c))).collect::<std::collections::BTreeMap<String, String>>(),
            // The calls of its chain a reply leans on without holding their
            // citations (`Verdict::rests_on`): the retirement pass retires it
            // with any of them. Empty on a question.
            "rests_on": v.rests_on(),
        });
        let source = enum_id(&v.source())?;
        let confidence = enum_id(&v.confidence())?;
        let cr_version: &str = v.cr_version().as_ref();
        // The HTTP call happens before the transaction; the space is then held
        // (shared lock, `db::space`) from the check to the insert, so a `reembed`
        // cannot commit in between and the vector, if kept, is of the row's space.
        // A private call and a reply are never prior-call examples, so
        // neither is embedded.
        let reply = v.in_reply_to();
        let mut embedding = if origin.is_private() || reply.is_some() {
            None
        } else {
            self.embed(&q.text, tally).await
        };
        let asker = origin.asker();
        let mut tx = self.pool.begin().await.map_err(upstream("begin persist"))?;
        if embedding.is_some() {
            let held = match &self.vectors {
                Some(v) => v.hold(&mut tx).await?,
                None => false,
            };
            if !held {
                embedding = None;
            }
        }
        // The cards the reply noted as unreleased (D42), so the stored call
        // shows the note it was given.
        let unreleased: Vec<Uuid> = v
            .cards()
            .iter()
            .filter(|c| c.status.noted())
            .map(|c| c.id.into_inner())
            .collect();
        // `ON CONFLICT ... DO UPDATE` (a no-op set) rather than `DO NOTHING`
        // so that `RETURNING id` yields the existing row on conflict.
        //
        // A reply's depth is its parent's plus one, read from the parent's
        // row in this statement rather than taken from the verdict: the
        // column is then right whatever the caller held; so is the time its
        // conversation began. The same read refuses a reply to a private
        // call from any origin but one that may read it in that call's
        // thread (`ReplyDepth::admit`'s rule, kept by the store too). With
        // no depth to read, for that or because the parent was deleted
        // since the reply was admitted, the row fails `calls_reply_depth`
        // and the answer goes out unstored.
        let reads_private = origin.history_scope() == Some(HistoryScope::WithPrivate);
        let id = sqlx::query_scalar!(
            r#"
            INSERT INTO calls (thread_id, question, answer, category, source, confidence,
                               citations, context_ids, cr_version, embedding, session_id,
                               interface, asker_id, asker_name, private, unreleased_cards,
                               reply_to, depth, conversation_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16,
                    $17,
                    coalesce((SELECT p.depth + 1 FROM calls p
                               WHERE p.id = $17
                                 AND (NOT p.private OR ($18 AND p.thread_id = $1))), 1),
                    (SELECT coalesce(p.conversation_at, p.created_at) FROM calls p
                      WHERE p.id = $17))
            ON CONFLICT (session_id) WHERE session_id IS NOT NULL
            DO UPDATE SET session_id = EXCLUDED.session_id
            RETURNING id
            "#,
            q.thread_id,
            q.text,
            v.answer(),
            v.category().id(),
            source,
            confidence,
            citations,
            context_ids,
            cr_version,
            embedding as _,
            session.map(|s| s.0),
            origin.interface().id(),
            asker.map(judge_core::Asker::id_string),
            asker
                .and_then(|a| a.name.as_ref())
                .map(AsRef::<str>::as_ref),
            origin.is_private(),
            &unreleased,
            reply.map(|r| r.to.into_inner()),
            reads_private,
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(upstream("insert call"))?;
        tx.commit().await.map_err(upstream("commit persist"))?;
        tracing::info!(
            call = %id,
            thread = %q.thread_id,
            interface = %origin.interface(),
            private = origin.is_private(),
            reply_to = reply.map(|r| tracing::field::display(r.to)),
            "call persisted"
        );
        Ok(CallId::new(id))
    }
}

#[async_trait]
impl PersistCall for PgCallStore {
    async fn persist_call(
        &self,
        session: SessionId,
        q: &Question,
        origin: &Origin,
        v: &Verdict<Validated>,
        ctx: &Context,
    ) -> Result<CallId, JudgeError> {
        // A session's run is not recorded (its model is the agent), so the
        // embedding's charge goes nowhere.
        self.insert(q, origin, v, ctx, Some(session), &Tally::new())
            .await
    }
}

#[async_trait]
impl CallStore for PgCallStore {
    async fn persist(
        &self,
        q: &Question,
        origin: &Origin,
        v: &Verdict<Validated>,
        ctx: &Context,
        tally: &Tally,
    ) -> Result<CallId, JudgeError> {
        self.insert(q, origin, v, ctx, None, tally).await
    }

    async fn rate(
        &self,
        call: CallId,
        rater: &Rater,
        rating: &Rating,
    ) -> Result<Rated, JudgeError> {
        match self.write(call, rater, rating, true).await? {
            RatedNew::Recorded => Ok(Rated::Recorded),
            RatedNew::CallGone => Ok(Rated::CallGone),
            // An upsert writes over an earlier rating; one left in place is
            // a database that did not do what it was told.
            RatedNew::Taken(_) => Err(bad_row("an upsert left the earlier rating in place")),
        }
    }

    async fn rate_if_new(
        &self,
        call: CallId,
        rater: &Rater,
        rating: &Rating,
    ) -> Result<RatedNew, JudgeError> {
        self.write(call, rater, rating, false).await
    }

    async fn comment(
        &self,
        call: CallId,
        rater: &Rater,
        score: Score,
        comment: Option<&judge_core::FeedbackText>,
        replace: bool,
    ) -> Result<Commented, JudgeError> {
        self.write_comment(call, rater, score, comment, replace)
            .await
    }

    async fn earlier_rating(
        &self,
        call: CallId,
        rater: RaterId,
    ) -> Result<Option<Earlier>, JudgeError> {
        let Some(row) = sqlx::query!(
            "SELECT score, comment FROM ratings WHERE call_id = $1 AND user_id = $2",
            call.into_inner(),
            rater.stored(),
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(upstream("read a rating"))?
        else {
            return Ok(None);
        };
        earlier(row.score, row.comment).map(Some)
    }

    async fn record_failure(&self, failed: &FailedCall) -> Result<FailedCallId, JudgeError> {
        let attempts: Vec<String> = failed
            .attempts
            .iter()
            .map(|a| cut(a, FAILED_ATTEMPT_CHARS))
            .collect();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(upstream("begin failure record"))?;
        let id = sqlx::query_scalar!(
            r#"
            INSERT INTO failed_calls (thread_id, private, asker_id, asker_name, interface,
                                      question, error, first_rejection, attempts)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            RETURNING id
            "#,
            failed.thread_id,
            failed.origin.is_private(),
            failed.origin.asker().map(judge_core::Asker::id_string),
            failed
                .origin
                .asker()
                .and_then(|a| a.name.as_ref())
                .map(AsRef::<str>::as_ref),
            failed.origin.interface().id(),
            cut(&failed.question, FAILED_QUESTION_CHARS),
            cut(&failed.error, FAILED_ERROR_CHARS),
            failed
                .first_rejection
                .as_deref()
                .map(|r| cut(r, FAILED_ERROR_CHARS)),
            &attempts,
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(upstream("insert failed call"))?;
        sqlx::query!(
            r#"
            DELETE FROM failed_calls
            WHERE created_at < now() - make_interval(days => $1::int)
               OR id NOT IN (SELECT id FROM failed_calls ORDER BY id DESC LIMIT $2)
            "#,
            FAILED_KEEP_DAYS,
            FAILED_KEEP_ROWS,
        )
        .execute(&mut *tx)
        .await
        .map_err(upstream("prune failed calls"))?;
        tx.commit()
            .await
            .map_err(upstream("commit failure record"))?;
        Ok(FailedCallId(id))
    }

    async fn record_run(&self, run: &RunRecord) -> Result<(), JudgeError> {
        let (call, failed) = match run.left {
            Left::Call(id) => (Some(id.into_inner()), None),
            Left::Failure(id) => (None, Some(id.0)),
            Left::Nothing => (None, None),
        };
        let n = run.charges.len();
        let (mut seq, mut stage, mut provider, mut model) = (
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
        );
        let (mut input, mut output, mut cache_read, mut cache_write, mut micro, mut estimated) = (
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
        );
        for (i, c) in run.charges.iter().enumerate() {
            seq.push(i16::try_from(i).map_err(|e| bad_row_from(e, "charge count"))?);
            stage.push(c.stage.id().to_owned());
            provider.push(c.provider.clone());
            model.push(c.model.clone());
            let tokens = |f: fn(&judge_core::Tokens) -> u64| {
                c.tokens
                    .as_ref()
                    .map(|t| i64::try_from(f(t)).unwrap_or(i64::MAX))
            };
            input.push(tokens(|t| t.input));
            output.push(tokens(|t| t.output));
            cache_read.push(tokens(|t| t.cache_read));
            cache_write.push(tokens(|t| t.cache_write));
            micro.push(micro_usd(c.cost.usd()));
            estimated.push(c.cost.is_estimate());
        }
        // A data-modifying CTE always runs, so a run with no charges is still recorded.
        sqlx::query!(
            r#"
            WITH run AS (
                INSERT INTO judge_runs (started_at, interface, private, outcome, retried,
                                        tool_round, call_id, failed_call_id)
                VALUES (now() - make_interval(secs => $1), $2, $3, $4, $5, $6, $7, $8)
                RETURNING id
            )
            INSERT INTO judge_run_charges (run_id, seq, stage, provider, model, input_tokens,
                                           output_tokens, cache_read_tokens,
                                           cache_write_tokens, micro_usd, cost_estimated)
            SELECT run.id, c.seq, c.stage, c.provider, c.model, c.input_tokens,
                   c.output_tokens, c.cache_read_tokens, c.cache_write_tokens, c.micro_usd,
                   c.cost_estimated
            FROM run,
                 UNNEST($9::smallint[], $10::text[], $11::text[], $12::text[], $13::bigint[],
                        $14::bigint[], $15::bigint[], $16::bigint[], $17::bigint[],
                        $18::boolean[])
                     AS c(seq, stage, provider, model, input_tokens, output_tokens,
                          cache_read_tokens, cache_write_tokens, micro_usd, cost_estimated)
            "#,
            run.elapsed.as_secs_f64(),
            run.interface.id(),
            run.private,
            run.outcome.id(),
            run.retried,
            run.tool_round(),
            call,
            failed,
            &seq,
            &stage,
            &provider,
            &model,
            &input as &[Option<i64>],
            &output as &[Option<i64>],
            &cache_read as &[Option<i64>],
            &cache_write as &[Option<i64>],
            &micro,
            &estimated,
        )
        .execute(&self.pool)
        .await
        .map_err(upstream("insert judge run"))?;
        Ok(())
    }

    async fn forget_user(&self, user_id: &str) -> Result<Forgotten, JudgeError> {
        let mut tx = self.pool.begin().await.map_err(upstream("begin forget"))?;
        // The CR loader rewrites every call's answer from a read it made
        // earlier, under the exclusive side of this lock; holding the shared
        // side means it cannot write a private answer back after we remove it.
        sqlx::query!(
            "SELECT pg_advisory_xact_lock_shared($1)",
            CALLS_REWRITE_LOCK
        )
        .execute(&mut *tx)
        .await
        .map_err(upstream("lock calls for forget"))?;
        // Lock order: a user's `ratings` rows, then their `feedback_queue`
        // items, the order `rate` takes them in (it upserts the rating, then
        // the item). Taking the items first deadlocked against a re-rate.
        // So the ratings are locked first, then the items are deleted (to
        // count them: deleting the ratings would take them along uncounted,
        // the foreign key cascades), then the ratings.
        sqlx::query!(
            "SELECT 1 AS locked FROM ratings WHERE user_id = $1 FOR UPDATE",
            user_id
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(upstream("lock ratings for forget"))?;
        let feedback = sqlx::query!("DELETE FROM feedback_queue WHERE user_id = $1", user_id)
            .execute(&mut *tx)
            .await
            .map_err(upstream("delete feedback items"))?
            .rows_affected();
        let ratings = sqlx::query!("DELETE FROM ratings WHERE user_id = $1", user_id)
            .execute(&mut *tx)
            .await
            .map_err(upstream("delete ratings"))?
            .rows_affected();
        // The record that their comments were sent for tagging (an hour's
        // worth, the user id and a time) names them too. The id goes and
        // the rows stay: they still count toward the instance's hourly
        // limit, which forgetting must not be a way around.
        sqlx::query!(
            "UPDATE tag_sends SET user_id = NULL WHERE user_id = $1",
            user_id
        )
        .execute(&mut *tx)
        .await
        .map_err(upstream("anonymize tagging sends"))?;
        // A public call keeps its text, which the channel saw: only who asked
        // goes. A private one was the asker's alone, so its text goes too, and
        // with it what it cited and which cards it was about.
        let calls = sqlx::query!(
            r#"
            UPDATE calls
            SET asker_id = NULL, asker_name = NULL,
                question = CASE WHEN private THEN '[removed]' ELSE question END,
                answer = CASE WHEN private THEN '[removed]' ELSE answer END,
                embedding = CASE WHEN private THEN NULL ELSE embedding END,
                citations = CASE WHEN private THEN '[]'::jsonb ELSE citations END,
                context_ids = CASE WHEN private THEN '{}'::jsonb ELSE context_ids END
            WHERE asker_id = $1
            "#,
            user_id
        )
        .execute(&mut *tx)
        .await
        .map_err(upstream("anonymize calls"))?
        .rows_affected();
        let failures = sqlx::query!(
            r#"
            UPDATE failed_calls
            SET asker_id = NULL, asker_name = NULL, question = '[removed]', error = '[removed]',
                first_rejection = NULL, attempts = '{}'
            WHERE asker_id = $1
            "#,
            user_id
        )
        .execute(&mut *tx)
        .await
        .map_err(upstream("anonymize failed calls"))?
        .rows_affected();
        tx.commit().await.map_err(upstream("commit forget"))?;
        Ok(Forgotten {
            ratings,
            feedback,
            failures,
            calls,
        })
    }

    async fn chain(&self, call: CallId) -> Result<Option<Chain>, JudgeError> {
        // From `call` up to the question its chain began with. `reply_to`
        // names a row that existed when the reply was inserted and is never
        // rewritten, so the walk ends; the hop count stops it in a database
        // edited by hand into a cycle.
        let rows = sqlx::query!(
            r#"
            WITH RECURSIVE up AS (
                SELECT c.id, c.reply_to, c.depth, c.question, c.answer, c.citations,
                       c.private, c.thread_id,
                       coalesce(c.context_ids -> 'cards', '[]'::jsonb) AS cards, 1 AS hops
                FROM calls c WHERE c.id = $1
                UNION ALL
                SELECT c.id, c.reply_to, c.depth, c.question, c.answer, c.citations,
                       c.private, c.thread_id,
                       coalesce(c.context_ids -> 'cards', '[]'::jsonb), up.hops + 1
                FROM calls c JOIN up ON c.id = up.reply_to
                WHERE up.hops < $2
            )
            SELECT id AS "id!", depth AS "depth!", question AS "question!", answer AS "answer!",
                   citations AS "citations!", private AS "private!", thread_id AS "thread_id!",
                   cards AS "cards!"
            FROM up
            ORDER BY hops DESC
            "#,
            call.into_inner(),
            i32::from(judge_core::ReplyDepth::MAX) + 1,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(upstream("read a call's chain"))?;
        // The last row is `call` itself: its visibility, thread and cards
        // are the chain's.
        let Some(last) = rows.last() else {
            return Ok(None);
        };
        let (private, thread_id) = (last.private, last.thread_id.clone());
        let card_ids: Vec<Uuid> =
            serde_json::from_value(last.cards.clone()).unwrap_or_else(|e| {
                tracing::warn!(%call, error = %e, "context_ids.cards is malformed; replying without the call's cards");
                Vec::new()
            });
        let turns: Vec<Turn> = rows
            .into_iter()
            .map(|r| Turn {
                call: CallId::new(r.id),
                question: r.question,
                answer: r.answer,
                // What cannot be read is not inherited; the reply cites for itself.
                citations: serde_json::from_value::<Vec<Citation>>(r.citations).unwrap_or_else(
                    |e| {
                        tracing::warn!(call = %r.id, error = %e, "stored citations do not decode; not inherited");
                        Vec::new()
                    },
                ),
            })
            .collect();
        let Some(turns) = NonEmpty::from_vec(turns) else {
            return Ok(None);
        };
        let cards = cards::load_cards(&self.pool, &card_ids).await?;
        Ok(Some(Chain::new(turns, cards, private, thread_id)))
    }

    async fn history(
        &self,
        thread_id: &str,
        n: usize,
        scope: HistoryScope,
    ) -> Result<Vec<Qa>, JudgeError> {
        if n == 0 {
            return Ok(vec![]);
        }
        let limit = i64::try_from(n).unwrap_or(i64::MAX);
        // Newest `n` first, then reversed: the caller wants them oldest first.
        // A reply is left out: without the conversation it continues its
        // question ("are you sure?") says nothing to the next question.
        let rows = sqlx::query!(
            r#"
            SELECT question, answer
            FROM calls
            WHERE thread_id = $1 AND (NOT private OR $3) AND reply_to IS NULL
            ORDER BY created_at DESC
            LIMIT $2
            "#,
            thread_id,
            limit,
            matches!(scope, HistoryScope::WithPrivate),
        )
        .fetch_all(&self.pool)
        .await
        .map_err(upstream("thread history"))?;
        Ok(rows
            .into_iter()
            .rev()
            .map(|r| Qa {
                question: r.question,
                answer: r.answer,
            })
            .collect())
    }
}
