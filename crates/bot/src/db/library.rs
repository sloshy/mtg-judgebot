//! [`PgLibrary`]: direct, read-only lookups over the same tables the
//! retriever draws on, for an agent that wants to consult the data rather
//! than run the pipeline: search the CR, read a card's rulings or notes, look
//! a glossary term up, fetch a card by id, or ask how fresh the data is.
//! Nothing here is a pipeline step and nothing here writes.

use std::{fmt, sync::Arc};

use judge_core::{Card, CardId, CardNote, GlossaryEntry, InputKind, JudgeError, RuleChunk, Ruling};
use pgvector::Vector;
use sqlx::PgPool;

use super::{Vectors, cards, retrieve, rules, upstream};
use crate::ingest::runs::FreshnessReader;

/// Glossary entries returned for one term lookup at most.
pub const GLOSSARY_LIMIT: i64 = 10;
/// Most chunks one `search_rules` returns, whatever the caller asks.
pub const MAX_SEARCH: usize = 25;

/// Read-only lookups over cards, rules, rulings, glossary and notes.
#[derive(Clone)]
pub struct PgLibrary {
    pool: PgPool,
    vectors: Option<Arc<Vectors>>,
    freshness: Arc<FreshnessReader>,
}

impl fmt::Debug for PgLibrary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgLibrary")
            .field("vectors", &self.vectors.as_ref().map(|v| v.space()))
            .finish_non_exhaustive()
    }
}

impl PgLibrary {
    /// Without an embedder: `search_rules` is full-text only.
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self {
            freshness: Arc::new(FreshnessReader::new(pool.clone())),
            pool,
            vectors: None,
        }
    }

    /// The pool, for the Discord layer's own reads of the run record.
    pub(crate) const fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// What the data is: the CR release loaded and the last refresh
    /// ([`FreshnessReader`]: cached for a minute). `None`, logged, when the
    /// database does not answer in time; never an error.
    pub async fn freshness(&self) -> Option<judge_core::Freshness> {
        self.freshness.read().await
    }

    /// Add the vector search to `search_rules`, subject to the space check in [`Vectors`].
    #[must_use]
    pub fn with_vectors(mut self, vectors: Arc<Vectors>) -> Self {
        self.vectors = Some(vectors);
        self
    }

    /// Rule-level chunks matching `query`: the full-text search, then (with an
    /// embedder) the nearest by cosine, unioned in that order and cut to
    /// `limit` (clamped to `1..=MAX_SEARCH`). The same two sources the retriever
    /// runs, minus the category map, which needs a classification. An empty
    /// query returns nothing and embeds nothing.
    ///
    /// # Errors
    /// `Upstream` from sqlx.
    pub async fn search_rules(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<RuleChunk>, JudgeError> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, MAX_SEARCH);
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let relevance = rules::Relevance::load(&self.pool, "", query).await?;
        let matched = rules::most_relevant(&self.pool, &relevance, limit).await?;
        let mut out: Vec<RuleChunk> = Vec::with_capacity(limit);
        for c in matched {
            if !out.iter().any(|r| r.id == c.id) {
                out.push(c);
            }
        }
        if let Some(v) = self.embed(query).await {
            for c in rules::nearest(&self.pool, &v, limit_i64).await? {
                if !out.iter().any(|r| r.id == c.id) {
                    out.push(c);
                }
            }
        }
        out.truncate(limit);
        Ok(out)
    }

    /// A search is not a judge run, so its embedding's charge is recorded
    /// nowhere (the spend cap still counts it).
    async fn embed(&self, text: &str) -> Option<Vector> {
        self.vectors
            .as_ref()?
            .embed(text, InputKind::Query, &judge_core::Tally::new())
            .await
    }

    /// The card with this oracle id.
    ///
    /// # Errors
    /// `Upstream` from sqlx.
    pub async fn card(&self, id: CardId) -> Result<Option<Card>, JudgeError> {
        Ok(cards::load_cards(&self.pool, &[id.into_inner()])
            .await?
            .into_iter()
            .next())
    }

    /// All Scryfall rulings of a card, newest first.
    ///
    /// # Errors
    /// `Upstream` from sqlx.
    pub async fn rulings(&self, card: CardId) -> Result<Vec<Ruling>, JudgeError> {
        retrieve::load_rulings(&self.pool, &[card.into_inner()]).await
    }

    /// The operator's report: the dashboard over every call, the spend, the
    /// budget and the runs (`judge-cli stats`, [`super::stats::usage`]).
    ///
    /// # Errors
    /// A span that names no report, or the store.
    pub async fn usage(
        &self,
        query: &super::stats::OperatorQuery,
    ) -> Result<super::stats::Usage, super::stats::StatsError> {
        super::stats::usage(&self.pool, query).await
    }

    /// The newest failed calls (`failed_calls`), newest first.
    ///
    /// # Errors
    /// `Upstream` from sqlx.
    pub async fn failures(&self, limit: u32) -> Result<Vec<super::stats::FailedRow>, JudgeError> {
        super::stats::failures(&self.pool, limit).await
    }

    /// A page of every stored call, private ones included
    /// ([`crate::admin::calls`]).
    ///
    /// # Errors
    /// `Upstream` from sqlx.
    pub async fn admin_calls(
        &self,
        filter: &crate::admin::CallFilter,
        after: Option<crate::feed::Cursor>,
    ) -> Result<crate::admin::CallsPage, JudgeError> {
        crate::admin::calls(&self.pool, filter, after).await
    }

    /// A page of the feedback queue ([`crate::feedback::list`]).
    ///
    /// # Errors
    /// `Upstream` from sqlx.
    pub async fn queue(
        &self,
        filter: crate::feedback::QueueFilter,
        after: Option<crate::feedback::Cursor>,
    ) -> Result<crate::feedback::QueuePage, JudgeError> {
        crate::feedback::list(&self.pool, filter, after).await
    }

    /// One feedback item with its call ([`crate::feedback::show`]).
    ///
    /// # Errors
    /// `Upstream` from sqlx.
    pub async fn queue_item(
        &self,
        id: uuid::Uuid,
    ) -> Result<Option<crate::feedback::QueueDetail>, JudgeError> {
        Ok(crate::feedback::show(&self.pool, id).await?.map(|(d, _)| d))
    }

    /// Resolve or dismiss a feedback item ([`crate::feedback::close`]).
    ///
    /// # Errors
    /// `Upstream` from sqlx.
    pub async fn close_item(
        &self,
        id: uuid::Uuid,
        close: &judge_core::Close,
    ) -> Result<Option<crate::feedback::QueueItem>, JudgeError> {
        crate::feedback::close(&self.pool, id, close).await
    }

    /// File a feedback item's comment under the operator's tags
    /// ([`crate::feedback::retag`]).
    ///
    /// # Errors
    /// `Upstream` from sqlx.
    pub async fn tag_item(
        &self,
        id: uuid::Uuid,
        tags: &judge_core::Tags,
        seen: Option<&str>,
    ) -> Result<crate::feedback::Retag, JudgeError> {
        crate::feedback::retag(&self.pool, id, tags, seen).await
    }

    /// Everything stored about one call ([`crate::admin::call`]).
    ///
    /// # Errors
    /// `Upstream` from sqlx.
    pub async fn admin_call(
        &self,
        id: judge_core::CallId,
    ) -> Result<Option<crate::admin::CallDetail>, JudgeError> {
        Ok(crate::admin::call(&self.pool, id).await?.map(|(c, _)| c))
    }

    /// The nightmare-card notes for a card.
    ///
    /// # Errors
    /// `Upstream` from sqlx.
    pub async fn notes(&self, card: CardId) -> Result<Vec<CardNote>, JudgeError> {
        let rows = sqlx::query!(
            "SELECT note FROM card_notes WHERE oracle_id = $1",
            card.into_inner()
        )
        .fetch_all(&self.pool)
        .await
        .map_err(upstream("card notes"))?;
        Ok(rows
            .into_iter()
            .map(|r| CardNote { card, note: r.note })
            .collect())
    }

    /// Glossary entries whose term is `term` (case-insensitively), then those
    /// whose term contains it, at most [`GLOSSARY_LIMIT`].
    ///
    /// # Errors
    /// `Upstream` from sqlx.
    pub async fn glossary(&self, term: &str) -> Result<Vec<GlossaryEntry>, JudgeError> {
        let term = term.trim();
        if term.is_empty() {
            return Ok(Vec::new());
        }
        // Escape the LIKE metacharacters so a term is matched literally.
        let pattern = format!(
            "%{}%",
            term.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let rows = sqlx::query!(
            r#"
            SELECT term, text
            FROM glossary
            WHERE lower(term) = lower($1) OR term ILIKE $2
            ORDER BY (lower(term) = lower($1)) DESC, length(term), term
            LIMIT $3
            "#,
            term,
            pattern,
            GLOSSARY_LIMIT
        )
        .fetch_all(&self.pool)
        .await
        .map_err(upstream("glossary term"))?;
        Ok(rows
            .into_iter()
            .map(|r| GlossaryEntry {
                term: r.term,
                text: r.text,
            })
            .collect())
    }
}
