//! The composition every serving role of a process builds on: the models
//! behind the one spend meter, the vector space check, the call store, the
//! spend ledger and the process's [`Shutdown`]. `judgebot` builds one [`Serving`] whatever roles it opens, so
//! the Discord bot and the HTTP interfaces of one process share a meter, a
//! `Vectors` and a budget period, and each role adds only its own adapter
//! ([`crate::discord::serve`], `judge_api::run`).

use std::sync::Arc;

use anyhow::Result;
use judge_core::{CallStore, Deps};
use sqlx::PgPool;

use crate::{
    Models, budget, build_deps_with,
    config::Config,
    db::{PgCallStore, Vectors},
    maintenance::Availability,
    shutdown::{FLUSH_LIMIT, Shutdown},
    tagging::{self, Tagger},
};

/// The process's shared composition. Made only by [`Serving::start`], which
/// also loads the period's spend, so no role can answer a question before the
/// cap knows what has been spent.
pub struct Serving {
    pool: PgPool,
    judge: Config,
    models: Models,
    vectors: Option<Arc<Vectors>>,
    store: Arc<dyn CallStore>,
    ledger: budget::Syncing,
    shutdown: Shutdown,
    /// Open, or closed for a major upgrade's migration.
    availability: Availability,
    process: &'static str,
}

impl Serving {
    /// Over `models` (built from `judge` before anything connected, one
    /// meter): probe a cloud endpoint's credentials, run the vector space
    /// check once, open the call store and start the spend ledger for
    /// `process` (its name in alerts and the log). Every role winds down on
    /// `shutdown`.
    ///
    /// # Errors
    /// A cloud endpoint whose credential chain is empty, or an embedder that
    /// cannot be built.
    pub async fn start(
        pool: PgPool,
        judge: &Config,
        models: Models,
        shutdown: Shutdown,
        availability: Availability,
        process: &'static str,
    ) -> Result<Self> {
        // A cloud endpoint with no credentials fails here, not on the first question.
        judge.probe_auth().await?;
        // The embedder is optional: without one the retriever skips its vector
        // source. One `Vectors` for every adapter in the process: the space
        // check against `embedding_space` runs once and disables them all on
        // a mismatch.
        let vectors = judge.vectors(pool.clone())?;
        // The verdict (on, absent row, mismatch) lands here beside the summary,
        // not in the first request's log.
        if let Some(v) = &vectors {
            v.enabled().await;
        } else {
            tracing::warn!(
                "no embedder configured (VOYAGE_API_KEY or [models.embed]); running without vector search"
            );
        }
        let mut store = PgCallStore::new(pool.clone());
        if let Some(v) = &vectors {
            store = store.with_vectors(Arc::clone(v));
        }
        // Raters' comments are tagged by a model unless the operator turned
        // that off. The store queues each comment as it writes it, and the
        // sweep picks up what that left (a stopped process, a failed call).
        if judge.tagging().is_on() {
            let tagger = Arc::new(Tagger::new(
                pool.clone(),
                models.tag(),
                models.meter().clone(),
                judge.tag_config(),
            ));
            store = store.with_tagger(Arc::clone(&tagger));
            tagging::watch(tagger, shutdown.clone(), availability.clone());
        } else {
            tracing::info!(
                "{}=false: raters' comments are not tagged by a model",
                tagging::TAGGING_ENV
            );
            // Comments that were waiting for tags when it was turned off
            // would wait for good, off the public pages.
            tagging::release_when_off(pool.clone(), shutdown.clone(), availability.clone());
        }
        let store: Arc<dyn CallStore> = Arc::new(store);
        // The period's spend so far is loaded before the first question can
        // arrive, on any role: they all bill to this one meter. The ledger
        // syncs on its own task for the life of the process; the handle
        // writes the last of it at a requested shutdown ([`Self::flush`]).
        let ledger = budget::start(
            pool.clone(),
            models.meter().clone(),
            judge.budget().clone(),
            process,
        )
        .await;
        tracing::info!(source = %judge.source_offer(), "source offer");
        Ok(Self {
            pool,
            judge: judge.clone(),
            models,
            vectors,
            store,
            ledger,
            shutdown,
            availability,
            process,
        })
    }

    /// The process's shutdown, which every role winds down on.
    #[must_use]
    pub fn shutdown(&self) -> &Shutdown {
        &self.shutdown
    }

    /// Whether the roles answer questions yet ([`crate::maintenance`]).
    #[must_use]
    pub fn availability(&self) -> &Availability {
        &self.availability
    }

    /// Write the spend since the ledger's last sync, before a requested
    /// shutdown exits: the answers drained last were billed after it.
    /// Bounded by [`FLUSH_LIMIT`].
    pub async fn flush(&self) {
        flush(&self.ledger).await;
    }

    /// The process's name, for alerts, the log and its leases.
    #[must_use]
    pub const fn process(&self) -> &'static str {
        self.process
    }

    /// The pool every adapter of the process shares.
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The loaded configuration.
    #[must_use]
    pub fn judge(&self) -> &Config {
        &self.judge
    }

    /// The models, billed to the process's one meter.
    #[must_use]
    pub fn models(&self) -> &Models {
        &self.models
    }

    /// The process's one `Vectors`, if an embedder is configured.
    #[must_use]
    pub fn vectors(&self) -> Option<&Arc<Vectors>> {
        self.vectors.as_ref()
    }

    /// The call store (with the vectors, when there are any).
    #[must_use]
    pub fn store(&self) -> Arc<dyn CallStore> {
        Arc::clone(&self.store)
    }

    /// A fresh [`Deps`] over the shared models and vectors. Each role takes
    /// its own: the Discord layer wraps the retriever in its own capture.
    #[must_use]
    pub fn deps(&self) -> Deps {
        build_deps_with(
            self.pool.clone(),
            &self.models,
            self.vectors.clone(),
            &self.judge.deps_config(),
        )
    }
}

/// `ledger`'s last write, given up after [`FLUSH_LIMIT`] (logged): the spend
/// was capped all the same, only its record is short.
pub async fn flush(ledger: &budget::Syncing) {
    if tokio::time::timeout(FLUSH_LIMIT, ledger.flush())
        .await
        .is_err()
    {
        tracing::warn!(
            limit_secs = FLUSH_LIMIT.as_secs(),
            "spend ledger: the last write got no answer; this run's last spend is missing from `judge-cli stats`"
        );
    }
}
