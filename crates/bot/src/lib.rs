//! `judge-bot` as a library: the sqlx adapters for the DB-backed ports, the
//! model adapters (extraction and synthesis over any `judge_llm::ChatModel`),
//! the [`config`] loader that picks providers and models, [`build_deps`],
//! the one composition shared by the `judgebot`, `eval` and `agent`
//! binaries, [`serving`], what `judgebot`'s serving roles share, the
//! [`discord`] adapter, [`ingest`], the data steps `judgebot ingest` runs,
//! [`jobs`], the schedule `judgebot --jobs` runs them on, [`lease`], the
//! advisory leases that keep a refresh run and the Discord gateway to one
//! process at a time, and [`backup`], the database backup `judgebot backup`
//! takes.

pub mod admin;
pub mod alert;
pub mod backup;
pub mod budget;
pub(crate) mod clock;
pub mod config;
pub mod db;
pub mod discord;
pub mod extract;
pub mod feed;
pub mod feedback;
pub mod ingest;
pub mod jobs;
pub mod lease;
pub mod maintenance;
pub mod reply;
pub mod run;
pub mod serving;
pub mod session;
pub mod shutdown;
pub mod synth;
pub mod tagging;
pub(crate) mod unread;

use std::sync::Arc;

use judge_core::{Deps, Retriever};
use judge_llm::{Backend, ChatModel, LlmError, Metered, Price, SpendMeter, SynthConfig};
use sqlx::PgPool;

use db::{PgResolver, PgRetriever, Vectors};

/// The schema migrations (`crates/bot/migrations`), embedded at compile time
/// so the published image can move a database forward by itself
/// (`judgebot ingest migrate`, run as `docker compose run --rm refresh migrate`):
/// the deploy host has no Rust toolchain and no `sqlx-cli`. The `#[sqlx::test]`
/// suites apply the same directory, so a migration the tests pass against is
/// the one the binary carries. `judgebot` applies it at startup
/// (`db::migrate::at_startup`, opt-out `JUDGE_AUTO_MIGRATE=false`), so a
/// pull-and-restart is a complete deploy (`docs/DEPLOYMENT.md` §8).
/// `build.rs` makes a new file under `migrations/` recompile this crate;
/// without it the embedded set goes stale.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The models the pipeline runs on: one per stage, both billed to one
/// meter. The stages may share one model (the zero-config setup) or not;
/// the meter is one per process either way, so an interface reads the whole
/// spend. The fields are private and the constructors wrap the backends
/// themselves, so a `Models` cannot hold an uncapped model or report a meter
/// its models do not bill to.
#[derive(Clone)]
pub struct Models {
    extract: Arc<dyn ChatModel>,
    synth: Arc<dyn ChatModel>,
    /// The model that tags raters' comments ([`tagging`]): the extraction
    /// model unless [`Self::with_tagger`] named another.
    tag: Arc<dyn ChatModel>,
    meter: SpendMeter,
}

impl std::fmt::Debug for Models {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Models")
            .field(
                "extract",
                &format_args!("{}/{}", self.extract.provider(), self.extract.model()),
            )
            .field(
                "synth",
                &format_args!("{}/{}", self.synth.provider(), self.synth.model()),
            )
            .field(
                "tag",
                &format_args!("{}/{}", self.tag.provider(), self.tag.model()),
            )
            .field("meter", &self.meter)
            .finish()
    }
}

impl Models {
    /// One model for both stages, behind `meter` at the built-in table's price.
    ///
    /// # Errors
    /// `Unpriced` when the table cannot price the model.
    pub fn single<B: Backend + 'static>(meter: SpendMeter, model: B) -> Result<Self, LlmError> {
        let model: Arc<dyn ChatModel> = Arc::new(Metered::new(model, meter.clone())?);
        Ok(Self {
            extract: Arc::clone(&model),
            tag: Arc::clone(&model),
            synth: model,
            meter,
        })
    }

    /// One model per stage, both behind `meter` at the built-in table's price.
    ///
    /// # Errors
    /// `Unpriced` when the table cannot price either model.
    pub fn pair<A: Backend + 'static, B: Backend + 'static>(
        meter: SpendMeter,
        extract: A,
        synth: B,
    ) -> Result<Self, LlmError> {
        let extract: Arc<dyn ChatModel> = Arc::new(Metered::new(extract, meter.clone())?);
        Ok(Self {
            tag: Arc::clone(&extract),
            extract,
            synth: Arc::new(Metered::new(synth, meter.clone())?),
            meter,
        })
    }

    /// One model per stage at explicit prices, both behind `meter`: what
    /// [`config::Config::models`] builds, where the price came from the file
    /// or the provider is free.
    #[must_use]
    pub fn priced<A: Backend + 'static, B: Backend + 'static>(
        meter: SpendMeter,
        extract: A,
        extract_price: Price,
        synth: B,
        synth_price: Price,
    ) -> Self {
        let extract: Arc<dyn ChatModel> =
            Arc::new(Metered::priced(extract, meter.clone(), extract_price));
        Self {
            tag: Arc::clone(&extract),
            extract,
            synth: Arc::new(Metered::priced(synth, meter.clone(), synth_price)),
            meter,
        }
    }

    /// `self` with `tag` at `price` as the model that tags raters'
    /// comments, behind the same meter as the other stages: what
    /// [`config::Config::models`] builds from `[models.tag]` or its default.
    #[must_use]
    pub fn with_tagger<T: Backend + 'static>(mut self, tag: T, price: Price) -> Self {
        self.tag = Arc::new(Metered::priced(tag, self.meter.clone(), price));
        self
    }

    /// The extraction/classification model (cheap, low effort).
    #[must_use]
    pub fn extract(&self) -> Arc<dyn ChatModel> {
        Arc::clone(&self.extract)
    }

    /// The synthesis model (the one that answers).
    #[must_use]
    pub fn synth(&self) -> Arc<dyn ChatModel> {
        Arc::clone(&self.synth)
    }

    /// The model that tags raters' comments (the cheapest call there is).
    #[must_use]
    pub fn tag(&self) -> Arc<dyn ChatModel> {
        Arc::clone(&self.tag)
    }

    /// The spend counters every model bills to.
    #[must_use]
    pub fn meter(&self) -> &SpendMeter {
        &self.meter
    }

    /// The zero-configuration setup, from the environment: Anthropic's
    /// first-party API with `ANTHROPIC_API_KEY` (and `ANTHROPIC_BASE_URL`),
    /// `claude-opus-5-6` for both stages, one spend cap from `JUDGE_MAX_USD`.
    /// The binaries go through [`config::Config::load`], which builds this
    /// same setup when there is no `judge.toml`.
    ///
    /// # Errors
    /// `MissingApiKey`, `BadMaxSpend`, or if the HTTP client cannot be built.
    pub fn from_env() -> Result<Self, LlmError> {
        Self::single(
            SpendMeter::from_env()?,
            judge_anthropic::Anthropic::from_env()?,
        )
    }
}

/// Knobs for [`build_deps_with`]; [`Default`] is what [`build_deps`] uses.
#[derive(Clone, Debug, Default)]
pub struct DepsConfig {
    /// Extraction request knobs: effort, output ceiling, history turns.
    pub extract: extract::ExtractConfig,
    /// Synthesis request knobs: effort, output ceiling, refusal fallback.
    pub synth: SynthConfig,
    /// Size caps for the synthesizer's user turn.
    pub budget: synth::Budget,
    /// A line appended to the cached material block, so one evaluation run
    /// cannot read another's cache of the same question's material (the eval
    /// sets one per run; see [`synth::LlmSynthesizer::with_cache_marker`]).
    /// `None` everywhere else, so the requests the bot sends are unchanged.
    pub cache_marker: Option<String>,
}

/// Wire the Postgres adapters and the model adapters into [`Deps`] with
/// [`DepsConfig::default`]. `vectors` is optional: without one the retriever
/// skips its vector search and orders prior calls by recency. A binary that also
/// builds a `PgCallStore` hands it the same `Arc` ([`config::Config::vectors`]),
/// so the space check runs once.
#[must_use]
pub fn build_deps(pool: PgPool, models: &Models, vectors: Option<Arc<Vectors>>) -> Deps {
    build_deps_with(pool, models, vectors, &DepsConfig::default())
}

/// [`build_deps`] with explicit configuration.
#[must_use]
pub fn build_deps_with(
    pool: PgPool,
    models: &Models,
    vectors: Option<Arc<Vectors>>,
    cfg: &DepsConfig,
) -> Deps {
    let mut retriever = PgRetriever::new(pool.clone());
    if let Some(v) = vectors {
        retriever = retriever.with_vectors(v);
    }
    let retriever: Arc<dyn Retriever> = Arc::new(retriever);
    let synthesizer =
        synth::LlmSynthesizer::new(models.synth(), cfg.synth.clone(), Arc::clone(&retriever))
            .with_budget(cfg.budget)
            .with_cache_marker(cfg.cache_marker.clone());
    Deps {
        extractor: Arc::new(extract::LlmExtractor::new(
            models.extract(),
            cfg.extract.clone(),
        )),
        resolver: Arc::new(PgResolver::new(pool)),
        retriever,
        synthesizer: Arc::new(synthesizer),
    }
}
