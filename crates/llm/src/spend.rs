//! The spend cap: [`Metered`] wraps any [`ChatModel`] and refuses a request
//! whose worst-case cost would take the shared total past the cap.
//!
//! Enforcement is by *reservation*: before a request is sent, a worst-case
//! estimate of its cost (`max_tokens` at the output price plus the request
//! at the input price) is added to the shared counter and the request is
//! refused if that would exceed the cap; after the response the reservation
//! is replaced by the actual usage. Concurrent callers therefore cannot
//! collectively overshoot by more than the estimation error of one call, and
//! a 2xx body that fails to decode is still billed from its usage when the
//! backend could parse that much ([`LlmError::Decode`]'s `billed`).
//!
//! The counters live in a [`SpendMeter`]: every `Metered` built over the
//! same meter shares one total and one cap (one cap per process, as the
//! interfaces expect), and the meter is what they read `spent_usd()` from.
//!
//! The total is this process's, for its lifetime. A *budget period* is built
//! on one extra number, the [`SpendMeter::set_adjustment_micro`] adjustment:
//! what to add to the process total to get "spent this period" (other
//! processes' spend in, this process's earlier periods out). The cap is
//! checked against total plus adjustment. Whoever owns the ledger computes
//! it (`judge_bot::budget`); this crate stays free of storage and clocks.
//!
//! `Metered` is the only [`ChatModel`] there is (the trait is sealed), so
//! the pipeline cannot be handed a backend that skips this. A model that
//! costs nothing ([`Price::Free`], a local server) skips the reservation and
//! is only counted, so an exhausted cap on a paid sibling does not refuse it.
//!
//! The embedders (`judge-embed`'s `MeteredEmbedder`) bill to the same meter
//! through [`SpendMeter::reserve_embedding_usd`] and the [`Reservation`] it
//! hands back: the same reserve-then-settle, against the same cap, so one
//! process has one total whatever it calls. Their requests and refusals are
//! counted apart from the chat calls ([`SpendMeter::embedding_calls`],
//! [`SpendMeter::embedding_refusals`]), so a chat call count and the
//! "questions are being refused" alert mean what they always did. A chat
//! call billed as [`Stage::Tagging`] is refused apart too
//! ([`SpendMeter::tagging_refusals`]): it tags a rater's comment in the
//! background, and no question waits on it.
//!
//! The worst-case input term is sized from the serialized *neutral* request,
//! not the wire body the backend builds afterwards; it is a few percent
//! larger than the body (untransformed schemas, tags), pessimistic either
//! way, and replaced by the real usage after the call.

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
};

use async_trait::async_trait;
use judge_core::{Bill, Cost, Stage, Tokens};

use crate::{
    Backend, Capabilities, ChatModel, ChatRequest, ChatResponse, LlmError, Usage, types::sealed,
};

/// `JUDGE_MAX_USD` fallback, and the cap every [`SpendMeter::new`] starts
/// with: deliberately conservative for a prototype on a small credit balance.
pub const DEFAULT_MAX_SPEND_USD: f64 = 5.00;
/// Micro-dollars per dollar (spend is tracked as an integer so `AtomicU64` can hold it).
const MICRO_PER_USD: f64 = 1_000_000.0;

/// USD per million tokens for one model.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pricing {
    /// Uncached input tokens.
    pub input: f64,
    /// Output tokens (reasoning included).
    pub output: f64,
    /// Prompt-cache reads.
    pub cache_read: f64,
    /// Prompt-cache writes.
    pub cache_write: f64,
}

impl Pricing {
    /// Estimated cost of `usage` in USD.
    #[must_use]
    pub fn usd(&self, usage: &Usage) -> f64 {
        #[expect(
            clippy::cast_precision_loss,
            reason = "u64 -> f64 loses nothing below 2^53 tokens; billing estimates need no more"
        )]
        let tok = |n: u64| n as f64 / 1_000_000.0;
        tok(usage.input) * self.input
            + tok(usage.output) * self.output
            + tok(usage.cache_read) * self.cache_read
            + tok(usage.cache_write) * self.cache_write
    }
}

/// A built-in table entry: one rate card, or two chosen by how long the
/// prompt is. Anthropic bills some models at a higher card once the prompt
/// passes a threshold, for every token of that request. Operator rates
/// ([`Price::PerToken`]) stay a single [`Pricing`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    /// The card for a prompt at or below `long`'s threshold (or every prompt).
    pub base: Pricing,
    /// The card for a longer prompt, where the model has one.
    pub long: Option<LongContext>,
}

/// The rate card a model is billed at once its prompt passes `above` tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LongContext {
    /// Prompt tokens (uncached input, cache reads and cache writes) at or
    /// below which [`Rate::base`] applies.
    pub above: u64,
    /// The card for every token of a longer request, output included.
    pub pricing: Pricing,
}

impl Rate {
    /// One card for every prompt length.
    #[must_use]
    pub const fn flat(base: Pricing) -> Self {
        Self { base, long: None }
    }

    /// The card a request with `prompt_tokens` of prompt is billed at.
    #[must_use]
    pub fn card(&self, prompt_tokens: u64) -> Pricing {
        match self.long {
            Some(long) if prompt_tokens > long.above => long.pricing,
            _ => self.base,
        }
    }

    /// Estimated cost of `usage` in USD, on the card its prompt length selects.
    #[must_use]
    pub fn usd(&self, usage: &Usage) -> f64 {
        self.card(usage.input + usage.cache_read + usage.cache_write)
            .usd(usage)
    }
}

/// What a model is billed at. A closed sum so that "costs nothing" is a
/// state the cap understands rather than a bypass beside it, and so that
/// where a rate came from decides how a response is settled: the built-in
/// table is looked up again by the model the *response* names (an Anthropic
/// fallback may have routed elsewhere), an operator's rate is the rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Price {
    /// Never reserves and never settles; calls are still counted and usage
    /// still logged. For a local server or a flat-rate proxy.
    Free,
    /// The built-in table's rate for the configured model. Reserves at this
    /// rate; settles at [`pricing_for`] the response's model, which prices an
    /// Anthropic model the table does not list as the default.
    Table(Rate),
    /// An operator-supplied rate (`[models.<stage>.pricing]`): reserves and
    /// settles at exactly this, whatever model the response names. The table
    /// is never consulted, so a proxy priced above or below it bills as the
    /// operator said.
    PerToken(Pricing),
}

/// The Anthropic provider key in [`PRICES`].
pub const ANTHROPIC: &str = "anthropic";
/// Opus 5.5 and 5.6 alike.
const OPUS_5: Pricing = Pricing {
    input: 4.0,
    output: 20.0,
    cache_read: 0.20,
    cache_write: 5.0,
};
/// Sonnet 5.5 and 5.6 alike.
const SONNET_5: Pricing = Pricing {
    input: 2.0,
    output: 10.0,
    cache_read: 0.10,
    cache_write: 2.50,
};
/// Haiku 5.5 has two cards: this one up to 100K prompt tokens, five times it beyond.
const HAIKU_5_5: Rate = Rate {
    base: Pricing {
        input: 0.10,
        output: 0.50,
        cache_read: 0.01,
        cache_write: 0.125,
    },
    long: Some(LongContext {
        above: 100_000,
        pricing: Pricing {
            input: 0.50,
            output: 2.50,
            cache_read: 0.05,
            cache_write: 0.625,
        },
    }),
};

/// Built-in price table, `(provider, model)` → USD per million tokens.
/// Opus 5.6 and Sonnet 5.6 taken from their launch pricing 2026-12-21 (cache
/// reads at 0.05 × input), Haiku 5.5 from its launch pricing 2026-10-07 (cache
/// reads at 0.1 ×), writes at the usual 1.25 × input. Opus 5.5 and Sonnet 5.5
/// cost what their successors do.
///
/// The table lists the current models and the version before each upgraded one. An upgrade adds
/// its row once its own gold runs have been read, and drops the row of the
/// model before its predecessor: 5.5 stays beside 5.6, and goes with the
/// upgrade after it. [`crate::SYNTH_EFFORTS`] and [`crate::EXTRACT_EFFORTS`]
/// list the same models.
/// Re-check when a model is added or a price changes.
pub const PRICES: &[(&str, &str, Rate)] = &[
    (ANTHROPIC, "claude-opus-5-6", Rate::flat(OPUS_5)),
    (ANTHROPIC, "claude-sonnet-5-6", Rate::flat(SONNET_5)),
    (ANTHROPIC, "claude-haiku-5-5", HAIKU_5_5),
    // The previous generation, until the next upgrade.
    (ANTHROPIC, "claude-opus-5-5", Rate::flat(OPUS_5)),
    (ANTHROPIC, "claude-sonnet-5-5", Rate::flat(SONNET_5)),
];

/// Pricing for `model` at `provider`. An unknown Anthropic model (including
/// a fallback the server routed to) is priced as the default model, Opus 5.6,
/// the dearest in the table; a dearer one needs an operator's rate. An unknown
/// model elsewhere is `None`, because it could be anything and the operator
/// must say.
#[must_use]
pub fn pricing_for(provider: &str, model: &str) -> Option<Rate> {
    PRICES
        .iter()
        .find(|(p, m, _)| *p == provider && *m == model)
        .map(|(_, _, rate)| *rate)
        .or_else(|| (provider == ANTHROPIC).then_some(Rate::flat(OPUS_5)))
}

/// Spend counters and cap shared by everything built over one meter.
#[derive(Debug)]
struct Spend {
    /// Recorded spend plus in-flight reservations, in micro-dollars.
    micro_usd: AtomicU64,
    /// Billed chat calls ([`Metered`]).
    calls: AtomicU64,
    /// Billed embedding requests ([`SpendMeter::reserve_embedding_usd`]),
    /// kept apart so a chat call count reads as it always did.
    embedding_calls: AtomicU64,
    /// Cap in micro-dollars; shared, so a change through any handle applies to all.
    cap_micro_usd: AtomicU64,
    /// Added to `micro_usd` before it is compared with the cap (see the
    /// module docs). Zero unless a budget period is configured.
    adjustment_micro_usd: AtomicI64,
    /// Chat requests refused by the cap, so a watcher can tell the operator
    /// that questions are being refused.
    refusals: AtomicU64,
    /// Embedding requests refused by the cap. Not news by themselves: a
    /// question still answers without its vector search.
    embedding_refusals: AtomicU64,
    /// Tagging calls refused by the cap. No question was refused: the
    /// comment waits for budget.
    tagging_refusals: AtomicU64,
}

impl Spend {
    /// Reserve `estimate` micro-dollars atomically, or report the cap,
    /// counting the refusal in `refused`.
    fn reserve(&self, estimate: u64, refused: &AtomicU64) -> Result<(), LlmError> {
        let cap = self.cap_micro_usd.load(Ordering::Relaxed);
        let adjustment = self.adjustment_micro_usd.load(Ordering::Relaxed);
        let mut spent = self.micro_usd.load(Ordering::Relaxed);
        loop {
            let counted = counted(spent, adjustment);
            if counted >= cap || counted.saturating_add(estimate) > cap {
                refused.fetch_add(1, Ordering::Relaxed);
                return Err(LlmError::SpendCapExceeded {
                    spent: from_micro(counted),
                    cap: from_micro(cap),
                });
            }
            match self.micro_usd.compare_exchange_weak(
                spent,
                spent + estimate,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(()),
                Err(actual) => spent = actual,
            }
        }
    }

    /// Replace a reservation by the actual cost; returns the new total.
    fn settle(&self, reserved: u64, actual: u64) -> u64 {
        if actual >= reserved {
            self.micro_usd
                .fetch_add(actual - reserved, Ordering::Relaxed)
                + (actual - reserved)
        } else {
            self.micro_usd
                .fetch_sub(reserved - actual, Ordering::Relaxed)
                - (reserved - actual)
        }
    }
}

/// `spent` as the cap sees it: with the period adjustment, never below zero.
fn counted(spent: u64, adjustment: i64) -> u64 {
    if adjustment >= 0 {
        spent.saturating_add(adjustment.unsigned_abs())
    } else {
        spent.saturating_sub(adjustment.unsigned_abs())
    }
}

/// The handle to one process's spend counters and cap. Cheap to clone;
/// every clone reads and caps the same total.
#[derive(Clone)]
pub struct SpendMeter(Arc<Spend>);

impl Default for SpendMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for SpendMeter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpendMeter")
            .field("spent_usd", &self.spent_usd())
            .field("max_spend_usd", &self.max_spend_usd())
            .field("calls", &self.calls())
            .finish()
    }
}

impl SpendMeter {
    /// A fresh meter capped at [`DEFAULT_MAX_SPEND_USD`].
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(Spend {
            micro_usd: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            embedding_calls: AtomicU64::new(0),
            cap_micro_usd: AtomicU64::new(to_micro(DEFAULT_MAX_SPEND_USD)),
            adjustment_micro_usd: AtomicI64::new(0),
            refusals: AtomicU64::new(0),
            embedding_refusals: AtomicU64::new(0),
            tagging_refusals: AtomicU64::new(0),
        }))
    }

    /// A fresh meter capped by `JUDGE_MAX_USD`, defaulting to [`DEFAULT_MAX_SPEND_USD`].
    ///
    /// # Errors
    /// `BadMaxSpend` when the variable is set but not a finite non-negative number.
    pub fn from_env() -> Result<Self, LlmError> {
        Self::from_var(crate::env::process("JUDGE_MAX_USD").as_deref())
    }

    /// [`Self::from_env`] over the variable's value as read by the caller
    /// (a config loader that injects its environment), so nothing here
    /// touches the process environment.
    ///
    /// # Errors
    /// `BadMaxSpend` when `raw` is not a finite non-negative number.
    pub fn from_var(raw: Option<&str>) -> Result<Self, LlmError> {
        let meter = Self::new();
        match raw {
            Some(raw) => meter.with_max_spend_usd(env_cap(raw)?),
            None => Ok(meter),
        }
    }

    /// Cap cumulative estimated spend. The cap is shared with every clone
    /// (made before or after this call), like the counter itself.
    ///
    /// # Errors
    /// `BadMaxSpend` unless `cap_usd` is finite and non-negative.
    pub fn with_max_spend_usd(self, cap_usd: f64) -> Result<Self, LlmError> {
        self.set_max_spend_usd(cap_usd)?;
        Ok(self)
    }

    /// [`Self::with_max_spend_usd`] in place.
    ///
    /// # Errors
    /// `BadMaxSpend` unless `cap_usd` is finite and non-negative.
    pub fn set_max_spend_usd(&self, cap_usd: f64) -> Result<(), LlmError> {
        if !(cap_usd.is_finite() && cap_usd >= 0.0) {
            return Err(LlmError::BadMaxSpend {
                setting: "spend cap",
                value: cap_usd.to_string(),
            });
        }
        self.0
            .cap_micro_usd
            .store(to_micro(cap_usd), Ordering::Relaxed);
        Ok(())
    }

    /// The cap in USD.
    #[must_use]
    pub fn max_spend_usd(&self) -> f64 {
        from_micro(self.0.cap_micro_usd.load(Ordering::Relaxed))
    }

    /// Estimated USD spent through every model sharing this meter.
    #[must_use]
    pub fn spent_usd(&self) -> f64 {
        from_micro(self.0.micro_usd.load(Ordering::Relaxed))
    }

    /// Billed chat calls through every model sharing this meter. Embedding
    /// requests are [`Self::embedding_calls`].
    #[must_use]
    pub fn calls(&self) -> u64 {
        self.0.calls.load(Ordering::Relaxed)
    }

    /// Billed embedding requests through every embedder sharing this meter.
    #[must_use]
    pub fn embedding_calls(&self) -> u64 {
        self.0.embedding_calls.load(Ordering::Relaxed)
    }

    /// [`Self::spent_usd`] in whole micro-dollars, in-flight reservations
    /// included: the exact figure a ledger does its arithmetic in.
    #[must_use]
    pub fn spent_micro(&self) -> u64 {
        self.0.micro_usd.load(Ordering::Relaxed)
    }

    /// What the cap is compared with: the process total plus the adjustment.
    #[must_use]
    pub fn counted_usd(&self) -> f64 {
        from_micro(self.counted_micro())
    }

    /// [`Self::counted_usd`] in whole micro-dollars, in-flight reservations
    /// included.
    #[must_use]
    pub fn counted_micro(&self) -> u64 {
        counted(
            self.0.micro_usd.load(Ordering::Relaxed),
            self.0.adjustment_micro_usd.load(Ordering::Relaxed),
        )
    }

    /// [`Self::max_spend_usd`] in whole micro-dollars.
    #[must_use]
    pub fn max_spend_micro(&self) -> u64 {
        self.0.cap_micro_usd.load(Ordering::Relaxed)
    }

    /// Set what is added to the process total before the cap is checked, in
    /// micro-dollars. Positive counts spend this meter never saw (another
    /// process in the same budget period); negative discounts spend it did
    /// see (an earlier period). Shared with every clone.
    pub fn set_adjustment_micro(&self, adjustment: i64) {
        self.0
            .adjustment_micro_usd
            .store(adjustment, Ordering::Relaxed);
    }

    /// Add `micro` micro-dollars to the process total with no call behind it
    /// and no cap check. For a ledger's tests, which need a total to move and
    /// have no backend to send through; nothing in the pipeline calls it.
    #[doc(hidden)]
    pub fn record_micro(&self, micro: u64) {
        self.0.micro_usd.fetch_add(micro, Ordering::Relaxed);
    }

    /// Chat requests the cap has refused since the process started: what
    /// the "questions are being refused" alert watches.
    #[must_use]
    pub fn refusals(&self) -> u64 {
        self.0.refusals.load(Ordering::Relaxed)
    }

    /// Embedding requests the cap has refused since the process started.
    #[must_use]
    pub fn embedding_refusals(&self) -> u64 {
        self.0.embedding_refusals.load(Ordering::Relaxed)
    }

    /// Tagging calls ([`Stage::Tagging`]) the cap has refused since the
    /// process started. Not among [`Self::refusals`]: no question was
    /// refused.
    #[must_use]
    pub fn tagging_refusals(&self) -> u64 {
        self.0.tagging_refusals.load(Ordering::Relaxed)
    }

    /// What is left under the cap: the cap less [`Self::counted_usd`],
    /// never below zero.
    #[must_use]
    pub fn remaining_usd(&self) -> f64 {
        (self.max_spend_usd() - self.counted_usd()).max(0.0)
    }

    /// Take `usd` (a worst case) out of what is left under the cap before an
    /// embedding request is sent, or refuse it as a chat model's send is
    /// refused ([`LlmError::SpendCapExceeded`]). For the embedders in
    /// `judge-embed`; [`Metered`] reserves the same way for chat. A refusal
    /// counts in [`Self::embedding_refusals`] and a settled request in
    /// [`Self::embedding_calls`], not in the chat counters.
    ///
    /// # Errors
    /// [`LlmError::SpendCapExceeded`] when the reservation would pass the cap.
    pub fn reserve_embedding_usd(&self, usd: f64) -> Result<Reservation, LlmError> {
        let micro = to_micro(usd);
        self.0.reserve(micro, &self.0.embedding_refusals)?;
        Ok(Reservation {
            meter: self.clone(),
            micro,
            open: true,
        })
    }

    /// Count an embedding request that reserved nothing (a free model).
    pub fn count_free_embedding(&self) {
        self.0.embedding_calls.fetch_add(1, Ordering::Relaxed);
    }
}

/// A worst case taken out of a [`SpendMeter`] by
/// [`SpendMeter::reserve_embedding_usd`], to be replaced by what the request
/// really cost. A request that failed before anything was billed hands it
/// back with [`Reservation::release`]. Dropped unsettled (its future was
/// cancelled, perhaps after the provider billed) it is kept whole as the
/// cost, as [`Metered`] keeps a cancelled chat call's: the cap errs high,
/// never low.
#[derive(Debug)]
#[must_use = "settle a reservation once the request is billed, or release it if it was not"]
pub struct Reservation {
    meter: SpendMeter,
    micro: u64,
    open: bool,
}

impl Reservation {
    /// The amount reserved, in USD.
    #[must_use]
    pub fn usd(&self) -> f64 {
        from_micro(self.micro)
    }

    /// Replace the reservation by `usd`, the billed cost, and count the
    /// request. Returns the meter's process total afterwards, in USD.
    #[must_use = "the total is what the call log line reports"]
    pub fn settle_usd(mut self, usd: f64) -> f64 {
        self.open = false;
        let total = self.meter.0.settle(self.micro, to_micro(usd));
        self.meter.0.embedding_calls.fetch_add(1, Ordering::Relaxed);
        from_micro(total)
    }

    /// Keep the whole reservation as the cost and count the request: for a
    /// billed response that did not say what it used. Returns the process
    /// total afterwards, in USD.
    #[must_use = "the total is what the call log line reports"]
    pub fn settle_reserved(self) -> f64 {
        let usd = self.usd();
        self.settle_usd(usd)
    }

    /// Hand the reservation back: the request failed before the provider
    /// billed anything (a transport failure, an error status).
    pub fn release(mut self) {
        self.open = false;
        self.meter.0.settle(self.micro, 0);
    }
}

impl Drop for Reservation {
    /// Unsettled and unreleased: the request's fate is unknown, so the worst
    /// case stays spent and the request is counted.
    fn drop(&mut self) {
        if self.open {
            self.meter.0.embedding_calls.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A [`Backend`] behind the spend cap, and the only [`ChatModel`]. Every
/// send goes through [`ChatModel::complete`] here: reserve, send, settle.
pub struct Metered<B> {
    inner: B,
    meter: SpendMeter,
    /// What the configured model is billed at (see [`Price`] for how the
    /// response's model figures in settlement).
    price: Price,
}

impl<B: Clone> Clone for Metered<B> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            meter: self.meter.clone(),
            price: self.price,
        }
    }
}

impl<B: fmt::Debug> fmt::Debug for Metered<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Metered")
            .field("inner", &self.inner)
            .field("meter", &self.meter)
            .field("price", &self.price)
            .finish()
    }
}

impl<B: Backend> Metered<B> {
    /// Put `inner` behind `meter` at the built-in table's price.
    ///
    /// # Errors
    /// `Unpriced` when the table cannot price the model (see [`pricing_for`]).
    pub fn new(inner: B, meter: SpendMeter) -> Result<Self, LlmError> {
        let pricing =
            pricing_for(inner.provider(), inner.model()).ok_or_else(|| LlmError::Unpriced {
                provider: inner.provider().to_owned(),
                model: inner.model().to_owned(),
            })?;
        Ok(Self::priced(inner, meter, Price::Table(pricing)))
    }

    /// Put `inner` behind `meter` at a given price: an operator-supplied
    /// rate ([`Price::PerToken`], authoritative), the table's
    /// ([`Price::Table`]), or [`Price::Free`].
    #[must_use]
    pub fn priced(inner: B, meter: SpendMeter, price: Price) -> Self {
        Self {
            inner,
            meter,
            price,
        }
    }

    /// What this model is billed at.
    #[must_use]
    pub fn price(&self) -> Price {
        self.price
    }

    /// The shared meter.
    #[must_use]
    pub fn meter(&self) -> SpendMeter {
        self.meter.clone()
    }

    /// The wrapped backend.
    #[must_use]
    pub fn inner(&self) -> &B {
        &self.inner
    }

    /// Reserve the worst case of `req`, or nothing for a free model. A
    /// refusal is noted on `bill`.
    fn reserve(&self, req: &ChatRequest, bill: &Bill) -> Result<Option<ChatReservation>, LlmError> {
        let (rate, from_table) = match self.price {
            Price::Free => return Ok(None),
            Price::Table(rate) => (rate, true),
            Price::PerToken(pricing) => (Rate::flat(pricing), false),
        };
        let micro = estimate_micro(req, &rate);
        // A tagging refused is not a question refused, which is what
        // `refusals` tells the operator about.
        let refused = match bill.stage() {
            Stage::Tagging => &self.meter.0.tagging_refusals,
            Stage::Extraction | Stage::Synthesis | Stage::ToolRound | Stage::Embedding => {
                &self.meter.0.refusals
            }
        };
        self.meter
            .0
            .reserve(micro, refused)
            .inspect_err(|_| bill.cap_refused())?;
        Ok(Some(ChatReservation {
            rate,
            from_table,
            micro,
        }))
    }

    /// Replace `reserved` by the real cost of a billed response in the
    /// shared counters, add it to `bill`, and log it. A response that
    /// reported no `usage` (or all zeros, for a paid model) keeps the whole
    /// reservation on the meter, and is charged at it as a
    /// [`Cost::WorstCase`], with no tokens.
    fn record(
        &self,
        reserved: Option<ChatReservation>,
        model: &str,
        usage: Option<&Usage>,
        bill: &Bill,
    ) {
        // A count of nothing on a paid response is not a measurement: a server
        // that fills `usage` with zeros is billed as one that leaves it out.
        let usage = usage.filter(|u| reserved.is_none() || **u != Usage::default());
        let cost = match (reserved, usage) {
            (None, _) => Cost::ZERO,
            (Some(r), Some(usage)) => {
                // Only a table price is re-read for the model the response
                // names; an operator's rate is what the operator pays,
                // whatever the server called the model.
                let rate = if r.from_table {
                    pricing_for(self.inner.provider(), model).unwrap_or(r.rate)
                } else {
                    r.rate
                };
                let usd = rate.usd(usage);
                self.meter.0.settle(r.micro, to_micro(usd));
                Cost::Billed(usd)
            }
            // Billed at an unknown amount: the worst case stays spent.
            (Some(r), None) => Cost::WorstCase(from_micro(r.micro)),
        };
        let tokens = usage.map(|u| Tokens {
            input: u.input,
            output: u.output,
            cache_read: u.cache_read,
            cache_write: u.cache_write,
        });
        bill.charge(self.inner.provider(), model, tokens, cost);
        let total = self.meter.0.micro_usd.load(Ordering::Relaxed);
        let calls = self.meter.0.calls.fetch_add(1, Ordering::Relaxed) + 1;
        let usage = usage.copied().unwrap_or_default();
        tracing::info!(
            provider = self.inner.provider(),
            model,
            stage = bill.stage().id(),
            input_tokens = usage.input,
            output_tokens = usage.output,
            cache_read_tokens = usage.cache_read,
            cache_write_tokens = usage.cache_write,
            usage_reported = tokens.is_some(),
            usd = format_args!("{:.4}", cost.usd()),
            worst_case = cost.is_estimate(),
            cumulative_usd = format_args!("{:.4}", from_micro(total)),
            calls,
            "llm call"
        );
    }
}

/// A worst case taken out of the shared total before a send, to be replaced by the real cost.
#[derive(Clone, Copy)]
struct ChatReservation {
    /// The rate reserved at.
    rate: Rate,
    /// Whether `rate` came from the table (settle by the response's model) or the operator (settle at `rate`).
    from_table: bool,
    micro: u64,
}

impl<B: Backend> sealed::Sealed for Metered<B> {}

#[async_trait]
impl<B: Backend> ChatModel for Metered<B> {
    async fn complete(&self, req: &ChatRequest, bill: &Bill) -> Result<ChatResponse, LlmError> {
        // Checked before anything is reserved: nobody is waiting for the answer.
        if bill.stop_if_abandoned() {
            tracing::info!(
                stage = bill.stage().id(),
                "the caller went away; request not sent"
            );
            return Err(LlmError::Abandoned);
        }
        let reserved = self.reserve(req, bill)?;
        match self.inner.complete(req).await {
            Ok(resp) => {
                self.record(reserved, &resp.model, resp.usage.as_ref(), bill);
                Ok(resp)
            }
            // A body that was billed but did not decode still counts; anything else frees the reservation.
            Err(LlmError::Decode {
                source,
                billed: Some(billed),
            }) => {
                self.record(
                    reserved,
                    billed
                        .model
                        .as_deref()
                        .unwrap_or_else(|| self.inner.model()),
                    Some(&billed.usage),
                    bill,
                );
                Err(LlmError::Decode {
                    source,
                    billed: Some(billed),
                })
            }
            // A 2xx body neither a response nor a usage could be read from: the
            // provider billed it at an amount nobody knows, so the worst case stays.
            Err(LlmError::Decode {
                source,
                billed: None,
            }) => {
                self.record(reserved, self.inner.model(), None, bill);
                Err(LlmError::Decode {
                    source,
                    billed: None,
                })
            }
            Err(err) => {
                if let Some(r) = reserved {
                    self.meter.0.settle(r.micro, 0);
                }
                Err(err)
            }
        }
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn provider(&self) -> &'static str {
        self.inner.provider()
    }

    fn model(&self) -> &str {
        self.inner.model()
    }
}

/// `JUDGE_MAX_USD`'s value as a cap, naming the variable when it is not one
/// (an operator reading the startup failure must know which key to fix).
fn env_cap(raw: &str) -> Result<f64, LlmError> {
    let bad = || LlmError::BadMaxSpend {
        setting: "JUDGE_MAX_USD",
        value: raw.to_owned(),
    };
    let cap = raw.trim().parse::<f64>().map_err(|_| bad())?;
    (cap.is_finite() && cap >= 0.0)
        .then_some(cap)
        .ok_or_else(bad)
}

/// Worst-case cost of `req` in micro-dollars: `max_tokens` at the output
/// price plus the serialized neutral request at roughly four bytes per token
/// at the uncached input price. Deliberately pessimistic; the reservation is
/// replaced by the real usage afterwards. The card is chosen at half as many
/// tokens again as the estimate, because a newer tokenizer counts about 30%
/// more tokens than four bytes each: a prompt near a long-context threshold
/// is reserved on the dearer card rather than settling five times over it.
fn estimate_micro(req: &ChatRequest, rate: &Rate) -> u64 {
    let body_bytes = serde_json::to_vec(req).map_or(0, |b| b.len());
    let tokens = u64::try_from(body_bytes / 4).unwrap_or(u64::MAX);
    let p = rate.card(tokens.saturating_add(tokens / 2));
    #[expect(
        clippy::cast_precision_loss,
        reason = "a rough token estimate from a byte count; far below 2^53"
    )]
    let input_tokens = tokens as f64;
    let usd = (f64::from(req.max_tokens) * p.output + input_tokens * p.input) / 1_000_000.0;
    to_micro(usd)
}

/// USD → micro-dollars, rounded to nearest; negative or NaN clamps to 0.
fn to_micro(usd: f64) -> u64 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "rounded and clamped at 0 first; values are tiny relative to u64::MAX"
    )]
    let m = (usd * MICRO_PER_USD).round().max(0.0) as u64;
    m
}

fn from_micro(micro: u64) -> f64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "micro-dollar amounts stay far below 2^53"
    )]
    let usd = micro as f64 / MICRO_PER_USD;
    usd
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AssistantTurn, Billed, Stop, StructuredOutput, ToolChoice};
    use std::sync::Mutex;

    /// A bill for a run nobody reads.
    fn bill() -> Bill {
        judge_core::Tally::new().bill(judge_core::Stage::Synthesis)
    }

    /// Answers with a scripted outcome and remembers nothing else.
    struct Stub {
        provider: &'static str,
        replies: Mutex<Vec<Result<ChatResponse, LlmError>>>,
    }

    fn reply(input: u64, output: u64, cache_read: u64, cache_write: u64) -> ChatResponse {
        ChatResponse {
            text: vec!["hi".into()],
            tool_calls: vec![],
            stop: Stop::EndTurn,
            usage: Some(Usage {
                input,
                output,
                cache_read,
                cache_write,
            }),
            model: "claude-opus-5-6".into(),
            assistant: AssistantTurn {
                backend: "stub",
                raw: serde_json::Value::Null,
            },
        }
    }

    fn stub(replies: Vec<Result<ChatResponse, LlmError>>) -> Stub {
        Stub {
            provider: ANTHROPIC,
            replies: Mutex::new(replies),
        }
    }

    #[async_trait]
    impl Backend for Stub {
        async fn complete(&self, _req: &ChatRequest) -> Result<ChatResponse, LlmError> {
            let mut r = self
                .replies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if r.is_empty() {
                return Err(LlmError::Request("no scripted reply".into()));
            }
            r.remove(0)
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                structured_output: StructuredOutput::Enforced,
                strict_tools: true,
                effort: true,
                cache_hints: true,
                refusal_fallbacks: true,
            }
        }
        fn provider(&self) -> &'static str {
            self.provider
        }
        fn model(&self) -> &'static str {
            "claude-opus-5-6"
        }
    }

    fn req(max_tokens: u32) -> ChatRequest {
        ChatRequest {
            max_tokens,
            system: vec![],
            turns: vec![crate::Turn::User(vec![crate::TextBlock::plain("hi")])],
            tools: vec![],
            tool_choice: ToolChoice::None,
            output: None,
            effort: None,
            thinking: false,
            fallbacks: None,
        }
    }

    #[test]
    fn anthropic_pricing_matches_table() {
        let u = Usage {
            input: 1_000_000,
            output: 1_000_000,
            cache_read: 1_000_000,
            cache_write: 1_000_000,
        };
        let usd = pricing_for(ANTHROPIC, "claude-opus-5-6").map_or_default(|p| p.usd(&u));
        assert!((usd - (4.0 + 20.0 + 0.2 + 5.0)).abs() < 1e-9, "{usd}");
        let usd = pricing_for(ANTHROPIC, "claude-sonnet-5-6").map_or_default(|p| p.usd(&u));
        assert!((usd - (2.0 + 10.0 + 0.1 + 2.5)).abs() < 1e-9, "{usd}");
        // The previous generation keeps its own price: Sonnet 5.5 is not billed as Opus.
        for (previous, current) in [
            ("claude-opus-5-5", "claude-opus-5-6"),
            ("claude-sonnet-5-5", "claude-sonnet-5-6"),
        ] {
            assert_eq!(
                pricing_for(ANTHROPIC, previous),
                pricing_for(ANTHROPIC, current)
            );
        }
        // Haiku 5.5's 4M-token prompt is past 100K, so every token is on the long card.
        let usd = pricing_for(ANTHROPIC, "claude-haiku-5-5").map_or_default(|p| p.usd(&u));
        assert!((usd - (0.5 + 2.5 + 0.05 + 0.625)).abs() < 1e-9, "{usd}");
        // Up to 100K prompt tokens, counting cache reads and writes, it is the base card.
        let short = |input, cache_read| Usage {
            input,
            output: 1_000_000,
            cache_read,
            cache_write: 0,
        };
        let haiku = pricing_for(ANTHROPIC, "claude-haiku-5-5").ok_or(LlmError::BadMaxSpend {
            setting: "test",
            value: String::new(),
        });
        let usd = haiku.as_ref().map_or_default(|r| r.usd(&short(100_000, 0)));
        assert!((usd - (0.01 + 0.5)).abs() < 1e-9, "{usd}");
        let usd = haiku
            .as_ref()
            .map_or_default(|r| r.usd(&short(60_000, 40_001)));
        assert!((usd - (0.03 + 2.5 + 0.002_000_05)).abs() < 1e-9, "{usd}");
        // The reservation takes the long card from two thirds of the threshold on, so a
        // prompt the tokenizer counts higher than four bytes a token is not under-reserved.
        let rate = haiku.unwrap_or(Rate::flat(OPUS_5));
        let at = |bytes: usize| {
            let mut r = req(0);
            r.system = vec![crate::TextBlock::plain("x".repeat(bytes))];
            estimate_micro(&r, &rate)
        };
        // Micro-dollars; the request's own JSON adds a few dozen tokens.
        let base = at(240_000);
        assert!(
            (6_000..6_100).contains(&base),
            "60K tokens: the base card, {base}"
        );
        let long = at(280_000);
        assert!(
            (35_000..35_100).contains(&long),
            "70K tokens: the long card, {long}"
        );
        // Unknown Anthropic models price as the default, Opus 5.6; unknown providers are unpriced.
        assert_eq!(
            pricing_for(ANTHROPIC, "claude-something-new"),
            pricing_for(ANTHROPIC, "claude-opus-5-6")
        );
        assert_eq!(pricing_for("somewhere-else", "claude-opus-5-6"), None);
    }

    /// A model is supported in all three tables or in none: dropping a
    /// generation from one and not the others would change what it costs.
    #[test]
    fn the_price_and_effort_tables_list_the_same_models() {
        let priced: Vec<_> = PRICES.iter().map(|(p, m, _)| (*p, *m)).collect();
        for efforts in [crate::SYNTH_EFFORTS, crate::EXTRACT_EFFORTS] {
            let listed: Vec<_> = efforts.iter().map(|(p, m, _)| (*p, *m)).collect();
            assert_eq!(listed, priced);
        }
    }

    /// Each settled call is one charge on the run's tally, under the stage
    /// the caller named; an unreported usage is an unknown charge that keeps
    /// the reservation on the meter; a cap refusal marks the tally.
    #[tokio::test]
    async fn every_call_is_charged_to_the_run_it_names() -> Result<(), LlmError> {
        use judge_core::{Cost, Stage, Tally, Tokens};
        let mut unreported = reply(0, 0, 0, 0);
        unreported.usage = None;
        let meter = SpendMeter::new().with_max_spend_usd(20.0)?;
        let m = Metered::new(
            stub(vec![Ok(reply(1_000_000, 200_000, 0, 0)), Ok(unreported)]),
            meter.clone(),
        )?;
        let (run, other) = (Tally::new(), Tally::new());
        m.complete(&req(64), &run.bill(Stage::Extraction)).await?;
        let charges = run.charges();
        assert_eq!(charges.len(), 1);
        let first = charges
            .first()
            .ok_or(LlmError::Request("no charge".into()))?;
        assert_eq!(first.stage, Stage::Extraction);
        assert_eq!(
            (first.provider.as_str(), first.model.as_str()),
            (ANTHROPIC, "claude-opus-5-6")
        );
        assert_eq!(
            first.tokens,
            Some(Tokens {
                input: 1_000_000,
                output: 200_000,
                cache_read: 0,
                cache_write: 0
            })
        );
        assert!(
            matches!(run.cost(), Cost::Billed(usd) if (usd - 8.0).abs() < 1e-6),
            "{:?}",
            run.cost()
        );
        let before = meter.spent_usd();
        m.complete(&req(64), &other.bill(Stage::ToolRound)).await?;
        assert_eq!(
            run.charges().len(),
            1,
            "another run's call is not this run's"
        );
        assert_eq!(other.count(Stage::ToolRound), 1);
        let kept = meter.spent_usd() - before;
        assert!(kept > 0.0, "the reservation stays spent");
        assert!(
            matches!(other.cost(), Cost::WorstCase(usd) if (usd - kept).abs() < 1e-6),
            "no usage: charged at the worst case the meter kept, flagged; {:?}",
            other.cost()
        );
        assert!(!run.was_capped());
        let capped = Tally::new();
        let refused = m
            .complete(&req(16_000_000), &capped.bill(Stage::Synthesis))
            .await;
        assert!(
            matches!(refused, Err(LlmError::SpendCapExceeded { .. })),
            "{refused:?}"
        );
        assert!(capped.was_capped() && capped.charges().is_empty());
        // A tagging the cap refuses is counted apart: no question was
        // refused, so the count the questions alert watches does not move.
        let questions_refused = meter.refusals();
        let tagging = Tally::new();
        assert!(matches!(
            m.complete(&req(16_000_000), &tagging.bill(Stage::Tagging))
                .await,
            Err(LlmError::SpendCapExceeded { .. })
        ));
        assert_eq!(
            (meter.refusals(), meter.tagging_refusals()),
            (questions_refused, 1)
        );
        // A run whose caller went away sends nothing more and reserves nothing.
        let gone = Tally::new();
        gone.abandon();
        let queued = m.inner().replies.lock().map_or(0, |r| r.len());
        let before_gone = meter.spent_usd();
        assert!(matches!(
            m.complete(&req(64), &gone.bill(Stage::Synthesis)).await,
            Err(LlmError::Abandoned)
        ));
        assert_eq!(
            m.inner().replies.lock().map_or(0, |r| r.len()),
            queued,
            "not sent"
        );
        assert!((meter.spent_usd() - before_gone).abs() < 1e-12 && gone.charges().is_empty());
        assert!(gone.was_stopped() && !gone.was_capped());
        // All zeros from a paid model, and a 2xx body that read as nothing at
        // all, are worst cases too.
        let undecodable = || {
            serde_json::from_str::<u8>("x").map_or_else(
                |source| LlmError::Decode {
                    source,
                    billed: None,
                },
                |_| LlmError::Request("parsed".into()),
            )
        };
        let m = Metered::new(
            stub(vec![Ok(reply(0, 0, 0, 0)), Err(undecodable())]),
            SpendMeter::new(),
        )?;
        let zeros = Tally::new();
        m.complete(&req(64), &zeros.bill(Stage::Synthesis)).await?;
        assert!(
            zeros.cost().is_estimate() && zeros.cost().usd() > 0.0,
            "{:?}",
            zeros.cost()
        );
        let garbled = Tally::new();
        assert!(
            m.complete(&req(64), &garbled.bill(Stage::Synthesis))
                .await
                .is_err()
        );
        assert!(garbled.cost().is_estimate() && garbled.cost().usd() > 0.0);
        assert!(
            (m.meter().spent_usd() - zeros.cost().usd() - garbled.cost().usd()).abs() < 1e-9,
            "both reservations stay on the meter"
        );
        let free = Metered::priced(
            stub(vec![Ok(reply(1_000_000, 200_000, 0, 0))]),
            SpendMeter::new(),
            Price::Free,
        );
        let tally = Tally::new();
        free.complete(&req(64), &tally.bill(Stage::Synthesis))
            .await?;
        assert_eq!(
            tally.cost(),
            Cost::ZERO,
            "a free model costs a known nothing"
        );
        Ok(())
    }

    #[tokio::test]
    async fn usage_accumulates_and_cap_blocks_without_sending() -> Result<(), LlmError> {
        // 1M input + 200k output = $4 + $4 = $8 per call.
        let replies = (0..3)
            .map(|_| Ok(reply(1_000_000, 200_000, 0, 0)))
            .collect();
        let meter = SpendMeter::new().with_max_spend_usd(15.0)?;
        let m = Metered::new(stub(replies), meter.clone())?;
        m.complete(&req(64), &bill()).await?;
        assert!(
            (meter.spent_usd() - 8.0).abs() < 1e-6,
            "{}",
            meter.spent_usd()
        );
        m.complete(&req(64), &bill()).await?;
        assert!(
            (m.meter().spent_usd() - 16.0).abs() < 1e-6,
            "{}",
            meter.spent_usd()
        );
        assert_eq!(meter.calls(), 2);
        let third = m.complete(&req(64), &bill()).await;
        assert!(
            matches!(third, Err(LlmError::SpendCapExceeded { spent, cap }) if (spent - 16.0).abs() < 1e-6 && (cap - 15.0).abs() < 1e-6),
            "{third:?}"
        );
        assert_eq!(
            m.inner()
                .replies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            1,
            "the third was not sent"
        );
        assert_eq!(meter.calls(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn failed_calls_do_not_count_and_free_the_reservation() -> Result<(), LlmError> {
        let err = LlmError::Api {
            status: reqwest::StatusCode::BAD_REQUEST,
            kind: "invalid_request_error".into(),
            message: "nope".into(),
        };
        let m = Metered::new(stub(vec![Err(err)]), SpendMeter::new())?;
        assert!(matches!(
            m.complete(&req(64), &bill()).await,
            Err(LlmError::Api { .. })
        ));
        assert_eq!(m.meter().calls(), 0);
        assert!(m.meter().spent_usd().abs() < f64::EPSILON);
        Ok(())
    }

    #[tokio::test]
    async fn undecodable_2xx_body_is_still_billed() -> Result<(), LlmError> {
        let source = match serde_json::from_str::<u8>("x") {
            Err(e) => e,
            Ok(_) => serde::de::Error::custom("unreachable: \"x\" is not a number"),
        };
        let billed = Some(Billed {
            model: None,
            usage: Usage {
                input: 1_000_000,
                ..Usage::default()
            },
        });
        let m = Metered::new(
            stub(vec![Err(LlmError::Decode { source, billed })]),
            SpendMeter::new(),
        )?;
        assert!(matches!(
            m.complete(&req(64), &bill()).await,
            Err(LlmError::Decode {
                billed: Some(_),
                ..
            })
        ));
        assert!(
            (m.meter().spent_usd() - 4.0).abs() < 1e-6,
            "{}",
            m.meter().spent_usd()
        );
        assert_eq!(m.meter().calls(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn reservation_refuses_a_request_that_cannot_fit() -> Result<(), LlmError> {
        // 16k output tokens at $25/MTok reserve $0.40; a $0.10 cap cannot fit it.
        let m = Metered::new(
            stub(vec![Ok(reply(1, 1, 0, 0))]),
            SpendMeter::new().with_max_spend_usd(0.10)?,
        )?;
        assert!(matches!(
            m.complete(&req(16_000), &bill()).await,
            Err(LlmError::SpendCapExceeded { .. })
        ));
        // The small request fits, and afterwards the reservation is gone.
        m.complete(&req(64), &bill()).await?;
        assert!(m.meter().spent_usd() < 0.001, "{}", m.meter().spent_usd());
        assert_eq!(m.meter().calls(), 1);
        Ok(())
    }

    #[test]
    fn cap_is_shared_by_clones_and_validated() -> Result<(), LlmError> {
        let a = SpendMeter::new();
        assert!((a.max_spend_usd() - DEFAULT_MAX_SPEND_USD).abs() < 1e-9);
        let b = a.clone();
        let a = a.with_max_spend_usd(1.5)?;
        assert!(
            (b.max_spend_usd() - 1.5).abs() < 1e-9,
            "clone made before the call shares the cap"
        );
        for bad in [f64::NAN, -1.0, f64::INFINITY] {
            assert!(
                matches!(
                    a.clone().with_max_spend_usd(bad),
                    Err(LlmError::BadMaxSpend {
                        setting: "spend cap",
                        ..
                    })
                ),
                "{bad}"
            );
        }
        Ok(())
    }

    #[test]
    fn the_adjustment_moves_what_the_cap_sees_and_refusals_are_counted() -> Result<(), LlmError> {
        let meter = SpendMeter::new().with_max_spend_usd(1.0)?;
        let clone = meter.clone();
        // Nothing spent here, $0.90 spent by another process this period.
        meter.set_adjustment_micro(900_000);
        assert!((clone.counted_usd() - 0.9).abs() < 1e-9, "clones share it");
        assert!(meter.0.reserve(50_000, &meter.0.refusals).is_ok());
        assert!(matches!(
            meter.0.reserve(100_000, &meter.0.refusals),
            Err(LlmError::SpendCapExceeded { spent, cap })
                if (spent - 0.95).abs() < 1e-9 && (cap - 1.0).abs() < 1e-9
        ));
        assert_eq!(meter.refusals(), 1);
        // A new period: what this process spent before it no longer counts.
        meter.set_adjustment_micro(-50_000);
        assert!(meter.counted_usd().abs() < 1e-9);
        assert_eq!(
            meter.spent_micro(),
            50_000,
            "the process total never moves back"
        );
        assert!(meter.0.reserve(1_000_000, &meter.0.refusals).is_ok());
        // A reservation settled below the discount cannot go negative.
        meter.set_adjustment_micro(i64::MIN);
        assert!(meter.counted_usd().abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn an_unpriced_model_is_refused_at_construction_unless_priced_explicitly() {
        let unpriced = || Stub {
            provider: "elsewhere",
            replies: Mutex::new(vec![]),
        };
        assert!(matches!(
            Metered::new(unpriced(), SpendMeter::new()),
            Err(LlmError::Unpriced { .. })
        ));
        let rate = Pricing {
            input: 1.0,
            output: 2.0,
            cache_read: 0.1,
            cache_write: 1.25,
        };
        assert_eq!(
            Metered::priced(unpriced(), SpendMeter::new(), Price::PerToken(rate)).price(),
            Price::PerToken(rate)
        );
        assert_eq!(
            Metered::priced(unpriced(), SpendMeter::new(), Price::Free).price(),
            Price::Free
        );
        assert_eq!(
            Metered::new(stub(vec![]), SpendMeter::new())
                .map(|m| m.price())
                .ok(),
            Some(Price::Table(Rate::flat(OPUS_5))),
            "the table's price is marked as such"
        );
    }

    #[tokio::test]
    async fn an_operator_price_settles_at_that_price_even_on_a_tabled_provider()
    -> Result<(), LlmError> {
        // An Anthropic-kind provider (a proxy, say) whose reply names claude-opus-5-6, which the
        // table prices at $4/$20: the operator said $1/$5, so 1M input + 200k output is $2, not $8.
        let rate = Pricing {
            input: 1.0,
            output: 5.0,
            cache_read: 0.1,
            cache_write: 1.25,
        };
        let meter = SpendMeter::new();
        let m = Metered::priced(
            stub(vec![Ok(reply(1_000_000, 200_000, 0, 0))]),
            meter.clone(),
            Price::PerToken(rate),
        );
        m.complete(&req(64), &bill()).await?;
        assert!(
            (meter.spent_usd() - 2.0).abs() < 1e-6,
            "{}",
            meter.spent_usd()
        );
        // The reverse direction matters more: a rate above the table's must not settle below it.
        let dear = Pricing {
            input: 50.0,
            output: 250.0,
            cache_read: 5.0,
            cache_write: 62.5,
        };
        let meter = SpendMeter::new().with_max_spend_usd(1_000.0)?;
        let m = Metered::priced(
            stub(vec![Ok(reply(1_000_000, 200_000, 0, 0))]),
            meter.clone(),
            Price::PerToken(dear),
        );
        m.complete(&req(64), &bill()).await?;
        assert!(
            (meter.spent_usd() - 100.0).abs() < 1e-6,
            "{}",
            meter.spent_usd()
        );
        // A table price does follow the response's model (a fallback may have routed elsewhere).
        let meter = SpendMeter::new();
        let m = Metered::priced(
            stub(vec![Ok(reply(1_000_000, 200_000, 0, 0))]),
            meter.clone(),
            Price::Table(Rate::flat(rate)),
        );
        m.complete(&req(64), &bill()).await?;
        assert!(
            (meter.spent_usd() - 8.0).abs() < 1e-6,
            "{}",
            meter.spent_usd()
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_free_model_is_counted_but_never_capped() -> Result<(), LlmError> {
        // A paid sibling exhausts the shared cap ($8 of a $6 cap)...
        let meter = SpendMeter::new().with_max_spend_usd(6.0)?;
        let paid = Metered::new(
            stub(vec![Ok(reply(1_000_000, 200_000, 0, 0))]),
            meter.clone(),
        )?;
        paid.complete(&req(64), &bill()).await?;
        assert!(matches!(
            paid.complete(&req(64), &bill()).await,
            Err(LlmError::SpendCapExceeded { .. })
        ));
        // ...and the free one still answers, counted but not billed, even for a huge output.
        let free = Metered::priced(
            Stub {
                provider: "elsewhere",
                replies: Mutex::new(vec![Ok(reply(5_000_000, 5_000_000, 0, 0))]),
            },
            meter.clone(),
            Price::Free,
        );
        free.complete(&req(16_000), &bill()).await?;
        assert!(
            (meter.spent_usd() - 8.0).abs() < 1e-6,
            "{}",
            meter.spent_usd()
        );
        assert_eq!(meter.calls(), 2);
        // A failure on a free model has nothing to free and nothing to count.
        let failing = Metered::priced(
            Stub {
                provider: "elsewhere",
                replies: Mutex::new(vec![Err(LlmError::Request("nope".into()))]),
            },
            meter.clone(),
            Price::Free,
        );
        assert!(matches!(
            failing.complete(&req(64), &bill()).await,
            Err(LlmError::Request(_))
        ));
        assert_eq!(meter.calls(), 2);
        assert!((meter.spent_usd() - 8.0).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn an_embedding_reservation_settles_releases_or_is_kept_when_dropped() -> Result<(), LlmError> {
        let meter = SpendMeter::new().with_max_spend_usd(1.0)?;
        let r = meter.reserve_embedding_usd(0.40)?;
        assert!((r.usd() - 0.40).abs() < 1e-9);
        assert!(
            (meter.remaining_usd() - 0.60).abs() < 1e-9,
            "held while in flight"
        );
        // A second worst case that cannot fit beside it is refused, and counted
        // apart from the chat refusals the questions alert watches.
        assert!(matches!(
            meter.reserve_embedding_usd(0.70),
            Err(LlmError::SpendCapExceeded { .. })
        ));
        assert_eq!((meter.embedding_refusals(), meter.refusals()), (1, 0));
        let total = r.settle_usd(0.01);
        assert!((total - 0.01).abs() < 1e-9, "{total}");
        assert_eq!((meter.embedding_calls(), meter.calls()), (1, 0));
        // Released (nothing billed): handed back, not counted.
        meter.reserve_embedding_usd(0.5)?.release();
        assert!((meter.spent_usd() - 0.01).abs() < 1e-9);
        assert_eq!(meter.embedding_calls(), 1);
        // Dropped unsettled (a cancelled request, maybe billed): the worst case stays.
        drop(meter.reserve_embedding_usd(0.1)?);
        assert!((meter.spent_usd() - 0.11).abs() < 1e-9);
        assert_eq!(meter.embedding_calls(), 2);
        // Settled at the reservation: the whole worst case stays as the cost.
        assert!((meter.reserve_embedding_usd(0.2)?.settle_reserved() - 0.31).abs() < 1e-9);
        meter.count_free_embedding();
        assert_eq!(meter.embedding_calls(), 4);
        assert!(
            (meter.spent_usd() - 0.31).abs() < 1e-9,
            "a free request bills nothing"
        );
        meter.set_adjustment_micro(2_000_000);
        assert!(
            meter.remaining_usd().abs() < f64::EPSILON,
            "never below zero"
        );
        Ok(())
    }

    #[test]
    fn a_bad_env_cap_names_the_variable() -> Result<(), LlmError> {
        assert!((env_cap(" 2.5 ")? - 2.5).abs() < 1e-9);
        assert!((SpendMeter::from_var(Some("2.5"))?.max_spend_usd() - 2.5).abs() < 1e-9);
        assert!((SpendMeter::from_var(None)?.max_spend_usd() - DEFAULT_MAX_SPEND_USD).abs() < 1e-9);
        assert!(matches!(
            SpendMeter::from_var(Some("$5")),
            Err(LlmError::BadMaxSpend {
                setting: "JUDGE_MAX_USD",
                ..
            })
        ));
        for raw in ["$5", "", "-1", "inf", "NaN"] {
            let err = env_cap(raw).err().map(|e| e.to_string());
            assert_eq!(
                err,
                Some(format!(
                    "JUDGE_MAX_USD is not a finite non-negative number: {raw:?}"
                )),
                "{raw}"
            );
        }
        Ok(())
    }
}
