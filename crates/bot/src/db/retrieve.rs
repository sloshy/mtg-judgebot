//! [`PgRetriever`]: pipeline step 4 (ARCHITECTURE.md §3).
//!
//! `Context.rules` is the union of three sources, deduplicated by id in priority
//! order ([`priority_order`]): the primary category's curated subsections
//! ranked by relevance to the question (BM25), full-text (the same ranking over
//! the whole CR), vector (pgvector cosine, only when a [`Vectors`] is
//! configured, its space is the stored one, and embedding succeeds), then the
//! secondary categories, also ranked. The rules a card's note names lead them
//! all. The synthesis prompt shows a prefix of it. Then Scryfall rulings and nightmare notes for
//! the cards, glossary entries whose term occurs in any face's Oracle text,
//! and up to five prior calls as examples ([`PgRetriever::prior_calls`]: in
//! one of the question's categories, about one of its cards if any resolved,
//! public, not retired, not from an agent session, not down-voted). Their CR
//! version is not checked: a call whose citations stopped holding is retired
//! by the next retirement pass instead (`retire.rs`).

use std::{fmt, sync::Arc};

use async_trait::async_trait;
use judge_core::{
    CallId, Card, CardId, CardNote, Category, Context, CrVersion, Extraction, GlossaryEntry,
    InputKind, JudgeError, PriorCall, Question, Retriever, RuleChunk, RuleId, Ruling, RulingKey,
    Tally,
    verdict::{named_rules, rule_of},
};
use pgvector::Vector;
use sqlx::PgPool;
use uuid::Uuid;

use super::{Vectors, bad_row, cards, rules, upstream};

/// Rule-level rows taken from the full-text search.
pub const BM25_LIMIT: usize = 12;
/// How many of the primary category's matching rules go ahead of the other
/// two sources. The rest of them follow those sources.
const PRIMARY_LEAD: usize = 12;
/// Most rules named by the cards' notes put ahead of everything retrieved.
const MAX_NOTE_RULES: usize = 8;
/// Most text those rules may take, of the 30,000 bytes the synthesis budget
/// shows: one long rule (608.2) fits, two do not.
const MAX_NOTE_RULE_BYTES: usize = 12_000;
/// Rule-level rows taken from the vector search.
pub const VECTOR_LIMIT: i64 = 12;
/// Prior calls shown as examples.
pub const PRIOR_LIMIT: i64 = 5;

/// Category map + tsvector BM25 + pgvector cosine, unioned and expanded to full chunks.
#[derive(Clone)]
pub struct PgRetriever {
    pool: PgPool,
    vectors: Option<Arc<Vectors>>,
}

impl fmt::Debug for PgRetriever {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgRetriever")
            .field("vectors", &self.vectors.as_ref().map(|v| v.space()))
            .finish_non_exhaustive()
    }
}

impl PgRetriever {
    /// A retriever without an embedder: the vector search and similarity-ordered
    /// prior calls are skipped (with a warning) until [`Self::with_vectors`].
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            vectors: None,
        }
    }

    /// Enable the vector search and similarity ordering of prior calls, subject
    /// to the space check in [`Vectors`].
    #[must_use]
    pub fn with_vectors(mut self, vectors: Arc<Vectors>) -> Self {
        self.vectors = Some(vectors);
        self
    }

    /// Embed the question, or `None` (logged) when no embedder is configured,
    /// its space is not the stored one, or it fails.
    async fn embed_query(&self, text: &str, tally: &Tally) -> Option<Vector> {
        let Some(vectors) = &self.vectors else {
            tracing::warn!(
                "no embedder configured; skipping the vector search and prior-call similarity"
            );
            return None;
        };
        vectors.embed(text, InputKind::Query, tally).await
    }

    /// Source (a): the rule-level chunks of the subsections curated for each of
    /// `categories`, one list per category in the given (priority) order, each
    /// ranked by relevance to the question.
    async fn category_map(
        &self,
        categories: &[Category],
        relevance: &rules::Relevance,
    ) -> Result<Vec<rules::CategoryRules>, JudgeError> {
        if categories.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = categories.iter().map(|c| c.id().to_owned()).collect();
        let rows = sqlx::query!(
            "SELECT id, subsections FROM categories WHERE id = ANY($1)",
            &ids
        )
        .fetch_all(&self.pool)
        .await
        .map_err(upstream("categories"))?;
        let mut sources = Vec::with_capacity(categories.len());
        for c in categories {
            let wanted: Vec<String> = if let Some(r) = rows.iter().find(|r| r.id == c.id()) {
                r.subsections.clone()
            } else {
                // The compiled taxonomy names titles, and the numbers they
                // stand for are known only to the load that wrote this table.
                tracing::warn!(category = %c, "no categories row, so none of its curated sections; the next refresh writes it");
                Vec::new()
            };
            let (subsections, exact) = rules::partition_ids(&wanted);
            sources.push(
                rules::in_subsections_ranked(&self.pool, &subsections, &exact, relevance).await?,
            );
        }
        Ok(sources)
    }

    /// The rules `notes` name, as [`note_lead`] picks them. The model reads
    /// the note, and an answer that repeats a rule number must cite the rule
    /// (D20), so it should be shown the text.
    async fn noted_rules(&self, notes: &[CardNote]) -> Result<Vec<RuleChunk>, JudgeError> {
        let named: Vec<Vec<String>> = notes
            .iter()
            .map(|n| {
                named_rules(&n.note)
                    .iter()
                    .map(|id| rule_of(id.as_ref()).to_owned())
                    .collect()
            })
            .collect();
        let held = rules::by_ids(&self.pool, &[], &named.concat()).await?;
        Ok(note_lead(&named, &held))
    }

    /// Source (c): nearest rule-level chunks, when the question could be embedded.
    async fn nearest(&self, embedding: Option<&Vector>) -> Result<Vec<RuleChunk>, JudgeError> {
        match embedding {
            Some(v) => rules::nearest(&self.pool, v, VECTOR_LIMIT).await,
            None => Ok(Vec::new()),
        }
    }

    async fn rulings(&self, ids: &[Uuid]) -> Result<Vec<Ruling>, JudgeError> {
        load_rulings(&self.pool, ids).await
    }

    /// Glossary entries whose term (or, for compound headwords such as
    /// "Control, Controller", any comma-separated part of it) occurs as whole
    /// words (case-insensitive, punctuation-insensitive) in any of `texts`.
    async fn glossary(&self, texts: &[String]) -> Result<Vec<GlossaryEntry>, JudgeError> {
        if texts.iter().all(|t| t.trim().is_empty()) {
            return Ok(Vec::new());
        }
        let rows = sqlx::query!(
            r#"
            WITH txt AS (
                SELECT ' ' || lower(regexp_replace(t, '[^[:alnum:]]+', ' ', 'g')) || ' ' AS norm
                FROM unnest($1::text[]) AS u(t)
            ), g AS (
                -- Compound headwords ("Control, Controller", "Base Power, Base Toughness")
                -- match on any of their comma-separated parts; "(Obsolete)" is dropped.
                SELECT term, text, trim(lower(regexp_replace(part, '[^[:alnum:]]+', ' ', 'g'))) AS norm_term
                FROM glossary,
                     regexp_split_to_table(regexp_replace(term, '\s*\(Obsolete\)$', ''), '\s*,\s*') AS part
            )
            SELECT DISTINCT g.term AS "term!", g.text AS "text!"
            FROM g
            WHERE g.norm_term <> ''
              AND EXISTS (SELECT 1 FROM txt WHERE position((' ' || g.norm_term || ' ') IN txt.norm) > 0)
            ORDER BY g.term
            "#,
            texts
        )
        .fetch_all(&self.pool)
        .await
        .map_err(upstream("glossary"))?;
        Ok(rows
            .into_iter()
            .map(|r| GlossaryEntry {
                term: r.term,
                text: r.text,
            })
            .collect())
    }

    async fn notes(&self, ids: &[Uuid]) -> Result<Vec<CardNote>, JudgeError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut rows = sqlx::query!(
            "SELECT oracle_id, note FROM card_notes WHERE oracle_id = ANY($1)",
            ids
        )
        .fetch_all(&self.pool)
        .await
        .map_err(upstream("card notes"))?;
        rows.sort_by_key(|r| ids.iter().position(|id| *id == r.oracle_id));
        Ok(rows
            .into_iter()
            .map(|r| CardNote {
                card: CardId::new(r.oracle_id),
                note: r.note,
            })
            .collect())
    }

    /// Prior calls in any of `categories` that were answered about at least one
    /// of `cards` (any call when no card resolved), not retired (every citation
    /// still supported by the current data — see `retire.rs`), excluding calls
    /// whose judge-aware `effective_score` is below 1.5 (a judge's rating
    /// alone, the crowd's with five or more), and excluding calls persisted
    /// from agent sessions
    /// (`session_id` set): their citations were validated but their answer
    /// text is an outside agent's, and nothing can rate them (no Discord
    /// message to vote on), so they serve as history for their own thread
    /// and never as examples for other askers. A call about a card that was
    /// not out yet when it was answered (first printed after the call's day,
    /// or noted as unreleased) is never an example either, even once the card
    /// is out: the CR it was answered under may not have had the card's rules
    /// (D42). Nearest-first when the
    /// question was embedded, else newest.
    async fn prior_calls(
        &self,
        categories: &[Category],
        cards: &[Uuid],
        embedding: Option<&Vector>,
    ) -> Result<Vec<PriorCall>, JudgeError> {
        let cats: Vec<String> = if categories.is_empty() {
            vec![Category::Other.id().to_owned()]
        } else {
            categories.iter().map(|c| c.id().to_owned()).collect()
        };
        let rows = match embedding {
            Some(v) => {
                sqlx::query_as!(
                    PriorRow,
                    r#"
                    SELECT c.id, c.question, c.answer, c.category, c.citations, c.cr_version,
                           r.effective_score AS "rating!", r.n AS "n!"
                    FROM calls c
                    JOIN calls_rated r ON r.call_id = c.id
                    WHERE c.category = ANY($1)
                      AND c.retired_at IS NULL
                      AND c.session_id IS NULL
                      AND c.reply_to IS NULL
                      AND NOT c.private
                      AND NOT (r.effective_score < 1.5 AND (r.n >= 5 OR r.judge_score IS NOT NULL))
                      AND cardinality(c.unreleased_cards) = 0
                      AND NOT EXISTS (
                            SELECT 1 FROM jsonb_array_elements_text(c.context_ids->'cards') AS u(v)
                            JOIN cards k ON k.oracle_id = u.v::uuid
                            WHERE k.first_printed > c.created_at::date)
                      AND (cardinality($4::uuid[]) = 0 OR EXISTS (
                            SELECT 1 FROM jsonb_array_elements_text(c.context_ids->'cards') AS x(v)
                            WHERE x.v::uuid = ANY($4)))
                    ORDER BY c.embedding <=> $2, c.created_at DESC
                    LIMIT $3
                    "#,
                    &cats,
                    v as _,
                    PRIOR_LIMIT,
                    cards
                )
                .fetch_all(&self.pool)
                .await
            }
            None => {
                sqlx::query_as!(
                    PriorRow,
                    r#"
                    SELECT c.id, c.question, c.answer, c.category, c.citations, c.cr_version,
                           r.effective_score AS "rating!", r.n AS "n!"
                    FROM calls c
                    JOIN calls_rated r ON r.call_id = c.id
                    WHERE c.category = ANY($1)
                      AND c.retired_at IS NULL
                      AND c.session_id IS NULL
                      AND c.reply_to IS NULL
                      AND NOT c.private
                      AND NOT (r.effective_score < 1.5 AND (r.n >= 5 OR r.judge_score IS NOT NULL))
                      AND cardinality(c.unreleased_cards) = 0
                      AND NOT EXISTS (
                            SELECT 1 FROM jsonb_array_elements_text(c.context_ids->'cards') AS u(v)
                            JOIN cards k ON k.oracle_id = u.v::uuid
                            WHERE k.first_printed > c.created_at::date)
                      AND (cardinality($3::uuid[]) = 0 OR EXISTS (
                            SELECT 1 FROM jsonb_array_elements_text(c.context_ids->'cards') AS x(v)
                            WHERE x.v::uuid = ANY($3)))
                    ORDER BY c.created_at DESC
                    LIMIT $2
                    "#,
                    &cats,
                    PRIOR_LIMIT,
                    cards
                )
                .fetch_all(&self.pool)
                .await
            }
        }
        .map_err(upstream("prior calls"))?;
        Ok(rows
            .into_iter()
            .filter_map(PriorRow::into_prior_call)
            .collect())
    }
}

struct PriorRow {
    id: Uuid,
    question: String,
    answer: String,
    category: String,
    citations: serde_json::Value,
    cr_version: String,
    rating: f32,
    n: i32,
}

impl PriorRow {
    /// A corrupt row is logged and skipped rather than failing retrieval.
    fn into_prior_call(self) -> Option<PriorCall> {
        let id = CallId::new(self.id);
        let category = match self.category.parse::<Category>() {
            Ok(c) => c,
            Err(e) => {
                if crate::unread::first(crate::unread::Site::PriorCall, self.id) {
                    tracing::warn!(call = %id, error = %e, "skipping prior call with unknown category (logged once)");
                }
                return None;
            }
        };
        let cr_version = match CrVersion::try_new(self.cr_version) {
            Ok(v) => v,
            Err(e) => {
                if crate::unread::first(crate::unread::Site::PriorCall, self.id) {
                    tracing::warn!(call = %id, error = %e, "skipping prior call with bad cr_version (logged once)");
                }
                return None;
            }
        };
        let citations = serde_json::from_value(self.citations).unwrap_or_else(|e| {
            if crate::unread::first(crate::unread::Site::PriorCall, id.into_inner()) {
                tracing::warn!(call = %id, error = %e, "prior call has undecodable citations; using none (logged once)");
            }
            Vec::new()
        });
        Some(PriorCall {
            id,
            question: self.question,
            answer: self.answer,
            category,
            citations,
            cr_version,
            rating: self.rating,
            rating_count: u32::try_from(self.n).unwrap_or(0),
        })
    }
}

/// All rulings of these cards, newest first within a card.
pub(super) async fn load_rulings(
    pool: impl sqlx::PgExecutor<'_>,
    ids: &[Uuid],
) -> Result<Vec<Ruling>, JudgeError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query!(
        r#"
        SELECT oracle_id, key, to_char(published_at, 'YYYY-MM-DD') AS "published_at!", text
        FROM rulings
        WHERE oracle_id = ANY($1)
        ORDER BY oracle_id, published_at DESC, key
        "#,
        ids
    )
    .fetch_all(pool)
    .await
    .map_err(upstream("rulings"))?;
    rows.into_iter()
        .map(|r| {
            let key: RulingKey = r
                .key
                .parse()
                .map_err(|e| bad_row(format!("card {}: {e}", r.oracle_id)))?;
            Ok(Ruling {
                card: CardId::new(r.oracle_id),
                key,
                published_at: r.published_at,
                text: r.text,
            })
        })
        .collect()
}

#[async_trait]
impl Retriever for PgRetriever {
    async fn retrieve(
        &self,
        q: &Question,
        cards: &[Card],
        e: &Extraction,
        tally: &Tally,
    ) -> Result<Context, JudgeError> {
        let categories: Vec<Category> = e.categories().map(|g| g.category).collect();
        let concepts = e.concepts.join(" ");
        let embedding = self.embed_query(&q.text, tally).await;
        let card_ids: Vec<Uuid> = cards.iter().map(|c| c.id.into_inner()).collect();
        let texts: Vec<String> = cards
            .iter()
            .flat_map(|c| c.faces.iter().map(|f| f.oracle_text.clone()))
            .collect();

        // Legality is material only for a question classified as about it, so
        // every other question reads what it read before the data was shown.
        let legality_ids: &[Uuid] = if categories.contains(&Category::FormatLegality) {
            &card_ids
        } else {
            &[]
        };
        let relevance = rules::Relevance::load(&self.pool, &concepts, &q.text).await?;
        let (mapped, matched, nearest, rulings, glossary, notes, prior, legality) = tokio::try_join!(
            self.category_map(&categories, &relevance),
            rules::most_relevant(&self.pool, &relevance, BM25_LIMIT),
            self.nearest(embedding.as_ref()),
            self.rulings(&card_ids),
            self.glossary(&texts),
            self.notes(&card_ids),
            self.prior_calls(&categories, &card_ids, embedding.as_ref()),
            cards::load_legality(&self.pool, legality_ids),
        )?;

        let lead = self.noted_rules(&notes).await?;

        let mut ctx = Context {
            cards: cards.to_vec(),
            rulings,
            glossary,
            notes,
            prior,
            legality,
            show_color_identity: categories.iter().any(|c| {
                matches!(
                    c,
                    Category::Commander
                        | Category::FormatLegality
                        | Category::ColorsAndColorIdentity
                )
            }),
            ..Context::default()
        };
        let n_map = mapped
            .iter()
            .map(|c| c.matching.len() + c.rest.len())
            .sum::<usize>();
        let (n_bm25, n_vec) = (matched.len(), nearest.len());
        let n_lead = lead.len();
        ctx.extend_rules(lead);
        ctx.extend_rules(priority_order(mapped, matched, nearest));
        tracing::info!(
            noted = n_lead,
            category_map = n_map,
            full_text = n_bm25,
            vector = n_vec,
            rules = ctx.rules.len(),
            rulings = ctx.rulings.len(),
            glossary = ctx.glossary.len(),
            notes = ctx.notes.len(),
            prior = ctx.prior.len(),
            legality = ctx.legality.len(),
            "context built"
        );
        Ok(ctx)
    }

    async fn lookup_rules(&self, ids: &[RuleId]) -> Result<Vec<RuleChunk>, JudgeError> {
        let (subsections, exact) = rules::partition_ids(ids.iter().map(ToString::to_string));
        rules::by_ids(&self.pool, &subsections, &exact).await
    }
}

/// The rules that lead `Context.rules` because a card's note names them:
/// `named` holds each note's rule ids in the order it names them, and `held`
/// the ones the CR has. Notes take turns, so a long one does not push out
/// another card's. At most [`MAX_NOTE_RULES`], and one that would pass
/// [`MAX_NOTE_RULE_BYTES`] is left to the other sources.
fn note_lead(named: &[Vec<String>], held: &[RuleChunk]) -> Vec<RuleChunk> {
    let longest = named.iter().map(Vec::len).max().unwrap_or(0);
    let turns = (0..longest).flat_map(|i| named.iter().filter_map(move |ids| ids.get(i)));
    let mut out: Vec<RuleChunk> = Vec::new();
    let mut bytes = 0;
    for id in turns {
        if out.len() == MAX_NOTE_RULES {
            break;
        }
        let Some(rule) = held.iter().find(|r| r.id.as_ref() == id.as_str()) else {
            continue;
        };
        let size = rule.text().len();
        if bytes + size <= MAX_NOTE_RULE_BYTES && !out.iter().any(|r| r.id == rule.id) {
            bytes += size;
            out.push(rule.clone());
        }
    }
    out
}

/// The three sources in the order the synthesis prompt fills its budget from:
///
/// 1. the primary category's [`PRIMARY_LEAD`] most relevant rules;
/// 2. the full-text hits, then the vector hits;
/// 3. the primary category's other rules that share a word with the question,
///    then those that share none;
/// 4. each secondary category (matching rules, then the rest), in the
///    classifier's order;
///
/// deduplicated by id, first occurrence winning.
///
/// The budget renders a *prefix* of this list (`synth::shown_rules`) and the
/// sources together return several times what it shows, so this order decides
/// what the model reads; `eval recall` scores exactly that.
///
/// The lead is bounded because a large primary category, whose rules nearly
/// all share some word with the question, otherwise fills the budget before a
/// better full-text hit (the gold trample + deathtouch question under
/// `combat`), and a question filed under the wrong category shows little else.
/// The bound needs the BM25 ranking: under `ts_rank_cd` it gained nothing.
/// Numbers are in `docs/DECISIONS.md` D4.
fn priority_order(
    categories: Vec<rules::CategoryRules>,
    matched: Vec<RuleChunk>,
    nearest: Vec<RuleChunk>,
) -> Vec<RuleChunk> {
    let mut categories = categories.into_iter();
    let mut primary = categories.next().unwrap_or_default();
    let after = primary
        .matching
        .split_off(PRIMARY_LEAD.min(primary.matching.len()));
    let sources = [primary.matching, matched, nearest, after, primary.rest]
        .into_iter()
        .chain(categories.flat_map(|c| [c.matching, c.rest]));
    let mut out: Vec<RuleChunk> = Vec::new();
    for c in sources.flatten() {
        if !out.iter().any(|r| r.id == c.id) {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rules::CategoryRules;

    fn chunks(ids: &[&str]) -> Result<Vec<RuleChunk>, Box<dyn std::error::Error>> {
        ids.iter()
            .map(|id| {
                Ok(RuleChunk {
                    id: RuleId::try_new((*id).to_owned())?,
                    parent_id: None,
                    subsection: RuleId::try_new(id.get(..3).unwrap_or("100").to_owned())?,
                    heading: String::new(),
                    body: String::new(),
                    examples: vec![],
                    cr_version: CrVersion::try_new("20260819".to_owned())?,
                })
            })
            .collect()
    }

    fn ids(rules: &[RuleChunk]) -> Vec<&str> {
        rules.iter().map(|r| r.id.as_ref()).collect()
    }

    #[test]
    fn noted_rules_take_turns_within_both_limits() -> Result<(), Box<dyn std::error::Error>> {
        let named = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        // Turns, a shared rule once, and ids the CR lacks take no slot.
        let first = named(&["999.1", "999.2", "613.1", "613.2", "613.3"]);
        let second = named(&["614.6", "613.1", "111.10"]);
        let held = chunks(&["111.10", "613.1", "613.2", "613.3", "614.6"])?;
        assert_eq!(
            ids(&note_lead(&[first, second], &held)),
            ["614.6", "613.1", "111.10", "613.2", "613.3"]
        );
        // Too many: cut at the count.
        let many: Vec<String> = (1..=MAX_NOTE_RULES + 3)
            .map(|n| format!("508.{n}"))
            .collect();
        let held = chunks(&many.iter().map(String::as_str).collect::<Vec<_>>())?;
        assert_eq!(note_lead(&[many], &held).len(), MAX_NOTE_RULES);
        // Too long: the second long rule is passed over, a short one still fits.
        let mut held = chunks(&["601.2", "608.2", "614.6"])?;
        for r in held.iter_mut().take(2) {
            r.body = "x".repeat(MAX_NOTE_RULE_BYTES - 100);
        }
        assert_eq!(
            ids(&note_lead(&[named(&["608.2", "601.2", "614.6"])], &held)),
            ["608.2", "614.6"]
        );
        assert!(note_lead(&[], &[]).is_empty());
        Ok(())
    }

    #[test]
    fn primary_then_full_text_then_vector_then_secondaries_first_occurrence_wins()
    -> Result<(), Box<dyn std::error::Error>> {
        let category = |matching: &[&str],
                        rest: &[&str]|
         -> Result<CategoryRules, Box<dyn std::error::Error>> {
            Ok(CategoryRules {
                matching: chunks(matching)?,
                rest: chunks(rest)?,
            })
        };
        let ordered = priority_order(
            vec![
                category(&["709.5", "709.1"], &["710.1"])?,
                category(&["100.1", "702.19"], &["101.1"])?,
                category(&[], &["205.3"])?,
            ],
            chunks(&["702.19", "709.5"])?,
            chunks(&["708.4", "100.1"])?,
        );
        assert_eq!(
            ids(&ordered),
            [
                "709.5", "709.1", "702.19", "708.4", "100.1", "710.1", "101.1", "205.3"
            ]
        );
        // A primary category longer than the lead: the other two sources go in
        // after its first PRIMARY_LEAD rules, and its remainder follows them.
        let long: Vec<String> = (1..=PRIMARY_LEAD + 2).map(|n| format!("508.{n}")).collect();
        let long: Vec<&str> = long.iter().map(String::as_str).collect();
        let ordered = priority_order(
            vec![category(&long, &["509.1"])?],
            chunks(&["702.19"])?,
            chunks(&["702.2"])?,
        );
        let (lead, after) = long.split_at(PRIMARY_LEAD);
        assert_eq!(
            ids(&ordered),
            [lead, &["702.19", "702.2"], after, &["509.1"]].concat()
        );
        assert!(priority_order(vec![], vec![], vec![]).is_empty());
        assert_eq!(
            ids(&priority_order(vec![], chunks(&["702.19"])?, vec![])),
            ["702.19"]
        );
        Ok(())
    }
}
