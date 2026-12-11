//! `eval answer`: run the full `judge()` pipeline over the gold set, score
//! citations and source, account for model spend, and write a run file
//! that `eval show` renders for human review.

use std::{path::PathBuf, time::Instant};

use anyhow::Context as _;
use judge_bot::config::Config;
use judge_core::{JudgeError, Question, Rejection, Traced, judge_traced};
use judge_llm::LlmError;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::{
    gold::{Gold, GoldQuestion, Weight},
    score::{self, CiteCounts, Recall},
};

/// Parsed `answer` flags.
#[derive(Debug)]
pub struct Options {
    /// Gold file.
    pub gold: PathBuf,
    /// Run at most this many questions (after `--ids` filtering).
    pub limit: usize,
    /// Only these gold ids, in gold order.
    pub ids: Vec<String>,
    /// Spend cap for this run.
    pub max_usd: f64,
    /// Where the JSON goes.
    pub out: PathBuf,
    /// Run label (also the default file stem).
    pub label: String,
    /// Replace the LLM extractor with the gold file's cards/categories/source.
    pub gold_extraction: bool,
    /// A `judge.toml` to run with (`--config`), ahead of `JUDGE_CONFIG`.
    pub config: Option<PathBuf>,
    /// Grade the answers after the run (`--grade`), on the same spend cap.
    pub grade: bool,
    /// Questions in flight at once (`--concurrency`, default 1), after the
    /// first, which runs alone. Above 1, `secs` includes waiting on the others.
    pub concurrency: usize,
}

impl Options {
    /// Parse `answer` flags. `--label` is required unless `--out` is given.
    ///
    /// # Errors
    /// On an unknown flag or a missing value.
    pub fn parse(mut args: impl Iterator<Item = String>) -> anyhow::Result<Self> {
        let (mut gold, mut limit, mut ids, mut max_usd, mut out, mut label) = (
            None,
            None::<usize>,
            Vec::<String>::new(),
            2.00f64,
            None::<PathBuf>,
            None::<String>,
        );
        let mut gold_extraction = false;
        let mut grade = false;
        let mut config = None;
        let mut concurrency = 1usize;
        while let Some(a) = args.next() {
            let mut val = || {
                args.next()
                    .ok_or_else(|| anyhow::anyhow!("{a} needs a value"))
            };
            match a.as_str() {
                "--gold" => gold = Some(PathBuf::from(val()?)),
                "--config" => config = Some(PathBuf::from(val()?)),
                "--limit" => limit = Some(val()?.parse().context("--limit must be an integer")?),
                "--ids" => {
                    ids = val()?
                        .split(',')
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
                "--max-usd" => max_usd = val()?.parse().context("--max-usd must be a number")?,
                "--out" => out = Some(PathBuf::from(val()?)),
                "--label" => label = Some(val()?),
                "--gold-extraction" => gold_extraction = true,
                "--grade" => grade = true,
                "--concurrency" => {
                    concurrency = val()?.parse().context("--concurrency must be an integer")?;
                    if concurrency == 0 {
                        anyhow::bail!("--concurrency must be at least 1");
                    }
                }
                other => anyhow::bail!("unknown flag {other}"),
            }
        }
        let label = match (&label, &out) {
            (Some(l), _) => l.clone(),
            (None, Some(o)) => o
                .file_stem()
                .map_or_default(|s| s.to_string_lossy().into_owned()),
            (None, None) => anyhow::bail!("--label <name> is required (or pass --out <path>)"),
        };
        let out = out.unwrap_or_else(|| PathBuf::from("eval/runs").join(format!("{label}.json")));
        // Explicit ids are all run unless --limit says otherwise; a bare run defaults to two questions.
        let limit = limit.unwrap_or(if ids.is_empty() { 2 } else { ids.len() });
        if limit == 0 {
            anyhow::bail!("--limit must be at least 1");
        }
        if !(max_usd.is_finite() && max_usd >= 0.0) {
            anyhow::bail!("--max-usd must be a finite non-negative number");
        }
        Ok(Self {
            gold: gold.unwrap_or_else(crate::gold::default_path),
            limit,
            ids,
            max_usd,
            out,
            label,
            gold_extraction,
            config,
            grade,
            concurrency,
        })
    }
}

/// The bot's output for one question, as recorded.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Outcome {
    /// A validated verdict.
    Verdict {
        /// Answer text.
        answer: String,
        /// Self-reported confidence.
        confidence: String,
        /// Citations as `Display`ed with the whole quote (`rule 702.19b: "..."`).
        /// Run files from before traced runs cut quotes at
        /// `judge_core::DISPLAY_QUOTE_CHARS`.
        citations: Vec<String>,
        /// Category assigned.
        category: String,
        /// Source assigned (`cr`, `commander`, ...).
        source: String,
        /// CR version validated against.
        cr_version: String,
    },
    /// `judge()` failed.
    Error {
        /// Variant name.
        variant: String,
        /// `Display` text.
        message: String,
    },
}

/// One scored question.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Row {
    /// Gold id.
    pub id: String,
    /// The question text.
    pub question: String,
    /// Gold reference answer.
    pub expected_answer: String,
    /// Gold source label.
    pub expected_source: String,
    /// Gold decisive rule ids, which recall is scored on (in run files from
    /// before the split, every expected id).
    pub expected_rule_ids: Vec<String>,
    /// Gold supporting rule ids: background a good answer may leave out.
    #[serde(default)]
    pub supporting_rule_ids: Vec<String>,
    /// The supporting ids some citation covers. Never a miss.
    #[serde(default)]
    pub supporting_cited: Vec<String>,
    /// What the bot did.
    pub outcome: Outcome,
    /// Rule ids the validated citations reference (empty on error).
    pub cited_rule_ids: Vec<String>,
    /// Citation recall against `expected_rule_ids`.
    pub recall: Recall,
    /// Whether at least one `expected_rule_ids` entry was cited (`recall.hit` non-empty).
    #[serde(default)]
    pub any_expected_cited: bool,
    /// Rule and ruling citation counts (older run files lack them: zero).
    #[serde(default, flatten)]
    pub cites: CiteCounts,
    /// Whether the produced source (or out-of-scope error) matches the gold source.
    pub source_ok: bool,
    /// `true` for a verdict, or for an `OutOfScope` error on an unanswerable gold item.
    pub correct_shape: bool,
    /// Wall time in milliseconds.
    pub elapsed_ms: u128,
    /// Anthropic calls this question made.
    pub calls: u64,
    /// Why the first synthesis attempt was rejected, when it was: the one
    /// retry ran, and `outcome` is its result. Only meaningful in a traced
    /// run ([`Run::traced`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_rejection: Option<Rejection>,
    /// Stub citations dropped from the accepted verdict (D21). Stubs of a
    /// rejected first attempt are not counted.
    #[serde(default)]
    pub stubs_dropped: usize,
    /// Estimated USD this question cost.
    pub usd: f64,
    /// Tokens this question's model calls used; absent in run files from
    /// before they were recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<RowTokens>,
    /// A model's grade of the answer (`eval grade`, D28); absent until graded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade: Option<crate::grade::Grade>,
    /// The unreleased-card note (D42): what the gold question expects and
    /// what the answer noted. Absent when neither names a card, and in run
    /// files from before the note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreleased: Option<UnreleasedCheck>,
    /// The legality citations (D44): the entries the gold question expects
    /// and the ones the answer cited. Absent when neither has any, and in run
    /// files from before the kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legality: Option<LegalityCheck>,
}

/// The legality entries an answer cited against what a gold question expects.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegalityCheck {
    /// The entries the gold question says the answer must cite.
    pub expected: Vec<String>,
    /// The entries the answer cited. Each was checked against the card's
    /// stored legality when the verdict was validated.
    pub cited: Vec<String>,
}

impl LegalityCheck {
    /// Compare the verdict's legality citations with the gold question's list.
    fn of(q: &GoldQuestion, citations: &[judge_core::Citation]) -> Option<Self> {
        let cited: Vec<String> = citations
            .iter()
            .filter_map(|c| match c {
                judge_core::Citation::Legality { quote, .. } => Some(quote.as_ref().to_owned()),
                judge_core::Citation::Rule { .. }
                | judge_core::Citation::ScryfallRuling { .. }
                | judge_core::Citation::OracleText { .. }
                | judge_core::Citation::PriorCall { .. } => None,
            })
            .collect();
        (!q.legality.is_empty() || !cited.is_empty()).then(|| Self {
            expected: q.legality.clone(),
            cited,
        })
    }

    /// Every expected entry was cited. A validated citation of an entry the
    /// question does not list is true of the card, so it is not a miss.
    #[must_use]
    pub fn as_expected(&self) -> bool {
        self.expected.iter().all(|e| self.cited.contains(e))
    }
}

/// The unreleased-card note against what a gold question expects.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreleasedCheck {
    /// The cards the gold question says the answer must note.
    pub expected: Vec<String>,
    /// The cards the answer noted.
    pub noted: Vec<String>,
    /// Expected cards the answer resolved as out, or as covered by the loaded
    /// CR: the question needs re-authoring, not the bot fixing.
    pub stale: Vec<String>,
}

impl UnreleasedCheck {
    /// Compare the verdict's cards with the gold question's list.
    fn of(q: &GoldQuestion, cards: &[judge_core::CardRef]) -> Option<Self> {
        let noted: Vec<String> = cards
            .iter()
            .filter(|c| c.status.noted())
            .map(|c| c.name.clone())
            .collect();
        let stale = q
            .unreleased
            .iter()
            .filter(|name| cards.iter().any(|c| &c.name == *name && !c.status.noted()))
            .cloned()
            .collect();
        (!q.unreleased.is_empty() || !noted.is_empty()).then(|| Self {
            expected: q.unreleased.clone(),
            noted,
            stale,
        })
    }

    /// The answer noted exactly the expected cards.
    #[must_use]
    pub fn as_expected(&self) -> bool {
        let mut a = self.expected.clone();
        let mut b = self.noted.clone();
        a.sort();
        b.sort();
        a == b
    }
}

/// The tokens one question's model calls used, as the provider reported them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowTokens {
    /// Uncached input.
    pub input: u64,
    /// Output, thinking included.
    pub output: u64,
    /// Input read from the prompt cache.
    pub cache_read: u64,
    /// Input written to the prompt cache.
    pub cache_write: u64,
    /// Whether the question's first synthesis call wrote its material to the
    /// cache (cold, as every production question is) rather than reading a
    /// copy another run wrote (warm, billed at a tenth of the price).
    /// `None` when no synthesis call ran or a call reported no usage. Only
    /// meaningful where the provider reports cache writes (the `OpenAI`
    /// backend reports none), so the summary shows `-` for a run in which no
    /// question wrote any.
    pub cold: Option<bool>,
}

impl RowTokens {
    /// Sum what the model calls among `charges` report (embeddings left
    /// out); `None` when none reported tokens.
    #[must_use]
    pub fn of(charges: &[judge_core::Charge]) -> Option<Self> {
        let mut t = Self::default();
        let mut any = false;
        for c in charges
            .iter()
            .filter(|c| c.stage != judge_core::Stage::Embedding)
        {
            if let Some(k) = &c.tokens {
                any = true;
                t.input += k.input;
                t.output += k.output;
                t.cache_read += k.cache_read;
                t.cache_write += k.cache_write;
            }
        }
        t.cold = charges
            .iter()
            .find(|c| c.stage == judge_core::Stage::Synthesis)
            .and_then(|c| c.tokens.as_ref())
            .map(|k| k.cache_write > 0);
        any.then_some(t)
    }
}

/// Which model answered each stage of a run, as `provider/model`, so
/// `show`/`rescore` can compare two providers on the same gold set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunModels {
    /// The extraction model (`gold` when `--gold-extraction` replaced it).
    pub extract: String,
    /// The extraction effort as resolved; absent with the gold extraction
    /// and in run files from before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract_effort: Option<String>,
    /// The synthesis model.
    pub synth: String,
    /// The synthesis effort as resolved (`medium`, `high`, …); absent in run
    /// files from before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synth_effort: Option<String>,
}

/// The run file.
#[derive(Debug, Serialize, Deserialize)]
pub struct Run {
    /// `--label`.
    pub label: String,
    /// Gold file path.
    pub gold: String,
    /// Cap the client was given.
    pub max_usd: f64,
    /// Which models ran; absent in run files from before providers were configurable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<RunModels>,
    /// Whether rows record `first_rejection` and `stubs_dropped`. Older run
    /// files do not, and their empty fields mean "not recorded", not "none".
    #[serde(default)]
    pub traced: bool,
    /// Rows in gold order.
    pub rows: Vec<Row>,
    /// Sum of `usd`.
    pub total_usd: f64,
    /// Sum of `calls`.
    pub total_calls: u64,
    /// A question was refused at the spend cap: the run is cut short, even
    /// when questions in flight beside the refused one filled every row.
    #[serde(default)]
    pub capped: bool,
}

impl Run {
    /// `extract=<provider/model> synth=<provider/model>` for the table and
    /// `show` headers, so two providers' runs compare without opening the
    /// JSON; `models=unknown` for a run file from before that was recorded.
    #[must_use]
    pub fn models_line(&self) -> String {
        self.models.as_ref().map_or_else(
            || "models=unknown".to_owned(),
            |m| {
                let effort = m
                    .synth_effort
                    .as_deref()
                    .map_or_else(String::new, |e| format!(" effort={e}"));
                let extract_effort = m
                    .extract_effort
                    .as_deref()
                    .map_or_else(String::new, |e| format!("@{e}"));
                format!(
                    "extract={}{extract_effort} synth={}{effort}",
                    m.extract, m.synth
                )
            },
        )
    }

    /// `(questions with ≥1 expected id cited, questions expecting any id)`.
    #[must_use]
    pub fn any_expected_cited(&self) -> (usize, usize) {
        let expecting = self.rows.iter().filter(|r| r.recall.expects_any()).count();
        let cited = self.rows.iter().filter(|r| r.any_expected_cited).count();
        (cited, expecting)
    }

    /// Aggregate citation recall over answerable questions' decisive ids.
    #[must_use]
    pub fn recall(&self) -> Option<f64> {
        let hit: usize = self.rows.iter().map(|r| r.recall.hit.len()).sum();
        let total: usize = self
            .rows
            .iter()
            .map(|r| r.recall.hit.len() + r.recall.missed.len())
            .sum();
        if total == 0 {
            return None;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "counts of gold questions, far below 2^53"
        )]
        let f = hit as f64 / total as f64;
        Some(f)
    }
}

/// Pick the questions to run.
fn select<'a>(gold: &'a Gold, opts: &Options) -> Vec<&'a GoldQuestion> {
    gold.questions
        .iter()
        .filter(|q| opts.ids.is_empty() || opts.ids.contains(&q.id))
        .take(opts.limit)
        .collect()
}

/// Run and score; prints the table and writes `opts.out`.
///
/// # Errors
/// DB / client construction, or writing the run file. Per-question failures are recorded, not raised.
pub async fn run(
    pool: PgPool,
    opts: &Options,
) -> anyhow::Result<(Run, Option<crate::grade::Pass>)> {
    let gold = crate::gold::load(&opts.gold)?;
    if let Some(known) = opts
        .ids
        .iter()
        .find(|id| !gold.questions.iter().any(|q| &q.id == *id))
    {
        anyhow::bail!("--ids: no gold question with id {known:?}");
    }
    let config = Config::load_from(opts.config.as_deref())?;
    tracing::info!("{}", config.summary());
    let models = config.models()?;
    // A cloud endpoint with no credentials fails here, before any question is spent on.
    config.probe_auth().await?;
    models.meter().set_max_spend_usd(opts.max_usd)?;
    let meter = models.meter().clone();
    let vectors = config.vectors(pool.clone())?;
    // A definite "vector search on/off" fact in the run's log before any question is spent on.
    if let Some(v) = &vectors {
        v.enabled().await;
    } else {
        tracing::warn!("no embedder; retrieval runs without vector search");
    }
    let run_models = RunModels {
        extract: if opts.gold_extraction {
            "gold".to_owned()
        } else {
            config
                .extract()
                .map_or_default(judge_bot::config::Stage::label)
        },
        extract_effort: (!opts.gold_extraction)
            .then(|| {
                config
                    .extract()
                    .map(|s| format!("{:?}", s.effort).to_lowercase())
            })
            .flatten(),
        synth: config
            .synth()
            .map_or_default(judge_bot::config::Stage::label),
        synth_effort: config
            .synth()
            .map(|s| format!("{:?}", s.effort).to_lowercase()),
    };
    // A fresh marker per run: no run reads the material cache another wrote.
    let deps_config = judge_bot::DepsConfig {
        cache_marker: Some(uuid::Uuid::new_v4().simple().to_string()),
        ..config.deps_config()
    };
    let deps = crate::deps::build(
        pool,
        &models,
        vectors,
        &deps_config,
        &gold,
        opts.gold_extraction,
    )
    .await?;
    let selected = select(&gold, opts);

    let mut rows = Vec::with_capacity(selected.len());
    let mut capped_run = false;
    let deps = &deps;
    crate::concurrent::in_order(
        selected,
        opts.concurrency,
        |q| async move {
            // This question's own tally: exact, whatever else shares the meter.
            let tally = judge_core::Tally::new();
            let question = Question {
                thread_id: q.id.clone(),
                text: q.question.clone(),
            };
            let started = Instant::now();
            let traced = judge_traced(deps, &question, &judge_core::Preceding::none(), &tally).await;
            let elapsed_ms = started.elapsed().as_millis();
            let model_calls = tally.count(judge_core::Stage::Extraction)
                + tally.count(judge_core::Stage::Synthesis)
                + tally.count(judge_core::Stage::ToolRound);
            let row = score_row(
                q,
                &traced,
                elapsed_ms,
                u64::try_from(model_calls).unwrap_or(u64::MAX),
                tally.cost().usd(),
                RowTokens::of(&tally.charges()),
            );
            let capped = matches!(&traced.result, Err(JudgeError::Upstream(e))
                if e.downcast_ref::<LlmError>()
                    .is_some_and(|c| matches!(c, LlmError::SpendCapExceeded { .. })));
            Ok((row, capped))
        },
        |(row, capped)| {
            tracing::info!(id = %row.id, ok = row.correct_shape, usd = format_args!("{:.4}", row.usd), "scored");
            rows.push(row);
            if capped {
                capped_run = true;
                tracing::warn!("spend cap reached; stopping the run");
                return Ok(crate::concurrent::Flow::Stop);
            }
            Ok(crate::concurrent::Flow::Continue)
        },
    )
    .await?;
    let mut run = Run {
        label: opts.label.clone(),
        gold: opts.gold.display().to_string(),
        max_usd: opts.max_usd,
        models: Some(run_models),
        traced: true,
        total_usd: rows.iter().map(|r| r.usd).sum(),
        total_calls: rows.iter().map(|r| r.calls).sum(),
        capped: capped_run,
        rows,
    };
    if let Some(dir) = opts.out.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    crate::grade::write_run(&opts.out, &run)?;
    let pass = if opts.grade {
        let pass = crate::grade::grade_rows(
            &models.synth(),
            &meter,
            &mut run,
            &gold,
            false,
            opts.concurrency,
            |run| crate::grade::write_run(&opts.out, run),
        )
        .await?;
        Some(pass)
    } else {
        None
    };
    print!("{}", table(&run));
    if let Some(pass) = &pass {
        println!("{}", crate::grade::pass_line(pass));
    }
    println!("wrote {}", opts.out.display());
    Ok((run, pass))
}

fn score_row(
    q: &GoldQuestion,
    traced: &Traced,
    elapsed_ms: u128,
    calls: u64,
    usd: f64,
    tokens: Option<RowTokens>,
) -> Row {
    let result = &traced.result;
    let expected_rule_ids = q.ids(Weight::Decisive);
    let supporting_rule_ids = q.ids(Weight::Supporting);
    let (outcome, cited, counts, source_ok, correct_shape) = match result {
        Ok(v) => {
            let cited = score::cited_rule_ids(v.citations());
            let counts = score::cite_counts(v.citations());
            let source = serde_json::to_value(v.source())
                .ok()
                .and_then(|s| s.as_str().map(str::to_owned))
                .unwrap_or_default();
            let outcome = Outcome::Verdict {
                answer: v.answer().to_owned(),
                confidence: format!("{:?}", v.confidence()).to_ascii_lowercase(),
                citations: v.citations().iter().map(|c| format!("{c:#}")).collect(),
                category: v.category().to_string(),
                source,
                cr_version: v.cr_version().to_string(),
            };
            (
                outcome,
                cited,
                counts,
                q.sources.accepts(v.source()),
                q.is_answerable(),
            )
        }
        Err(e) => {
            let variant = match e {
                JudgeError::AmbiguousCards(_) => "AmbiguousCards",
                JudgeError::CardsNotFound(_) => "CardsNotFound",
                JudgeError::OutOfScope(_) => "OutOfScope",
                JudgeError::BadCitation(_) => "BadCitation",
                JudgeError::MalformedCitation(_) => "MalformedCitation",
                JudgeError::EmptyVerdict(_) => "EmptyVerdict",
                JudgeError::UncitedRules(_) => "UncitedRules",
                JudgeError::ToolMisuse(_) => "ToolMisuse",
                JudgeError::LlmRefused => "LlmRefused",
                JudgeError::Upstream(_) => "Upstream",
            };
            let (source_ok, shape) = match e {
                JudgeError::OutOfScope(s) => (q.sources.accepts(*s), !q.is_answerable()),
                _ => (false, false),
            };
            (
                Outcome::Error {
                    variant: variant.into(),
                    message: format!("{e:#}"),
                },
                Vec::new(),
                CiteCounts::default(),
                source_ok,
                shape,
            )
        }
    };
    let (recall, supporting_cited) = if q.is_answerable() {
        let equivalents = q.equivalents();
        (
            score::recall_with(&cited, &expected_rule_ids, &equivalents),
            score::recall_with(&cited, &supporting_rule_ids, &equivalents).hit,
        )
    } else {
        (
            Recall {
                hit: vec![],
                missed: vec![],
            },
            Vec::new(),
        )
    };
    let any_expected_cited = recall.any_hit();
    Row {
        id: q.id.clone(),
        question: q.question.clone(),
        expected_answer: q.expected_answer.clone(),
        expected_source: q.sources.label(),
        expected_rule_ids,
        supporting_rule_ids,
        supporting_cited,
        outcome,
        cited_rule_ids: cited,
        recall,
        any_expected_cited,
        cites: counts,
        source_ok,
        correct_shape,
        elapsed_ms,
        calls,
        usd,
        first_rejection: traced.first_rejection.clone(),
        stubs_dropped: result
            .as_ref()
            .map_or(0, judge_core::Verdict::stubs_dropped),
        tokens,
        grade: None,
        unreleased: match result {
            Ok(v) => UnreleasedCheck::of(q, v.cards()),
            Err(_) => UnreleasedCheck::of(q, &[]),
        },
        legality: match result {
            Ok(v) => LegalityCheck::of(q, v.citations()),
            Err(_) => LegalityCheck::of(q, &[]),
        },
    }
}

/// A rejection's kind as the table shows it.
fn rejection_kind(r: &Rejection) -> &'static str {
    match r {
        Rejection::BadCitation(_) => "citation",
        Rejection::Malformed(_) => "malformed",
        Rejection::Empty(_) => "empty",
        Rejection::Uncited(_) => "uncited",
        Rejection::Tool(_) => "tool",
        Rejection::Oversized { .. } => "oversized",
    }
}

/// Milliseconds → seconds for display.
fn secs(ms: u128) -> f64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "display only; a run never approaches 2^53 ms"
    )]
    let s = ms as f64 / 1000.0;
    s
}

/// Compact per-question table plus totals.
#[must_use]
pub fn table(run: &Run) -> String {
    use std::fmt::Write as _;
    let width = run
        .rows
        .iter()
        .map(|r| r.id.len())
        .max()
        .unwrap_or(8)
        .max(8);
    let mut s = String::new();
    let _ = writeln!(
        s,
        "{:<width$}  {:<14}  {:<9}  {:>6}  {:>5}  {:<3}  {:>5}  {:>5}  {:>5}  {:<3}  {:<3}  {:<11}  {:>7}  {:>5}  {:>8}",
        "question",
        "outcome",
        "retry",
        "recall",
        "supp",
        "any",
        "rules",
        "rlngs",
        "orcl",
        "src",
        "ok",
        "grade",
        "secs",
        "calls",
        "usd"
    );
    for r in &run.rows {
        let outcome = match &r.outcome {
            Outcome::Verdict { confidence, .. } => format!("verdict/{confidence}"),
            Outcome::Error { variant, .. } => variant.clone(),
        };
        let recall = format!(
            "{}/{}",
            r.recall.hit.len(),
            r.recall.hit.len() + r.recall.missed.len()
        );
        let retry = match (&r.first_rejection, run.traced) {
            (Some(rej), _) => rejection_kind(rej),
            (None, true) => "-",
            (None, false) => "?",
        };
        let _ = writeln!(
            s,
            "{:<width$}  {:<14}  {:<9}  {:>6}  {:>5}  {:<3}  {:>5}  {:>5}  {:>5}  {:<3}  {:<3}  {:<11}  {:>7.1}  {:>5}  {:>8.4}",
            r.id,
            outcome,
            retry,
            recall,
            format!(
                "{}/{}",
                r.supporting_cited.len(),
                r.supporting_rule_ids.len()
            ),
            if r.any_expected_cited { "yes" } else { "no" },
            r.cites.n_rule_cites,
            r.cites.n_ruling_cites,
            r.cites.n_oracle_cites,
            if r.source_ok { "yes" } else { "no" },
            if r.correct_shape { "yes" } else { "NO" },
            r.grade
                .as_ref()
                .map_or_else(|| "-".to_owned(), crate::grade::Grade::cell),
            secs(r.elapsed_ms),
            r.calls,
            r.usd
        );
    }
    let ok = run.rows.iter().filter(|r| r.correct_shape).count();
    let src = run.rows.iter().filter(|r| r.source_ok).count();
    let (any, expecting) = run.any_expected_cited();
    let n_rules: usize = run.rows.iter().map(|r| r.cites.n_rule_cites).sum();
    let n_rulings: usize = run.rows.iter().map(|r| r.cites.n_ruling_cites).sum();
    let n_oracle: usize = run.rows.iter().map(|r| r.cites.n_oracle_cites).sum();
    let n_legality: usize = run.rows.iter().map(|r| r.cites.n_legality_cites).sum();
    let supporting: usize = run.rows.iter().map(|r| r.supporting_rule_ids.len()).sum();
    let supporting_cited: usize = run.rows.iter().map(|r| r.supporting_cited.len()).sum();
    let _ = writeln!(
        s,
        "\n{} questions: {ok} correct shape, {src} source match, decisive recall {}, {} calls, TOTAL ${:.4} (cap ${:.2}); {}",
        run.rows.len(),
        run.recall()
            .map_or_else(|| "n/a".to_owned(), |f| format!("{:.1}%", f * 100.0)),
        run.total_calls,
        run.total_usd,
        run.max_usd,
        run.models_line()
    );
    let _ = writeln!(
        s,
        "questions with ≥1 decisive id cited: {any}/{expecting}; supporting ids also cited: {supporting_cited}/{supporting}; {n_rules} rule citations, {n_rulings} ruling citations, {n_oracle} oracle citations, {n_legality} legality citations"
    );
    let _ = writeln!(s, "{}", retries_line(run));
    if let Some(line) = unreleased_line(run) {
        let _ = writeln!(s, "{line}");
    }
    if let Some(line) = legality_line(run) {
        let _ = writeln!(s, "{line}");
    }
    if let Some(line) = crate::grade::totals_line(run) {
        let _ = writeln!(s, "{line}");
    }
    s
}

/// The unreleased-card note (D42) across the run, or `None` when no question
/// expected one and no answer gave one: how many matched, which did not, and
/// which questions are stale.
fn unreleased_line(run: &Run) -> Option<String> {
    use std::fmt::Write as _;
    let checks: Vec<(&str, &UnreleasedCheck)> = run
        .rows
        .iter()
        .filter_map(|r| r.unreleased.as_ref().map(|c| (r.id.as_str(), c)))
        .collect();
    if checks.is_empty() {
        return None;
    }
    let ok = checks.iter().filter(|(_, c)| c.as_expected()).count();
    let mut line = format!("unreleased-card note as expected: {ok}/{}", checks.len());
    let wrong: Vec<&str> = checks
        .iter()
        .filter(|(_, c)| !c.as_expected() && c.stale.is_empty())
        .map(|(id, _)| *id)
        .collect();
    if !wrong.is_empty() {
        let _ = write!(line, "; wrong on {}", wrong.join(", "));
    }
    let stale: Vec<String> = checks
        .iter()
        .filter(|(_, c)| !c.stale.is_empty())
        .map(|(id, c)| format!("{id} ({})", c.stale.join(", ")))
        .collect();
    if !stale.is_empty() {
        let _ = write!(
            line,
            "; STALE, the card is out or the CR covers it now, re-author: {}",
            stale.join(", ")
        );
    }
    Some(line)
}

/// The legality citations (D44) across the run, or `None` when no question
/// expected one and no answer gave one: how many cited every expected entry,
/// and which did not. A miss on a question whose answer was otherwise right
/// usually means a banned list changed: check the entry before the bot.
fn legality_line(run: &Run) -> Option<String> {
    use std::fmt::Write as _;
    let checks: Vec<(&str, &LegalityCheck)> = run
        .rows
        .iter()
        .filter_map(|r| r.legality.as_ref().map(|c| (r.id.as_str(), c)))
        .collect();
    if checks.is_empty() {
        return None;
    }
    let ok = checks.iter().filter(|(_, c)| c.as_expected()).count();
    let mut line = format!("legality entries cited as expected: {ok}/{}", checks.len());
    // Said in the line, since whoever reads a miss needs it then.
    let hint = " (check the cards' entries first: a banned-list change makes the question stale)";
    let wrong: Vec<&str> = checks
        .iter()
        .filter(|(_, c)| !c.as_expected())
        .map(|(id, _)| *id)
        .collect();
    if !wrong.is_empty() {
        let _ = write!(line, "; not on {}{hint}", wrong.join(", "));
    }
    Some(line)
}

/// How many first attempts were rejected, by kind, and the stubs dropped.
fn retries_line(run: &Run) -> String {
    if !run.traced {
        return "retries and dropped stubs: not recorded in this run file".to_owned();
    }
    let mut kinds = std::collections::BTreeMap::<&str, usize>::new();
    for rej in run.rows.iter().filter_map(|r| r.first_rejection.as_ref()) {
        *kinds.entry(rejection_kind(rej)).or_default() += 1;
    }
    let retried: usize = kinds.values().sum();
    let by_kind = if kinds.is_empty() {
        String::new()
    } else {
        format!(
            " ({})",
            kinds
                .iter()
                .map(|(k, n)| format!("{n} {k}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let stubs: usize = run.rows.iter().map(|r| r.stubs_dropped).sum();
    format!(
        "first attempts rejected: {retried}/{}{by_kind}; {stubs} stub citations dropped",
        run.rows.len()
    )
}

/// Re-score a stored run against the CURRENT gold file (equivalence lists and
/// edited expectations apply retroactively; nothing is re-asked of the model).
/// Recomputes each row's recall from its stored `cited_rule_ids` and rewrites
/// the derived columns; the run file itself is not modified.
pub fn rescore(path: &std::path::Path, gold_path: &std::path::Path) -> anyhow::Result<String> {
    Ok(table(&regraded(path, gold_path)?))
}

/// A stored run, its expectations and recall recomputed against the gold file
/// (the stored citations are kept; nothing is re-asked of the model).
fn regraded(path: &std::path::Path, gold_path: &std::path::Path) -> anyhow::Result<Run> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut run: Run =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    let gold = crate::gold::load(gold_path)?;
    regrade(&mut run, &gold);
    Ok(run)
}

/// [`regraded`]'s work on a run already read: every derived column of each
/// row recomputed against `gold`.
fn regrade(run: &mut Run, gold: &crate::gold::Gold) {
    for row in &mut run.rows {
        let Some(q) = gold.questions.iter().find(|q| q.id == row.id) else {
            tracing::warn!(id = %row.id, "row not in gold file; keeping stored recall");
            continue;
        };
        row.expected_rule_ids = q.ids(Weight::Decisive);
        row.supporting_rule_ids = q.ids(Weight::Supporting);
        row.expected_source = q.sources.label();
        // A verdict stores the source it named; an error row stores only its
        // variant, so its stored match stands.
        match &row.outcome {
            Outcome::Verdict { source, .. } => {
                row.correct_shape = q.is_answerable();
                match serde_json::from_value::<judge_core::Source>(source.as_str().into()) {
                    Ok(s) => row.source_ok = q.sources.accepts(s),
                    Err(_) => {
                        tracing::warn!(id = %row.id, source, "stored source unreadable; keeping stored match");
                    }
                }
            }
            Outcome::Error { variant, .. } => {
                row.correct_shape = variant == "OutOfScope" && !q.is_answerable();
            }
        }
        if row
            .grade
            .as_ref()
            .is_some_and(|g| g.reference != q.expected_answer)
        {
            tracing::warn!(id = %row.id, "grade made against an older reference; left out (`grade` makes it again)");
            row.grade = None;
        }
        if q.is_answerable() {
            let equivalents = q.equivalents();
            row.recall =
                score::recall_with(&row.cited_rule_ids, &row.expected_rule_ids, &equivalents);
            row.supporting_cited =
                score::recall_with(&row.cited_rule_ids, &row.supporting_rule_ids, &equivalents).hit;
            row.any_expected_cited = row.recall.any_hit();
        }
    }
}

/// `eval show <run.json>`, graded against the current gold file as
/// [`rescore`] grades it, so its expectations match the table's.
///
/// # Errors
/// If the run or the gold file cannot be read or parsed.
pub fn show(path: &std::path::Path, gold_path: &std::path::Path) -> anyhow::Result<String> {
    use std::fmt::Write as _;
    let run = regraded(path, gold_path)?;
    let mut s = String::new();
    let _ = writeln!(
        s,
        "run {} ({} questions, ${:.4}; {})\n",
        run.label,
        run.rows.len(),
        run.total_usd,
        run.models_line()
    );
    for r in &run.rows {
        let _ = writeln!(
            s,
            "{}\n=== {} [{}] ===",
            "=".repeat(78),
            r.id,
            r.expected_source
        );
        let _ = writeln!(s, "Q: {}\n", r.question.trim());
        let _ = writeln!(
            s,
            "--- expected ({}{}) ---\n{}\n",
            r.expected_rule_ids.join(" "),
            if r.supporting_rule_ids.is_empty() {
                String::new()
            } else {
                format!("; supporting {}", r.supporting_rule_ids.join(" "))
            },
            r.expected_answer.trim()
        );
        match &r.outcome {
            Outcome::Verdict {
                answer,
                confidence,
                citations,
                category,
                source,
                cr_version,
            } => {
                let _ = writeln!(
                    s,
                    "--- bot ({confidence}, {category}, {source}, CR {cr_version}) ---\n{}\n",
                    answer.trim()
                );
                for c in citations {
                    let _ = writeln!(s, "  * {c}");
                }
            }
            Outcome::Error { variant, message } => {
                let _ = writeln!(s, "--- bot: {variant} ---\n{message}");
            }
        }
        if let Some(rej) = &r.first_rejection {
            let _ = writeln!(s, "\nfirst attempt rejected, retried: {rej}");
        }
        if r.stubs_dropped > 0 {
            let _ = writeln!(s, "{} stub citation(s) dropped", r.stubs_dropped);
        }
        let _ = writeln!(
            s,
            "\nrecall {}/{} (missed: {}{})  cites {} rule / {} ruling / {} oracle  source {}  {:.1}s  ${:.4}\n",
            r.recall.hit.len(),
            r.recall.hit.len() + r.recall.missed.len(),
            r.recall.missed.join(" "),
            if r.supporting_rule_ids.is_empty() {
                String::new()
            } else {
                format!(
                    "; supporting cited {}/{}: {}",
                    r.supporting_cited.len(),
                    r.supporting_rule_ids.len(),
                    r.supporting_cited.join(" ")
                )
            },
            r.cites.n_rule_cites,
            r.cites.n_ruling_cites,
            r.cites.n_oracle_cites,
            if r.source_ok { "ok" } else { "MISMATCH" },
            secs(r.elapsed_ms),
            r.usd
        );
        if let Some(g) = &r.grade {
            let _ = writeln!(s, "{}", crate::grade::show_block(g));
        }
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_question_is_cold_when_its_first_synthesis_call_wrote_the_cache() {
        let charge = |stage, read, write| judge_core::Charge {
            stage,
            provider: "anthropic".into(),
            model: "m".into(),
            tokens: Some(judge_core::Tokens {
                input: 10,
                output: 5,
                cache_read: read,
                cache_write: write,
            }),
            cost: judge_core::Cost::ZERO,
        };
        let cold = RowTokens::of(&[
            charge(judge_core::Stage::Extraction, 100, 0),
            charge(judge_core::Stage::Synthesis, 4000, 9000),
            charge(judge_core::Stage::ToolRound, 13000, 0),
        ]);
        assert_eq!(
            cold,
            Some(RowTokens {
                input: 30,
                output: 15,
                cache_read: 17100,
                cache_write: 9000,
                cold: Some(true),
            })
        );
        let with_embedding = RowTokens::of(&[
            charge(judge_core::Stage::Embedding, 0, 0),
            charge(judge_core::Stage::Synthesis, 4000, 9000),
        ]);
        assert_eq!(
            with_embedding.map(|t| t.input),
            Some(10),
            "embeddings left out"
        );
        let warm = RowTokens::of(&[charge(judge_core::Stage::Synthesis, 13000, 0)]);
        assert_eq!(warm.and_then(|t| t.cold), Some(false));
        assert_eq!(RowTokens::of(&[]), None);
    }

    use super::*;

    /// Every key path in `v`, arrays folded to `[]`.
    fn key_paths(v: &serde_json::Value, at: &str, out: &mut std::collections::BTreeSet<String>) {
        match v {
            serde_json::Value::Object(m) => {
                for (k, v) in m {
                    let path = format!("{at}.{k}");
                    out.insert(path.clone());
                    key_paths(v, &path, out);
                }
            }
            serde_json::Value::Array(a) => {
                for v in a {
                    key_paths(v, &format!("{at}[]"), out);
                }
            }
            _ => {}
        }
    }

    /// `grade` rewrites a run file whole, so a field the types do not know
    /// would be dropped. The published runs are the files that matter.
    #[test]
    fn published_runs_round_trip_without_losing_a_field() -> anyhow::Result<()> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../eval/published");
        let mut checked = 0;
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
            let run: Run = serde_json::from_value(raw.clone())?;
            let (mut before, mut after) = Default::default();
            key_paths(&raw, "", &mut before);
            key_paths(&serde_json::to_value(&run)?, "", &mut after);
            let lost: Vec<&String> = before.difference(&after).collect();
            assert!(lost.is_empty(), "{}: {lost:?}", path.display());
            checked += 1;
        }
        assert!(checked > 0, "no published runs under {}", dir.display());
        Ok(())
    }

    #[test]
    fn parse_defaults_and_flags() -> anyhow::Result<()> {
        let o = Options::parse(["--label", "smoke"].iter().map(|s| (*s).to_owned()))?;
        assert_eq!(o.limit, 2);
        assert!((o.max_usd - 2.0).abs() < f64::EPSILON);
        assert_eq!(o.out, PathBuf::from("eval/runs/smoke.json"));
        let o = Options::parse(
            [
                "--limit",
                "5",
                "--ids",
                "a, b",
                "--max-usd",
                "0.5",
                "--out",
                "x/y.json",
            ]
            .iter()
            .map(|s| (*s).to_owned()),
        )?;
        assert_eq!((o.limit, o.ids.len(), o.label.as_str()), (5, 2, "y"));
        // --ids without --limit runs every listed id.
        let o = Options::parse(
            ["--label", "l", "--ids", "a,b,c,d,e"]
                .iter()
                .map(|s| (*s).to_owned()),
        )?;
        assert_eq!(o.limit, 5);
        assert!(Options::parse(std::iter::empty()).is_err());
        assert!(Options::parse(["--bogus"].iter().map(|s| (*s).to_owned())).is_err());
        assert!(
            Options::parse(
                ["--label", "l", "--limit", "0"]
                    .iter()
                    .map(|s| (*s).to_owned())
            )
            .is_err()
        );
        assert!(
            Options::parse(
                ["--label", "l", "--max-usd", "nan"]
                    .iter()
                    .map(|s| (*s).to_owned())
            )
            .is_err()
        );
        assert!(
            Options::parse(
                ["--label", "l", "--max-usd", "-1"]
                    .iter()
                    .map(|s| (*s).to_owned())
            )
            .is_err()
        );
        Ok(())
    }

    fn expected(id: &str, weight: Weight) -> anyhow::Result<crate::gold::Expected> {
        Ok(crate::gold::Expected {
            id: judge_core::RuleId::try_new(id.to_owned())?,
            weight,
            equivalents: vec![],
        })
    }

    /// A result with no first rejection.
    fn untraced(result: Result<judge_core::Verdict<judge_core::Validated>, JudgeError>) -> Traced {
        Traced {
            result,
            attempts: vec![],
            first_rejection: None,
            context: None,
        }
    }

    #[test]
    fn out_of_scope_error_counts_as_correct() {
        let q = GoldQuestion {
            id: "t".into(),
            question: "q".into(),
            cards: vec![],
            nicknames_used: vec![],
            categories: vec![],
            sources: crate::gold::Sources::single(judge_core::Source::Tournament),
            expected: vec![],
            expected_answer: String::new(),
            unreleased: Vec::new(),
            fixture_cards: Vec::new(),
            legality: vec![],
        };
        let r = score_row(
            &q,
            &untraced(Err(JudgeError::OutOfScope(judge_core::Source::Tournament))),
            1,
            1,
            0.01,
            None,
        );
        assert!(r.correct_shape && r.source_ok);
        let r = score_row(
            &q,
            &untraced(Err(JudgeError::OutOfScope(judge_core::Source::OutOfScope))),
            1,
            1,
            0.01,
            None,
        );
        assert!(r.correct_shape && !r.source_ok);
        let r = score_row(&q, &untraced(Err(JudgeError::LlmRefused)), 1, 1, 0.01, None);
        assert!(!r.correct_shape);
        let run = Run {
            label: "l".into(),
            gold: "g".into(),
            max_usd: 1.0,
            models: None,
            traced: false,
            rows: vec![r],
            total_usd: 0.01,
            total_calls: 1,
            capped: false,
        };
        assert!(table(&run).contains("TOTAL $0.0100"));
        assert!(
            table(&run).contains("(cap $1.00); models=unknown"),
            "{}",
            table(&run)
        );
        assert!(
            table(&run).contains("questions with ≥1 decisive id cited: 0/0"),
            "{}",
            table(&run)
        );
        let with_models = Run {
            models: Some(RunModels {
                extract: "ollama/qwen3:8b".into(),
                extract_effort: None,
                synth: "anthropic/claude-opus-5-5".into(),
                synth_effort: Some("medium".into()),
            }),
            ..run
        };
        assert!(
            table(&with_models).contains(
                "(cap $1.00); extract=ollama/qwen3:8b synth=anthropic/claude-opus-5-5 effort=medium"
            ),
            "{}",
            table(&with_models)
        );
    }

    #[test]
    fn verdict_rows_count_cites_and_any_expected() -> anyhow::Result<()> {
        use judge_core::{
            AnswerableSource, Category, Citation, Confidence, Context, CrVersion, RuleChunk,
            RuleId, Verdict,
        };
        let q = GoldQuestion {
            id: "t".into(),
            question: "q".into(),
            cards: vec![],
            nicknames_used: vec![],
            categories: vec![],
            sources: crate::gold::Sources::single(judge_core::Source::Cr),
            expected: vec![
                expected("702.15", Weight::Decisive)?,
                expected("100.2", Weight::Decisive)?,
                expected("702.15b", Weight::Supporting)?,
                expected("100.1", Weight::Supporting)?,
            ],
            expected_answer: String::new(),
            unreleased: Vec::new(),
            fixture_cards: Vec::new(),
            legality: vec![],
        };
        let ctx = Context {
            rules: vec![RuleChunk {
                id: RuleId::try_new("702.15b".to_owned())?,
                parent_id: None,
                subsection: RuleId::try_new("702".to_owned())?,
                heading: "Lifelink".into(),
                body: "gain that much life".into(),
                examples: vec![],
                cr_version: CrVersion::try_new("20250801".to_owned())?,
            }],
            ..Context::default()
        };
        let v = Verdict::new(
            "Lifelink causes its controller to gain that much life at the same time.".into(),
            Confidence::High,
            vec![Citation::Rule {
                id: RuleId::try_new("702.15b".to_owned())?,
                quote: judge_core::Quote::try_new("gain that much life")?,
            }],
            Category::KeywordAbilities,
        )
        .validate(&ctx, AnswerableSource::Cr)?;
        let r = score_row(&q, &untraced(Ok(v)), 1, 1, 0.01, None);
        assert!(r.any_expected_cited);
        assert_eq!((r.cites.n_rule_cites, r.cites.n_ruling_cites), (1, 0));
        assert_eq!(r.recall.missed, vec!["100.2".to_owned()]);
        let run = Run {
            label: "l".into(),
            gold: "g".into(),
            max_usd: 1.0,
            models: None,
            traced: false,
            rows: vec![r],
            total_usd: 0.01,
            total_calls: 1,
            capped: false,
        };
        assert_eq!(run.any_expected_cited(), (1, 1));
        let t = table(&run);
        assert!(t.contains("questions with ≥1 decisive id cited: 1/1; supporting ids also cited: 1/2; 1 rule citations, 0 ruling citations, 0 oracle citations, 0 legality citations"), "{t}");
        // Old run files without the new fields still load.
        let json = serde_json::to_string(&run)?
            .replace(",\"any_expected_cited\":true", "")
            .replace(",\"n_rule_cites\":1", "");
        let old: Run = serde_json::from_str(&json)?;
        assert!(!old.rows.first().is_some_and(|r| r.any_expected_cited));
        Ok(())
    }

    /// A traced run records why the first attempt was rejected and the
    /// stubs dropped, and keeps a long quote whole; an older run file says
    /// it recorded neither rather than showing none.
    #[test]
    fn a_traced_row_records_the_retry_the_stubs_and_whole_quotes()
    -> Result<(), Box<dyn std::error::Error>> {
        use judge_core::{
            AnswerableSource, Category, Citation, Confidence, Context, CrVersion, RuleChunk,
            RuleId, Verdict,
        };
        let q = GoldQuestion {
            id: "t".into(),
            question: "q".into(),
            cards: vec![],
            nicknames_used: vec![],
            categories: vec![],
            sources: crate::gold::Sources::single(judge_core::Source::Cr),
            expected: vec![expected("702.15", Weight::Decisive)?],
            expected_answer: String::new(),
            unreleased: Vec::new(),
            fixture_cards: Vec::new(),
            legality: vec![],
        };
        let long = "gain that much life ".repeat(20);
        let ctx = Context {
            rules: vec![RuleChunk {
                id: RuleId::try_new("702.15b".to_owned())?,
                parent_id: None,
                subsection: RuleId::try_new("702".to_owned())?,
                heading: "Lifelink".into(),
                body: long.clone(),
                examples: vec![],
                cr_version: CrVersion::try_new("20250801".to_owned())?,
            }],
            ..Context::default()
        };
        let rule = |quote: &str| -> Result<Citation, Box<dyn std::error::Error>> {
            Ok(Citation::Rule {
                id: RuleId::try_new("702.15b".to_owned())?,
                quote: judge_core::Quote::try_new(quote)?,
            })
        };
        let v = Verdict::new(
            "Lifelink causes its controller to gain that much life at the same time.".into(),
            Confidence::High,
            vec![rule(long.trim())?, rule("placeholder")?],
            Category::KeywordAbilities,
        )
        .validate(&ctx, AnswerableSource::Cr)?;
        let first = Rejection::Tool(judge_core::ToolMisuse::SecondRound { ids: vec![] });
        let r = score_row(
            &q,
            &Traced {
                result: Ok(v),
                first_rejection: Some(first.clone()),
                attempts: vec![],
                context: None,
            },
            1,
            1,
            0.01,
            None,
        );
        assert_eq!(r.first_rejection, Some(first));
        assert_eq!(r.stubs_dropped, 1);
        let Outcome::Verdict { citations, .. } = &r.outcome else {
            return Err("a verdict".into());
        };
        assert!(
            citations
                .first()
                .is_some_and(|c| c.contains(long.trim()) && !c.contains('…'))
        );
        let mut run = Run {
            label: "l".into(),
            gold: "g".into(),
            max_usd: 1.0,
            models: None,
            traced: true,
            rows: vec![r],
            total_usd: 0.01,
            total_calls: 1,
            capped: false,
        };
        let t = table(&run);
        assert!(t.contains("verdict/high    tool"), "{t}");
        assert!(
            t.contains("first attempts rejected: 1/1 (1 tool); 1 stub citations dropped"),
            "{t}"
        );
        // Round-trips, and a file from before tracing says so.
        let back: Run = serde_json::from_str(&serde_json::to_string(&run)?)?;
        assert_eq!(back.rows.first().map(|r| r.stubs_dropped), Some(1));
        run.traced = false;
        if let Some(r) = run.rows.first_mut() {
            r.first_rejection = None;
        }
        let t = table(&run);
        assert!(t.contains("verdict/high    ?"), "{t}");
        assert!(t.contains("not recorded"), "{t}");
        Ok(())
    }

    #[test]
    fn rescore_recomputes_the_source_columns() -> anyhow::Result<()> {
        let row = |id: &str, outcome: &str, source_ok: bool| -> anyhow::Result<Row> {
            Ok(serde_json::from_str(&format!(
                r#"{{"id": "{id}", "question": "q", "expected_answer": "a", "expected_source": "CR",
                    "expected_rule_ids": [], "outcome": {outcome},
                    "cited_rule_ids": [], "recall": {{"hit": [], "missed": []}},
                    "source_ok": {source_ok}, "correct_shape": true, "elapsed_ms": 1, "calls": 1, "usd": 0.01}}"#
            ))?)
        };
        let verdict = |source: &str| {
            format!(
                r#"{{"kind": "verdict", "answer": "a", "confidence": "high", "citations": [],
                    "category": "c", "source": "{source}", "cr_version": "v"}}"#
            )
        };
        let gold: crate::gold::Gold = serde_yaml_ng::from_str(
            "questions:\n\
             - {id: two, question: q, source: [Commander, CR]}\n\
             - {id: one, question: q, source: CR}\n\
             - {id: out, question: q, source: Tournament}\n",
        )?;
        let mut run = Run {
            label: "l".into(),
            gold: "g".into(),
            max_usd: 1.0,
            models: None,
            traced: false,
            rows: vec![
                row("two", &verdict("cr"), false)?,
                row("one", &verdict("commander"), true)?,
                row("out", &verdict("cr"), false)?,
                row("one", &verdict(""), true)?,
            ],
            total_usd: 0.04,
            total_calls: 4,
            capped: false,
        };
        regrade(&mut run, &gold);
        let cols: Vec<_> = run
            .rows
            .iter()
            .map(|r| (r.expected_source.as_str(), r.source_ok, r.correct_shape))
            .collect();
        assert_eq!(
            cols,
            vec![
                ("Commander | CR", true, true),
                ("CR", false, true),
                ("Tournament", false, false),
                // An unreadable stored source keeps its stored match.
                ("CR", true, true),
            ]
        );
        Ok(())
    }

    #[test]
    fn legacy_row_without_cite_fields_loads_with_defaults() -> anyhow::Result<()> {
        // A row as written before `any_expected_cited` / `n_rule_cites` / `n_ruling_cites` existed.
        let json = r#"{
            "id": "g1", "question": "q", "expected_answer": "a", "expected_source": "CR",
            "expected_rule_ids": ["702.15"],
            "outcome": {"kind": "error", "variant": "LlmRefused", "message": "refused"},
            "cited_rule_ids": [], "recall": {"hit": [], "missed": ["702.15"]},
            "source_ok": false, "correct_shape": false, "elapsed_ms": 12, "calls": 1, "usd": 0.01
        }"#;
        let row: Row = serde_json::from_str(json)?;
        assert!(!row.any_expected_cited);
        assert_eq!(row.cites, CiteCounts::default());
        assert_eq!(row.recall.missed, vec!["702.15".to_owned()]);
        Ok(())
    }
}
