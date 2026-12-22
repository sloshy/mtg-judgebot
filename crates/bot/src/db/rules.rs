//! `rules` table access shared by the retriever's three sources and `lookup_rules`.
//!
//! "Rule-level" rows are those whose id has the shape `NNN.M` (e.g. `702.19`):
//! that is the chunk granularity of ARCHITECTURE.md §2. Section rows (`702`)
//! and leaf rows (`702.19b`) are only returned when asked for by exact id.

use judge_core::{CrVersion, JudgeError, RuleChunk, RuleId};
use pgvector::Vector;
use sqlx::PgPool;

use super::{bad_row_from, upstream};

/// One `rules` row without `embedding` / `tsv`.
pub(super) struct RuleRow {
    id: String,
    parent_id: Option<String>,
    subsection: String,
    heading: String,
    body: String,
    examples: Vec<String>,
    cr_version: String,
}

impl TryFrom<RuleRow> for RuleChunk {
    type Error = JudgeError;

    fn try_from(r: RuleRow) -> Result<Self, JudgeError> {
        let rule_id = |what: &str, s: String| {
            RuleId::try_new(s.clone())
                .map_err(|e| bad_row_from(e, format!("rules.{what} {s:?} of {}", r.id)))
        };
        Ok(RuleChunk {
            parent_id: r
                .parent_id
                .clone()
                .map(|p| rule_id("parent_id", p))
                .transpose()?,
            subsection: rule_id("subsection", r.subsection.clone())?,
            id: rule_id("id", r.id.clone())?,
            cr_version: CrVersion::try_new(r.cr_version.clone()).map_err(|e| {
                bad_row_from(
                    e,
                    format!("rules.cr_version {:?} of {}", r.cr_version, r.id),
                )
            })?,
            heading: r.heading,
            body: r.body,
            examples: r.examples,
        })
    }
}

fn chunks(rows: Vec<RuleRow>) -> Result<Vec<RuleChunk>, JudgeError> {
    rows.into_iter().map(RuleChunk::try_from).collect()
}

/// Natural ordering key for a rule id: `(section, rule number, letters)`, so
/// `613.2` sorts before `613.10`, `613.10` before `613.10a`, and the two-letter
/// `704.5aa` after `704.5z` (shorter suffix first, then lexicographic).
pub(super) fn sort_key(id: &str) -> (u32, u32, usize, String) {
    let (section, rest) = id.split_once('.').unwrap_or((id, ""));
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let letters: String = rest
        .chars()
        .skip_while(char::is_ascii_digit)
        .take_while(char::is_ascii_alphabetic)
        .collect();
    (
        section.parse().unwrap_or(0),
        digits.parse().unwrap_or(0),
        letters.len(),
        letters,
    )
}

/// Split requested ids into three-digit subsections (to be expanded to their
/// rule-level rows) and exact ids. A leaf id (`704.5q`) also requests its
/// enclosing rule (`704.5`), whose body folds the leaf text in.
pub(super) fn partition_ids<S: AsRef<str>>(
    ids: impl IntoIterator<Item = S>,
) -> (Vec<String>, Vec<String>) {
    let mut subsections = Vec::new();
    let mut exact = Vec::new();
    for id in ids {
        let id = id.as_ref().trim();
        if id.is_empty() {
            continue;
        }
        if id.contains('.') {
            exact.push(id.to_owned());
            let stem = id.trim_end_matches(|c: char| c.is_ascii_alphabetic());
            if stem != id {
                exact.push(stem.to_owned());
            }
        } else {
            subsections.push(id.to_owned());
        }
    }
    (subsections, exact)
}

/// Rule-level rows of `subsections` plus the rows with exactly these `ids`
/// (rule or leaf), in natural id order.
pub(super) async fn by_ids(
    pool: impl sqlx::PgExecutor<'_>,
    subsections: &[String],
    ids: &[String],
) -> Result<Vec<RuleChunk>, JudgeError> {
    if subsections.is_empty() && ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_as!(
        RuleRow,
        r#"
        SELECT id, parent_id, subsection, heading, body, examples, cr_version
        FROM rules
        WHERE (subsection = ANY($1) AND id ~ '^[0-9]{3}\.[0-9]+$')
           OR id = ANY($2)
        "#,
        subsections,
        ids
    )
    .fetch_all(pool)
    .await
    .map_err(upstream("rules by id"))?;
    let mut out = chunks(rows)?;
    out.sort_by_key(|c| sort_key(c.id.as_ref()));
    Ok(out)
}

/// One category's rules split by whether they share a word with the question.
#[derive(Debug, Default)]
pub(super) struct CategoryRules {
    /// Rows matching a lexeme of the concepts or the question, most relevant
    /// first ([`Relevance`]), ties in natural id order.
    pub matching: Vec<RuleChunk>,
    /// Rows matching nothing, in natural id order.
    pub rest: Vec<RuleChunk>,
}

/// Every rule-level row that shares a word with the question, scored by BM25,
/// most relevant first (ties in natural id order).
///
/// Postgres's own `ts_rank_cd` knows nothing of the other rows, so to it a
/// word in a quarter of the CR ("creature", "control") counts as much as one in
/// a fifteenth of it ("instead"). BM25 weighs a word by how few rows hold it, and levels
/// off when one row repeats it.
#[derive(Debug, Default)]
pub(super) struct Relevance(Vec<(String, f64)>);

impl Relevance {
    /// Score the rule-level rows against `concepts` (each word weighing
    /// double) and `question`. A word is a lexeme of the `english`
    /// configuration; punctuation-only tokens, numeric-dotted tokens (rule
    /// ids) and the stray single letters they shed (`702.19b` → `702.19` +
    /// `b`) are dropped. The constants are BM25's usual k1 = 1.2, b = 0.75.
    pub(super) async fn load(
        pool: impl sqlx::PgExecutor<'_>,
        concepts: &str,
        question: &str,
    ) -> Result<Self, JudgeError> {
        if concepts.trim().is_empty() && question.trim().is_empty() {
            return Ok(Self::default());
        }
        let rows = sqlx::query!(
            r#"
            WITH word AS (
                SELECT lexeme, sum(weight)::float8 AS weight
                FROM (SELECT lexeme, 2 AS weight FROM unnest(to_tsvector('english', $1))
                      UNION ALL
                      SELECT lexeme, 1 FROM unnest(to_tsvector('english', $2))) AS w
                WHERE lexeme ~ '^[[:alpha:]][[:alnum:]]+$'
                GROUP BY lexeme
            ), entry AS (
                SELECT r.id, u.lexeme, cardinality(u.positions)::float8 AS n
                FROM rules r, unnest(r.tsv) AS u
                WHERE r.id ~ '^[0-9]{3}\.[0-9]+$'
            ), len AS (
                SELECT id, sum(n) AS len FROM entry GROUP BY id
            ), corpus AS (
                SELECT count(*)::float8 AS docs, avg(len) AS avg_len FROM len
            ), hit AS (
                SELECT e.id, e.n, w.weight, count(*) OVER (PARTITION BY e.lexeme)::float8 AS docs
                FROM entry e JOIN word w USING (lexeme)
            )
            SELECT h.id AS "id!",
                   sum(h.weight
                       * ln(1 + (c.docs - h.docs + 0.5) / (h.docs + 0.5))
                       * h.n * (1.2 + 1)
                       / (h.n + 1.2 * (1 - 0.75 + 0.75 * l.len / c.avg_len)))::float8 AS "score!"
            FROM hit h JOIN len l USING (id) CROSS JOIN corpus c
            GROUP BY h.id
            "#,
            concepts,
            question
        )
        .fetch_all(pool)
        .await
        .map_err(upstream("rules full-text"))?;
        let mut scored: Vec<(String, f64)> = rows.into_iter().map(|r| (r.id, r.score)).collect();
        scored.sort_by(|(x, a), (y, b)| b.total_cmp(a).then_with(|| sort_key(x).cmp(&sort_key(y))));
        Ok(Self(scored))
    }

    /// Where `id` ranks (0 is the most relevant), or `None` when it shares no word.
    fn rank(&self, id: &str) -> Option<usize> {
        self.0.iter().position(|(r, _)| r == id)
    }
}

/// Category-map query, ranked: the rule-level rows of `subsections` plus the
/// rows named exactly by `ids`, in `relevance` order.
///
/// A curated category is a *set*, not a ranking: `multi_faced_cards` alone is
/// ~50 chunks, about twice what the synthesis prompt shows. In id order that
/// set shows whichever subsection has the lowest number (split cards before
/// adventurers) whatever was asked.
pub(super) async fn in_subsections_ranked(
    pool: impl sqlx::PgExecutor<'_>,
    subsections: &[String],
    ids: &[String],
    relevance: &Relevance,
) -> Result<CategoryRules, JudgeError> {
    let mut out = CategoryRules::default();
    let mut matching = Vec::new();
    // `by_ids` returns natural id order, which `rest` keeps.
    for c in by_ids(pool, subsections, ids).await? {
        match relevance.rank(c.id.as_ref()) {
            Some(rank) => matching.push((rank, c)),
            None => out.rest.push(c),
        }
    }
    matching.sort_by_key(|(rank, _)| *rank);
    out.matching = matching.into_iter().map(|(_, c)| c).collect();
    Ok(out)
}

/// Full-text search: the `limit` most relevant rule-level rows.
pub(super) async fn most_relevant(
    pool: impl sqlx::PgExecutor<'_>,
    relevance: &Relevance,
    limit: usize,
) -> Result<Vec<RuleChunk>, JudgeError> {
    let ids: Vec<String> = relevance
        .0
        .iter()
        .take(limit)
        .map(|(id, _)| id.clone())
        .collect();
    let mut out = by_ids(pool, &[], &ids).await?;
    out.sort_by_key(|c| relevance.rank(c.id.as_ref()));
    Ok(out)
}

/// Vector search: the `limit` rule-level rows nearest to `embedding` by cosine distance.
/// `parent_id IS NULL` matches the partial HNSW index (only rule-level rows are
/// embedded), so the index scan is not post-filtered down below `limit`.
pub(super) async fn nearest(
    pool: &PgPool,
    embedding: &Vector,
    limit: i64,
) -> Result<Vec<RuleChunk>, JudgeError> {
    let rows = sqlx::query_as!(
        RuleRow,
        r#"
        SELECT id, parent_id, subsection, heading, body, examples, cr_version
        FROM rules
        WHERE parent_id IS NULL AND embedding IS NOT NULL AND id ~ '^[0-9]{3}\.[0-9]+$'
        ORDER BY embedding <=> $1
        LIMIT $2
        "#,
        embedding as _,
        limit
    )
    .fetch_all(pool)
    .await
    .map_err(upstream("rules vector"))?;
    chunks(rows)
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn natural_order() {
        let mut ids = vec![
            "613.10a", "613.2", "613", "613.10", "614.1", "613.1d", "704.5aa", "704.5z", "704.5b",
        ];
        ids.sort_by_key(|id| sort_key(id));
        assert_eq!(
            ids,
            [
                "613", "613.1d", "613.2", "613.10", "613.10a", "614.1", "704.5b", "704.5z",
                "704.5aa"
            ]
        );
    }

    #[test]
    fn partitions_and_adds_leaf_parent() {
        let (subs, exact) = partition_ids(["613", "903.4", "704.5q", " ", "702"]);
        assert_eq!(subs, ["613", "702"]);
        assert_eq!(exact, ["903.4", "704.5q", "704.5"]);
    }
}
