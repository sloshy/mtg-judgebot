//! `judge-cli` — every agent operation as a subcommand printing JSON.
//!
//! ```text
//! judge-cli judge <question> [--thread T] [--pin "span=Full Name"]... [--reply-to CALL]
//!                                              # built-in pipeline (API spend; own JUDGE_MAX_USD
//!                                              #  per invocation); --reply-to makes the question a
//!                                              #  reply to a stored call (JUDGE_REPLY_DEPTH)
//! judge-cli begin <question> [--thread T] [--reply-to CALL]
//!                                              # start a session; prints the extraction prompt
//! judge-cli prompt <session>                   # re-read the current step's prompt
//! judge-cli status <session>
//! judge-cli extract <session> <file|->         # submit the extraction JSON; prints the synthesis prompt
//! judge-cli rules <session> <id>...            # the one lookup_rules round
//! judge-cli verdict <session> <file|-> [--persist]   # submit the verdict JSON
//! judge-cli persist <session>
//! judge-cli card <name>                        # resolve a name (never guesses)
//! judge-cli card-info <oracle-uuid>            # faces, rulings, notes
//! judge-cli get-rules <id>...
//! judge-cli search <query> [--limit N]
//! judge-cli glossary <term>
//! judge-cli config                             # the resolved model configuration, secrets redacted
//! judge-cli about                              # the source offer: repository, commit, licence,
//!                                              #  and the data's freshness
//!
//! # The operator's reads: private calls and askers included (D37)
//! judge-cli stats [--days N | --from D] [--to D] [--interface I] [--asker A] [--model M]
//!                                              # the dashboard as the admin page shows it: questions by
//!                                              #  day, interface, outcome, rating, category, card, model;
//!                                              #  spend by day, month, interface, stage, model; budget,
//!                                              #  latency, dearest runs, the queue, recent refreshes
//! judge-cli failures [--limit N]               # the newest failed calls: question, error, what the model sent
//! judge-cli calls [--interface I] [--asker A] [--model M] [--private | --public] [--search Q] [--cursor C]
//!                                              # every stored call, newest first, 50 a page
//! judge-cli call <id>                          # one call: origin, answer, ratings with raters, run, charges
//! judge-cli queue [--status S] [--tag T] [--unwanted] [--interface I] [--rater discord|web] [--cursor C]
//!                                              # the feedback queue: ratings given a comment, newest first;
//!                                              #  --unwanted also lists spam, harassment and junk
//! judge-cli queue-show <item>                  # one item with its call's question, answer, citations, cards
//! judge-cli queue-resolve <item> --note N [--fixed-by F]   # fixed: what was done, and what fixed it
//! judge-cli queue-dismiss <item> --note N      # nothing to fix, and why
//! judge-cli queue-tag <item> <tag>.. [--seen T]   # file the comment under these tags, as the operator's;
//!                                              #  with the item's commented_at, only if it is still that comment
//! judge-cli admin-url                          # the admin page's address with its #token= (ADMIN_TOKEN)
//! ```
//!
//! Flags may appear anywhere after the subcommand; `--` ends them so a
//! question may itself start with `--`. Every reply is one JSON document on
//! stdout, `kind`-tagged where the outcome varies (`ready` / `ambiguous` /
//! `rejected` / …). A failure the caller cannot act on is
//! `{"kind":"error","message":…}` with exit status 1. Environment as for
//! `judge-mcp`; `RUST_LOG` controls stderr logging. Each invocation is its
//! own process: the spend cap and concurrency of `judge` are per invocation.

use std::{io::Read as _, path::Path, process::ExitCode};

use anyhow::{Context as _, Result};
use judge_agent::{
    Toolbox, Transport,
    ops::{
        BeginInput, CallInput, CallsInput, CardInput, CloseInput, ExtractionInput, FailuresInput,
        IdsInput, ItemInput, JudgeInput, LookupInput, NameInput, Pin, QueueInput, SearchInput,
        SessionInput, StatsInput, TagInput, TermInput, VerdictInput,
    },
    release::Notice,
};
use judge_bot::{
    admin::AdminSettings,
    feed::Asked,
    ingest::runs,
    session::{AgentThread, SessionId},
};
use judge_core::{CallId, CardId, FeedbackTag, QueueStatus, RaterKind, RuleId};
use serde::Serialize;

/// The usage an error quotes: English, as every error is (the catalog's
/// for `--help`, which a person reads, is in their language).
const USAGE: &str = judge_agent::catalog::EN.usage;

#[derive(Debug)]
enum Command {
    Judge(JudgeInput),
    Begin(BeginInput),
    Prompt(SessionInput),
    Status(SessionInput),
    Extract {
        session: SessionId,
        input: String,
    },
    ExtractParsed {
        session: SessionId,
        extraction: judge_core::Extraction,
    },
    Rules(LookupInput),
    Verdict {
        session: SessionId,
        input: String,
        persist: bool,
    },
    VerdictParsed {
        session: SessionId,
        verdict: judge_core::Verdict<judge_core::Unvalidated>,
        persist: bool,
    },
    Persist(SessionInput),
    Card(NameInput),
    CardInfo(CardInput),
    GetRules(IdsInput),
    Search(SearchInput),
    Glossary(TermInput),
    /// Usage, spend and the worst-rated calls.
    Stats(StatsInput),
    Failures(FailuresInput),
    /// Every stored call, private ones included.
    Calls(CallsInput),
    /// One stored call, whole.
    Call(CallInput),
    /// The feedback queue.
    Queue(QueueInput),
    /// One feedback item with its call.
    QueueShow(ItemInput),
    /// Resolve a feedback item.
    QueueResolve(CloseInput),
    /// Dismiss a feedback item.
    QueueDismiss(CloseInput),
    /// Tag a feedback item's comment.
    QueueTag(TagInput),
    /// The admin page's address with its token; needs no database.
    AdminUrl,
    /// The resolved `judge.toml` (or environment) setup; needs no database.
    Config,
    /// The source offer; needs no database.
    About,
}

/// Flags this CLI knows, with whether each takes a value. Anything else that
/// starts with `--` is an error rather than a positional, so a typo cannot
/// become a question.
const FLAGS: &[(&str, bool)] = &[
    ("--thread", true),
    ("--limit", true),
    ("--days", true),
    ("--from", true),
    ("--to", true),
    ("--pin", true),
    ("--reply-to", true),
    ("--persist", false),
    ("--private", false),
    ("--public", false),
    ("--interface", true),
    ("--asker", true),
    ("--model", true),
    ("--search", true),
    ("--cursor", true),
    ("--status", true),
    ("--tag", true),
    ("--unwanted", false),
    ("--seen", true),
    ("--rater", true),
    ("--note", true),
    ("--fixed-by", true),
];

/// The arguments after the subcommand, split into positionals and flags.
#[derive(Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one field per flag of the command line, and four of them take no value"
)]
struct Args {
    positional: Vec<String>,
    thread: Option<String>,
    limit: Option<String>,
    days: Option<String>,
    from: Option<String>,
    to: Option<String>,
    pins: Vec<String>,
    reply_to: Option<String>,
    persist: bool,
    private: bool,
    public: bool,
    interface: Option<String>,
    asker: Option<String>,
    model: Option<String>,
    search: Option<String>,
    cursor: Option<String>,
    status: Option<String>,
    tag: Option<String>,
    unwanted: bool,
    seen: Option<String>,
    rater: Option<String>,
    note: Option<String>,
    fixed_by: Option<String>,
}

/// One pass over the tokens: a known flag consumes its value, `--` ends flag
/// parsing (so a question may start with `--`), everything else is positional.
fn split_args(tokens: Vec<String>) -> Result<Args> {
    let mut out = Args::default();
    let mut it = tokens.into_iter();
    let mut literal = false;
    while let Some(t) = it.next() {
        if literal || !t.starts_with("--") {
            out.positional.push(t);
            continue;
        }
        if t == "--" {
            literal = true;
            continue;
        }
        let Some((name, takes_value)) = FLAGS.iter().find(|(n, _)| *n == t) else {
            anyhow::bail!("unknown flag {t:?}; {USAGE}");
        };
        let value = if *takes_value {
            Some(
                it.next()
                    .ok_or_else(|| anyhow::anyhow!("{name} needs a value"))?,
            )
        } else {
            None
        };
        match (*name, value) {
            ("--thread", Some(v)) => out.thread = Some(v),
            ("--limit", Some(v)) => out.limit = Some(v),
            ("--days", Some(v)) => out.days = Some(v),
            ("--from", Some(v)) => out.from = Some(v),
            ("--to", Some(v)) => out.to = Some(v),
            ("--pin", Some(v)) => out.pins.push(v),
            ("--reply-to", Some(v)) => out.reply_to = Some(v),
            ("--persist", None) => out.persist = true,
            ("--private", None) => out.private = true,
            ("--public", None) => out.public = true,
            ("--interface", Some(v)) => out.interface = Some(v),
            ("--asker", Some(v)) => out.asker = Some(v),
            ("--model", Some(v)) => out.model = Some(v),
            ("--search", Some(v)) => out.search = Some(v),
            ("--cursor", Some(v)) => out.cursor = Some(v),
            ("--status", Some(v)) => out.status = Some(v),
            ("--tag", Some(v)) => out.tag = Some(v),
            ("--unwanted", None) => out.unwanted = true,
            ("--seen", Some(v)) => out.seen = Some(v),
            ("--rater", Some(v)) => out.rater = Some(v),
            ("--note", Some(v)) => out.note = Some(v),
            ("--fixed-by", Some(v)) => out.fixed_by = Some(v),
            _ => anyhow::bail!("{USAGE}"),
        }
    }
    Ok(out)
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Command> {
    let cmd = args.next().ok_or_else(|| anyhow::anyhow!("{USAGE}"))?;
    let a = split_args(args.collect())?;
    let positional = |n: usize| -> Result<&String> {
        a.positional
            .get(n)
            .ok_or_else(|| anyhow::anyhow!("{USAGE}"))
    };
    let thread = || -> Result<Option<AgentThread>> {
        a.thread
            .as_deref()
            .map(|t| {
                t.parse::<AgentThread>()
                    .map_err(|e| anyhow::anyhow!("--thread: {e}"))
            })
            .transpose()
    };
    let session = |n: usize| -> Result<SessionId> {
        let raw = positional(n)?;
        raw.parse()
            .with_context(|| format!("session id {raw:?} is not a uuid"))
    };
    let rule_ids = |from: usize| -> Result<Vec<RuleId>> {
        let ids = a.positional.get(from..).unwrap_or_default();
        anyhow::ensure!(!ids.is_empty(), "{USAGE}");
        ids.iter()
            .map(|s| RuleId::try_new(s.clone()).map_err(|e| anyhow::anyhow!("rule id {s:?}: {e}")))
            .collect()
    };
    let no_extra = |n: usize| -> Result<()> {
        anyhow::ensure!(
            a.positional.len() <= n,
            "unexpected argument {:?}; {USAGE}",
            a.positional.get(n).map_or("", String::as_str)
        );
        Ok(())
    };
    // A flag the subcommand does not take is an error, not a silent no-op: a
    // `--pin` on `begin` or a `--persist` on `judge` would otherwise look honoured.
    let uses =
        |thread: bool, limit: bool, pins: bool, persist: bool, private: bool| -> Result<()> {
            anyhow::ensure!(
                thread || a.thread.is_none(),
                "{cmd} does not take --thread; {USAGE}"
            );
            anyhow::ensure!(
                limit || a.limit.is_none(),
                "{cmd} does not take --limit; {USAGE}"
            );
            anyhow::ensure!(
                pins || a.pins.is_empty(),
                "{cmd} does not take --pin; {USAGE}"
            );
            anyhow::ensure!(
                persist || !a.persist,
                "{cmd} does not take --persist; {USAGE}"
            );
            anyhow::ensure!(
                private || !a.private,
                "{cmd} does not take --private; {USAGE}"
            );
            Ok(())
        };
    match cmd.as_str() {
        "judge" => uses(true, false, true, false, true)?,
        "begin" | "calls" => uses(cmd == "begin", false, false, false, true)?,
        "verdict" => uses(false, false, false, true, false)?,
        "search" | "failures" => uses(false, true, false, false, false)?,
        _ => uses(false, false, false, false, false)?,
    }
    // Only a question can be a reply.
    anyhow::ensure!(
        matches!(cmd.as_str(), "judge" | "begin") || a.reply_to.is_none(),
        "{cmd} does not take --reply-to; {USAGE}"
    );
    let reply_to = || -> Result<Option<CallId>> {
        a.reply_to
            .as_deref()
            .map(|raw| {
                raw.parse::<uuid::Uuid>()
                    .map(CallId::new)
                    .map_err(|_| anyhow::anyhow!("--reply-to: {raw:?} is not a call id (a uuid)"))
            })
            .transpose()
    };
    // The lists' own flags, on them alone.
    let stats = cmd == "stats";
    let calls = cmd == "calls";
    let queue = cmd == "queue";
    let closing = cmd == "queue-resolve" || cmd == "queue-dismiss";
    for (given, flag, takes) in [
        (a.days.is_some(), "--days", stats),
        (a.from.is_some(), "--from", stats),
        (a.to.is_some(), "--to", stats),
        (a.public, "--public", calls),
        (
            a.interface.is_some(),
            "--interface",
            calls || queue || stats,
        ),
        (a.asker.is_some(), "--asker", calls || stats),
        (a.model.is_some(), "--model", calls || stats),
        (a.search.is_some(), "--search", calls),
        (a.cursor.is_some(), "--cursor", calls || queue),
        (a.status.is_some(), "--status", queue),
        (a.tag.is_some(), "--tag", queue),
        (a.unwanted, "--unwanted", queue),
        (a.seen.is_some(), "--seen", cmd == "queue-tag"),
        (a.rater.is_some(), "--rater", queue),
        (a.note.is_some(), "--note", closing),
        (a.fixed_by.is_some(), "--fixed-by", cmd == "queue-resolve"),
    ] {
        anyhow::ensure!(takes || !given, "{cmd} does not take {flag}; {USAGE}");
    }
    let interface = || {
        a.interface
            .as_deref()
            .map(|i| {
                Asked::parse(i).ok_or_else(|| {
                    anyhow::anyhow!(
                        "--interface must be one of: {}",
                        Asked::ALL.map(Asked::id).join(", ")
                    )
                })
            })
            .transpose()
    };
    let item = |n: usize| -> Result<uuid::Uuid> {
        positional(n)?
            .parse()
            .context("the item id must be a uuid (as `queue` lists it)")
    };
    let close = || -> Result<CloseInput> {
        no_extra(1)?;
        Ok(CloseInput {
            item: item(0)?,
            note: a
                .note
                .clone()
                .ok_or_else(|| anyhow::anyhow!("{cmd} needs --note; {USAGE}"))?,
            fixed_by: a.fixed_by.clone(),
        })
    };
    Ok(match cmd.as_str() {
        "judge" => {
            no_extra(1)?;
            let pins = a
                .pins
                .iter()
                .map(|p| {
                    let (span, name) = p
                        .split_once('=')
                        .ok_or_else(|| anyhow::anyhow!("--pin takes span=Full Name, got {p:?}"))?;
                    Ok(Pin {
                        span: span.to_owned(),
                        name: name.to_owned(),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            Command::Judge(JudgeInput {
                question: positional(0)?.clone(),
                thread: thread()?,
                pins,
                private: a.private,
                reply_to: reply_to()?,
            })
        }
        "begin" => {
            no_extra(1)?;
            Command::Begin(BeginInput {
                question: positional(0)?.clone(),
                thread: thread()?,
                private: a.private,
                reply_to: reply_to()?,
            })
        }
        "prompt" => {
            no_extra(1)?;
            Command::Prompt(SessionInput {
                session: session(0)?,
            })
        }
        "status" => {
            no_extra(1)?;
            Command::Status(SessionInput {
                session: session(0)?,
            })
        }
        "extract" => {
            no_extra(2)?;
            Command::Extract {
                session: session(0)?,
                input: positional(1)?.clone(),
            }
        }
        "rules" => Command::Rules(LookupInput {
            session: session(0)?,
            ids: rule_ids(1)?,
        }),
        "verdict" => {
            no_extra(2)?;
            Command::Verdict {
                session: session(0)?,
                input: positional(1)?.clone(),
                persist: a.persist,
            }
        }
        "persist" => {
            no_extra(1)?;
            Command::Persist(SessionInput {
                session: session(0)?,
            })
        }
        "card" => {
            no_extra(1)?;
            Command::Card(NameInput {
                name: positional(0)?.clone(),
            })
        }
        "card-info" => {
            no_extra(1)?;
            Command::CardInfo(CardInput {
                card: CardId::new(
                    positional(0)?
                        .parse()
                        .context("card id must be the oracle uuid")?,
                ),
            })
        }
        "get-rules" => Command::GetRules(IdsInput { ids: rule_ids(0)? }),
        "search" => {
            no_extra(1)?;
            Command::Search(SearchInput {
                query: positional(0)?.clone(),
                limit: a
                    .limit
                    .as_deref()
                    .map(|l| l.parse::<usize>().context("--limit must be an integer"))
                    .transpose()?,
            })
        }
        "config" => {
            no_extra(0)?;
            Command::Config
        }
        "glossary" => {
            no_extra(1)?;
            Command::Glossary(TermInput {
                term: positional(0)?.clone(),
            })
        }
        "stats" => {
            no_extra(0)?;
            anyhow::ensure!(
                a.days.is_none() || a.from.is_none(),
                "--days counts back from --to; with --from, give --to instead; {USAGE}"
            );
            Command::Stats(StatsInput {
                days: a
                    .days
                    .as_deref()
                    .map(|d| d.parse::<u32>().context("--days must be an integer"))
                    .transpose()?,
                from: a.from.clone(),
                to: a.to.clone(),
                interface: interface()?,
                asker: a.asker.clone(),
                model: a.model.clone(),
            })
        }
        "failures" => {
            no_extra(0)?;
            Command::Failures(FailuresInput {
                limit: a
                    .limit
                    .as_deref()
                    .map(|d| d.parse::<u32>().context("--limit must be an integer"))
                    .transpose()?,
            })
        }
        "about" => {
            no_extra(0)?;
            Command::About
        }
        "calls" => {
            no_extra(0)?;
            anyhow::ensure!(
                !(a.private && a.public),
                "--private and --public together name no call; {USAGE}"
            );
            Command::Calls(CallsInput {
                cursor: a.cursor.clone(),
                interface: interface()?,
                asker: a.asker.clone(),
                model: a.model.clone(),
                private: if a.private {
                    Some(true)
                } else if a.public {
                    Some(false)
                } else {
                    None
                },
                q: a.search.clone(),
            })
        }
        "call" => {
            no_extra(1)?;
            Command::Call(CallInput {
                call: CallId::new(positional(0)?.parse().context("call id must be a uuid")?),
            })
        }
        "queue" => {
            no_extra(0)?;
            let one_of = |flag: &str, ids: &[&str]| {
                anyhow::anyhow!("{flag} must be one of: {}", ids.join(", "))
            };
            Command::Queue(QueueInput {
                cursor: a.cursor.clone(),
                status: a
                    .status
                    .as_deref()
                    .map(|s| {
                        QueueStatus::parse(s).ok_or_else(|| {
                            one_of("--status", &QueueStatus::ALL.map(QueueStatus::id))
                        })
                    })
                    .transpose()?,
                tag: a
                    .tag
                    .as_deref()
                    .map(|t| {
                        FeedbackTag::parse(t)
                            .ok_or_else(|| one_of("--tag", &FeedbackTag::ALL.map(FeedbackTag::id)))
                    })
                    .transpose()?,
                unwanted: a.unwanted,
                interface: interface()?,
                rater: a
                    .rater
                    .as_deref()
                    .map(|r| {
                        RaterKind::parse(r)
                            .ok_or_else(|| one_of("--rater", &RaterKind::ALL.map(RaterKind::id)))
                    })
                    .transpose()?,
            })
        }
        "queue-show" => {
            no_extra(1)?;
            Command::QueueShow(ItemInput { item: item(0)? })
        }
        "queue-resolve" => Command::QueueResolve(close()?),
        "queue-dismiss" => Command::QueueDismiss(close()?),
        "queue-tag" => {
            let named = a.positional.get(1..).unwrap_or_default();
            anyhow::ensure!(!named.is_empty(), "{cmd} needs at least one tag; {USAGE}");
            let tags = named
                .iter()
                .map(|t| {
                    FeedbackTag::parse(t).ok_or_else(|| {
                        anyhow::anyhow!(
                            "{t:?} is not a tag; one of: {}",
                            FeedbackTag::ALL.map(FeedbackTag::id).join(", ")
                        )
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            Command::QueueTag(TagInput {
                item: item(0)?,
                tags,
                seen: a.seen.clone(),
            })
        }
        "admin-url" => {
            no_extra(0)?;
            Command::AdminUrl
        }
        other => anyhow::bail!("{USAGE} (got {other:?})"),
    })
}

/// A JSON document from a file path, or stdin for `-`.
fn read_json<T: serde::de::DeserializeOwned>(input: &str, what: &str) -> Result<T> {
    let text = if input == "-" {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .context("read stdin")?;
        s
    } else {
        std::fs::read_to_string(Path::new(input)).with_context(|| format!("read {input}"))?
    };
    serde_json::from_str(&text).with_context(|| format!("{what} JSON did not match the schema"))
}

fn print<T: Serialize>(v: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

async fn run(cmd: Command) -> Result<()> {
    // Read any input file before opening a connection: a malformed file
    // should not cost a pool.
    let cmd = match cmd {
        Command::Extract { session, input } => Command::ExtractParsed {
            session,
            extraction: read_json(&input, "extraction")?,
        },
        Command::Verdict {
            session,
            input,
            persist,
        } => Command::VerdictParsed {
            session,
            verdict: read_json(&input, "verdict")?,
            persist,
        },
        other => other,
    };
    if matches!(cmd, Command::AdminUrl) {
        match dotenvy::dotenv() {
            Ok(_) | Err(dotenvy::Error::Io(_)) => {}
            Err(e) => return Err(anyhow::Error::from(e).context("load .env")),
        }
        return admin_url();
    }
    if matches!(cmd, Command::Config | Command::About) {
        // No toolbox (models, pool) needed: load .env as the toolbox would,
        // then resolve. `about` reads the data's freshness on a connection of
        // its own, and prints the offer without it when there is no database.
        match dotenvy::dotenv() {
            Ok(_) | Err(dotenvy::Error::Io(_)) => {}
            Err(e) => return Err(anyhow::Error::from(e).context("load .env")),
        }
        let config = judge_bot::config::Config::load()?;
        return match cmd {
            Command::About => {
                let freshness = about_freshness().await;
                print(&config.source_offer().about(
                    config.operator(),
                    freshness,
                    judge_agent::ops::AGENT_LOCALE,
                ))
            }
            _ => print(&config.report()),
        };
    }
    // This process holds DATABASE_URL, so it holds the operator's reads too.
    let judge_agent::Local { toolbox, admin } = Toolbox::from_env(Transport::Cli).await?;
    // A newer release of the instance is a note on stderr; an incompatible
    // one is each operation's error.
    if let Some(Notice::Info(note)) = toolbox.release_notice().await {
        tracing::warn!("{note}");
    }
    match cmd {
        Command::Judge(i) => print(&toolbox.judge(i).await?),
        Command::Begin(i) => print(&toolbox.begin_session(i).await?),
        Command::Prompt(i) => print(&toolbox.session_prompt(i).await?),
        Command::Status(i) => print(&toolbox.session_status(i).await?),
        Command::Extract { .. } | Command::Verdict { .. } => {
            anyhow::bail!("unreachable: parsed above")
        }
        Command::ExtractParsed {
            session,
            extraction,
        } => print(
            &toolbox
                .submit_extraction(ExtractionInput {
                    session,
                    extraction,
                })
                .await?,
        ),
        Command::Rules(i) => print(&toolbox.lookup_rules(i).await?),
        Command::VerdictParsed {
            session,
            verdict,
            persist,
        } => print(
            &toolbox
                .submit_verdict(VerdictInput {
                    session,
                    verdict,
                    persist,
                })
                .await?,
        ),
        Command::Persist(i) => print(&toolbox.persist_session(i).await?),
        Command::Card(i) => print(&toolbox.resolve_card(i).await?),
        Command::CardInfo(i) => print(&toolbox.card_info(i).await?),
        Command::GetRules(i) => print(&toolbox.get_rules(i).await?),
        Command::Search(i) => print(&toolbox.search_rules(i).await?),
        Command::Glossary(i) => print(&toolbox.glossary(i).await?),
        Command::Stats(i) => print(&toolbox.stats(&admin, i).await?),
        Command::Failures(i) => print(&toolbox.failures(&admin, i).await?),
        Command::Calls(i) => print(&toolbox.admin_calls(&admin, i).await?),
        Command::Call(i) => print(&toolbox.admin_call(&admin, i).await?),
        Command::Queue(i) => print(&toolbox.queue_list(&admin, i).await?),
        Command::QueueShow(i) => print(&toolbox.queue_show(&admin, i).await?),
        Command::QueueResolve(i) => print(&toolbox.queue_resolve(&admin, i).await?),
        Command::QueueDismiss(i) => print(&toolbox.queue_dismiss(&admin, i).await?),
        Command::QueueTag(i) => print(&toolbox.queue_tag(&admin, i).await?),
        Command::Config | Command::About | Command::AdminUrl => {
            anyhow::bail!("unreachable: handled above")
        }
    }
}

/// The admin page's address with `ADMIN_TOKEN` in its fragment, as
/// `{"url": …}`, for a browser on this machine (an SSH port forward makes
/// that any machine). The token is checked as `judgebot --admin` checks it.
fn admin_url() -> Result<()> {
    #[derive(Serialize)]
    struct Url {
        url: String,
    }
    let settings = AdminSettings::from_vars(judge_llm::env::process)?;
    let token = settings.token.as_ref().ok_or_else(|| {
        anyhow::anyhow!(
            "ADMIN_TOKEN is not set: set it in .env (`openssl rand -base64 32`, at least {} \
             characters, not MCP_TOKEN) and add --admin to the roles",
            judge_bot::admin::MIN_TOKEN_BYTES
        )
    })?;
    print(&Url {
        url: settings.page_url(token),
    })
}

/// The data's freshness for `about`, read on a connection of its own:
/// `None` (logged) when `DATABASE_URL` is unset or the database does not
/// answer within [`runs::FRESHNESS_TIMEOUT`], and `about` prints the offer
/// regardless, as it did before it read anything.
async fn about_freshness() -> Option<judge_core::Freshness> {
    let url = match judge_llm::env::secret("DATABASE_URL", judge_llm::env::process) {
        Ok(url) => url,
        Err(e) => {
            tracing::warn!("{e}: the data's freshness is unknown");
            return None;
        }
    };
    let Some(url) = url else {
        tracing::warn!("DATABASE_URL is not set: the data's freshness is unknown");
        return None;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(runs::FRESHNESS_TIMEOUT)
        .connect(&url);
    match tokio::time::timeout(runs::FRESHNESS_TIMEOUT, pool).await {
        Ok(Ok(pool)) => runs::freshness(&pool).await,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "connecting to Postgres: the data's freshness is unknown");
            None
        }
        Err(_) => {
            tracing::warn!("connecting to Postgres timed out: the data's freshness is unknown");
            None
        }
    }
}

#[derive(Serialize)]
struct ErrorReply<'a> {
    kind: &'static str,
    message: &'a str,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let mut args = std::env::args().skip(1).peekable();
    if args
        .peek()
        .is_some_and(|a| ["--help", "-h", "help"].contains(&a.as_str()))
    {
        // Plain text on purpose: a person asked; every other output is JSON.
        let locale = judge_core::Locale::for_command_line(judge_llm::env::process);
        println!("{}", judge_agent::catalog::messages(locale).usage);
        return ExitCode::SUCCESS;
    }
    let outcome = match parse_args(args) {
        Ok(cmd) => run(cmd).await,
        Err(e) => Err(e),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let message = format!("{e:#}");
            match serde_json::to_string_pretty(&ErrorReply {
                kind: "error",
                message: &message,
            }) {
                Ok(j) => println!("{j}"),
                Err(_) => eprintln!("{message}"),
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &[&str]) -> Result<Command> {
        parse_args(line.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn flags_may_sit_anywhere_and_their_values_are_not_positionals() -> Result<()> {
        let Command::Search(s) = parse(&["search", "--limit", "2", "lifelink"])? else {
            anyhow::bail!("search")
        };
        assert_eq!((s.query.as_str(), s.limit), ("lifelink", Some(2)));
        let thread = AgentThread::new();
        let Command::Begin(b) = parse(&["begin", "--thread", thread.as_str(), "q?"])? else {
            anyhow::bail!("begin")
        };
        assert_eq!(
            (b.question.as_str(), b.thread),
            ("q?", Some(thread.clone()))
        );
        let Command::Judge(j) = parse(&[
            "judge",
            "--thread",
            thread.as_str(),
            "does bob work?",
            "--pin",
            "bob=Dark Confidant",
        ])?
        else {
            anyhow::bail!("judge")
        };
        assert_eq!(j.question, "does bob work?");
        assert_eq!(j.thread, Some(thread));
        assert_eq!(
            j.pins,
            vec![Pin {
                span: "bob".into(),
                name: "Dark Confidant".into()
            }]
        );
        let Command::Verdict { persist, input, .. } = parse(&[
            "verdict",
            "--persist",
            "0b6a0f4e-1c5b-4a2e-9d3e-7f4c1b2a3d4e",
            "v.json",
        ])?
        else {
            anyhow::bail!("verdict")
        };
        assert!(persist);
        assert_eq!(input, "v.json");
        Ok(())
    }

    /// `--reply-to` names the call a question replies to, on the two
    /// commands that ask one, and nothing but a call id.
    #[test]
    fn a_question_may_reply_to_a_stored_call() -> Result<()> {
        let call = "0b6a0f4e-1c5b-4a2e-9d3e-7f4c1b2a3d4e";
        let id = CallId::new(call.parse()?);
        let Command::Judge(j) = parse(&["judge", "are you sure?", "--reply-to", call])? else {
            anyhow::bail!("judge")
        };
        assert_eq!(
            (j.question.as_str(), j.reply_to),
            ("are you sure?", Some(id))
        );
        let Command::Begin(b) = parse(&["begin", "--reply-to", call, "are you sure?"])? else {
            anyhow::bail!("begin")
        };
        assert_eq!(b.reply_to, Some(id));
        let Command::Begin(b) = parse(&["begin", "a question of its own"])? else {
            anyhow::bail!("begin")
        };
        assert_eq!(b.reply_to, None);
        let not_a_call = parse(&["judge", "q?", "--reply-to", "the last one"])
            .err()
            .map(|e| e.to_string());
        assert!(
            not_a_call
                .as_deref()
                .is_some_and(|e| e.contains("--reply-to")),
            "{not_a_call:?}"
        );
        for line in [
            &["search", "lifelink", "--reply-to", call][..],
            &["calls", "--reply-to", call],
            &["persist", call, "--reply-to", call],
        ] {
            let e = parse(line).err().map(|e| e.to_string());
            assert!(
                e.as_deref()
                    .is_some_and(|e| e.contains("does not take --reply-to")),
                "{line:?}: {e:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn config_takes_nothing() -> Result<()> {
        assert!(matches!(parse(&["config"])?, Command::Config));
        assert!(matches!(parse(&["about"])?, Command::About));
        assert!(matches!(
            parse(&["stats", "--days", "7"])?,
            Command::Stats(StatsInput { days: Some(7), .. })
        ));
        assert!(matches!(
            parse(&["stats"])?,
            Command::Stats(StatsInput { days: None, .. })
        ));
        assert!(parse(&["stats", "--days", "week"]).is_err());
        assert!(matches!(
            parse(&["failures", "--limit", "3"])?,
            Command::Failures(FailuresInput { limit: Some(3) })
        ));
        assert!(parse(&["failures", "--limit", "x"]).is_err());
        assert!(parse(&["about", "extra"]).is_err());
        assert!(matches!(parse(&["admin-url"])?, Command::AdminUrl));
        assert!(parse(&["admin-url", "--days", "3"]).is_err());
        assert!(parse(&["config", "extra"]).is_err());
        assert!(parse(&["config", "--thread", "agent:x"]).is_err());
        Ok(())
    }

    #[test]
    fn mistakes_are_errors_not_questions() {
        for bad in [
            vec!["begin", "--thread"],
            vec!["begin", "--thread", "12345", "q"],
            vec!["begin", "--typo", "q"],
            vec!["begin", "q", "extra"],
            vec!["judge", "q", "--pin", "no-equals"],
            vec!["begin", "q", "--pin", "bob=Dark Confidant"],
            vec!["judge", "q", "--persist"],
            vec![
                "search",
                "q",
                "--thread",
                "agent:0b6a0f4e-1c5b-4a2e-9d3e-7f4c1b2a3d4e",
            ],
            vec![
                "rules",
                "0b6a0f4e-1c5b-4a2e-9d3e-7f4c1b2a3d4e",
                "702.19",
                "--limit",
                "3",
            ],
            vec!["search", "--limit", "x", "q"],
            vec!["rules", "0b6a0f4e-1c5b-4a2e-9d3e-7f4c1b2a3d4e"],
            vec!["prompt", "not-a-uuid"],
            vec!["nope"],
            vec![],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_call_list_takes_its_filters_and_nothing_else_does() -> Result<()> {
        let Command::Calls(c) = parse(&[
            "calls",
            "--interface",
            "discord",
            "--asker",
            "alice",
            "--model",
            "claude-opus-5-5",
            "--private",
            "--search",
            "trample",
        ])?
        else {
            anyhow::bail!("calls")
        };
        assert_eq!(c.interface, Some(Asked::Discord));
        assert_eq!(c.asker.as_deref(), Some("alice"));
        assert_eq!(c.private, Some(true));
        assert_eq!(c.q.as_deref(), Some("trample"));
        let Command::Calls(c) = parse(&["calls", "--public"])? else {
            anyhow::bail!("calls")
        };
        assert_eq!(c.private, Some(false));
        let id = "0b6a0f4e-1c5b-4a2e-9d3e-7f4c1b2a3d4e";
        assert!(matches!(parse(&["call", id])?, Command::Call(_)));
        for bad in [
            vec!["calls", "--private", "--public"],
            vec!["calls", "--interface", "telegram"],
            vec!["calls", "--thread", "agent:x"],
            vec!["calls", "extra"],
            vec!["call", "not-a-uuid"],
            vec!["call"],
            vec!["stats", "--private"],
            vec!["stats", "--search", "x"],
            vec!["calls", "--from", "2026-10-01"],
            vec!["judge", "q", "--public"],
            vec!["search", "q", "--model", "m"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
        Ok(())
    }

    /// `stats` takes the dashboard's range and filters, the same as the admin
    /// page's, and refuses a first day beside a count of days.
    #[test]
    fn stats_takes_a_range_and_the_dashboard_filters() -> Result<()> {
        let Command::Stats(s) = parse(&[
            "stats",
            "--from",
            "2026-09-01",
            "--to",
            "2026-09-30",
            "--interface",
            "discord",
            "--asker",
            "alice",
            "--model",
            "claude-opus-5-5",
        ])?
        else {
            anyhow::bail!("stats")
        };
        assert_eq!(
            s,
            StatsInput {
                days: None,
                from: Some("2026-09-01".into()),
                to: Some("2026-09-30".into()),
                interface: Some(Asked::Discord),
                asker: Some("alice".into()),
                model: Some("claude-opus-5-5".into()),
            }
        );
        for bad in [
            vec!["stats", "--days", "7", "--from", "2026-09-01"],
            vec!["stats", "--interface", "telegram"],
            vec!["stats", "--from"],
            vec!["stats", "extra"],
            vec!["failures", "--days", "3"],
            vec!["queue", "--from", "2026-09-01"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
        // The days themselves are checked by the operation, as for MCP.
        let input = StatsInput {
            from: Some("2026-02-30".into()),
            ..StatsInput::default()
        };
        assert!(judge_agent::ops::stats_query(&input).is_err());
        let input = StatsInput {
            days: Some(400),
            ..StatsInput::default()
        };
        assert!(judge_agent::ops::stats_query(&input).is_err());
        Ok(())
    }

    #[test]
    fn the_queue_takes_its_filters_and_closing_needs_a_note() -> Result<()> {
        let Command::Queue(q) = parse(&[
            "queue",
            "--status",
            "open",
            "--tag",
            "wrong_card",
            "--unwanted",
            "--interface",
            "web",
            "--rater",
            "discord",
        ])?
        else {
            anyhow::bail!("queue")
        };
        assert_eq!(q.status, Some(QueueStatus::Open));
        assert_eq!(q.tag, Some(FeedbackTag::WrongCard));
        assert!(q.unwanted);
        assert!(!matches!(parse(&["queue"])?, Command::Queue(q) if q.unwanted));
        assert_eq!(q.interface, Some(Asked::Web));
        assert_eq!(q.rater, Some(RaterKind::Discord));
        let id = "0b6a0f4e-1c5b-4a2e-9d3e-7f4c1b2a3d4e";
        assert!(matches!(parse(&["queue-show", id])?, Command::QueueShow(_)));
        let Command::QueueResolve(c) = parse(&[
            "queue-resolve",
            id,
            "--note",
            "added a note",
            "--fixed-by",
            "abc123",
        ])?
        else {
            anyhow::bail!("resolve")
        };
        assert_eq!(c.note, "added a note");
        assert_eq!(c.fixed_by.as_deref(), Some("abc123"));
        assert!(matches!(
            parse(&["queue-dismiss", id, "--note", "spam"])?,
            Command::QueueDismiss(_)
        ));
        let Command::QueueTag(t) = parse(&["queue-tag", id, "spam", "junk"])? else {
            anyhow::bail!("tag")
        };
        assert_eq!(t.tags, [FeedbackTag::Spam, FeedbackTag::Junk]);
        assert_eq!(t.seen, None);
        let seen = "2026-12-12T18:00:00.123456Z";
        let Command::QueueTag(t) = parse(&["queue-tag", id, "other", "--seen", seen])? else {
            anyhow::bail!("tag")
        };
        assert_eq!(t.seen.as_deref(), Some(seen));
        for bad in [
            vec!["queue", "--status", "closed"],
            vec!["queue", "--tag", "typo"],
            // A category from before 3.0 is not a tag, and its flag is gone.
            vec!["queue", "--tag", "wrong_conclusion"],
            vec!["queue", "--category", "wrong_card"],
            vec!["queue-tag", id],
            vec!["queue-tag", id, "typo"],
            vec!["queue-tag", "not-a-uuid", "spam"],
            vec!["calls", "--unwanted"],
            vec!["queue", "--seen", "x"],
            vec!["queue", "--rater", "mcp"],
            vec!["queue", "--asker", "alice"],
            vec!["queue-show", "not-a-uuid"],
            vec!["queue-resolve", id],
            vec!["queue-dismiss", id, "--note", "x", "--fixed-by", "y"],
            vec!["calls", "--status", "open"],
            vec!["stats", "--note", "x"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
        Ok(())
    }

    #[test]
    fn a_double_dash_lets_a_question_start_with_dashes() -> Result<()> {
        let Command::Begin(b) = parse(&["begin", "--", "--is this a flag?"])? else {
            anyhow::bail!("begin")
        };
        assert_eq!(b.question, "--is this a flag?");
        Ok(())
    }
}
