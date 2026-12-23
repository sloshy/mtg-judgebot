//! `judgebot ingest` — Scryfall bulk sync, CR parser, alias loader, embedding:
//! argument parsing over the steps in `judge_bot::ingest`, where they live so
//! that the long-running roles can run them too.
//!
//! ```text
//! judgebot ingest cards                 # Scryfall bulk: cards, card_faces, printed_names, rulings
//! judgebot ingest rules <path-or-url>   # Comprehensive Rules txt -> rules + glossary
//! judgebot ingest rules latest          # the release linked from Wizards' rules page, if newer than the DB
//! judgebot ingest aliases [yaml]        # nicknames -> card_aliases: the built-in list with the operator's
//!                                       #   changes over it. A file replaces those changes, --clear drops
//!                                       #   them, --changes prints them as such a file and loads nothing
//! judgebot ingest notes [yaml]          # nightmare-card notes -> card_notes (likewise)
//! judgebot ingest embed                 # fill NULL embeddings on rules/glossary/calls via the configured embedder
//! judgebot ingest reembed [--yes] [--clear]  # make the database hold the configured embedder's space: switch
//!                                       #   and re-embed all when it holds another, else fill what is empty
//!                                       #   (--clear: redo all)
//! judgebot ingest emoji                 # Scryfall card symbols -> the bot's Discord application emoji
//! judgebot ingest retire                # retire/restore calls by whether their citations still hold
//! judgebot ingest prune                 # delete calls older than JUDGE_CALL_RETENTION_DAYS, with their ratings
//! judgebot ingest migrate               # apply the embedded schema migrations (the serving roles do this at
//!                                       #   startup; this is for an empty database, or JUDGE_AUTO_MIGRATE=false)
//! judgebot ingest refresh               # cards, rules latest, lists, prune, sweep, retire, embed, emoji — the scheduled job
//! judgebot ingest upgrade               # print what this binary's pending migrations are (`upgrade: in-place`,
//!                                       #   `upgrade: major` or `upgrade: major-from-1.x`, after
//!                                       #   `auto-migrate: off` when JUDGE_AUTO_MIGRATE is), changing nothing;
//!                                       #   scripts/deploy.sh asks the new image before it deploys
//! ```
//!
//! `refresh` is what an operator's own cron runs (`scripts/refresh-data.sh`,
//! docs/DEPLOYMENT.md). Every step is idempotent and each runs even if an earlier
//! one failed — a Scryfall outage must not delay a CR release — and the exit status
//! is non-zero if any step failed, so the scheduler's failure hook fires. The run
//! is recorded in `refresh_runs` as `manual`.
//!
//! Every command that writes data first takes the refresh lease (a database
//! advisory lock, `judge_bot::lease`), waiting for a run in progress, so
//! a manual step or a cron run never overlaps another; [`Leased`] lists them.
//! `init` takes it itself after migrating; `migrate` has its own lock; `emoji`
//! writes no database.
//!
//! `DATABASE_URL` is read from the environment (a `.env` file is honoured); the
//! embedder comes from `judge.toml` / `VOYAGE_API_KEY` through `judge_bot::config`,
//! the same loader the serving roles use, so `embed` writes the space they query.
//!
//! Every embedding is behind the spend cap: the command makes one meter from
//! `JUDGE_MAX_USD` and runs the spend ledger on it (`judge_bot::budget`, with
//! `JUDGE_BUDGET_PERIOD`) like a serving process, so a re-embed counts toward
//! the period the bot is capped by and shows in `judge-cli stats`. The ledger
//! is written once more as the command exits. A run larger than what is left
//! fails at the cap with what it embedded kept; `JUDGE_MAX_USD=… judgebot
//! ingest reembed --yes` raises the cap for that run alone.
//! `emoji` needs no database at all, only `DISCORD_TOKEN`.
//! Downloads are cached under `INGEST_CACHE_DIR` (default `.cache/`).

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use judge_bot::budget::{self, Budget};
use judge_bot::ingest::{
    Caller, Embedder, RefreshLease, cache_dir, connect, cr, embed, embedder_from_config, emoji,
    ensure_writable, init, lease,
    lists::{self, Changes, Edit, List},
    prune, reembed, refresh, retire, schema, scryfall,
};
use judge_llm::SpendMeter;
use sqlx::PgPool;

#[derive(Debug)]
pub enum Command {
    /// Migrates under its own lock, then takes the lease for the rest.
    Init,
    /// Its own lock, and runs before any table exists.
    Migrate,
    /// Reads only: what this binary's pending migrations are, for
    /// `scripts/deploy.sh`.
    Upgrade,
    /// Scryfall and Discord only; must work with no `DATABASE_URL`.
    Emoji,
    /// Reads only: prints the operator's changes to a curated list.
    Changes(List),
    /// Writes data: runs under the refresh lease.
    Leased(Leased),
}

impl Command {
    /// Whether standard output is the command's result, to be redirected to
    /// a file, so log lines must not go there.
    #[must_use]
    pub const fn prints_a_file(&self) -> bool {
        matches!(self, Self::Changes(_))
    }
}

/// The commands that write data, each run under the refresh lease.
#[derive(Debug)]
pub enum Leased {
    Cards,
    Rules {
        source: String,
    },
    List {
        list: List,
        source: ChangeSource,
    },
    Embed,
    /// The dry run too, to keep it simple: it waits for a run in progress
    /// rather than report counts that run is changing.
    Reembed {
        yes: bool,
        clear: bool,
    },
    Retire,
    Prune,
    Refresh,
}

/// What `refresh_runs.process` says ran a refresh from this command line.
const PROCESS: &str = "ingest";

/// Where the operator's changes to a curated list come from.
#[derive(Debug, PartialEq, Eq)]
pub enum ChangeSource {
    /// The ones on record stay.
    Kept,
    /// A file replaces them.
    File(PathBuf),
    /// None: the built-in copy as it is.
    Cleared,
}

impl ChangeSource {
    fn read(&self, list: List) -> Result<Edit> {
        match self {
            Self::Kept => Ok(Edit::Keep),
            Self::Cleared => Ok(Edit::Replace(Changes::default())),
            Self::File(path) => std::fs::read_to_string(path)
                .map_err(anyhow::Error::from)
                .and_then(|text| Changes::parse(list, &text))
                .map(Edit::Replace)
                .with_context(|| format!("reading {}", path.display())),
        }
    }
}

/// The arguments after `aliases` or `notes`: at most one.
fn list_command(list: List, mut args: impl Iterator<Item = String>) -> Result<Command> {
    let usage = || {
        let name = list.name();
        anyhow::anyhow!("usage: judgebot ingest {name} [<yaml> | --clear | --changes]")
    };
    let arg = args.next();
    if args.next().is_some() {
        return Err(usage());
    }
    let source = match arg.as_deref() {
        None => ChangeSource::Kept,
        Some("--changes") => return Ok(Command::Changes(list)),
        Some("--clear") => ChangeSource::Cleared,
        Some(flag) if flag.starts_with('-') => return Err(usage()),
        Some(path) => ChangeSource::File(PathBuf::from(path)),
    };
    Ok(Command::Leased(Leased::List { list, source }))
}

/// The `rules` argument that means "whatever Wizards currently publishes".
const LATEST: &str = "latest";

/// The usage an error quotes: English, as every error is (`--help` prints
/// the catalog's, in the reader's language).
pub const USAGE: &str = crate::catalog::EN.ingest_usage;

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Command> {
    let leased = |l| Ok(Command::Leased(l));
    match args.next().as_deref() {
        Some("cards") => leased(Leased::Cards),
        Some("rules") => leased(Leased::Rules {
            source: args.next().ok_or_else(|| {
                anyhow::anyhow!("usage: judgebot ingest rules <path-or-url | latest>")
            })?,
        }),
        Some("aliases") => list_command(List::Aliases, args),
        Some("notes") => list_command(List::Notes, args),
        Some("init") => Ok(Command::Init),
        Some("embed") => leased(Leased::Embed),
        Some("reembed") => {
            let (mut yes, mut clear) = (false, false);
            for flag in args {
                match flag.as_str() {
                    "--yes" => yes = true,
                    "--clear" => clear = true,
                    other => anyhow::bail!(
                        "usage: judgebot ingest reembed [--yes] [--clear] (got {other:?}); --yes: do it, not a dry run; \
                         --clear: clear and re-pay every vector even when the database already holds the configured space"
                    ),
                }
            }
            leased(Leased::Reembed { yes, clear })
        }
        Some("emoji") => Ok(Command::Emoji),
        Some("retire") => leased(Leased::Retire),
        Some("prune") => leased(Leased::Prune),
        Some("migrate") => Ok(Command::Migrate),
        Some("upgrade") => Ok(Command::Upgrade),
        Some("refresh") => leased(Leased::Refresh),
        other => anyhow::bail!("{USAGE} (got {other:?})"),
    }
}

/// What the ingest command line asked for.
#[derive(Debug)]
pub enum Launch {
    /// Print [`USAGE`] and exit successfully.
    Help,
    /// Run this command.
    Run(Command),
}

/// Parse the arguments after `ingest`. Help and a
/// typo need no database, no `.env` and no logging.
///
/// # Errors
/// An argument that is not UTF-8 (a path must not be altered to fit), or one
/// this command line does not take, with the usage.
pub fn parse(args: Vec<OsString>) -> Result<Launch> {
    let args = args
        .into_iter()
        .map(|a| {
            a.into_string().map_err(|a| {
                anyhow::anyhow!("argument {:?} is not UTF-8\n\n{USAGE}", a.to_string_lossy())
            })
        })
        .collect::<Result<Vec<String>>>()?;
    if args
        .first()
        .is_some_and(|a| ["--help", "-h", "help"].contains(&a.as_str()))
    {
        return Ok(Launch::Help);
    }
    parse_args(args.into_iter()).map(Launch::Run)
}

/// Run `cmd`. The caller has loaded `.env` and started logging.
///
/// # Errors
/// The command's own failure; for `refresh`, any step's.
pub async fn run(cmd: Command) -> Result<()> {
    let cache_dir = cache_dir();
    tracing::info!(?cmd, cache_dir = %cache_dir.display(), categories = judge_core::Category::ALL.len(), "ingest");
    // The pool is opened per arm rather than up front: `emoji` talks to
    // Scryfall and Discord only, and must not fail on a missing DATABASE_URL.
    match cmd {
        Command::Init => {
            let pool = connect().await?;
            // The ledger's table first: on an empty database `init` would
            // create it only after the ledger had failed to read it. `init`
            // migrates again, finding nothing to do.
            schema::migrate(&pool).await.context("init: migrate")?;
            let (meter, ledger) = metered(&pool).await?;
            let result = init(&pool, &cache_dir, PROCESS, &meter).await;
            ledger.flush().await;
            result
        }
        Command::Migrate => schema::migrate(&connect().await?).await.map(drop),
        Command::Upgrade => {
            let kind = match judge_bot::db::migrate::upgrade(&connect().await?).await? {
                judge_bot::db::migrate::Upgrade::InPlace => "in-place",
                judge_bot::db::migrate::Upgrade::Major { from: Some(_) } => "major",
                judge_bot::db::migrate::Upgrade::Major { from: None } => "major-from-1.x",
            };
            // On its own lines, after any log line: deploy.sh reads them. A
            // major with JUDGE_AUTO_MIGRATE off would never migrate by
            // itself, so deploy.sh refuses it rather than wait on it.
            if !judge_bot::db::migrate::auto_migrate_enabled()? {
                println!("auto-migrate: off");
            }
            println!("upgrade: {kind}");
            Ok(())
        }
        Command::Changes(list) => {
            let name = list.name();
            let changes = lists::changes(&connect().await?, list)
                .await?
                .with_context(|| {
                    format!(
                        "this release has not loaded the {name} list yet: run `judgebot ingest \
                         {name}` first"
                    )
                })?;
            print!("{}", changes.to_yaml()?);
            Ok(())
        }
        Command::Emoji => emoji::run(&cache_dir).await.map(drop),
        Command::Leased(cmd) => {
            let meter = SpendMeter::from_env()?;
            // Inputs first, so a typo fails now rather than after a wait.
            let job = Job::prepare(cmd, &meter)?;
            if let Job::Nothing(why) = job {
                tracing::info!("{why}");
                return Ok(());
            }
            let pool = connect().await?;
            let ledger = budget::start(pool.clone(), meter.clone(), budget()?, PROCESS).await;
            // Waits (with a warning) for a refresh or step in progress, so cron
            // and a manual run take turns instead of failing.
            let mut held = lease(&pool, PROCESS).await?;
            let result = job.run(&mut held, &cache_dir, &meter).await;
            held.release().await;
            ledger.flush().await;
            result
        }
    }
}

/// The command's spend cap (`JUDGE_MAX_USD`), period (`JUDGE_BUDGET_PERIOD`)
/// and warnings (`JUDGE_SPEND_WARN_AT`). The command fails at the cap itself,
/// naming it; the questions alert counts chat refusals, which it never has.
fn budget() -> Result<Budget> {
    Ok(judge_bot::config::budget(judge_llm::env::process)?)
}

/// A meter from `JUDGE_MAX_USD` with the spend ledger running on it.
async fn metered(pool: &PgPool) -> Result<(SpendMeter, budget::Syncing)> {
    let meter = SpendMeter::from_env()?;
    let ledger = budget::start(pool.clone(), meter.clone(), budget()?, PROCESS).await;
    Ok((meter, ledger))
}

/// A [`Leased`] command with its inputs read: the list file, the embedder.
enum Job {
    Cards,
    RulesLatest,
    Rules(String),
    List(List, Edit),
    Embed(Option<Embedder>),
    Reembed {
        embedder: Option<Embedder>,
        yes: bool,
        clear: bool,
    },
    Retire,
    Prune(prune::Days),
    Refresh,
    /// Nothing to do, and why: no lease needed.
    Nothing(&'static str),
}

impl Job {
    /// `meter` is what the embedder bills to.
    fn prepare(cmd: Leased, meter: &SpendMeter) -> Result<Self> {
        Ok(match cmd {
            Leased::Cards => Self::Cards,
            Leased::Rules { source } if source == LATEST => Self::RulesLatest,
            Leased::Rules { source } => Self::Rules(source),
            Leased::List { list, source } => Self::List(list, source.read(list)?),
            Leased::Embed => Self::Embed(embedder_from_config(meter)?),
            Leased::Reembed { yes, clear } => Self::Reembed {
                embedder: embedder_from_config(meter)?,
                yes,
                clear,
            },
            Leased::Retire => Self::Retire,
            // Read before the lease, so a bad value fails at once and an
            // unset one waits for nothing (`run` sees `Keep` first).
            Leased::Prune => match prune::Retention::from_env()? {
                prune::Retention::Days(days) => Self::Prune(days),
                prune::Retention::Keep => Self::Nothing(
                    "JUDGE_CALL_RETENTION_DAYS is unset or 0: every call is kept, nothing to prune",
                ),
            },
            // Its embedder is read at its embed step: a configuration that
            // does not load fails that step, and the others still run.
            Leased::Refresh => Self::Refresh,
        })
    }

    async fn run(
        self,
        lease: &mut RefreshLease,
        cache_dir: &Path,
        meter: &SpendMeter,
    ) -> Result<()> {
        // `refresh` checks before each of its steps; a single step checks once.
        if !matches!(self, Self::Refresh) {
            ensure_writable(lease).await?;
        }
        match self {
            Self::Cards => scryfall::run(lease, cache_dir).await,
            Self::RulesLatest => cr::run_latest(lease, cache_dir).await.map(drop),
            Self::Rules(source) => cr::run(lease, &source, cache_dir).await.map(drop),
            Self::List(list, edit) => {
                let outcome = lists::load(lease, list, edit).await?;
                tracing::info!(list = list.name(), ?outcome, "list done");
                Ok(())
            }
            Self::Embed(embedder) => embed::run(lease, embedder.as_deref()).await.map(drop),
            Self::Reembed {
                embedder,
                yes,
                clear,
            } => reembed::run(lease, embedder.as_deref(), yes, clear).await,
            Self::Retire => retire(lease).await.map(drop),
            Self::Prune(days) => prune::run(lease, days).await.map(drop),
            Self::Nothing(why) => {
                tracing::info!("{why}");
                Ok(())
            }
            Self::Refresh => refresh(lease, cache_dir, Caller::Manual, meter)
                .await
                .ensure_ok(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command> {
        parse_args(args.iter().map(|a| (*a).to_owned()))
    }

    #[test]
    fn a_curated_list_takes_a_file_or_one_flag() -> Result<()> {
        assert!(matches!(parse(&["init"])?, Command::Init));
        for (args, want) in [
            (&["aliases"][..], ChangeSource::Kept),
            (&["aliases", "--clear"], ChangeSource::Cleared),
            (
                &["aliases", "/d/a.yaml"],
                ChangeSource::File("/d/a.yaml".into()),
            ),
        ] {
            assert!(
                matches!(
                    parse(args)?,
                    Command::Leased(Leased::List { list: List::Aliases, source }) if source == want
                ),
                "{args:?}"
            );
        }
        let print = parse(&["notes", "--changes"])?;
        assert!(matches!(print, Command::Changes(List::Notes)) && print.prints_a_file());
        for bad in [
            &["nonsense"][..],
            &["aliases", "--clean"],
            &["aliases", "a.yaml", "--clear"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        Ok(())
    }

    #[test]
    fn help_is_asked_for_first_and_needs_nothing_else() -> Result<()> {
        for help in ["--help", "-h", "help"] {
            assert!(matches!(
                super::parse(vec![OsString::from(help)])?,
                Launch::Help
            ));
        }
        let r = super::parse(vec![]);
        assert!(
            r.as_ref()
                .is_err_and(|e| format!("{e:#}").contains("usage: judgebot ingest")),
            "{r:?}"
        );
        Ok(())
    }

    /// Every command that writes data parses to [`Leased`], so `main` runs
    /// it under the lease; only these three do not.
    #[test]
    fn only_init_migrate_and_emoji_run_without_the_lease() -> Result<()> {
        for args in [
            &["cards"][..],
            &["rules", "latest"],
            &["aliases"],
            &["notes"],
            &["embed"],
            &["reembed"],
            &["retire"],
            &["prune"],
            &["refresh"],
        ] {
            assert!(matches!(parse(args)?, Command::Leased(_)), "{args:?}");
        }
        assert!(matches!(parse(&["init"])?, Command::Init));
        assert!(matches!(parse(&["migrate"])?, Command::Migrate));
        assert!(matches!(parse(&["upgrade"])?, Command::Upgrade));
        assert!(matches!(parse(&["emoji"])?, Command::Emoji));
        Ok(())
    }

    #[test]
    fn a_missing_file_fails_before_anything_connects() {
        let file = ChangeSource::File("/nonexistent/aliases.yaml".into());
        assert!(file.read(List::Aliases).is_err());
    }
}
