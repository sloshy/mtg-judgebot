//! `eval` — offline scoring against `eval/gold.yaml`. Needs `DATABASE_URL`
//! (read from the environment or `.env`) and an ingested database; no API key.
//!
//! `eval recall [--vectors] [path/to/gold.yaml]`: for every CR/Commander
//! question, resolves its card names and nicknames, runs the retriever with the
//! gold categories and reports which expected rule ids (decisive and supporting) the synthesis prompt
//! shows under the production budget (and which were retrieved but cut). No
//! embedder unless `--vectors`, which embeds each question with the configured
//! one (a fraction of a cent for the gold set). Exits non-zero if aggregate
//! retrieved recall is below 90% or shown recall below 75%.
//!
//! `eval rescore <run.json> | answer --label L [--limit N] [--ids a,b] [--max-usd X] [--out p] [--gold p] [--config judge.toml]`:
//! runs the full `judge()` pipeline (live model calls on the configured
//! providers, capped at `--max-usd`, default $2.00) over at most `--limit`
//! (default 2) gold questions and writes `eval/runs/L.json`, recording which
//! model answered each stage.
//!
//! `--grade` grades the answers after the run, as `grade` does.
//!
//! `eval grade <run.json> [--max-usd X] [--config judge.toml] [--gold p] [--force]`:
//! the configured synthesis model grades each stored answer against its
//! quotes and the gold reference (D28, live calls capped at `--max-usd`,
//! default $1.00), written back into the run file. Already graded rows are
//! skipped unless `--force`, so a capped pass resumes.
//!
//! `eval show <run.json>`: expected vs. bot answers side by side, graded
//! against the current gold file as `rescore` grades it, with any grade.
//!
//! `eval sweep <plan.toml> [--dry-run] [--summary] [--only k,k] [--repeats N] [--max-usd X] [--concurrency N] [--parallel N]`:
//! a models × efforts grid for the extraction stage alone, the synthesis
//! stage on the gold extraction, and named end-to-end configurations, each
//! run `repeats` times under one spend cap, graded by one fixed model and
//! averaged into `eval/runs/sweep-<label>/summary.md`. Resumable (see
//! `sweep.rs`); `eval/sweeps/` holds the plans.

mod answer;
mod categories;
mod concurrent;
mod deps;
mod fixtures;
mod gold;
mod grade;
mod recall;
mod score;
mod sweep;

use std::process::ExitCode;

use anyhow::Context as _;

/// The retrieval gate from ARCHITECTURE.md §6 step 4: expected rules retrieved at all.
const RECALL_GATE: f64 = 0.90;
/// Expected rules the synthesis prompt shows under the production budget.
/// 54/67 (81%) on the gold set when this gate was added, from 29/67 (43%)
/// before the sources were ranked. Set a few ids below that on purpose, so a CR
/// update that shifts one rank does not turn it red, while a regression of the
/// kind it was added for (every slot taken by one low-value category) does.
const SHOWN_GATE: f64 = 0.75;

#[tokio::main]
async fn main() -> ExitCode {
    // A missing .env is fine; a malformed one is not.
    match dotenvy::dotenv() {
        Ok(_) | Err(dotenvy::Error::Io(_)) => {}
        Err(e) => {
            eprintln!("error: load .env: {e}");
            return ExitCode::FAILURE;
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,sqlx=warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    match run().await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> anyhow::Error {
    anyhow::anyhow!(
        "usage:\n  eval recall [--vectors] [gold.yaml]\n  eval rescore <run.json> | answer --label <name> [--limit N] [--ids a,b] [--max-usd X] [--out path] [--gold path] [--gold-extraction] [--grade] [--config judge.toml] [--concurrency N]\n  eval grade <run.json> [--max-usd X] [--config judge.toml] [--gold path] [--force] [--concurrency N]\n  eval show <run.json>\n  eval sweep <plan.toml> [--dry-run] [--summary] [--only extract,synth,pipeline] [--repeats N] [--max-usd X] [--concurrency N] [--parallel N]"
    )
}

/// `Ok(true)` when the run passed its gate.
async fn run() -> anyhow::Result<bool> {
    let mut args = std::env::args().skip(1);
    let cmd = args.next().ok_or_else(usage)?;
    if ["--help", "-h", "help"].contains(&cmd.as_str()) {
        println!("{}", usage());
        return Ok(true);
    }
    match cmd.as_str() {
        "recall" => {
            let mut rest: Vec<String> = args.collect();
            let with_vectors = rest.iter().any(|a| a == "--vectors");
            rest.retain(|a| a != "--vectors");
            let path = rest
                .first()
                .map_or_else(gold::default_path, std::path::PathBuf::from);
            let gold = gold::load(&path)?;
            let pool = connect(1).await?;
            let vectors = if with_vectors {
                let config = judge_bot::config::Config::load()?;
                Some(
                    config
                        .vectors(pool.clone())?
                        .ok_or_else(|| anyhow::anyhow!("--vectors: no embedder configured"))?,
                )
            } else {
                None
            };
            let report = recall::run(&pool, &gold, vectors).await?;
            print!("{report}");
            Ok(report.retrieved() >= RECALL_GATE && report.recall() >= SHOWN_GATE)
        }
        "answer" => {
            let opts = answer::Options::parse(args)?;
            let pool = connect(opts.concurrency).await?;
            let (run, pass) = answer::run(pool, &opts).await?;
            Ok(run.rows.iter().all(|r| r.correct_shape)
                && pass.as_ref().is_none_or(grade::Pass::complete))
        }
        "grade" => {
            let opts = grade::Options::parse(args)?;
            let (_, pass) = grade::run(&opts).await?;
            Ok(pass.complete())
        }
        "sweep" => {
            let opts = sweep::Options::parse(args)?;
            sweep::run(&opts).await
        }
        "show" => {
            let path = args.next().ok_or_else(usage)?;
            print!(
                "{}",
                answer::show(std::path::Path::new(&path), &gold::default_path())?
            );
            Ok(true)
        }
        "rescore" => {
            let path = args.next().ok_or_else(usage)?;
            print!(
                "{}",
                answer::rescore(std::path::Path::new(&path), &gold::default_path())?
            );
            Ok(true)
        }
        _ => Err(usage()),
    }
}

/// Names another database on `DATABASE_URL`'s server to run against. Stored
/// calls are shown to the model as examples, so a measured run wants a copy
/// that has none, and this way nobody has to handle the URL's password.
const DATABASE_VAR: &str = "EVAL_DATABASE";

/// A pool with room for `concurrency` questions in flight at once.
pub(crate) async fn connect(concurrency: usize) -> anyhow::Result<sqlx::PgPool> {
    let database_url = judge_llm::env::secret("DATABASE_URL", judge_llm::env::process)?
        .context("DATABASE_URL is not set")?;
    // Retrieval runs several queries at once per question; the long acquire
    // timeout lets a busy pool queue them rather than fail a question.
    let size = u32::try_from(concurrency.saturating_mul(2).saturating_add(3)).unwrap_or(u32::MAX);
    let mut options: sqlx::postgres::PgConnectOptions = database_url
        .parse()
        .context("DATABASE_URL does not parse")?;
    if let Some(name) = judge_llm::env::process(DATABASE_VAR).filter(|name| !name.trim().is_empty())
    {
        options = options.database(name.trim());
    }
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(size.max(4))
        .acquire_timeout(std::time::Duration::from_secs(120))
        .connect_with(options)
        .await
        .context("connecting to DATABASE_URL")?;
    // Asked of the server, not read off the URL: a malformed URL can parse
    // with part of its password as the database name.
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await
        .context("reading the database's name")?;
    tracing::info!(%database, "eval database");
    Ok(pool)
}
