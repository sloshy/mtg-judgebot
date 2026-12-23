//! The Discord adapter (build-order step 6): the `/judge` slash command,
//! rating buttons and the "did you mean…?" flow, on Discord's API directly:
//! [`wire`] (its JSON, as our types), [`rest`] (the REST calls) and
//! [`shard`] (the gateway connection), no Discord library (D43).
//!
//! Everything that does not need the gateway lives in a pure submodule:
//! [`command`] (the slash commands: registration and parsing), [`render`]
//! (verdict / error → text), [`mana`] (card symbols → the bot's custom
//! emoji), [`ids`] (typed `custom_id`s), [`pick`] (how old a card pick's
//! prompt is) and [`question`] (span replacement). [`reply`] answers a
//! command over the REST API. [`symbols`] lists the
//! card-symbol emoji and keeps the table current while the bot runs.
//! [`gateway`] keeps the gateway connection to one process of all those
//! running `--discord` on a database. This file is the glue: [`wire`] types
//! in, those modules out.
//!
//! Flows:
//! * `/judge question:<text>` → defer → `judge()` with the thread's last N
//!   Q&A → persist → answer + two rating buttons. Beyond
//!   [`Config::max_concurrent`] runs in flight a caller waits up to
//!   [`ACQUIRE_WAIT`] for a slot (FIFO), then gets "busy".
//! * Rating button (D38, D50) → the rater's earlier rating of the call,
//!   read within Discord's 3 s (nothing is deferred first: a form must be
//!   the click's initial response) → [`judge_core::feedback::next_step`]:
//!   the same Correct again is "already recorded"; any other earlier rating
//!   gets a private Replace / Keep prompt first; otherwise *Correct* is
//!   recorded (deferred ack, then the judge-role lookup over HTTP and
//!   `CallStore::rate_if_new`) and confirmed with an *Add a comment*
//!   button, and *Incorrect* opens the rating form ([`feedback`]): one
//!   modal with one optional text, the comment. Submitting it defers,
//!   looks up the role, stores the rating with its comment (which opens a
//!   feedback-queue item) and confirms privately. *Add a comment* reads
//!   the rating again and opens the form on the Correct's own comment;
//!   submitting that changes the comment alone (`CallStore::comment`),
//!   never the verdict. A rating is written over another only from the
//!   Replace prompt. Every step's id carries the call and score ([`ids`]),
//!   so any process answers it.
//! * `AmbiguousCards` → up to five "did you mean…?" buttons for the first
//!   ambiguous span, on a message that restates the question verbatim
//!   ([`render::PickPrompt`]). Nothing is held in memory: a click is answered
//!   from that message and the button's `custom_id` ([`ids::Pick`]: asker,
//!   audience, the span's byte range, the card), so any process holding the
//!   gateway answers it, after any restart. A pick (by the asker only, within
//!   [`Config::pick_ttl`], once: `pick_claims`) rewrites that span as
//!   `[[Full Name]]` and re-runs `judge()`, editing the same message; another
//!   ambiguous span simply starts the loop again. A question too long for the
//!   message gets the choices listed and no buttons.
//! * `/judge-private question:…` → the same, shown to the asker alone
//!   ([`Audience::Private`]): no thread history read, and the call stored
//!   private (with rating buttons), so it never reaches the channel's
//!   follow-ups or the prior-call examples.
//! * Reply button (D48), under a public answer where replies are on →
//!   the reply form ([`reply_form`]) → the reply judged with the
//!   conversation it continues and answered through the interaction, the
//!   reply restated above it. No message is read, so it works where the bot
//!   answers none (`DISCORD_MENTIONS=false`) or lacks permissions in the
//!   channel.
//! * Each user gets [`Config::user_limit`] questions per window, charged once
//!   ([`cooldown`]); a pick re-runs a question already counted and is free.
//! * `/card` and `/rule` read the database and call no model.

pub mod catalog;
pub mod command;
pub mod cooldown;
pub mod endpoint;
pub mod feedback;
pub mod gateway;
pub mod ids;
pub mod mana;
pub mod message;
pub mod permissions;
pub mod pick;
pub mod question;
pub mod render;
pub mod reply;
pub mod reply_form;
pub mod rest;
pub mod shard;
pub mod symbols;
pub mod wire;

use std::{
    collections::{HashMap, HashSet},
    num::{NonZeroU32, NonZeroU64},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Context as _;
use judge_core::{
    Ambiguous, Asker, CallId, CallStore, Card, Commented, Deps, DiscordOperator, Earlier,
    JudgeError, Locale, Next, Origin, Preceding, Question, Rated, RatedNew, Rater, RaterId, Rating,
    ReplyDepth, ReplyTo, Resolution, RuleId, Score, SourceOffer, Validated, Verdict, Visibility,
    feedback::{next_step, replace_step},
};
use judge_llm::ApiKey;
use nonempty::NonEmpty;
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::{
    db::{PgLibrary, PickKey, claim_pick, release_pick, replies},
    feed::Feed,
    maintenance::Availability,
    reply::NotAdmitted,
    run,
    serving::Serving,
    shutdown::{Drained, Shutdown},
};
pub use command::QUESTION_MAX_CHARS;
use command::{Command, Unparsed};
use cooldown::{Cooldowns, UserLimit};
use feedback::FormProblem;
use ids::{ButtonAction, ByteSpan, Form, FormId, Pick, Retry};
use judge_core::feedback::BadText;
use mana::{SharedSymbols, SymbolTable};
use permissions::{Answered, Hears, Needed, Permissions, Place};
use pick::Digest;
use render::{PickPrompt, RetryPrompt};
use reply::{Ack, Message, Reply};
use rest::{Rest, RestError};
use wire::{
    Base, Body, Button, ChannelMessage, CommandInteraction, ComponentInteraction, Embed, Footer,
    GuildId, IncomingMessage, Interaction, Member, MessageId, ModalInteraction, Response, Row,
    Style, UserId,
};

/// How an answer is laid out ([`Data::ask`], [`Data::run_reply`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// With what was asked restated above it (`<@asker> asked: …`): an
    /// interaction's response does not show it. A command's question, or a
    /// reply sent through the Reply button's form.
    Restated,
    /// Under the asker's own message, which Discord shows: a question
    /// asked by mention, or a reply sent as a message.
    UnderQuestion,
}

impl Layout {
    /// How the question was asked, for the log.
    const fn asked_by(self) -> &'static str {
        match self {
            Self::Restated => "command",
            Self::UnderQuestion => "mention",
        }
    }

    /// How the reply was sent, for the log.
    const fn replied_by(self) -> &'static str {
        match self {
            Self::Restated => "button",
            Self::UnderQuestion => "message",
        }
    }
}

/// What a reply was answered with ([`Data::answer_reply`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Replied {
    /// The answer.
    Answer,
    /// What the pipeline said in place of one (an unknown or ambiguous
    /// card, out of scope, a failure). The run was paid for and counted
    /// against the member's allowance, so it is always posted.
    Ran,
    /// A notice that cost nothing, limited per member ([`Data::notices`]).
    Notice,
    /// The same, where the call replied to is not there: nothing to record
    /// the notice as showing.
    NoCall,
}

/// Post `message` to `channel`, trying again where that can help: on its
/// own when replying is refused (replying needs Read Message History, which
/// sending does not), and once more after no answer or a failure of
/// Discord's, which the message's nonce makes safe. At most three sends.
///
/// A message is answered only where the bot was found to hold every
/// permission ([`Data::lacking_in`]), so a refused reply means they could
/// not be read, or changed since: what was run is posted all the same,
/// naming `to`, the member whose message it answers
/// ([`ChannelMessage::on_its_own`]).
async fn post(
    rest: &Rest,
    channel: wire::ChannelId,
    mut message: ChannelMessage,
    to: UserId,
) -> Result<MessageId, RestError> {
    let mut resent = false;
    loop {
        match rest.create_message(channel, &message).await {
            Err(RestError::Status {
                status: 400 | 403, ..
            }) if message.message_reference.is_some() => {
                message = message.on_its_own(to, render::CONTENT_LIMIT);
            }
            Err(RestError::Transport(_) | RestError::Status { status: 500.., .. }) if !resent => {
                resent = true;
            }
            done => return done,
        }
    }
}

/// What the log says when a message's answer cannot be posted.
const POSTING_NEEDS: &str = "Answering a message (a reply, or a question by mention) needs View \
Channels, Send Messages, Send Messages in Threads, Embed Links and Read Message History for the bot \
in the channel";

/// The most channels [`Data::warn_unanswerable`] keeps, and so logs.
const UNANSWERABLE_CHANNELS: usize = 1000;

/// How long what the bot's permissions are worked out from
/// ([`Data::lacking_in`]) stands, once read from Discord: a server's roles
/// with the bot's own, and a channel. Requests to Discord otherwise, for
/// every message sent the bot's way. Short, so that a server admin who
/// grants what was missing sees it work within the minute.
const PERMISSIONS_FOR: Duration = Duration::from_mins(1);

/// The most servers, and the most channels, kept at once ([`Kept`]). Past
/// it the record is emptied.
const KEPT_MOST: usize = 1000;

/// What was read from Discord lately, by what it is about, each for
/// [`PERMISSIONS_FOR`].
#[derive(Debug)]
struct Kept<K, V>(Mutex<HashMap<K, (Instant, V)>>);

impl<K, V> Default for Kept<K, V> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<K: Eq + std::hash::Hash, V: Clone> Kept<K, V> {
    /// What is kept for `key`, unless it is too old at `now`.
    fn get(&self, key: &K, now: Instant) -> Option<V> {
        let kept = self.0.lock().ok()?;
        kept.get(key)
            .filter(|(at, _)| now.saturating_duration_since(*at) < PERMISSIONS_FOR)
            .map(|(_, value)| value.clone())
    }

    /// Keep `value` for `key`, read at `now`. A poisoned lock keeps
    /// nothing: the next message reads it again.
    fn put(&self, key: K, now: Instant, value: V) {
        if let Ok(mut kept) = self.0.lock() {
            if kept.len() >= KEPT_MOST {
                kept.clear();
            }
            kept.insert(key, (now, value));
        }
    }
}

/// The bot's standing in a server: what its permissions there start from.
#[derive(Clone, Debug)]
struct Standing {
    /// Every role of the server, with what it grants.
    roles: Vec<(u64, Permissions)>,
    /// The roles the bot holds.
    held: Vec<u64>,
}

/// How often the typing indicator is renewed while a reply is answered:
/// Discord shows it for ten seconds.
const TYPING_EVERY: Duration = Duration::from_secs(8);

/// The notices one member is sent per window for replies that get no answer
/// ([`Data::notices`]).
const NOTICE_LIMIT: UserLimit = UserLimit {
    max: NonZeroU32::MIN.saturating_add(2),
    window: Duration::from_mins(1),
};

/// How long `http` mode waits for its message connection to be ready before
/// it opens the interactions endpoint, so that a new process is receiving
/// replies before a deploy stops the old one. Past it the endpoint opens
/// anyway: commands do not wait on Discord's gateway.
const MESSAGES_WAIT: Duration = Duration::from_secs(10);

/// How long a `/judge` (or a card pick) waits for a free slot before replying
/// "busy". Under Discord's 3 s initial-response deadline, so short bursts queue
/// instead of being refused outright.
pub const ACQUIRE_WAIT: Duration = Duration::from_secs(2);

/// Everything the adapter reads from the environment.
#[derive(Clone, Debug)]
pub struct Config {
    /// Bot token (`DISCORD_TOKEN`). An [`ApiKey`] so a `{:?}` of this
    /// struct (a log line, a panic, a test) prints `<redacted>`, never the token.
    pub token: ApiKey,
    /// Register `/judge` in this guild only (`GUILD_ID`; instant) instead of
    /// globally (up to an hour to propagate).
    pub guild_id: Option<GuildId>,
    /// Name of the role whose members' ratings count as judge rulings (`JUDGE_ROLE`).
    pub judge_role: String,
    /// Most `judge()` runs in flight at once (`JUDGE_CONCURRENCY`).
    pub max_concurrent: usize,
    /// Thread Q&A pairs handed to `judge()` as history.
    pub history_len: usize,
    /// How long a "did you mean…?" stays answerable, from when its prompt
    /// was shown ([`pick`]).
    pub pick_ttl: Duration,
    /// `/judge` questions one user may ask per window (`JUDGE_USER_LIMIT` per
    /// `JUDGE_USER_WINDOW_SECS`); `None` is no per-user limit.
    pub user_limit: Option<UserLimit>,
    /// How Discord delivers interactions (`DISCORD_INTERACTIONS`).
    pub interactions: Delivery,
    /// Whether to ask Discord for every message's text
    /// (`DISCORD_MESSAGE_CONTENT`), so a reply is read even with its
    /// mention switched off. A privileged intent: it must be enabled for
    /// the application in the Developer Portal first. Read only where
    /// replies are on (`JUDGE_REPLY_DEPTH`) and messages are answered
    /// (`DISCORD_MENTIONS`).
    pub message_content: bool,
    /// Whether the bot answers messages (`DISCORD_MENTIONS`): a question
    /// asked by mentioning it, and a reply sent as a message.
    pub mentions: Mentions,
}

/// Whether the bot answers messages (`DISCORD_MENTIONS`, D49): one that
/// names it, as a question, and where replies are on a Discord reply to
/// one of its answers, which mentions it too. On unless the operator turns
/// it off: a server that added the bot has asked for its answers, and its
/// admins decide where with the bot's permissions in each channel. Off, the
/// bot is sent no message, and a reply goes through the Reply button.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mentions {
    /// Answered. Unset is this.
    #[default]
    On,
    /// No message is answered, and none is asked of Discord.
    Off,
}

impl Mentions {
    /// The variable.
    pub const ENV: &'static str = "DISCORD_MENTIONS";

    /// Read [`Self::ENV`]'s value.
    ///
    /// # Errors
    /// A value that is neither true nor false.
    pub fn parse(value: Option<&str>) -> anyhow::Result<Self> {
        match value {
            None | Some("true" | "1" | "yes" | "on") => Ok(Self::On),
            Some("false" | "0" | "no" | "off") => Ok(Self::Off),
            Some(other) => {
                anyhow::bail!("{} must be true or false, got {other:?}", Self::ENV)
            }
        }
    }

    /// Whether they are answered.
    #[must_use]
    pub const fn answered(self) -> bool {
        match self {
            Self::On => true,
            Self::Off => false,
        }
    }
}

/// How Discord delivers this application's interactions: one way or the
/// other, set per application in the Developer Portal (D30).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Over the gateway connection one process holds ([`gateway`]): the
    /// application has no Interactions Endpoint URL.
    Gateway,
    /// Posted to the application's Interactions Endpoint URL, which reaches
    /// [`endpoint::PATH`] on this process's HTTP listener. No gateway
    /// connection is opened for them: one for messages alone, where the bot
    /// answers those ([`messages`]).
    Http,
}

impl Delivery {
    /// The variable that chooses it.
    pub const ENV: &'static str = "DISCORD_INTERACTIONS";

    fn parse(raw: Option<&str>) -> anyhow::Result<Self> {
        match raw {
            None | Some("gateway") => Ok(Self::Gateway),
            Some("http") => Ok(Self::Http),
            Some(other) => anyhow::bail!("{} must be gateway or http, got {other:?}", Self::ENV),
        }
    }
}

/// Who sees a `/judge` reply.
///
/// Discord fixes this when the command is acknowledged, so it is chosen up
/// front and carried through a "did you mean…?" pick in the button's
/// `custom_id` ([`ids::Pick`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Audience {
    /// The channel: thread history in, the call stored public.
    Channel,
    /// The asker alone. The question stands by itself: it reads no thread
    /// history, and its call is stored private, so it cannot become a prior
    /// call or surface in anyone's follow-up ([`Visibility::Private`]).
    Private,
}

impl Audience {
    const fn from_option(private: Option<bool>) -> Self {
        match private {
            Some(true) => Self::Private,
            Some(false) | None => Self::Channel,
        }
    }

    const fn is_private(self) -> bool {
        matches!(self, Self::Private)
    }

    /// How the call is stored.
    const fn visibility(self) -> Visibility {
        match self {
            Self::Channel => Visibility::Public,
            Self::Private => Visibility::Private,
        }
    }
}

impl Config {
    /// `JUDGE_ROLE` default.
    pub const DEFAULT_JUDGE_ROLE: &'static str = "Judge";
    /// `JUDGE_CONCURRENCY` default.
    pub const DEFAULT_CONCURRENCY: usize = 2;
    /// Thread history length.
    pub const DEFAULT_HISTORY: usize = 5;
    /// `JUDGE_USER_LIMIT` default.
    pub const DEFAULT_USER_LIMIT: u32 = 6;
    /// `JUDGE_USER_WINDOW_SECS` default.
    pub const DEFAULT_USER_WINDOW: Duration = Duration::from_mins(10);
    /// The variable that asks for the message-content intent.
    pub const MESSAGE_CONTENT_ENV: &'static str = "DISCORD_MESSAGE_CONTENT";

    /// Build from a variable lookup: `DISCORD_TOKEN` (required, non-blank),
    /// `GUILD_ID` (optional, non-zero integer), `JUDGE_ROLE` (default
    /// [`Self::DEFAULT_JUDGE_ROLE`]), `JUDGE_CONCURRENCY` (default
    /// [`Self::DEFAULT_CONCURRENCY`], at least 1), `JUDGE_USER_LIMIT`
    /// (default [`Self::DEFAULT_USER_LIMIT`]; `0` turns the per-user limit
    /// off) and `JUDGE_USER_WINDOW_SECS` (default
    /// [`Self::DEFAULT_USER_WINDOW`], at least 1). Blank values count as unset.
    ///
    /// # Errors
    /// A missing token, or a malformed `GUILD_ID`, `JUDGE_CONCURRENCY`,
    /// `JUDGE_USER_LIMIT` or `JUDGE_USER_WINDOW_SECS`, or a
    /// `DISCORD_INTERACTIONS` other than `gateway` (the default) or `http`.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let var = |k: &str| {
            get(k)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        // The token may be given as `DISCORD_TOKEN_FILE` (judge_llm::env).
        let token = judge_llm::env::secret("DISCORD_TOKEN", &get)?
            .map(|t| wire::bare_token(&t).to_owned())
            .filter(|t| !t.is_empty())
            .map(ApiKey::from)
            .ok_or_else(|| {
            anyhow::anyhow!(
                "DISCORD_TOKEN is not set: put the bot token in the environment (or .env) and retry"
            )
        })?;
        let guild_id = var("GUILD_ID")
            .map(|g| {
                g.parse::<NonZeroU64>()
                    .map(GuildId::from)
                    .with_context(|| format!("GUILD_ID must be a non-zero integer, got {g:?}"))
            })
            .transpose()?;
        let judge_role = var("JUDGE_ROLE").unwrap_or_else(|| Self::DEFAULT_JUDGE_ROLE.to_owned());
        let max_concurrent = var("JUDGE_CONCURRENCY")
            .map(|c| {
                c.parse::<usize>()
                    .ok()
                    .filter(|n| *n >= 1)
                    .with_context(|| {
                        format!("JUDGE_CONCURRENCY must be an integer >= 1, got {c:?}")
                    })
            })
            .transpose()?
            .unwrap_or(Self::DEFAULT_CONCURRENCY);
        let user_max = var("JUDGE_USER_LIMIT")
            .map(|n| {
                n.parse::<u32>().with_context(|| {
                    format!("JUDGE_USER_LIMIT must be an integer >= 0 (0 = no limit), got {n:?}")
                })
            })
            .transpose()?
            .unwrap_or(Self::DEFAULT_USER_LIMIT);
        let user_window = var("JUDGE_USER_WINDOW_SECS")
            .map(|n| {
                n.parse::<u64>()
                    .ok()
                    .filter(|n| *n >= 1)
                    .map(Duration::from_secs)
                    .with_context(|| {
                        format!("JUDGE_USER_WINDOW_SECS must be an integer >= 1, got {n:?}")
                    })
            })
            .transpose()?
            .unwrap_or(Self::DEFAULT_USER_WINDOW);
        let user_limit = NonZeroU32::new(user_max).map(|max| UserLimit {
            max,
            window: user_window,
        });
        let interactions = Delivery::parse(var(Delivery::ENV).as_deref())?;
        let message_content = match var(Self::MESSAGE_CONTENT_ENV).as_deref() {
            None | Some("false" | "0" | "no" | "off") => false,
            Some("true" | "1" | "yes" | "on") => true,
            Some(other) => anyhow::bail!(
                "{} must be true or false, got {other:?}",
                Self::MESSAGE_CONTENT_ENV
            ),
        };
        let mentions = Mentions::parse(var(Mentions::ENV).as_deref())?;
        Ok(Self {
            token,
            guild_id,
            judge_role,
            max_concurrent,
            history_len: Self::DEFAULT_HISTORY,
            pick_ttl: pick::DEFAULT_TTL,
            user_limit,
            interactions,
            message_content,
            mentions,
        })
    }

    /// What the gateway connection asks Discord to send: nothing beyond
    /// interactions unless the bot answers messages (`DISCORD_MENTIONS`),
    /// then the server's messages. Every message's text only if the
    /// operator asked for it and replies are on: a message that names the
    /// bot always comes with its text, and a reply sent with its mention
    /// off is what does not.
    #[must_use]
    pub const fn intents(&self, replies: ReplyDepth) -> shard::Intents {
        if !self.mentions.answered() {
            return shard::Intents::NONE;
        }
        if self.message_content && replies.enabled() {
            shard::Intents::GUILD_MESSAGES.with(shard::Intents::MESSAGE_CONTENT)
        } else {
            shard::Intents::GUILD_MESSAGES
        }
    }
}

/// Shared state behind every command and button.
pub struct Data {
    deps: Deps,
    store: Arc<dyn CallStore>,
    /// How long a "did you mean…?" stays answerable.
    pick_ttl: Duration,
    permits: Semaphore,
    judge_role: String,
    history_len: usize,
    /// Card-symbol emoji, listed after `Ready` and kept current by
    /// [`symbols::watch`]; empty until its first listing (and for as long as
    /// this application has none uploaded).
    symbols: Arc<SharedSymbols>,
    /// What `/help` and `/license` say about where this instance's source is.
    offer: SourceOffer,
    /// Whom `/help` and `/license` tell users to contact.
    operator: DiscordOperator,
    /// Per-user `/judge` windows; `None` when the operator turned the limit off.
    cooldowns: Option<Cooldowns>,
    /// Rulings for `/card`. The resolver and retriever in `deps` serve the
    /// rest of the lookups.
    library: PgLibrary,
    /// Whether a connection of this role has registered the slash commands,
    /// so a reconnect after a lost lease does not register them again.
    registered: AtomicBool,
    /// Open, or closed while a major upgrade migrates: then every command but
    /// `/help` and `/license` gets the maintenance reply.
    availability: Availability,
    /// The instance's language (`JUDGE_LOCALE`), for an asker whose own is
    /// not one the bot speaks.
    locale: Locale,
    /// Whether `/help` says public calls may be on the web feed.
    feed: Feed,
    /// Whether raters' comments are shown on the public pages
    /// (`JUDGE_PUBLIC_FEEDBACK`), which the form and its confirmation say.
    public_feedback: bool,
    /// How long a conversation of replies may be (`JUDGE_REPLY_DEPTH`).
    reply_depth: ReplyDepth,
    /// Whether the bot answers messages ([`Mentions::answered`]): a
    /// question that names it, and a reply to an answer where replies are
    /// on. Off, replies go through the Reply button alone.
    mentions: bool,
    /// The channels already logged as ones where the bot lacks permissions
    /// to answer a message ([`Data::warn_unanswerable`]), so each is a WARN
    /// once per process.
    unanswerable: Mutex<HashSet<wire::ChannelId>>,
    /// The bot's standing in the servers messages came from lately, and
    /// those channels, with the channels their threads are in
    /// ([`Data::lacking_in`]).
    standing: Kept<GuildId, Standing>,
    channels: Kept<wire::ChannelId, rest::Channel>,
    /// The bot's own user id, from the gateway's `READY`: a reply is one to
    /// a message of this user's. Unset until a connection is ready, and
    /// messages are only delivered after that.
    me: OnceLock<UserId>,
    /// Whether the connection asked for every message's text
    /// ([`gateway_intents`]): what a reply with no text is told.
    reads_all_text: AtomicBool,
    /// The notices a member may be sent in reply to replies that are not
    /// answered (unreadable, too long, a full conversation, busy, the
    /// allowance used up). They are ordinary channel messages, so past
    /// [`NOTICE_LIMIT`] a member's further replies get none.
    notices: Cooldowns,
}

impl std::fmt::Debug for Data {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Data")
            .field("pick_ttl", &self.pick_ttl)
            .field("permits", &self.permits.available_permits())
            .field("judge_role", &self.judge_role)
            .field("history_len", &self.history_len)
            .finish_non_exhaustive()
    }
}

impl Data {
    /// Wire the shared state from the process's composition: its pipeline,
    /// store, source offer and availability.
    #[must_use]
    pub fn new(serving: &Serving, cfg: &Config, operator: DiscordOperator) -> Self {
        let deps = serving.deps();
        let store = serving.store();
        let offer = serving.judge().source_offer().clone();
        // `/card` reads rulings by card id only, so its library needs no vectors.
        let library = PgLibrary::new(serving.pool().clone());
        let availability = serving.availability().clone();
        let locale = serving.judge().locale();
        let feed = serving.judge().feed();
        let public_feedback = matches!(
            serving.judge().public_feedback(),
            crate::feed::Comments::Shown
        );
        Self {
            deps,
            store,
            pick_ttl: cfg.pick_ttl,
            permits: Semaphore::new(cfg.max_concurrent),
            judge_role: cfg.judge_role.clone(),
            history_len: cfg.history_len,
            symbols: Arc::new(SharedSymbols::default()),
            offer,
            operator,
            cooldowns: cfg.user_limit.map(Cooldowns::new),
            library,
            registered: AtomicBool::new(false),
            availability,
            locale,
            feed,
            public_feedback,
            reply_depth: serving.judge().reply_depth(),
            mentions: cfg.mentions.answered(),
            unanswerable: Mutex::default(),
            standing: Kept::default(),
            channels: Kept::default(),
            me: OnceLock::new(),
            reads_all_text: AtomicBool::new(false),
            notices: Cooldowns::new(NOTICE_LIMIT),
        }
    }

    /// A judge slot, waiting up to [`ACQUIRE_WAIT`] for one (tokio's
    /// semaphore hands permits out FIFO); `None` means "busy".
    async fn acquire(&self) -> Option<SemaphorePermit<'_>> {
        match tokio::time::timeout(ACQUIRE_WAIT, self.permits.acquire()).await {
            Ok(Ok(p)) => Some(p),
            // The semaphore is never closed; a timeout is the only real `None`.
            Ok(Err(_)) | Err(_) => None,
        }
    }

    /// Whether the bot answers any message: a question asked by mention,
    /// or a reply sent as one. It asks Discord for messages only then.
    const fn hears_messages(&self) -> bool {
        self.mentions
    }

    /// Which of a channel's messages this instance answers, if any.
    const fn answered(&self) -> Option<Answered> {
        Answered::of(self.reply_depth, self.mentions)
    }

    /// What to say about messages to the bot where `from` was used: whether
    /// it could answer a reply or a question by mention posted there, by
    /// the permissions Discord says it holds ([`permissions`]).
    fn hears_at(&self, from: &Base) -> Hears {
        Hears::at(
            self.answered(),
            from.guild_id.is_some(),
            from.app_permissions,
            from.place,
        )
    }

    /// Note `channel` as one logged for answering no message, and say how
    /// many now are. `None` when it was logged before, and where no more
    /// is to be said: more channels than are worth listing, or a poisoned
    /// lock.
    fn first_logged(&self, channel: wire::ChannelId) -> Option<usize> {
        self.unanswerable.lock().map_or(None, |mut seen| {
            (seen.len() < UNANSWERABLE_CHANNELS && seen.insert(channel)).then(|| seen.len())
        })
    }

    /// Log, once per channel, that a message to the bot gets no answer in
    /// `channel` for want of `lacking`: learned `from` a command answered
    /// there, or a message that arrived from it. For a channel the bot
    /// cannot see it is the operator's only sign, since Discord does not
    /// send the bot a message from one. A thread is passed as the channel
    /// it is in, whose permissions it takes. `true` when this call logged
    /// it.
    fn warn_unanswerable(
        &self,
        guild: Option<GuildId>,
        channel: wire::ChannelId,
        lacking: &NonEmpty<Needed>,
        from: &'static str,
    ) -> bool {
        let Some(listed) = self.first_logged(channel) else {
            return false;
        };
        let guild = guild.map(GuildId::get);
        let lacking = lacking
            .iter()
            .map(|p| p.name())
            .collect::<Vec<_>>()
            .join(", ");
        tracing::warn!(
            ?guild,
            %channel,
            lacking,
            from,
            "a message to the bot (a reply, or a question by mention) gets no answer in a \
             channel: the bot lacks permissions there. {POSTING_NEEDS}"
        );
        if listed == UNANSWERABLE_CHANNELS {
            tracing::warn!(
                channels = listed,
                "no further channel lacking the permissions to answer a message is logged until a restart"
            );
        }
        true
    }

    /// What the bot lacks in `channel` of what an answer to a message
    /// needs, and the channel that decides it (the one a thread is in).
    /// A message carries no permissions, so they are worked out as Discord
    /// does ([`Permissions::in_channel`]) from the server's roles, the
    /// bot's own and the channel's overwrites, each read from Discord and
    /// kept for [`PERMISSIONS_FOR`]: a second channel of a server, or a
    /// second thread of a channel, costs one request. `None` when they
    /// cannot be read: nothing is then claimed about the channel.
    async fn lacking_in(
        &self,
        rest: &Rest,
        guild: GuildId,
        channel: wire::ChannelId,
        me: UserId,
    ) -> Option<(Vec<Needed>, wire::ChannelId)> {
        let now = Instant::now();
        let read = async {
            let (at, standing) = tokio::try_join!(
                self.channel(rest, channel, now),
                self.standing(rest, guild, me, now),
            )?;
            let place = Place::of(Some(at.kind));
            // A thread has no overwrites: the channel it is in decides.
            let (overwrites, decided_in) = match (place, at.parent_id) {
                (Place::Thread, Some(parent)) => (
                    self.channel(rest, parent, now).await?.permission_overwrites,
                    parent,
                ),
                _ => (at.permission_overwrites, channel),
            };
            let overwrites: Vec<permissions::Overwrite> = overwrites
                .iter()
                .map(|o| permissions::Overwrite {
                    id: o.id.get(),
                    allow: o.allow,
                    deny: o.deny,
                })
                .collect();
            let granted = Permissions::in_channel(
                guild.get(),
                me.get(),
                &standing.roles,
                &standing.held,
                &overwrites,
            );
            Ok::<_, RestError>((granted.lacking(place), decided_in))
        };
        match read.await {
            Ok(found) => Some(found),
            Err(e) => {
                tracing::debug!(
                    %channel,
                    error = %e,
                    "the bot's permissions in a channel could not be read; answering as if it holds them"
                );
                None
            }
        }
    }

    /// `channel` as Discord describes it, read now or kept.
    async fn channel(
        &self,
        rest: &Rest,
        channel: wire::ChannelId,
        now: Instant,
    ) -> Result<rest::Channel, RestError> {
        if let Some(kept) = self.channels.get(&channel, now) {
            return Ok(kept);
        }
        let read = rest.channel(channel).await?;
        self.channels.put(channel, now, read.clone());
        Ok(read)
    }

    /// The bot's (`me`) standing in `guild`, read now or kept.
    async fn standing(
        &self,
        rest: &Rest,
        guild: GuildId,
        me: UserId,
        now: Instant,
    ) -> Result<Standing, RestError> {
        if let Some(kept) = self.standing.get(&guild, now) {
            return Ok(kept);
        }
        let (roles, member) =
            tokio::try_join!(rest.guild_roles(guild), rest.guild_member(guild, me))?;
        let read = Standing {
            roles: roles.iter().map(|r| (r.id.get(), r.permissions)).collect(),
            held: member.roles.iter().map(|r| r.get()).collect(),
        };
        self.standing.put(guild, now, read.clone());
        Ok(read)
    }

    /// A message (`heard`) the bot will not answer, because in its channel
    /// it lacks `lacking`: the operator is told once per channel
    /// (`decided_in`), and the member in the channel, where the bot may
    /// send there. Under their message, or on its own with them named when
    /// replying is what it may not do. Nothing was run.
    async fn refuse_here(
        &self,
        rest: &Rest,
        heard: &message::Heard,
        decided_in: wire::ChannelId,
        lacking: &NonEmpty<Needed>,
    ) {
        self.warn_unanswerable(Some(heard.guild), decided_in, lacking, "message");
        if lacking.iter().any(|n| n.silences()) {
            return;
        }
        if self
            .notices
            .take(heard.author.id.get(), Instant::now())
            .is_err()
        {
            return;
        }
        let lacking: Vec<Needed> = lacking.iter().copied().collect();
        let text = render::messages_not_here(self.locale, &lacking, self.reply_depth.enabled());
        let body = ChannelMessage::reply(heard.message, Outgoing::text(text).into_edit());
        let body = if lacking.contains(&Needed::ReadMessageHistory) {
            body.on_its_own(heard.author.id, render::CONTENT_LIMIT)
        } else {
            body
        };
        if let Err(e) = post(rest, heard.channel, body, heard.author.id).await {
            tracing::warn!(
                error = %e,
                channel = %heard.channel,
                "could not say in a channel that the bot lacks permissions there. {POSTING_NEEDS}"
            );
        }
    }

    /// Run the pipeline for `q`, asked through the interaction `from`, and
    /// build the reply ([`Self::ask`]), restating the question. Where a
    /// message to the bot would get no answer the operator is told of the
    /// channel, and a public answer says so when a reply to it is what
    /// would get none.
    async fn answer(
        &self,
        locale: Locale,
        q: &Question,
        from: &Base,
        audience: Audience,
    ) -> Outgoing {
        let asker = (from.user.id, from.user.name.as_str());
        let (out, answered) = self.ask(locale, q, asker, audience, Layout::Restated).await;
        // A private answer is shown to its asker alone: nobody can reply to
        // it. Nor to what a run came to in place of an answer.
        if !answered || audience.is_private() {
            return out;
        }
        let hears = self.hears_at(from);
        let Some((answers, lacking)) = hears.unanswered() else {
            return out;
        };
        if let Some(channel) = from.thread_parent.or(from.channel_id) {
            self.warn_unanswerable(from.guild_id, channel, lacking, "command");
        }
        if answers.replies().is_some() {
            out.noting(render::replies_not_here(locale))
        } else {
            out
        }
    }

    /// Run the pipeline for `q`, asked by `asker` (their id and username),
    /// and build what to show: the answer with rating buttons (`true`), or
    /// in its place "did you mean…?" with pick buttons, or an error message
    /// (`false`). `layout` says whether the question is restated above it.
    async fn ask(
        &self,
        locale: Locale,
        q: &Question,
        (asker, name): (UserId, &str),
        audience: Audience,
        layout: Layout,
    ) -> (Outgoing, bool) {
        let origin = Origin::Discord {
            asker: Asker::new(asker.into(), name),
            visibility: audience.visibility(),
        };
        // `None` for a private question: a channel is shared, so it reads none.
        let history = match origin.history_scope() {
            None => vec![],
            Some(scope) => match self
                .store
                .history(&q.thread_id, self.history_len, scope)
                .await
            {
                Ok(h) => h,
                Err(e) => {
                    tracing::warn!(
                        error = format_args!("{e:#}"),
                        "thread history unavailable; judging without it"
                    );
                    vec![]
                }
            },
        };
        // An interaction runs on a task of its own, so the caller's permit
        // (held until this returns) already outlives the run's result.
        let ran = run::run(
            &self.deps,
            &self.store,
            q,
            &origin,
            Preceding::Thread(history),
            (),
        )
        .await;
        tracing::info!(
            user = %asker,
            thread = %q.thread_id,
            elapsed_ms = ran.elapsed.as_millis(),
            usd = format_args!("{:.4}", ran.cost.usd()),
            worst_case = ran.cost.is_estimate(),
            llm_calls = ran.model_calls,
            outcome = %ran.outcome,
            private = audience.is_private(),
            by = layout.asked_by(),
            "/judge"
        );
        let run::Ran {
            result,
            context,
            call,
            ..
        } = ran;
        let symbols = self.symbols.get();
        // A public answer can be replied to where replies are on: it
        // carries the Reply button. A private one cannot.
        let replies = self.reply_depth.enabled() && !audience.is_private();
        // What stands in for an answer, said under the question or with it
        // restated above.
        let instead = |body: String| match layout {
            Layout::Restated => Outgoing {
                content: render::with_header(locale, asker.get(), &q.text, &body, &symbols),
                embed: None,
                components: vec![],
                call: None,
            },
            Layout::UnderQuestion => Outgoing::text(body),
        };
        match result {
            // No stored call, no rating buttons.
            Ok(v) => {
                let out = match layout {
                    Layout::Restated => Outgoing::answer(
                        locale,
                        &v,
                        context.as_ref(),
                        call,
                        (asker, &q.text),
                        &symbols,
                        replies,
                    ),
                    Layout::UnderQuestion => {
                        Outgoing::under(locale, &v, context.as_ref(), call, &symbols, replies)
                    }
                };
                (out, true)
            }
            // The prompt restates the question however it was asked: the
            // click reads it back from the message.
            Err(JudgeError::AmbiguousCards(spans)) => {
                let out = Outgoing::pick(locale, asker, audience, &q.text, &spans).unwrap_or_else(
                    |why| {
                        tracing::info!(
                            chars = q.text.chars().count(),
                            bytes = q.text.len(),
                            why = why.as_str(),
                            "no pick buttons for this question; listing the choices without them"
                        );
                        instead(render::did_you_mean(locale, &spans))
                    },
                );
                (out, false)
            }
            Err(e) => {
                // Same classification as the HTTP interface, from the same
                // place: an unknown card or an out-of-scope question is the
                // pipeline working, and says all it needs to in the reply.
                if e.is_operator_failure() {
                    tracing::warn!(error = format_args!("{e:#}"), "judge failed");
                } else {
                    tracing::debug!(
                        error = format_args!("{e:#}"),
                        "question answered with a non-verdict reply"
                    );
                }
                (instead(render::error(locale, &e)), false)
            }
        }
    }

    /// Record that the bot's message `message` shows `call`, so a reply to
    /// it is a reply to that call ([`replies`]). Only where replies are on.
    /// A failure is logged and nothing more: the message was sent, and an
    /// answer's rating buttons still name its call.
    async fn remember(&self, message: Option<MessageId>, call: Option<CallId>) {
        let (Some(message), Some(call)) = (message, call) else {
            return;
        };
        if !self.reply_depth.enabled() {
            return;
        }
        if let Err(e) = replies::record_message(self.library.pool(), message.get(), call).await {
            tracing::warn!(
                error = format_args!("{e:#}"),
                %call,
                "could not record which call a message shows; a reply to it may go unanswered"
            );
        }
    }

    /// A message from the gateway (`MESSAGE_CREATE`), where the bot answers
    /// messages (`DISCORD_MENTIONS`): answered when it is one of two things
    /// ([`message::hear`]) and ignored otherwise without a word:
    ///
    /// - a reply to a message of the bot's that shows a stored call, where
    ///   replies are on. A reply to a `/card`, a "did you mean…?" or an
    ///   error is not a reply to an answer.
    /// - a message that names the bot (D49): a question like `/judge`'s,
    ///   answered under the message. A reply to an answer that also names
    ///   the bot is a reply.
    ///
    /// Each message is answered once ([`replies::claim_reply`]): with
    /// `DISCORD_INTERACTIONS=http` the old and the new process both receive
    /// it during a deploy. A process closed for a major upgrade leaves it to
    /// one that is open, and touches no table. The answer is posted in reply
    /// to the message, as the bot, with the bot's own permissions in the
    /// channel. It needs all five ([`permissions`]): lacking one, nothing is
    /// run, and the bot says so in the channel where it may send there
    /// ([`Self::refuse_here`]).
    async fn on_message(&self, rest: &Arc<Rest>, raw: serde_json::Value) {
        // Before any read: the tables may be migrating, and another process
        // of an older release may be open and answer it.
        if !self.availability.is_open() {
            return;
        }
        // No message is answered: none is asked of Discord either, so
        // this is one from a connection opened before the setting changed.
        if !self.mentions {
            return;
        }
        let Some(me) = self.me.get().copied() else {
            return;
        };
        let message = match IncomingMessage::from_value(raw) {
            Ok(m) => m,
            Err(e) => {
                tracing::debug!(error = %e, "a gateway message does not read");
                return;
            }
        };
        let Some(heard) = message::hear(message, me) else {
            return;
        };
        let pool = self.library.pool();
        // The call a reply is to: what was recorded when the bot's message
        // was posted; else the call its rating buttons name (an answer
        // older than the record).
        let replied = match heard.reply.filter(|_| self.reply_depth.enabled()) {
            None => None,
            Some(reply) => match replies::call_shown(pool, reply.to.get()).await {
                Ok(call) => call.or(reply.rated),
                Err(e) => {
                    tracing::warn!(
                        error = format_args!("{e:#}"),
                        "could not read which call a message shows"
                    );
                    reply.rated
                }
            },
        };
        // A reply to an answer first; else a question, where it names the
        // bot.
        if replied.is_none() && !heard.mentioned {
            return;
        }
        match replies::claim_reply(pool, heard.message.get()).await {
            Ok(true) => {}
            // Another connection of this bot has it.
            Ok(false) => return,
            Err(e) => {
                tracing::error!(
                    error = format_args!("{e:#}"),
                    "message: claim failed; not answering"
                );
                return;
            }
        }
        // An answer needs every permission (`permissions`): lacking one,
        // nothing is run, and the channel is told where the bot may send.
        if let Some((lacking, decided_in)) =
            self.lacking_in(rest, heard.guild, heard.channel, me).await
            && let Some(lacking) = NonEmpty::from_vec(lacking)
        {
            self.refuse_here(rest, &heard, decided_in, &lacking).await;
            return;
        }
        // Where the permissions could not be read, or say less than Discord
        // does (a bot that is timed out): the typing indicator needs the
        // permission a message does. Refused, the answer could not be
        // posted either: nothing is run or billed. Not shown for a message
        // that gets a note whatever it says (no text, too long): nothing
        // will be typed.
        let asks =
            !heard.text.is_empty() && heard.text.chars().count() <= usize::from(QUESTION_MAX_CHARS);
        if asks
            && let Err(RestError::Status {
                status: 403 | 404,
                message,
            }) = rest.trigger_typing(heard.channel).await
        {
            // Once per channel, like a channel found to lack a permission.
            if self.first_logged(heard.channel).is_some() {
                tracing::warn!(
                    channel = %heard.channel,
                    error = %message,
                    "a message is not answered: the bot cannot send in that channel. {POSTING_NEEDS}"
                );
            }
            return;
        }
        let (out, kind) = match replied {
            Some(call) => self.answer_reply(rest, &heard, call).await,
            None => self.answer_mention(rest, &heard).await,
        };
        // A notice is a channel message like any other: a member is sent a
        // few a minute, and none past that. Only what cost nothing: the
        // outcome of a run is always posted.
        if matches!(kind, Replied::Notice | Replied::NoCall)
            && self
                .notices
                .take(heard.author.id.get(), Instant::now())
                .is_err()
        {
            return;
        }
        // A reply to a notice is a reply to what the refused reply aimed
        // at: "send it again" then works by replying to the bot's note.
        // Not where that call is not there to reply to, and a question's
        // notice shows no call.
        let shown = match (kind, replied) {
            (Replied::NoCall, _) => None,
            (Replied::Answer | Replied::Ran | Replied::Notice, to) => out.call.or(to),
        };
        let answered = kind == Replied::Answer;
        let body = ChannelMessage::reply(heard.message, out.into_edit());
        let sent = post(rest, heard.channel, body, heard.author.id).await;
        match sent {
            Ok(sent) => self.remember(Some(sent), shown).await,
            Err(e) => tracing::warn!(
                error = %e,
                channel = %heard.channel,
                answered,
                "could not post the answer to a message. {POSTING_NEEDS}"
            ),
        }
    }

    /// The answer to a question asked by mention, or what stands in for
    /// one, and which it is ([`Replied`]). A question like `/judge`'s in
    /// that channel: public, read with the channel's earlier questions,
    /// counted against the asker's allowance, rated. In the instance's
    /// language: a message carries no locale.
    ///
    /// The order is `/judge`'s: what costs nothing to refuse (no text, too
    /// long), then a slot, then the asker's allowance, so a "busy" is free
    /// and everything past it counts.
    async fn answer_mention(
        &self,
        rest: &Arc<Rest>,
        heard: &message::Heard,
    ) -> (Outgoing, Replied) {
        let locale = self.locale;
        let m = catalog::messages(locale);
        let notice = |text: &str| (Outgoing::text(text), Replied::Notice);
        if heard.text.is_empty() {
            return notice(m.mention_empty);
        }
        let limit = usize::from(QUESTION_MAX_CHARS);
        if heard.text.chars().count() > limit {
            return notice(&(m.mention_too_long)(limit));
        }
        let Some(_permit) = self.acquire().await else {
            return notice(m.busy);
        };
        let asker = heard.author.id;
        if let Some(cooldowns) = &self.cooldowns
            && let Err(wait) = cooldowns.take(asker.get(), Instant::now())
        {
            return notice(&render::cooling_down(locale, cooldowns.limit(), wait));
        }
        let _typing = typing(rest, heard.channel);
        let q = Question {
            thread_id: heard.channel.to_string(),
            text: heard.text.clone(),
        };
        let (out, answered) = self
            .ask(
                locale,
                &q,
                (asker, &heard.author.name),
                Audience::Channel,
                Layout::UnderQuestion,
            )
            .await;
        // What a run came to is always posted: it was paid for.
        let kind = if answered {
            Replied::Answer
        } else {
            Replied::Ran
        };
        (out, kind)
    }

    /// The answer to a reply to `call` sent as a message, or the notice that
    /// says why there is none, and which it is ([`Replied`]). In the
    /// instance's language: a message carries no locale.
    ///
    /// The order is `/judge`'s: what costs nothing to refuse (no text, too
    /// long, not admitted), then a slot, then the replier's allowance, so a
    /// "busy" is free and everything past it counts.
    async fn answer_reply(
        &self,
        rest: &Arc<Rest>,
        heard: &message::Heard,
        call: CallId,
    ) -> (Outgoing, Replied) {
        let locale = self.locale;
        let m = catalog::messages(locale);
        let notice = |text: &str| (Outgoing::text(text), Replied::Notice);
        if heard.text.is_empty() {
            // With every message's text asked for, an empty one is empty;
            // without, the text may have been withheld.
            return notice(if self.reads_all_text.load(Ordering::Relaxed) {
                m.reply_empty
            } else {
                m.reply_unread
            });
        }
        let limit = usize::from(QUESTION_MAX_CHARS);
        if heard.text.chars().count() > limit {
            return notice(&(m.reply_too_long)(limit));
        }
        let asker = heard.author.id;
        let origin = Origin::Discord {
            asker: Asker::new(asker.into(), &heard.author.name),
            visibility: Visibility::Public,
        };
        let q = Question {
            thread_id: heard.channel.to_string(),
            text: heard.text.clone(),
        };
        let admitted = crate::reply::admit(
            self.store.as_ref(),
            self.reply_depth,
            call,
            &origin,
            &q.thread_id,
        )
        .await;
        let to = match admitted {
            Ok(to) => to,
            Err(NotAdmitted::Refused(refused)) => {
                let text = Outgoing::text(render::reply_refused(locale, refused));
                return match refused {
                    judge_core::ReplyRefused::NotFound => (text, Replied::NoCall),
                    judge_core::ReplyRefused::Off | judge_core::ReplyRefused::TooDeep { .. } => {
                        (text, Replied::Notice)
                    }
                };
            }
            Err(NotAdmitted::Store(e)) => {
                tracing::warn!(
                    error = format_args!("{e:#}"),
                    "a reply's conversation could not be read"
                );
                return notice(m.failed);
            }
        };
        let Some(_permit) = self.acquire().await else {
            return notice(m.busy);
        };
        if let Some(cooldowns) = &self.cooldowns
            && let Err(wait) = cooldowns.take(asker.get(), Instant::now())
        {
            return notice(&render::cooling_down(locale, cooldowns.limit(), wait));
        }
        let _typing = typing(rest, heard.channel);
        let (out, answered) = self
            .run_reply(locale, &q, &origin, to, asker, Layout::UnderQuestion)
            .await;
        // What a run came to is always posted: it was paid for.
        let kind = if answered {
            Replied::Answer
        } else {
            Replied::Ran
        };
        (out, kind)
    }

    /// Run the pipeline for the reply `q` from `replier`, admitted to the
    /// conversation `to`, and build what to show: its answer (`true`), or
    /// what the pipeline said in place of one (`false`). Under the
    /// replier's message, or with the reply restated above it where it came
    /// through the form (`layout`). The answer carries the Reply button
    /// while the conversation may go on.
    async fn run_reply(
        &self,
        locale: Locale,
        q: &Question,
        origin: &Origin,
        to: ReplyTo,
        replier: UserId,
        layout: Layout,
    ) -> (Outgoing, bool) {
        let call = to.parent();
        // The reply's own place in the conversation: it can be replied to
        // while the setting allows one more.
        let open = self.reply_depth.open_at(to.depth());
        let ran = run::run(&self.deps, &self.store, q, origin, Preceding::Reply(to), ()).await;
        tracing::info!(
            user = %replier,
            thread = %q.thread_id,
            reply_to = %call,
            elapsed_ms = ran.elapsed.as_millis(),
            usd = format_args!("{:.4}", ran.cost.usd()),
            worst_case = ran.cost.is_estimate(),
            llm_calls = ran.model_calls,
            outcome = %ran.outcome,
            by = layout.replied_by(),
            "reply"
        );
        let symbols = self.symbols.get();
        let restated = match layout {
            Layout::Restated => Some((replier, q.text.as_str())),
            Layout::UnderQuestion => None,
        };
        match ran.result {
            Ok(v) => (
                Outgoing::reply(
                    locale,
                    &v,
                    ran.context.as_ref(),
                    ran.call,
                    &symbols,
                    restated,
                    open,
                ),
                true,
            ),
            // An ambiguous card is listed without buttons: a pick is an
            // interaction on the bot's own message, and would ask the
            // question again as a question, not as this reply.
            Err(e) => {
                if e.is_operator_failure() {
                    tracing::warn!(error = format_args!("{e:#}"), "reply failed");
                }
                let body = render::error(locale, &e);
                let out = match restated {
                    Some((by, text)) => Outgoing::text(render::with_reply_header(
                        locale,
                        by.get(),
                        text,
                        &body,
                        &symbols,
                    )),
                    None => Outgoing::text(body),
                };
                (out, false)
            }
        }
    }

    /// The Reply button under an answer: open the reply form, for a member
    /// who may send messages in the channel ([`may_post`]). Read first,
    /// within [`EARLIER_BUDGET`], whether the answer can be replied to, so
    /// that nobody writes a reply to an answer that is gone or to a
    /// conversation at its limit. A read that fails or takes too long opens
    /// the form all the same: the submission is checked again.
    async fn on_reply_button(
        &self,
        http: &Rest,
        c: &ComponentInteraction,
        ack: &Ack,
        locale: Locale,
        call: CallId,
    ) -> anyhow::Result<()> {
        if !may_post(c) {
            let m = catalog::messages(locale);
            return ephemeral(http, c, ack, m.reply_no_send).await;
        }
        let origin = Origin::Discord {
            asker: Asker::new(c.user.id.into(), &c.user.name),
            visibility: Visibility::Public,
        };
        let thread = c.thread_id();
        let admitted = tokio::time::timeout_at(
            ack.deadline(EARLIER_BUDGET),
            crate::reply::admit(
                self.store.as_ref(),
                self.reply_depth,
                call,
                &origin,
                &thread,
            ),
        )
        .await;
        if let Ok(Err(NotAdmitted::Refused(refused))) = admitted {
            return ephemeral(http, c, ack, &render::reply_refused(locale, refused)).await;
        }
        let form = reply_form::modal(locale, call, QUESTION_MAX_CHARS);
        respond(http, c, ack, Response::Modal(form))
            .await
            .context("open the reply form")
    }

    /// A submitted reply form: a reply to `call` like one sent as a
    /// message, answered through the interaction, so it needs no permission
    /// of the bot's in the channel. The replier needs theirs to send there
    /// ([`may_post`]): the answer posts their text. What costs nothing is
    /// refused to the replier alone, before the acknowledgement that makes
    /// the answer public: no text, too long, not admitted, no slot, no
    /// allowance left. A reply refused only for now is given back with the
    /// note, so it need not be written again.
    ///
    /// The conversation is read while a slot is waited for, both inside
    /// what Discord allows before an acknowledgement; a reply that is not
    /// admitted does not wait for a slot.
    async fn on_reply_form(
        &self,
        http: &Rest,
        f: &ModalInteraction,
        ack: &Ack,
        locale: Locale,
        call: CallId,
    ) -> anyhow::Result<()> {
        let m = catalog::messages(locale);
        if !self.availability.is_open() {
            return modal_ephemeral(http, f, ack, m.maintenance).await;
        }
        if !may_post(f) {
            return modal_ephemeral(http, f, ack, m.reply_no_send).await;
        }
        let text = reply_form::text(&f.data.components);
        if text.is_empty() {
            return modal_ephemeral(http, f, ack, m.reply_empty).await;
        }
        let limit = usize::from(QUESTION_MAX_CHARS);
        if text.chars().count() > limit {
            return modal_ephemeral(http, f, ack, &(m.reply_too_long)(limit)).await;
        }
        let replier = f.user.id;
        let origin = Origin::Discord {
            asker: Asker::new(replier.into(), &f.user.name),
            visibility: Visibility::Public,
        };
        let q = Question {
            thread_id: f.thread_id(),
            text,
        };
        // A note that the reply was not run for now, with the reply.
        let later = |notice: &str| render::reply_kept(locale, notice, &q.text);
        let (admitted, permit) = {
            let admit = tokio::time::timeout_at(
                ack.deadline(EARLIER_BUDGET),
                crate::reply::admit(
                    self.store.as_ref(),
                    self.reply_depth,
                    call,
                    &origin,
                    &q.thread_id,
                ),
            );
            let slot = self.acquire();
            tokio::pin!(admit, slot);
            tokio::select! {
                biased;
                admitted = &mut admit => {
                    let permit = if matches!(admitted, Ok(Ok(_))) {
                        slot.await
                    } else {
                        None
                    };
                    (admitted, permit)
                }
                permit = &mut slot => (admit.await, permit),
            }
        };
        let to = match admitted {
            Ok(Ok(to)) => to,
            Ok(Err(NotAdmitted::Refused(refused))) => {
                return modal_ephemeral(http, f, ack, &render::reply_refused(locale, refused))
                    .await;
            }
            Ok(Err(NotAdmitted::Store(e))) => {
                tracing::warn!(
                    error = format_args!("{e:#}"),
                    "a reply's conversation could not be read"
                );
                return modal_ephemeral(http, f, ack, &later(m.failed)).await;
            }
            Err(_) => {
                tracing::warn!(%call, "reading a reply's conversation took too long to answer the form");
                return modal_ephemeral(http, f, ack, &later(m.failed)).await;
            }
        };
        let Some(_permit) = permit else {
            return modal_ephemeral(http, f, ack, &later(m.busy)).await;
        };
        if let Some(cooldowns) = &self.cooldowns
            && let Err(wait) = cooldowns.take(replier.get(), Instant::now())
        {
            let wait = render::cooling_down(locale, cooldowns.limit(), wait);
            return modal_ephemeral(http, f, ack, &later(&wait)).await;
        }
        respond(http, f, ack, Response::Defer { ephemeral: false })
            .await
            .context("acknowledge the reply form")?;
        let (out, _) = self
            .run_reply(locale, &q, &origin, to, replier, Layout::Restated)
            .await;
        // A reply to this message, sent as a message, is a reply to the
        // call it shows: the reply's own, or the one replied to where the
        // run came to no answer.
        let shown = out.call.or(Some(call));
        match http
            .followup_created(f.application_id, &f.token, &out.into_edit())
            .await
        {
            Ok(sent) => self.remember(sent, shown).await,
            Err(e) => {
                // The run was paid for and the channel shows "thinking…":
                // say so in its place rather than leave it there.
                tracing::error!(error = %e, %call, "could not post a reply's answer; saying so");
                let msg = Body::default().content(m.reply_unsent).no_pings();
                http.followup(f.application_id, &f.token, &msg)
                    .await
                    .context("report a reply's answer that could not be posted")?;
            }
        }
        Ok(())
    }

    async fn on_component(
        &self,
        http: &Rest,
        c: &ComponentInteraction,
        ack: &Ack,
    ) -> anyhow::Result<()> {
        // Whoever clicked is told why a click did nothing in their language;
        // what a pick or retry asks is in the asker's, carried in the button.
        let locale = self.locale_of(&c.locale);
        let m = catalog::messages(locale);
        match ButtonAction::parse(&c.data.custom_id) {
            Ok(ButtonAction::Retry(retry)) => self.on_retry(http, c, ack, locale, retry).await,
            Ok(
                ButtonAction::Rate { .. }
                | ButtonAction::Replace { .. }
                | ButtonAction::Keep { .. }
                | ButtonAction::Comment { .. }
                | ButtonAction::Reply { .. }
                | ButtonAction::Pick(_),
            ) if !self.availability.is_open() => ephemeral(http, c, ack, m.maintenance).await,
            Ok(ButtonAction::Rate { call, score }) => {
                self.on_rate(http, c, ack, locale, call, score).await
            }
            Ok(ButtonAction::Replace { call, score }) => {
                self.on_replace(http, c, ack, locale, call, score).await
            }
            Ok(ButtonAction::Keep { call }) => self.on_keep(http, c, ack, locale, call).await,
            Ok(ButtonAction::Comment { call }) => {
                self.on_comment_button(http, c, ack, locale, call).await
            }
            Ok(ButtonAction::Reply { call }) => {
                self.on_reply_button(http, c, ack, locale, call).await
            }
            Ok(ButtonAction::Pick(pick)) => self.on_pick(http, c, ack, locale, pick).await,
            Ok(ButtonAction::LegacyPick) => ephemeral(http, c, ack, m.expired).await,
            Err(e) => {
                tracing::warn!(custom_id = %c.data.custom_id, error = %e, "unparseable button");
                ephemeral(http, c, ack, m.unknown_button).await
            }
        }
    }

    /// The language to answer an interaction in: the user's Discord locale,
    /// else the instance's. The guild's preferred locale is not consulted:
    /// Discord defaults it to `en-US`, so it would hide `JUDGE_LOCALE`, the
    /// community's own choice (one judgebot per community, D16).
    fn locale_of(&self, user: &str) -> Locale {
        answer_locale(user, self.locale)
    }

    /// A rating button: what the rater's earlier rating of the call says
    /// to do ([`judge_core::feedback::next_step`]). Nothing is deferred
    /// before the read: a form must be the click's initial response, so the
    /// read is bounded by [`EARLIER_BUDGET`], inside Discord's 3 s.
    async fn on_rate(
        &self,
        http: &Rest,
        c: &ComponentInteraction,
        ack: &Ack,
        locale: Locale,
        call: CallId,
        score: Score,
    ) -> anyhow::Result<()> {
        let m = catalog::messages(locale);
        let Ok(earlier) = self.current_rating(ack, call, c.user.id).await else {
            return ephemeral(http, c, ack, m.rate_failed).await;
        };
        match next_step(score, earlier.as_ref()) {
            Next::AlreadyRecorded => {
                // Nothing to record, but its comment can be added or changed.
                let commented = earlier.is_some_and(|e| e.commented());
                let already = Body::default()
                    .content(m.already_rated)
                    .components(vec![comment_row(locale, call, commented)])
                    .ephemeral(true);
                respond(http, c, ack, Response::Message(already))
                    .await
                    .context("say the rating is already recorded")
            }
            Next::Confirm(earlier) => {
                let prompt = Body::default()
                    .content(render::replace_prompt(locale, &earlier, score))
                    .components(vec![replace_row(locale, call, score)])
                    .ephemeral(true);
                respond(http, c, ack, Response::Message(prompt))
                    .await
                    .context("ask before replacing a rating")
            }
            Next::Record => {
                self.record_correct(http, c, ack, locale, call, Shown::New)
                    .await
            }
            Next::Form => {
                let form = FormId {
                    call,
                    score: Score::Incorrect,
                    replace: false,
                };
                self.ask_comment(http, c, ack, locale, form, None).await
            }
        }
    }

    /// The rater's rating of `call` as it stands, read within
    /// [`EARLIER_BUDGET`] of the interaction's arrival (of now, over the
    /// gateway), so the initial response that follows still makes Discord's
    /// 3 s. `Err` when the read failed or took too long (logged).
    async fn current_rating(
        &self,
        ack: &Ack,
        call: CallId,
        user: UserId,
    ) -> Result<Option<Earlier>, ()> {
        let rater = RaterId::Discord(user.into());
        match tokio::time::timeout_at(
            ack.deadline(EARLIER_BUDGET),
            self.store.earlier_rating(call, rater),
        )
        .await
        {
            Ok(Ok(earlier)) => Ok(earlier),
            Ok(Err(e)) => {
                tracing::error!(%call, error = format_args!("{e:#}"), "reading the earlier rating failed");
                Err(())
            }
            Err(_) => {
                tracing::warn!(%call, "reading the earlier rating took too long to answer the click");
                Err(())
            }
        }
    }

    /// Keep on "you already rated this": nothing changes, and the prompt
    /// says what is on record now. A prompt stays clickable after its
    /// Replace went on to a form (whose submission cannot touch the prompt),
    /// so "kept" is read back rather than assumed.
    async fn on_keep(
        &self,
        http: &Rest,
        c: &ComponentInteraction,
        ack: &Ack,
        locale: Locale,
        call: CallId,
    ) -> anyhow::Result<()> {
        let m = catalog::messages(locale);
        let text = match self.current_rating(ack, call, c.user.id).await {
            Ok(Some(now)) => render::on_record(locale, &now),
            Ok(None) => m.no_rating.to_owned(),
            Err(()) => m.rate_failed.to_owned(),
        };
        let kept = Body::default().content(text).components(vec![]);
        respond(http, c, ack, Response::Update(kept))
            .await
            .context("keep the earlier rating")
    }

    /// Replace on "you already rated this": the new rating's flow, shown in
    /// place of the prompt. What it writes may replace the earlier rating:
    /// the rater has just said so. A prompt stays clickable after the
    /// rating it asked about changed, so the rating is read again: a
    /// Correct asked for when Correct is already on record (through another
    /// prompt, since) changes nothing, and so cannot drop the comment that
    /// Correct has gained.
    async fn on_replace(
        &self,
        http: &Rest,
        c: &ComponentInteraction,
        ack: &Ack,
        locale: Locale,
        call: CallId,
        score: Score,
    ) -> anyhow::Result<()> {
        let m = catalog::messages(locale);
        let Ok(earlier) = self.current_rating(ack, call, c.user.id).await else {
            let failed = Body::default().content(m.rate_failed).components(vec![]);
            return respond(http, c, ack, Response::Update(failed))
                .await
                .context("say the rating could not be read");
        };
        if next_step(score, earlier.as_ref()) == Next::AlreadyRecorded {
            let commented = earlier.is_some_and(|e| e.commented());
            let already = Body::default()
                .content(m.already_rated)
                .components(vec![comment_row(locale, call, commented)]);
            return respond(http, c, ack, Response::Update(already))
                .await
                .context("say the rating is already recorded");
        }
        match replace_step(score) {
            Next::Form => {
                let form = FormId {
                    call,
                    score: Score::Incorrect,
                    replace: true,
                };
                self.ask_comment(http, c, ack, locale, form, None).await
            }
            // `replace_step` never confirms; record whatever is not a form.
            Next::Record | Next::AlreadyRecorded | Next::Confirm(_) => {
                self.record_correct(http, c, ack, locale, call, Shown::Update)
                    .await
            }
        }
    }

    /// Add a comment, under a Correct's confirmation: the form for the
    /// Correct on record, holding the comment it has. The button outlives
    /// the rating it was shown for, so the rating is read first: one that
    /// is no longer Correct (or is gone) gets no form, and is said instead.
    async fn on_comment_button(
        &self,
        http: &Rest,
        c: &ComponentInteraction,
        ack: &Ack,
        locale: Locale,
        call: CallId,
    ) -> anyhow::Result<()> {
        let m = catalog::messages(locale);
        match self.current_rating(ack, call, c.user.id).await {
            Ok(Some(now)) if now.score == Score::Correct => {
                // Opened on a comment, the form may change or remove it:
                // the rater is shown the words it would replace.
                let form = FormId {
                    call,
                    score: Score::Correct,
                    replace: now.commented(),
                };
                self.ask_comment(http, c, ack, locale, form, now.comment.as_deref())
                    .await
            }
            Ok(Some(now)) => ephemeral(http, c, ack, &render::on_record(locale, &now)).await,
            Ok(None) => ephemeral(http, c, ack, m.no_rating).await,
            Err(()) => ephemeral(http, c, ack, m.rate_failed).await,
        }
    }

    /// Record Correct: acknowledged first (the role lookup and the write
    /// can outlast Discord's 3 s), then confirmed privately, as a new
    /// message or in place of the prompt the click was on, with Add a
    /// comment under it when it was recorded. From the answer's own button
    /// it is written only as a first rating; in place of the Replace prompt
    /// it replaces.
    async fn record_correct(
        &self,
        http: &Rest,
        c: &ComponentInteraction,
        ack: &Ack,
        locale: Locale,
        call: CallId,
        shown: Shown,
    ) -> anyhow::Result<()> {
        let acknowledge = match shown {
            Shown::New => Response::Defer { ephemeral: true },
            Shown::Update => Response::Acknowledge,
        };
        respond(http, c, ack, acknowledge)
            .await
            .context("acknowledge rating")?;
        let judge = self.is_judge(http, c.guild_id, c.member.as_ref()).await;
        let rater = Rater::Discord {
            user: c.user.id.into(),
            judge,
        };
        let replace = matches!(shown, Shown::Update);
        let (text, recorded) = self
            .rate(locale, call, &rater, &Rating::bare(Score::Correct), replace)
            .await;
        let components = if recorded {
            vec![comment_row(locale, call, false)]
        } else {
            vec![]
        };
        let confirmed = Body::default().content(text).components(components);
        match shown {
            Shown::New => http
                .followup(c.application_id, &c.token, &confirmed.ephemeral(true))
                .await
                .context("confirm the rating"),
            Shown::Update => http
                .edit_original(c.application_id, &c.token, &confirmed)
                .await
                .context("confirm the replaced rating"),
        }
    }

    /// Open `form`: Incorrect's, where the rater may say what went wrong,
    /// or Correct's, from Add a comment, holding the comment `current`ly
    /// on the rating. In place of a click on a private prompt or as the
    /// click's reply.
    async fn ask_comment(
        &self,
        http: &Rest,
        c: &ComponentInteraction,
        ack: &Ack,
        locale: Locale,
        form: FormId,
        current: Option<&str>,
    ) -> anyhow::Result<()> {
        let form = feedback::modal(locale, form, current, self.public_feedback);
        respond(http, c, ack, Response::Modal(form))
            .await
            .context("open the rating form")
    }

    /// A submitted form: a rating's comment, or a reply.
    async fn on_form(&self, http: &Rest, f: &ModalInteraction, ack: &Ack) -> anyhow::Result<()> {
        let locale = self.locale_of(&f.locale);
        match Form::parse(&f.data.custom_id) {
            Ok(Form::Rating(form)) => self.on_rating_form(http, f, ack, locale, form).await,
            Ok(Form::Reply { call }) => self.on_reply_form(http, f, ack, locale, call).await,
            Err(e) => {
                tracing::warn!(custom_id = %f.data.custom_id, error = %e, "unparseable form");
                let m = catalog::messages(locale);
                modal_ephemeral(http, f, ack, m.unknown_button).await
            }
        }
    }

    /// A submitted rating form: the comment read from it (its components as
    /// Discord sent them), then, acknowledged (the role lookup and the
    /// write can outlast Discord's 3 s), what the form was for, confirmed
    /// privately.
    ///
    /// * The Incorrect form stores the rating with its comment: as a first
    ///   rating, or over the earlier one when the form followed Replace.
    /// * The Correct form changes the comment alone, and only while the
    ///   rating on record is still Correct ([`CallStore::comment`]): a form
    ///   left open cannot bring back a Correct the rater has since
    ///   replaced, nor make an old rating a judge's newest. Opened on a
    ///   comment, it changes that comment, or sent back empty removes it;
    ///   opened empty, it adds one only where there is still none.
    async fn on_rating_form(
        &self,
        http: &Rest,
        f: &ModalInteraction,
        ack: &Ack,
        locale: Locale,
        form: FormId,
    ) -> anyhow::Result<()> {
        let m = catalog::messages(locale);
        if !self.availability.is_open() {
            return modal_ephemeral(http, f, ack, m.maintenance).await;
        }
        let comment = match feedback::comment(&f.data.components) {
            Ok(comment) => comment,
            Err(FormProblem::NotThisForm) => {
                tracing::warn!(call = %form.call, "a rating form with no comment field; nothing recorded");
                return modal_ephemeral(http, f, ack, m.form_expired).await;
            }
            Err(FormProblem::BadText(BadText::TooLong { limit })) => {
                return modal_ephemeral(http, f, ack, &(m.form_too_long)(limit)).await;
            }
            Err(FormProblem::BadText(BadText::Control)) => {
                return modal_ephemeral(http, f, ack, m.form_bad_text).await;
            }
        };
        respond(http, f, ack, Response::Defer { ephemeral: true })
            .await
            .context("acknowledge the rating form")?;
        let text = match form.score {
            Score::Correct => {
                self.comment_on(locale, f, form.call, comment.as_ref(), form.replace)
                    .await
            }
            Score::Incorrect => {
                let judge = self.is_judge(http, f.guild_id, f.member.as_ref()).await;
                let rater = Rater::Discord {
                    user: f.user.id.into(),
                    judge,
                };
                let rating = Rating::new(Score::Incorrect, comment);
                let (text, _) = self
                    .rate(locale, form.call, &rater, &rating, form.replace)
                    .await;
                text
            }
        };
        let msg = Body::default().content(text).ephemeral(true);
        http.followup(f.application_id, &f.token, &msg)
            .await
            .context("confirm the rating")
    }

    /// Set, change or remove the comment on the Correct the form's sender
    /// has on `call`, and say what became of it, in `locale`. Whether the
    /// rating counts as a judge's is not this write's to change, so the
    /// role is not looked up.
    async fn comment_on(
        &self,
        locale: Locale,
        f: &ModalInteraction,
        call: CallId,
        comment: Option<&judge_core::FeedbackText>,
        replace: bool,
    ) -> String {
        let m = catalog::messages(locale);
        let rater = Rater::Discord {
            user: f.user.id.into(),
            judge: false,
        };
        // `replace`: the form opened on the comment that was there, so
        // sending it is the rater's own change to words they were shown.
        // A form that opened empty only adds: a comment written since (on
        // another device) comes back instead of being written over.
        match self
            .store
            .comment(call, &rater, Score::Correct, comment, replace)
            .await
        {
            Ok(Commented::Set) => {
                tracing::info!(%call, user = %rater.id().stored(), "commented on a Correct");
                (m.comment_saved)(self.public_feedback)
            }
            Ok(Commented::Removed) => {
                tracing::info!(%call, user = %rater.id().stored(), "removed the comment on a Correct");
                m.comment_removed.to_owned()
            }
            Ok(Commented::Unchanged) => m.no_comment.to_owned(),
            Ok(Commented::Refused(Some(now))) => render::on_record(locale, &now),
            Ok(Commented::Refused(None)) => m.no_rating.to_owned(),
            Err(e) => {
                tracing::error!(%call, error = format_args!("{e:#}"), "comment failed");
                m.rate_failed.to_owned()
            }
        }
    }

    /// Whether the member holds the judge role, looked up over HTTP.
    async fn is_judge(&self, http: &Rest, guild: Option<GuildId>, member: Option<&Member>) -> bool {
        match (guild, member) {
            (Some(guild), Some(member)) => has_role(http, guild, member, &self.judge_role).await,
            _ => false,
        }
    }

    /// Store `rating` and say what became of it, in `locale`; `true` when
    /// it was recorded. With `replace` it is written over the rater's
    /// earlier rating (they confirmed it); without, only as a first one,
    /// and a rating made since the click that led here is said, not
    /// replaced.
    async fn rate(
        &self,
        locale: Locale,
        call: CallId,
        rater: &Rater,
        rating: &Rating,
        replace: bool,
    ) -> (String, bool) {
        let m = catalog::messages(locale);
        let user = rater.id().stored();
        let written = if replace {
            self.store.rate(call, rater, rating).await.map(|r| match r {
                Rated::Recorded => RatedNew::Recorded,
                Rated::CallGone => RatedNew::CallGone,
            })
        } else {
            self.store.rate_if_new(call, rater, rating).await
        };
        match written {
            Ok(RatedNew::CallGone) => {
                tracing::info!(%call, "rating for a call no longer stored");
                (m.call_gone.to_owned(), false)
            }
            Ok(RatedNew::Taken(now)) => {
                tracing::info!(%call, %user, "a rating was already there; not replaced unasked");
                (render::on_record(locale, &now), false)
            }
            Ok(RatedNew::Recorded) => {
                let commented = rating.comment.is_some();
                tracing::info!(
                    %call,
                    %user,
                    score = rating.score.as_stored(),
                    commented,
                    is_judge = rater.is_judge(),
                    "rated"
                );
                let text = render::rated(
                    locale,
                    rating.score,
                    commented,
                    rater.is_judge(),
                    &self.offer,
                    &self.operator,
                    self.public_feedback,
                );
                (text, true)
            }
            Err(e) => {
                tracing::error!(%call, error = format_args!("{e:#}"), "rate failed");
                (m.rate_failed.to_owned(), false)
            }
        }
    }

    /// A "did you mean…?" click, answered from the button and the message it
    /// is on. Every check that changes nothing comes first, then the judge
    /// slot, then the claim, so a "busy" (or a failed check) leaves the
    /// buttons usable. A claim whose acknowledgement fails is given back, for
    /// the same reason.
    async fn on_pick(
        &self,
        http: &Rest,
        c: &ComponentInteraction,
        ack: &Ack,
        clicker: Locale,
        pick: Pick,
    ) -> anyhow::Result<()> {
        let m = catalog::messages(clicker);
        if c.user.id.get() != pick.asker.get() {
            return ephemeral(http, c, ack, m.not_yours).await;
        }
        let message = &c.message;
        let shown = pick::shown_ms(message.id.get(), message.edited_ms());
        if pick::expired(shown, pick::now_ms(), self.pick_ttl) {
            return ephemeral(http, c, ack, m.expired).await;
        }
        // The message is the bot's own, so its content arrives without the
        // message-content intent. It must be the very prompt the button was
        // made for (not a later prompt on the same message, nor content the
        // button was never on), still read as one, and asked by the same user.
        // Anything else, content that arrived empty included, is treated as
        // expired.
        let digest = Digest::of(&message.content);
        let prompt = (digest == pick.digest)
            .then(|| PickPrompt::parse(pick.locale, &message.content))
            .flatten()
            .filter(|p| p.asker() == pick.asker.get());
        let Some(prompt) = prompt else {
            tracing::warn!(
                message = %message.id,
                content_chars = message.content.chars().count(),
                digest_matches = digest == pick.digest,
                "a pick's message does not hold the prompt it was made for; answering as expired"
            );
            return ephemeral(http, c, ack, m.expired).await;
        };
        // The answer goes where the message is: a private button on a channel
        // message, or the reverse, is refused.
        let ephemeral_flag = message.ephemeral();
        let Some(audience) = pick::audience(pick.audience, ephemeral_flag) else {
            tracing::warn!(
                button = ?pick.audience,
                ephemeral = ?ephemeral_flag,
                "a pick's audience disagrees with its message; answering as expired"
            );
            return ephemeral(http, c, ack, m.expired).await;
        };
        let name = match self.library.card(pick.card).await {
            Ok(Some(card)) if prompt.lists(&card.name) => card.name,
            Ok(Some(_)) => {
                tracing::warn!(card = %pick.card, "a pick's card is not on its prompt's list");
                return ephemeral(http, c, ack, m.unknown_button).await;
            }
            Ok(None) => return ephemeral(http, c, ack, m.unknown_button).await,
            Err(e) => {
                tracing::error!(error = format_args!("{e:#}"), "pick: card lookup failed");
                return ephemeral(http, c, ack, m.pick_failed).await;
            }
        };
        let Some(text) = question::pin_at(prompt.question(), pick.span.map(ByteSpan::range), &name)
        else {
            tracing::warn!(span = ?pick.span, "a pick's span is not in its question; answering as expired");
            return ephemeral(http, c, ack, m.expired).await;
        };
        // Take the permit before the claim, so a "busy" leaves the buttons usable.
        let Some(_permit) = self.acquire().await else {
            return ephemeral(http, c, ack, m.busy).await;
        };
        let key = PickKey {
            message_id: message.id.get(),
            shown_ms: shown,
            digest: digest.as_i64(),
        };
        let pool = self.library.pool();
        match claim_pick(pool, key).await {
            Ok(true) => {}
            Ok(false) => return ephemeral(http, c, ack, m.already_picked).await,
            Err(e) => {
                tracing::error!(error = format_args!("{e:#}"), "pick: claim failed");
                return ephemeral(http, c, ack, m.pick_failed).await;
            }
        }
        // Replace the "did you mean…?" in place, then edit it again with the verdict.
        let working = Body::default()
            .content(render::working(pick.locale, &name))
            .components(vec![])
            .embeds(vec![]);
        let sent = respond(http, c, ack, Response::Update(working)).await;
        if let Err(e) = sent {
            // The buttons are most likely still there: give the claim back so
            // the next click is not told the card was already picked.
            if let Err(released) = release_pick(pool, key).await {
                tracing::error!(
                    error = format_args!("{released:#}"),
                    "pick: could not give the claim back after a failed acknowledgement"
                );
            }
            return Err(anyhow::Error::from(e).context("acknowledge pick"));
        }
        let q = Question {
            thread_id: c.thread_id(),
            text,
        };
        let out = self.answer(pick.locale, &q, &c.base, audience).await;
        let shown = out.shown(audience);
        if let Err(e) = http
            .edit_original(c.application_id, &c.token, &out.into_edit())
            .await
        {
            // The pick is claimed and the message shows "Working on it…" with
            // no buttons: tell the asker (ephemerally) to ask again rather
            // than leave them waiting on a message that will never change.
            tracing::error!(error = %e, "edit picked reply failed; asking the user to re-ask");
            ephemeral_followup(http, c, m.edit_failed)
                .await
                .context("report failed edit after pick")?;
            return Err(anyhow::Error::from(e).context("edit picked reply"));
        }
        // The answer replaced the prompt in the message the buttons were on.
        self.remember(Some(c.message.id), shown).await;
        Ok(())
    }
}

impl Data {
    /// A command while a major upgrade migrates: `/judge` gets the question
    /// back with a Retry button (in the audience it asked for), anything
    /// else the catalog's `maintenance`, privately. Nothing is charged or stored.
    async fn maintenance(
        &self,
        reply: &mut Reply<'_>,
        c: &CommandInteraction,
        locale: Locale,
        command: &Command,
    ) -> anyhow::Result<()> {
        let m = catalog::messages(locale);
        let message = match command {
            Command::Judge { question, audience } => {
                match (
                    RetryPrompt::new(locale, c.user.id.get(), question),
                    NonZeroU64::new(c.user.id.get()),
                ) {
                    (Some(prompt), Some(asker)) => {
                        let content = prompt.render();
                        let retry = Retry {
                            asker,
                            audience: *audience,
                            digest: Digest::of(&content),
                            locale,
                        };
                        Message::default()
                            .content(content)
                            .components(vec![retry_row(retry)])
                            .no_pings()
                            .ephemeral(audience.is_private())
                    }
                    _ => Message::default().content(m.maintenance).ephemeral(true),
                }
            }
            _ => Message::default().content(m.maintenance).ephemeral(true),
        };
        reply.send(message).await?;
        Ok(())
    }

    /// A Retry click: the question on the message asked again, by its asker,
    /// once the instance is open. Checked as a pick is (the message must be
    /// the very reply the button was made for, in the audience it names),
    /// then charged to the asker's window as the question it is, and claimed
    /// so a second click asks nothing.
    async fn on_retry(
        &self,
        http: &Rest,
        c: &ComponentInteraction,
        ack: &Ack,
        clicker: Locale,
        retry: Retry,
    ) -> anyhow::Result<()> {
        let m = catalog::messages(clicker);
        if c.user.id.get() != retry.asker.get() {
            return ephemeral(http, c, ack, m.not_your_retry).await;
        }
        let message = &c.message;
        let digest = Digest::of(&message.content);
        let prompt = (digest == retry.digest)
            .then(|| RetryPrompt::parse(retry.locale, &message.content))
            .flatten()
            .filter(|p| p.asker() == retry.asker.get());
        let Some(prompt) = prompt else {
            tracing::warn!(message = %message.id, "a retry's message does not hold the reply it was made for");
            return ephemeral(http, c, ack, m.expired).await;
        };
        let ephemeral_flag = message.ephemeral();
        let Some(audience) = pick::audience(retry.audience, ephemeral_flag) else {
            return ephemeral(http, c, ack, m.expired).await;
        };
        if !self.availability.is_open() {
            return ephemeral(http, c, ack, m.still_upgrading).await;
        }
        let Some(_permit) = self.acquire().await else {
            return ephemeral(http, c, ack, m.busy).await;
        };
        let key = PickKey {
            message_id: message.id.get(),
            shown_ms: pick::shown_ms(message.id.get(), message.edited_ms()),
            digest: digest.as_i64(),
        };
        let pool = self.library.pool();
        match claim_pick(pool, key).await {
            Ok(true) => {}
            Ok(false) => return ephemeral(http, c, ack, m.already_retried).await,
            Err(e) => {
                tracing::error!(error = format_args!("{e:#}"), "retry: claim failed");
                return ephemeral(http, c, ack, m.pick_failed).await;
            }
        }
        // The question was never charged: the maintenance reply cost nothing.
        if let Some(cooldowns) = &self.cooldowns
            && let Err(wait) = cooldowns.take(c.user.id.get(), Instant::now())
        {
            if let Err(released) = release_pick(pool, key).await {
                tracing::error!(
                    error = format_args!("{released:#}"),
                    "retry: could not give the claim back"
                );
            }
            let text = render::cooling_down(clicker, cooldowns.limit(), wait);
            return ephemeral(http, c, ack, &text).await;
        }
        let working = Body::default()
            .content(catalog::messages(retry.locale).retrying)
            .components(vec![])
            .embeds(vec![]);
        if let Err(e) = respond(http, c, ack, Response::Update(working)).await {
            if let Err(released) = release_pick(pool, key).await {
                tracing::error!(
                    error = format_args!("{released:#}"),
                    "retry: could not give the claim back"
                );
            }
            return Err(anyhow::Error::from(e).context("acknowledge retry"));
        }
        let q = Question {
            thread_id: c.thread_id(),
            text: prompt.question().to_owned(),
        };
        let out = self.answer(retry.locale, &q, &c.base, audience).await;
        let shown = out.shown(audience);
        if let Err(e) = http
            .edit_original(c.application_id, &c.token, &out.into_edit())
            .await
        {
            tracing::error!(error = %e, "edit retried reply failed; asking the user to re-ask");
            ephemeral_followup(http, c, m.edit_failed)
                .await
                .context("report failed edit after retry")?;
            return Err(anyhow::Error::from(e).context("edit retried reply"));
        }
        self.remember(Some(c.message.id), shown).await;
        Ok(())
    }
}

fn retry_row(retry: Retry) -> Row {
    Row::Buttons(vec![Button::new(
        ButtonAction::Retry(retry).to_custom_id(),
        catalog::messages(retry.locale).retry_label,
        Style::Primary,
    )])
}

/// Why a "did you mean…?" goes out without buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoPick {
    /// The question does not fit the prompt message.
    TooLong,
    /// The span's byte offsets do not fit a pick's `custom_id`.
    SpanPastU16,
    /// No asker to give the pick to.
    NoAsker,
}

impl NoPick {
    const fn as_str(self) -> &'static str {
        match self {
            Self::TooLong => "the question does not fit the prompt message",
            Self::SpanPastU16 => "the span's byte offsets are past u16",
            Self::NoAsker => "the asker's id is zero",
        }
    }
}

/// A reply before it is shaped as a command's [`Message`] or a pick's
/// edit.
struct Outgoing {
    content: String,
    embed: Option<Embed>,
    components: Vec<Row>,
    /// The stored call an answer shows, so that a reply to the message it
    /// is sent as can be matched to it ([`Data::remember`]). `None` for
    /// anything but a stored answer.
    call: Option<CallId>,
}

impl Outgoing {
    fn answer(
        locale: Locale,
        v: &Verdict<Validated>,
        ctx: Option<&judge_core::Context>,
        call: Option<CallId>,
        (asker, question): (UserId, &str),
        symbols: &SymbolTable,
        replies: bool,
    ) -> Self {
        let a = render::answer(locale, v, ctx, asker.get(), question, symbols);
        let embed = Embed {
            description: (!a.citations.is_empty()).then_some(a.citations),
            footer: Some(Footer { text: a.footer }),
            ..Embed::default()
        };
        Self {
            content: a.content,
            embed: Some(embed),
            components: call
                .map(|call| rating_row(locale, call, replies))
                .into_iter()
                .collect(),
            call,
        }
    }

    /// An answer for a message posted under the asker's own: as
    /// [`Self::answer`], without the question restated.
    fn under(
        locale: Locale,
        v: &Verdict<Validated>,
        ctx: Option<&judge_core::Context>,
        call: Option<CallId>,
        symbols: &SymbolTable,
        replies: bool,
    ) -> Self {
        let a = render::answer_under(locale, v, ctx, symbols);
        let embed = Embed {
            description: (!a.citations.is_empty()).then_some(a.citations),
            footer: Some(Footer { text: a.footer }),
            ..Embed::default()
        };
        Self {
            content: a.content,
            embed: Some(embed),
            components: call
                .map(|call| rating_row(locale, call, replies))
                .into_iter()
                .collect(),
            call,
        }
    }

    /// The same with `line` added under its footer. Only an answer has a
    /// footer: anything else is returned as it is.
    fn noting(mut self, line: &str) -> Self {
        if let Some(footer) = self.embed.as_mut().and_then(|e| e.footer.as_mut()) {
            footer.text = format!("{}\n{line}", footer.text);
        }
        self
    }

    /// A reply's answer: the answer, the citations it adds (when it adds
    /// any) and no rating buttons, since a reply is not rated. Posted in
    /// reply to the replier's own message, or with the reply `restated`
    /// above it (the replier and their text) where it came through the
    /// form. With `replies`, the Reply button: the conversation may go on.
    fn reply(
        locale: Locale,
        v: &Verdict<Validated>,
        ctx: Option<&judge_core::Context>,
        call: Option<CallId>,
        symbols: &SymbolTable,
        restated: Option<(UserId, &str)>,
        replies: bool,
    ) -> Self {
        let a = match restated {
            Some((by, text)) => render::reply_restated(locale, v, ctx, by.get(), text, symbols),
            None => render::reply(locale, v, ctx, symbols),
        };
        let embed = Embed {
            description: (!a.citations.is_empty()).then_some(a.citations),
            footer: Some(Footer { text: a.footer }),
            ..Embed::default()
        };
        Self {
            content: a.content,
            embed: Some(embed),
            components: call
                .filter(|_| replies)
                .map(|call| Row::Buttons(vec![reply_button(locale, call)]))
                .into_iter()
                .collect(),
            call,
        }
    }

    /// A line of text and nothing else.
    fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            embed: None,
            components: vec![],
            call: None,
        }
    }

    /// The call this message shows to everyone in the channel, if it shows
    /// one: nothing for an answer its asker alone sees, which cannot be
    /// replied to.
    fn shown(&self, audience: Audience) -> Option<CallId> {
        self.call.filter(|_| !audience.is_private())
    }

    /// The "did you mean…?" with buttons for the first ambiguous span, or
    /// why there can be none (the caller lists the choices without buttons
    /// instead).
    fn pick(
        locale: Locale,
        asker: UserId,
        audience: Audience,
        question: &str,
        spans: &NonEmpty<Ambiguous>,
    ) -> Result<Self, NoPick> {
        let prompt =
            PickPrompt::new(locale, asker.get(), question, spans).ok_or(NoPick::TooLong)?;
        let first = spans.first();
        // A span the question does not contain is appended on the pick, as
        // `question::pin_card` does; one past `u16` cannot occur under the
        // option's `max_length` and is offered no buttons.
        let span = match question::find_span(question, &first.query) {
            Some(r) => Some(ByteSpan::new(r).ok_or(NoPick::SpanPastU16)?),
            None => None,
        };
        let content = prompt.render();
        let base = Pick {
            // A `UserId` is never zero.
            asker: NonZeroU64::new(asker.get()).ok_or(NoPick::NoAsker)?,
            audience,
            span,
            digest: Digest::of(&content),
            card: first.candidates.first().id,
            locale,
        };
        Ok(Self {
            content,
            embed: None,
            components: vec![pick_row(base, &first.candidates)],
            call: None,
        })
    }

    fn into_message(self) -> Message {
        let mut m = Message::default()
            .content(self.content)
            .components(self.components)
            .no_pings();
        if let Some(e) = self.embed {
            m = m.embed(e);
        }
        m
    }

    /// The `<@asker>` in the restated question renders as a mention but
    /// pings nobody.
    fn into_edit(self) -> Body {
        Body::default()
            .content(self.content)
            .components(self.components)
            .embeds(self.embed.into_iter().collect())
            .no_pings()
    }
}

/// The buttons under an answer: Incorrect and Correct, then Reply where
/// the answer can be replied to (`replies`).
fn rating_row(locale: Locale, call: CallId, replies: bool) -> Row {
    let button = |score: Score, style: Style| {
        Button::new(
            ButtonAction::Rate { call, score }.to_custom_id(),
            render::rating_label(locale, score),
            style,
        )
    };
    let mut buttons = vec![
        button(Score::Incorrect, Style::Danger),
        button(Score::Correct, Style::Success),
    ];
    if replies {
        buttons.push(reply_button(locale, call));
    }
    Row::Buttons(buttons)
}

/// The Reply button under an answer that shows `call`.
fn reply_button(locale: Locale, call: CallId) -> Button {
    Button::new(
        ButtonAction::Reply { call }.to_custom_id(),
        catalog::messages(locale).reply_label,
        Style::Primary,
    )
}

/// Add a comment, under the confirmation of a Correct; Edit your comment
/// when it already has one (`commented`).
fn comment_row(locale: Locale, call: CallId, commented: bool) -> Row {
    let m = catalog::messages(locale);
    Row::Buttons(vec![Button::new(
        ButtonAction::Comment { call }.to_custom_id(),
        if commented {
            m.comment_edit_label
        } else {
            m.comment_label
        },
        Style::Secondary,
    )])
}

/// Replace and Keep, under "you already rated this…".
fn replace_row(locale: Locale, call: CallId, score: Score) -> Row {
    let m = catalog::messages(locale);
    Row::Buttons(vec![
        Button::new(
            ButtonAction::Replace { call, score }.to_custom_id(),
            m.replace_label,
            Style::Primary,
        ),
        Button::new(
            ButtonAction::Keep { call }.to_custom_id(),
            m.keep_label,
            Style::Secondary,
        ),
    ])
}

/// Where a rating step's reply goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    /// A new private message (a click on an answer's buttons, whose
    /// message is not ours to change).
    New,
    /// In place of the private prompt the click was on.
    Update,
}

/// How long after an interaction arrives a rating click may spend reading
/// the rater's earlier rating before it answers "couldn't record". Over
/// HTTP the endpoint answers Discord at [`endpoint::ACK_WAIT`] from arrival
/// whatever happens, so the read ends well before it, leaving the REST
/// callback the rest; over the gateway it counts from dispatch.
const EARLIER_BUDGET: Duration = Duration::from_millis(1_500);
const _: () = assert!(EARLIER_BUDGET.as_millis() + 1_000 <= endpoint::ACK_WAIT.as_millis());

/// One button per candidate, the first [`render::MAX_CHOICES`]: `base` with
/// each one's card.
fn pick_row(base: Pick, candidates: &NonEmpty<Card>) -> Row {
    let buttons = candidates
        .iter()
        .take(render::MAX_CHOICES)
        .map(|card| {
            let pick = Pick {
                card: card.id,
                ..base
            };
            Button::new(
                ButtonAction::Pick(pick).to_custom_id(),
                render::button_label(&card.name),
                Style::Primary,
            )
        })
        .collect();
    Row::Buttons(buttons)
}

async fn ephemeral(
    http: &Rest,
    c: &ComponentInteraction,
    ack: &Ack,
    text: &str,
) -> anyhow::Result<()> {
    let msg = Body::default().content(text).ephemeral(true);
    respond(http, c, ack, Response::Message(msg))
        .await
        .context("respond to button")
}

/// Whether the member who used `from` may send messages where they used
/// it, by the permissions Discord sent with the interaction
/// (`member.permissions`, the channel's overwrites included). What the
/// Reply button asks: its answer posts the member's text in the channel,
/// which a server that made the channel read-only for them did not allow.
/// Permissions that were not sent, or not in a server, are not held.
fn may_post(from: &Base) -> bool {
    let held = from.member.as_ref().and_then(|m| m.permissions);
    if held.is_none() {
        tracing::warn!(
            user = %from.user.id,
            "an interaction came without its member's permissions; not taking a reply from it"
        );
    }
    held.is_some_and(|p| p.may_send(from.place))
}

/// A button's or a submitted form's initial response, told to `ack`
/// whether or not it was sent. The only way a handler here sends one: the
/// interactions endpoint answers Discord's request when it hears of it.
async fn respond(
    http: &Rest,
    interaction: &Base,
    ack: &Ack,
    response: Response,
) -> Result<(), RestError> {
    let sent = http
        .respond(interaction.id, &interaction.token, &response)
        .await;
    ack.sent();
    sent
}

/// A private message as a modal submission's initial response.
async fn modal_ephemeral(
    http: &Rest,
    f: &ModalInteraction,
    ack: &Ack,
    text: &str,
) -> anyhow::Result<()> {
    let msg = Body::default().content(text).ephemeral(true);
    respond(http, f, ack, Response::Message(msg))
        .await
        .context("respond to a form")
}

/// An ephemeral follow-up after a deferred acknowledgement.
async fn ephemeral_followup(
    http: &Rest,
    c: &ComponentInteraction,
    text: &str,
) -> anyhow::Result<()> {
    let msg = Body::default().content(text).ephemeral(true);
    http.followup(c.application_id, &c.token, &msg)
        .await
        .context("follow up on button")
}

/// Whether `member` holds a role named `role_name` in `guild`. Looked up over
/// HTTP each time (the gateway is sent no member or role events, and
/// nothing is cached);
/// a lookup failure counts as "not a judge" and is logged.
async fn has_role(http: &Rest, guild: GuildId, member: &Member, role_name: &str) -> bool {
    match http.guild_roles(guild).await {
        Ok(roles) => roles
            .iter()
            .any(|r| r.name == role_name && member.roles.contains(&r.id)),
        Err(e) => {
            tracing::warn!(%guild, error = %e, "could not fetch guild roles; treating rater as non-judge");
            false
        }
    }
}

impl Data {
    /// Answer an interaction, however it arrived: a slash command, a
    /// button or menu, or a submitted rating form. Autocomplete is not
    /// registered, so none arrives. Never fails: a handler's error is
    /// logged here, and a command's is reported to the user.
    async fn dispatch(&self, http: &Rest, interaction: &Interaction, ack: &Ack) {
        match interaction {
            Interaction::Command(c) => self.on_command(http, c, ack).await,
            Interaction::Component(c) => {
                if let Err(e) = self.on_component(http, c, ack).await {
                    tracing::error!(error = format_args!("{e:#}"), "button handler failed");
                }
            }
            Interaction::Modal(f) => {
                if let Err(e) = self.on_form(http, f, ack).await {
                    tracing::error!(error = format_args!("{e:#}"), "form handler failed");
                }
            }
            Interaction::Ping => {
                tracing::warn!("a PING outside the interactions endpoint");
            }
            Interaction::Other(kind) => {
                tracing::warn!(kind, "an interaction of a kind this bot does not register");
            }
        }
    }

    /// A slash command: parsed, run, and on an error answered with the
    /// catalog's `failed`.
    async fn on_command(&self, http: &Rest, c: &CommandInteraction, ack: &Ack) {
        let locale = self.locale_of(&c.locale);
        let m = catalog::messages(locale);
        let command = match Command::parse(&c.data, c.guild_id.is_some()) {
            Ok(command) => command,
            Err(why) => {
                tracing::warn!(command = %c.data.name, error = %why, "a slash command this build cannot run");
                let text = match why {
                    Unparsed::NotInGuild => m.server_only,
                    Unparsed::Unknown(_) | Unparsed::BadOption { .. } => m.unknown_command,
                };
                if let Err(e) = Reply::new(http, c, true, ack)
                    .send(Message::text(text))
                    .await
                {
                    tracing::error!(error = %e, "could not answer an unusable command");
                }
                return;
            }
        };
        let name = command.name();
        let mut reply = Reply::new(http, c, command.ephemeral(), ack);
        if !self.availability.is_open() && !command.answers_in_maintenance() {
            if let Err(e) = self.maintenance(&mut reply, c, locale, &command).await {
                tracing::error!(error = %e, "could not send the maintenance reply");
            }
            return;
        }
        let ran = match command {
            Command::Judge { question, audience } => {
                self.judge(&mut reply, c, locale, question, audience).await
            }
            Command::Card { name } => self.card(&mut reply, locale, &name).await,
            Command::Rule { id } => self.rule(&mut reply, locale, &id).await,
            Command::Help => self.help(&mut reply, locale, &self.hears_at(&c.base)).await,
            Command::License => self.license(&mut reply, locale).await,
            Command::Forget => self.forget(&mut reply, locale, c.user.id).await,
        };
        if let Err(error) = ran {
            tracing::error!(
                command = name,
                error = format_args!("{error:#}"),
                "command failed"
            );
            if let Err(e) = reply.send(Message::default().content(m.failed)).await {
                tracing::error!(error = %e, "could not report the failure to the user");
            }
        }
    }

    /// `/judge`: ask a Magic rules question and get an answer that cites
    /// the Comprehensive Rules.
    async fn judge(
        &self,
        reply: &mut Reply<'_>,
        c: &CommandInteraction,
        locale: Locale,
        question: String,
        audience: Audience,
    ) -> anyhow::Result<()> {
        let Some(_permit) = self.acquire().await else {
            reply
                .send(
                    Message::default()
                        .content(catalog::messages(locale).busy)
                        .ephemeral(true),
                )
                .await?;
            return Ok(());
        };
        // After the slot, so a "busy" costs the asker none of their allowance.
        // Everything past here counts, answered or not: an ambiguous or unknown
        // card has already paid for an extraction call.
        if let Some(cooldowns) = &self.cooldowns
            && let Err(wait) = cooldowns.take(c.user.id.get(), Instant::now())
        {
            reply
                .send(
                    Message::default()
                        .content(render::cooling_down(locale, cooldowns.limit(), wait))
                        .ephemeral(true),
                )
                .await?;
            return Ok(());
        }
        // Answers take 20–45 s; Discord wants an acknowledgement within 3 s. The
        // acknowledgement is also where Discord fixes who sees the reply.
        reply.defer(audience.is_private()).await?;
        let q = Question {
            thread_id: c.thread_id(),
            text: question,
        };
        let out = self.answer(locale, &q, &c.base, audience).await;
        let shown = out.shown(audience);
        let sent = reply
            .send_created(out.into_message().ephemeral(audience.is_private()))
            .await?;
        self.remember(sent, shown).await;
        Ok(())
    }

    /// `/card`: look up a card's Oracle text and rulings. No model is called.
    async fn card(&self, reply: &mut Reply<'_>, locale: Locale, name: &str) -> anyhow::Result<()> {
        let m = catalog::messages(locale);
        let name = name.trim();
        if name.is_empty() || name.chars().count() > render::LOOKUP_INPUT_LIMIT {
            return say(reply, m.lookup_bad_name, true).await;
        }
        // The resolver's fuzzy step and a cold pool can outlast Discord's 3 s.
        // Discord fixes the reply's visibility here: what follows (the
        // result, or "not found") is in the channel.
        reply.defer(false).await?;
        let resolution = match self.deps.resolver.resolve(name).await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = format_args!("{e:#}"), "/card resolve failed");
                return say(reply, m.lookup_failed, true).await;
            }
        };
        match resolution {
            Resolution::Resolved { card, .. } => {
                let rulings = self.library.rulings(card.id).await.unwrap_or_else(|e| {
                    tracing::warn!(error = format_args!("{e:#}"), "/card rulings unavailable");
                    vec![]
                });
                let view = render::card(locale, &card, &rulings, &self.symbols.get());
                reply.send(lookup_message(view)).await?;
                Ok(())
            }
            Resolution::Ambiguous { candidates, .. } => {
                let names: Vec<&str> = candidates.iter().map(|c| c.name.as_str()).collect();
                say(reply, &render::card_ambiguous(locale, name, &names), true).await
            }
            Resolution::NotFound { .. } => {
                say(reply, &render::card_not_found(locale, name), true).await
            }
        }
    }

    /// `/rule`: look up Comprehensive Rules text by number. No model is
    /// called.
    async fn rule(&self, reply: &mut Reply<'_>, locale: Locale, id: &str) -> anyhow::Result<()> {
        let m = catalog::messages(locale);
        let Ok(rule) = RuleId::try_new(id.trim().trim_end_matches('.')) else {
            return say(reply, m.lookup_bad_rule, true).await;
        };
        reply.defer(false).await?;
        let chunks = match self
            .deps
            .retriever
            .lookup_rules(std::slice::from_ref(&rule))
            .await
        {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(error = format_args!("{e:#}"), "/rule lookup failed");
                return say(reply, m.lookup_failed, true).await;
            }
        };
        let Some(view) = render::rules(locale, &rule, &chunks, &self.symbols.get()) else {
            return say(reply, &render::rule_not_found(locale, &rule), true).await;
        };
        reply.send(lookup_message(view)).await?;
        Ok(())
    }

    /// `/help`: what the bot does, how to ask, what it stores, and where its
    /// source is.
    async fn help(
        &self,
        reply: &mut Reply<'_>,
        locale: Locale,
        hears: &Hears,
    ) -> anyhow::Result<()> {
        // Deferred first: the data's freshness is a database read, and the reply
        // must not miss Discord's 3 s deadline waiting on it.
        reply.defer(true).await?;
        let freshness = self.library.freshness().await;
        // Two ephemeral messages: the second is a follow-up to the first.
        for part in render::help(
            locale,
            &self.offer,
            &self.operator,
            freshness.as_ref(),
            self.feed,
            hears,
            self.reply_depth,
        ) {
            reply.send(Message::default().content(part)).await?;
        }
        Ok(())
    }

    /// `/license`: where this bot's source code is, at which commit, and
    /// under which licence.
    async fn license(&self, reply: &mut Reply<'_>, locale: Locale) -> anyhow::Result<()> {
        let text = render::license(locale, &self.offer, &self.operator);
        reply.send(Message::default().content(text)).await?;
        Ok(())
    }

    /// `/forget`: delete the caller's ratings and anonymize their failed
    /// calls.
    async fn forget(
        &self,
        reply: &mut Reply<'_>,
        locale: Locale,
        user: UserId,
    ) -> anyhow::Result<()> {
        let m = catalog::messages(locale);
        let user_id = user.to_string();
        // The id stays out of the log: the point of the command is to stop
        // keeping it.
        let text = match self.store.forget_user(&user_id).await {
            Ok(f) => {
                tracing::info!(
                    ratings = f.ratings,
                    calls = f.calls,
                    failures = f.failures,
                    "forgot a user"
                );
                (m.forgotten)(f)
            }
            Err(e) => {
                tracing::error!(error = format_args!("{e:#}"), "forget failed");
                m.forget_failed.to_owned()
            }
        };
        reply.send(Message::default().content(text)).await?;
        Ok(())
    }
}

/// A lookup's embed, pinging nobody.
fn lookup_message(view: render::Lookup) -> Message {
    let embed = Embed {
        title: Some(view.title),
        url: Some(view.url),
        description: Some(view.description),
        footer: view.footer.map(|text| Footer { text }),
    };
    Message::default().embed(embed).no_pings()
}

/// A plain text reply, pinging nobody.
async fn say(reply: &mut Reply<'_>, text: &str, ephemeral: bool) -> anyhow::Result<()> {
    reply.send(Message::text(text).ephemeral(ephemeral)).await?;
    Ok(())
}

/// The `--discord` role: build the adapter's [`Data`] over the process's
/// shared composition and serve it as `cfg.interactions` says (D30).
/// `cfg` holds the token and `operator` is the contact the bot must name, so
/// a process that reaches this has passed both requirements.
///
/// - [`Delivery::Gateway`]: [`run`] while this process holds the gateway
///   lease ([`gateway::hold`]: it stands by while another process holds it).
/// - [`Delivery::Http`]: fetch the application's public key over the REST
///   API, register the commands, then open `interactions`, which the HTTP
///   adapter serves at [`endpoint::PATH`]. No gateway for interactions and
///   no lease; a connection for messages where the bot answers them.
///
/// Either way it checks the application's Interactions Endpoint URL against
/// the mode, and reports a mismatch (ERROR, and the alert webhook) without
/// stopping: Discord saves a URL only once its endpoint answers, so an
/// `http` instance must run before the URL can be set.
///
/// On the process's requested shutdown it leaves the gateway (releasing the
/// lease once the connection is closed), or stops waiting for the HTTP
/// endpoint to open, and returns when every interaction in flight has been
/// answered, or the drain's limit has passed: an answer already deferred is
/// sent over the REST API, which needs no gateway.
///
/// # Errors
/// As [`run`], the gateway lease was lost, or the application's public key
/// is not one.
pub async fn serve(
    serving: &Serving,
    cfg: Config,
    operator: DiscordOperator,
    interactions: &endpoint::Interactions,
) -> anyhow::Result<()> {
    let judge = serving.judge();
    // One `Data` for the role, whichever connection serves it: the concurrency
    // slots, the per-user windows and the symbol table outlive a reconnect
    // after a lost lease. A "did you mean?" pick needs none of it: it is
    // answered from its message, by whichever process receives the click.
    let data = Arc::new(Data::new(serving, &cfg, operator));
    tracing::info!(
        guild = ?cfg.guild_id,
        judge_role = %cfg.judge_role,
        concurrency = cfg.max_concurrent,
        user_limit = ?cfg.user_limit,
        interactions = ?cfg.interactions,
        "starting Discord adapter"
    );
    let shutdown = serving.shutdown();
    let alert = judge.budget().alert.clone();
    let http = Arc::new(Rest::new(&cfg.token)?);
    match cfg.interactions {
        Delivery::Gateway => {
            // The URL check, on a task of its own: the gateway does not wait
            // for it, and it ends with the role.
            let _check = AbortTask(tokio::spawn({
                let (http, shutdown) = (Arc::clone(&http), shutdown.clone());
                async move {
                    if let Some(app) = application(&http, &shutdown).await {
                        let url = app.interactions_endpoint_url.as_deref();
                        report_delivery(Delivery::Gateway, url, alert.as_ref()).await;
                    }
                }
            }));
            gateway::hold(
                serving.pool(),
                serving.process(),
                gateway::Timing::DEFAULT,
                shutdown,
                |stop| {
                    run(
                        cfg.clone(),
                        Arc::clone(&data),
                        Arc::clone(&http),
                        shutdown.clone(),
                        stop,
                    )
                },
            )
            .await?;
            // A connection that ended by itself with no error: as before, the
            // role has stopped.
            if !shutdown.is_requested() {
                return Ok(());
            }
            // Left on the shutdown, with the gateway closed: no event is
            // dispatched after this point, and each one dispatched before it
            // took its `Work` as it arrived.
        }
        Delivery::Http => {
            // Nothing to drain if the shutdown came first.
            let Some(app) = application(&http, shutdown).await else {
                return Ok(());
            };
            let verifier = endpoint::verifier(&app.verify_key)?;
            let url = app.interactions_endpoint_url.clone();
            // A question by mention and a reply sent as a message arrive as
            // messages, which only the gateway carries: where the bot
            // answers them, a connection for those alone, for the life of
            // the role, ready (or waited for) before the endpoint opens.
            let _messages = if data.hears_messages() {
                let ready = Arc::new(tokio::sync::Notify::new());
                let task = AbortTask(tokio::spawn(messages(
                    cfg.clone(),
                    Arc::clone(&data),
                    Arc::clone(&http),
                    shutdown.clone(),
                    Arc::clone(&ready),
                )));
                tokio::select! {
                    () = ready.notified() => {}
                    () = tokio::time::sleep(MESSAGES_WAIT) => tracing::warn!(
                        waited_secs = MESSAGES_WAIT.as_secs(),
                        "the gateway connection for messages (questions by mention, replies sent as messages) is not ready yet; opening the endpoint without it"
                    ),
                    () = shutdown.requested() => {}
                }
                Some(task)
            } else {
                None
            };
            // Off the path to opening: an alert webhook may take its time.
            let _report = AbortTask(tokio::spawn(async move {
                report_delivery(Delivery::Http, url.as_deref(), alert.as_ref()).await;
            }));
            // These three for the life of the role: there is no connection
            // to start them again.
            let _register = AbortTask(tokio::spawn({
                let (http, data) = (Arc::clone(&http), Arc::clone(&data));
                async move { register_until_done(&http, cfg.guild_id, &data).await }
            }));
            let _watcher = AbortTask(tokio::spawn(symbols::watch(
                Arc::clone(&http),
                data.library.pool().clone(),
                Arc::clone(&data.symbols),
            )));
            interactions.open(
                verifier,
                Arc::clone(&data),
                Arc::clone(&http),
                shutdown.clone(),
                judge.budget().alert.clone(),
            );
            tracing::info!(
                path = endpoint::PATH,
                replies = data.reply_depth.enabled(),
                mentions = data.mentions,
                "receiving Discord interactions over HTTP; a gateway connection only for messages, where they are answered (DISCORD_MENTIONS)"
            );
            shutdown.requested().await;
            // The endpoint stays open while the listener drains: a request
            // that still arrives is Discord's only attempt, and is answered.
            // Its handler's work is counted only once the request is read,
            // so the drain starts when the listener has answered them all.
            tokio::select! {
                () = interactions.closed() => {}
                () = shutdown.limit_passed() => {}
            }
        }
    }
    match shutdown.drained().await {
        Drained::Finished => tracing::info!("Discord: every answer in flight was sent"),
        Drained::Abandoned(n) => tracing::warn!(
            in_flight = n,
            limit_secs = shutdown.limit().as_secs(),
            "Discord: interaction handlers still running at the drain's limit; they end with the process"
        ),
    }
    Ok(())
}

/// How long one request for the application's details may take.
const APPLICATION_TIMEOUT: Duration = Duration::from_secs(10);
/// The first pause after a failed request for them, doubling to
/// [`APPLICATION_RETRY_MAX`].
const APPLICATION_RETRY: Duration = Duration::from_secs(5);
/// The longest pause between requests for them.
const APPLICATION_RETRY_MAX: Duration = Duration::from_mins(1);

/// The application's details from the REST API (`GET /applications/@me`),
/// asked again with a growing pause until they come, or `None` once the
/// process's shutdown is requested.
async fn application(http: &Rest, shutdown: &Shutdown) -> Option<rest::Application> {
    let mut pause = APPLICATION_RETRY;
    loop {
        let asked = tokio::time::timeout(APPLICATION_TIMEOUT, http.application());
        let failed = tokio::select! {
            biased;
            () = shutdown.requested() => return None,
            got = asked => match got {
                Ok(Ok(app)) => return Some(app),
                Ok(Err(e)) => e.to_string(),
                Err(_) => format!("no answer within {}s", APPLICATION_TIMEOUT.as_secs()),
            },
        };
        tracing::warn!(
            error = %failed,
            retry_secs = pause.as_secs(),
            "could not read the Discord application's details; asking again"
        );
        tokio::select! {
            biased;
            () = shutdown.requested() => return None,
            () = tokio::time::sleep(pause) => {}
        }
        pause = (pause * 2).min(APPLICATION_RETRY_MAX);
    }
}

/// Log (and post to the alert webhook) what [`endpoint::mismatch`] finds.
async fn report_delivery(
    mode: Delivery,
    url: Option<&str>,
    alert: Option<&crate::alert::AlertWebhook>,
) {
    // Logs stay English; the webhook hears its own language.
    let Some(problem) = endpoint::mismatch(Locale::En, mode, url) else {
        tracing::info!(
            ?mode,
            url,
            "Discord's delivery of interactions matches DISCORD_INTERACTIONS"
        );
        return;
    };
    tracing::error!("{problem}");
    if let Some(hook) = alert {
        let told = endpoint::mismatch(hook.locale(), mode, url).unwrap_or(problem);
        crate::alert::post(
            &crate::alert::client(),
            hook,
            "Discord delivery alert",
            &told,
        )
        .await;
    }
}

/// "judgebot is typing…" in `channel` for as long as the returned task
/// lives: there is no deferred response to show on a message. The first
/// one was shown before the run ([`Data::on_message`]).
fn typing(rest: &Arc<Rest>, channel: wire::ChannelId) -> AbortTask {
    let rest = Arc::clone(rest);
    AbortTask(tokio::spawn(async move {
        loop {
            tokio::time::sleep(TYPING_EVERY).await;
            if let Err(e) = rest.trigger_typing(channel).await {
                tracing::debug!(error = %e, "typing indicator not shown");
            }
        }
    }))
}

/// Aborts its task when dropped.
struct AbortTask(tokio::task::JoinHandle<()>);

impl Drop for AbortTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The language to answer a user whose Discord client reports `user` in,
/// on an instance whose `JUDGE_LOCALE` is `instance` ([`Data::locale_of`]).
fn answer_locale(user: &str, instance: Locale) -> Locale {
    Locale::negotiate([user], instance)
}

/// [`Data::dispatch`] on a task of its own, so a panic in a handler is
/// caught: it is logged, and a command is told the catalog's `failed`, as
/// it is after an error.
async fn dispatch_guarded(data: Arc<Data>, http: Arc<Rest>, interaction: Interaction, ack: Ack) {
    let command = match &interaction {
        Interaction::Command(c) => Some(c.clone()),
        _ => None,
    };
    // Chosen before the handler takes `data`, so the reply after a panic is
    // in the language any other reply would have been.
    let locale = command
        .as_ref()
        .map_or(data.locale, |c| data.locale_of(&c.locale));
    let (h, a) = (Arc::clone(&http), ack.clone());
    let ran = tokio::spawn(async move {
        data.dispatch(&h, &interaction, &a).await;
    })
    .await;
    let Err(e) = ran else { return };
    if !e.is_panic() {
        return;
    }
    tracing::error!(error = %e, "an interaction handler panicked");
    let Some(c) = command else { return };
    let ephemeral = Command::parse(&c.data, c.guild_id.is_some()).map_or(true, |c| c.ephemeral());
    let message = || Message::default().content(catalog::messages(locale).failed);
    // The initial response if the handler sent none, else a follow-up.
    if Reply::new(&http, &c, ephemeral, &ack)
        .send(message())
        .await
        .is_err()
    {
        let mut after = Reply::new(&http, &c, ephemeral, &ack);
        after.responded();
        if let Err(e) = after.send(message()).await {
            tracing::error!(error = %e, "could not report the panic to the user");
        }
    }
}

/// Connect to the gateway and serve until the connection ends for good, or
/// until `stop` resolves, which closes it ([`shard::run`]). Called once per
/// lease: the hand-off ([`gateway::hold`]) calls it again after a lost lease.
///
/// The first `READY` registers the commands (once per role) and starts the
/// symbol watcher, which ends with the connection. Each interaction is
/// counted as in-flight work for `shutdown` from the moment it arrives, and
/// answered on a task of its own.
///
/// # Errors
/// A fatal close code (a bad token, intents refused) or a gateway that could
/// not be set up.
pub async fn run(
    cfg: Config,
    data: Arc<Data>,
    rest: Arc<Rest>,
    shutdown: Shutdown,
    mut stop: gateway::Stop,
) -> anyhow::Result<()> {
    // The connection's watcher, aborted when the connection ends (with the
    // callback that holds it), so reconnects never stack watchers.
    let mut watcher: Option<AbortTask> = None;
    let guild = cfg.guild_id;
    // Before connecting, and given up on a stop: the lease may be lost, or
    // the process leaving, while Discord is slow to answer.
    let intents = tokio::select! {
        biased;
        () = stop.requested() => return Ok(()),
        intents = gateway_intents(&cfg, &data, &rest) => intents,
    };
    let on_event = move |event| match event {
        shard::Event::Ready { id, user, guilds } => {
            tracing::info!(%user, guilds, replies = data.reply_depth.enabled(), mentions = data.mentions, "connected to Discord");
            // Whose messages a reply is to. Set before any message arrives.
            let _ = data.me.set(id);
            if watcher.is_some() {
                return;
            }
            let (data, rest) = (Arc::clone(&data), Arc::clone(&rest));
            // Off the gateway's loop: registration is bounded and only
            // logged on failure, and symbols render as text until the
            // watcher's first listing lands.
            watcher = Some(AbortTask(tokio::spawn(async move {
                register(&rest, guild, &data).await;
                symbols::watch(rest, data.library.pool().clone(), Arc::clone(&data.symbols)).await;
            })));
        }
        shard::Event::Interaction(raw) => {
            let work = shutdown.work();
            match Interaction::from_value(raw) {
                Ok(interaction) => {
                    let (data, rest) = (Arc::clone(&data), Arc::clone(&rest));
                    tokio::spawn(async move {
                        let _work = work;
                        dispatch_guarded(data, rest, interaction, Ack::none()).await;
                    });
                }
                Err(e) => tracing::warn!(error = %e, "a gateway interaction does not read"),
            }
        }
        shard::Event::Message(raw) => spawn_message(&data, &rest, &shutdown, raw),
    };
    let config = shard::Config {
        token: cfg.token.clone(),
        connect: shard::Connect::Discover {
            api_base: rest::API_BASE.to_owned(),
        },
        intents,
    };
    // Boxed: the connection's state is large, and lives as long as it does.
    Box::pin(shard::run(config, on_event, stop.requested()))
        .await
        .context("Discord gateway")
}

/// The intents to identify with: [`Config::intents`], less the privileged
/// message-content intent when the application may not ask for it.
///
/// Discord closes a connection that asks for an intent the application has
/// not enabled (4014), for good: in `gateway` mode that would end the role
/// after its deploy had passed. So with `DISCORD_MESSAGE_CONTENT=true` the
/// application is asked first (`GET /applications/@me`), and the intent is
/// left out, with an ERROR, when its flags do not carry it or cannot be
/// read. Replies then work as without the setting.
async fn gateway_intents(cfg: &Config, data: &Data, rest: &Rest) -> shard::Intents {
    let wanted = cfg.intents(data.reply_depth);
    if !wanted.has(shard::Intents::MESSAGE_CONTENT) {
        return wanted;
    }
    let allowed = match tokio::time::timeout(APPLICATION_TIMEOUT, rest.application()).await {
        Ok(Ok(app)) => {
            if !app.may_read_message_content() {
                tracing::error!(
                    "{}=true, but Message Content Intent is not enabled for the application (Developer \
                     Portal > Bot). Connecting without it: a reply is read only when it mentions the bot",
                    Config::MESSAGE_CONTENT_ENV
                );
            }
            app.may_read_message_content()
        }
        Ok(Err(e)) => {
            tracing::error!(
                error = %e,
                "could not check that Message Content Intent is enabled; connecting without it"
            );
            false
        }
        Err(_) => {
            tracing::error!(
                "no answer when checking that Message Content Intent is enabled; connecting without it"
            );
            false
        }
    };
    data.reads_all_text.store(allowed, Ordering::Relaxed);
    if allowed {
        wanted
    } else {
        cfg.intents(data.reply_depth)
            .without(shard::Intents::MESSAGE_CONTENT)
    }
}

/// Answer a gateway message on a task of its own, counted as work in flight
/// for `shutdown` from the moment it arrives, like an interaction. A panic in
/// the handler is caught and logged; there is no one to tell.
fn spawn_message(data: &Arc<Data>, rest: &Arc<Rest>, shutdown: &Shutdown, raw: serde_json::Value) {
    // Nearly every message is neither a reply nor names the bot: those
    // cost no task. Before the bot knows its own id, none is answered.
    if !data
        .me
        .get()
        .is_some_and(|me| message::may_concern(&raw, *me))
    {
        return;
    }
    let work = shutdown.work();
    let (data, rest) = (Arc::clone(data), Arc::clone(rest));
    tokio::spawn(async move {
        let _work = work;
        let handled = tokio::spawn(async move { data.on_message(&rest, raw).await });
        if let Err(e) = handled.await {
            tracing::error!(error = %e, "a message's handler panicked");
        }
    });
}

/// `http` mode's gateway connection, for message events alone: interactions
/// arrive at the endpoint, so this one registers nothing and takes no lease.
/// Every process of the bot has its own, and each message is answered by
/// the first to claim it ([`replies::claim_reply`]), which is what lets a
/// new process connect beside the old one during a deploy. `ready` is
/// notified on its first `READY`.
///
/// It runs until the shutdown is requested, then closes. A connection
/// Discord refuses for good ends it with an ERROR and the role goes on
/// without messages: commands and the Reply button do not depend on it.
async fn messages(
    cfg: Config,
    data: Arc<Data>,
    rest: Arc<Rest>,
    shutdown: Shutdown,
    ready: Arc<tokio::sync::Notify>,
) {
    let intents = gateway_intents(&cfg, &data, &rest).await;
    let token = cfg.token.clone();
    let on_event = {
        let shutdown = shutdown.clone();
        move |event| match event {
            shard::Event::Ready { id, user, guilds } => {
                tracing::info!(
                    %user,
                    guilds,
                    replies = data.reply_depth.enabled(),
                    mentions = data.mentions,
                    "connected to Discord for messages"
                );
                let _ = data.me.set(id);
                ready.notify_one();
            }
            // Discord sends these to the endpoint while the application has
            // an Interactions Endpoint URL; one here would be answered twice.
            shard::Event::Interaction(_) => {
                tracing::debug!(
                    "an interaction arrived on the message connection; left to the endpoint"
                );
            }
            shard::Event::Message(raw) => spawn_message(&data, &rest, &shutdown, raw),
        }
    };
    let config = shard::Config {
        token,
        connect: shard::Connect::Discover {
            api_base: rest::API_BASE.to_owned(),
        },
        intents,
    };
    let stop = {
        let shutdown = shutdown.clone();
        async move { shutdown.requested().await }
    };
    if let Err(e) = Box::pin(shard::run(config, on_event, stop)).await {
        tracing::error!(
            error = %e,
            "the gateway connection for messages ended and will not be retried; questions by mention \
             and replies sent as messages get no answer until the next start (commands and the Reply \
             button still work)"
        );
    }
}

/// How long registering the slash commands may take on a connection before
/// it goes on without them (the ones registered before stay in force).
const REGISTER_TIMEOUT: Duration = Duration::from_secs(30);

/// The first pause after a failed registration in `http` mode, doubling to
/// [`REGISTER_RETRY_MAX`].
const REGISTER_RETRY: Duration = Duration::from_secs(30);
/// The longest pause between registrations in `http` mode.
const REGISTER_RETRY_MAX: Duration = Duration::from_mins(10);

/// [`register`] until it succeeds, for `http` mode, where no next
/// connection would try again.
async fn register_until_done(http: &Rest, guild: Option<GuildId>, data: &Data) {
    let mut pause = REGISTER_RETRY;
    while !register(http, guild, data).await {
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(REGISTER_RETRY_MAX);
    }
}

/// Register the slash commands ([`command::definitions`]), once per role: in
/// `guild`, or globally; `true` once registered. Never fails: Discord keeps
/// the commands registered earlier, so a failure (or no answer in
/// [`REGISTER_TIMEOUT`]) is a warning, and it is tried again (on the next
/// gateway connection, or after a pause over HTTP).
async fn register(http: &Rest, guild: Option<GuildId>, data: &Data) -> bool {
    if data.registered.load(Ordering::Acquire) {
        tracing::debug!("slash commands already registered by this process");
        return true;
    }
    let commands = command::definitions();
    let registering = async {
        http.ensure_application_id().await?;
        http.set_commands(guild, &commands).await
    };
    let done = tokio::time::timeout(REGISTER_TIMEOUT, registering).await;
    match (done, guild) {
        (Ok(Ok(())), Some(g)) => {
            data.registered.store(true, Ordering::Release);
            tracing::info!(guild = %g, "registered /judge, /judge-private, /card, /rule, /help, /license and /forget in one guild");
        }
        (Ok(Ok(())), None) => {
            data.registered.store(true, Ordering::Release);
            tracing::info!(
                "registered /judge, /judge-private, /card, /rule, /help, /license and /forget globally (propagation can take up to an hour)"
            );
        }
        (Ok(Err(e)), _) => tracing::warn!(
            error = %e,
            "registering the slash commands failed; those registered before stay, and it is tried again"
        ),
        (Err(_), _) => tracing::warn!(
            secs = REGISTER_TIMEOUT.as_secs(),
            "registering the slash commands got no answer in time; those registered before stay, and it is tried again"
        ),
    }
    data.registered.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn the_per_user_limit_defaults_on_and_zero_turns_it_off() -> anyhow::Result<()> {
        let cfg = Config::from_vars(vars(&[("DISCORD_TOKEN", "t")]))?;
        assert_eq!(
            cfg.user_limit.map(|l| (l.max.get(), l.window)),
            Some((Config::DEFAULT_USER_LIMIT, Config::DEFAULT_USER_WINDOW))
        );
        let cfg = Config::from_vars(vars(&[
            ("DISCORD_TOKEN", "t"),
            ("JUDGE_USER_LIMIT", "2"),
            ("JUDGE_USER_WINDOW_SECS", "60"),
        ]))?;
        assert_eq!(
            cfg.user_limit.map(|l| (l.max.get(), l.window)),
            Some((2, Duration::from_mins(1)))
        );
        let off = Config::from_vars(vars(&[("DISCORD_TOKEN", "t"), ("JUDGE_USER_LIMIT", "0")]))?;
        assert_eq!(off.user_limit, None);
        for (k, v) in [
            ("JUDGE_USER_LIMIT", "-1"),
            ("JUDGE_USER_LIMIT", "many"),
            ("JUDGE_USER_WINDOW_SECS", "0"),
        ] {
            let r = Config::from_vars(vars(&[("DISCORD_TOKEN", "t"), (k, v)]));
            assert!(r.is_err_and(|e| e.to_string().contains(k)), "{k}={v}");
        }
        Ok(())
    }

    /// A private `/judge` is stored private and reads no channel history; a
    /// channel one reads only the channel's public calls.
    #[test]
    fn a_private_question_is_stored_private_and_reads_no_history() {
        let origin = |audience: Audience| Origin::Discord {
            asker: Asker::new(NonZeroU64::MIN, "urza"),
            visibility: audience.visibility(),
        };
        assert!(origin(Audience::Private).is_private());
        assert_eq!(origin(Audience::Private).history_scope(), None);
        assert!(!origin(Audience::Channel).is_private());
        assert_eq!(
            origin(Audience::Channel).history_scope(),
            Some(judge_core::HistoryScope::Public)
        );
    }

    /// While a major upgrade migrates only the commands that need no table
    /// answer, and `/judge`'s reply carries a Retry button for its asker.
    #[test]
    fn maintenance_answers_only_help_and_license_and_offers_a_retry() {
        let judge = Command::Judge {
            question: "q".into(),
            audience: Audience::Private,
        };
        assert!(!judge.answers_in_maintenance());
        assert!(Command::Help.answers_in_maintenance());
        assert!(Command::License.answers_in_maintenance());
        assert!(!Command::Forget.answers_in_maintenance());
        let retry = Retry {
            asker: NonZeroU64::MIN,
            audience: Audience::Private,
            digest: Digest::of("x"),
            locale: Locale::En,
        };
        assert_eq!(
            custom_ids(retry_row(retry)),
            vec![ButtonAction::Retry(retry)]
        );
    }

    /// The user's Discord locale first, then `JUDGE_LOCALE`, with the stub
    /// locale standing in for a second language.
    #[test]
    fn an_interaction_is_answered_in_its_users_language_then_the_instances() -> anyhow::Result<()> {
        assert_eq!(answer_locale("qps", Locale::En), Locale::Stub);
        assert_eq!(answer_locale("en-GB", Locale::Stub), Locale::En);
        assert_eq!(answer_locale("pt-BR", Locale::Stub), Locale::Stub);
        assert_eq!(answer_locale("pt-BR", Locale::En), Locale::En);
        let cfg = crate::config::instance_locale(vars(&[("JUDGE_LOCALE", "qps")]))?;
        assert_eq!(cfg, Locale::Stub);
        assert_eq!(
            catalog::messages(answer_locale("pt-BR", cfg)).busy,
            catalog::STUB.busy
        );
        Ok(())
    }

    #[test]
    fn only_an_explicit_true_makes_an_answer_private() {
        assert_eq!(Audience::from_option(None), Audience::Channel);
        assert_eq!(Audience::from_option(Some(false)), Audience::Channel);
        assert_eq!(Audience::from_option(Some(true)), Audience::Private);
    }

    #[test]
    fn config_requires_a_token_and_applies_defaults() {
        let err = Config::from_vars(vars(&[])).err().map(|e| e.to_string());
        assert!(
            err.as_ref().is_some_and(|m| m.contains("DISCORD_TOKEN")),
            "{err:?}"
        );
        let err = Config::from_vars(vars(&[("DISCORD_TOKEN", "   ")]))
            .err()
            .map(|e| e.to_string());
        assert!(
            err.is_some_and(|m| m.contains("DISCORD_TOKEN")),
            "blank counts as unset"
        );

        let cfg = Config::from_vars(vars(&[("DISCORD_TOKEN", "s3cret-bot-token")])).ok();
        let cfg = cfg.as_ref();
        assert_eq!(cfg.map(|c| c.token.expose()), Some("s3cret-bot-token"));
        assert!(
            cfg.is_some_and(|c| !format!("{c:?}").contains("s3cret")),
            "the token must not reach a Debug rendering of the config"
        );
        assert_eq!(cfg.and_then(|c| c.guild_id), None);
        assert_eq!(
            cfg.map(|c| c.judge_role.as_str()),
            Some(Config::DEFAULT_JUDGE_ROLE)
        );
        assert_eq!(
            cfg.map(|c| c.max_concurrent),
            Some(Config::DEFAULT_CONCURRENCY)
        );
        assert_eq!(cfg.map(|c| c.pick_ttl), Some(pick::DEFAULT_TTL));
    }

    #[test]
    fn config_parses_guild_role_and_concurrency() {
        let cfg = Config::from_vars(vars(&[
            ("DISCORD_TOKEN", "tok"),
            ("GUILD_ID", " 123456789 "),
            ("JUDGE_ROLE", "L2 Judge"),
            ("JUDGE_CONCURRENCY", "4"),
        ]))
        .ok();
        let cfg = cfg.as_ref();
        assert_eq!(
            cfg.and_then(|c| c.guild_id).map(GuildId::get),
            Some(123_456_789)
        );
        assert_eq!(cfg.map(|c| c.judge_role.as_str()), Some("L2 Judge"));
        assert_eq!(cfg.map(|c| c.max_concurrent), Some(4));
        for bad in [
            ("GUILD_ID", "0"),
            ("GUILD_ID", "abc"),
            ("JUDGE_CONCURRENCY", "0"),
            ("JUDGE_CONCURRENCY", "two"),
        ] {
            let r = Config::from_vars(vars(&[("DISCORD_TOKEN", "tok"), bad]));
            assert!(
                r.as_ref().is_err_and(|e| e.to_string().contains(bad.0)),
                "{bad:?}: {r:?}"
            );
        }
    }

    fn card(n: u128, name: &str) -> Card {
        Card {
            id: judge_core::CardId::new(uuid::Uuid::from_u128(n)),
            name: name.into(),
            layout: judge_core::Layout::Normal,
            faces: NonEmpty::new(judge_core::Face {
                name: name.into(),
                oracle_text: String::new(),
                mana_cost: String::new(),
                stats: None,
                color_indicator: judge_core::Colors::default(),
                type_line: String::new(),
            }),
            color_identity: None,
            release: judge_core::Release::Released,
        }
    }

    fn custom_ids(row: Row) -> Vec<ButtonAction> {
        let Row::Buttons(buttons) = row;
        serde_json::to_value(&buttons)
            .unwrap_or_default()
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b.get("custom_id").and_then(|s| s.as_str()))
            .filter_map(|s| ButtonAction::parse(s).ok())
            .collect()
    }

    #[test]
    fn rows_carry_typed_ids_and_at_most_five_picks() {
        let call = CallId::new(uuid::Uuid::from_u128(5));
        assert_eq!(
            custom_ids(rating_row(Locale::En, call, false)),
            [Score::Incorrect, Score::Correct].map(|score| ButtonAction::Rate { call, score })
        );
        // Where the answer can be replied to, Reply comes after the ratings.
        let with_reply = custom_ids(rating_row(Locale::En, call, true));
        assert_eq!(with_reply.len(), 3);
        assert_eq!(with_reply.last(), Some(&ButtonAction::Reply { call }));
        let seven = (1..=7).map(|i| card(i, &format!("Card {i}")));
        let candidates = NonEmpty::collect(seven).unwrap_or_else(|| NonEmpty::new(card(1, "x")));
        let base = Pick {
            asker: NonZeroU64::MIN,
            audience: Audience::Private,
            span: ByteSpan::new(3..7),
            digest: Digest::of("prompt"),
            card: candidates.first().id,
            locale: Locale::En,
        };
        let ids = custom_ids(pick_row(base, &candidates));
        assert_eq!(ids.len(), render::MAX_CHOICES);
        let picked: Vec<u128> = ids
            .iter()
            .filter_map(|a| match a {
                ButtonAction::Pick(p)
                    if Pick {
                        card: base.card,
                        ..*p
                    } == base =>
                {
                    Some(p.card.into_inner().as_u128())
                }
                _ => None,
            })
            .collect();
        assert_eq!(picked, [1, 2, 3, 4, 5]);
    }

    fn spans(query: &str) -> NonEmpty<Ambiguous> {
        NonEmpty::new(Ambiguous {
            query: query.into(),
            candidates: NonEmpty::from((card(1, "Dark Confidant"), vec![card(2, "Bob")])),
        })
    }

    #[test]
    fn a_pick_carries_the_span_the_click_pins() {
        let asker = UserId::new(NonZeroU64::new(42).unwrap_or(NonZeroU64::MIN));
        let question = "Does BOB die to bob?";
        let out = Outgoing::pick(
            Locale::En,
            asker,
            Audience::Channel,
            question,
            &spans("bob"),
        );
        let Ok(out) = out else {
            unreachable!("a short question fits");
        };
        let ids = custom_ids(
            out.components
                .into_iter()
                .next()
                .unwrap_or_else(|| Row::Buttons(vec![])),
        );
        let Some(ButtonAction::Pick(p)) = ids.first().copied() else {
            unreachable!("the first button is a pick");
        };
        assert_eq!((p.asker.get(), p.audience), (42, Audience::Channel));
        // Every button names the prompt it is on.
        assert_eq!(p.digest, Digest::of(&out.content));
        let prompt = PickPrompt::parse(Locale::En, &out.content);
        assert!(
            prompt
                .as_ref()
                .is_some_and(|q| q.lists("Dark Confidant") && q.lists("Bob"))
        );
        assert!(prompt.as_ref().is_some_and(|q| !q.lists("Bob's Burgers")));
        assert_eq!(prompt.as_ref().map(PickPrompt::question), Some(question));
        // The click, from the message and the button alone, pins as
        // `pin_card` would have on the question it was asked with.
        let pinned = prompt.and_then(|q| {
            question::pin_at(q.question(), p.span.map(ByteSpan::range), "Dark Confidant")
        });
        assert_eq!(
            pinned,
            Some(question::pin_card(question, "bob", "Dark Confidant"))
        );
        // A span the question does not contain travels as "append".
        let out = Outgoing::pick(
            Locale::En,
            asker,
            Audience::Private,
            question,
            &spans("urza"),
        );
        let ids = out.map_or_default(|o| {
            o.components
                .into_iter()
                .flat_map(custom_ids)
                .collect::<Vec<_>>()
        });
        assert!(
            matches!(ids.first(), Some(ButtonAction::Pick(p)) if p.span.is_none() && p.audience == Audience::Private),
            "{ids:?}"
        );
        // Too long for the message: no buttons, the caller lists the choices.
        let long = "q".repeat(render::CONTENT_LIMIT);
        assert_eq!(
            Outgoing::pick(Locale::En, asker, Audience::Channel, &long, &spans("q")).err(),
            Some(NoPick::TooLong)
        );
    }

    // ---- a native reply, end to end: gateway message in, channel message out ----

    use async_trait::async_trait;
    use judge_core::{
        Category, CategoryGuess, Citation, Confidence, Context, CrVersion, Extraction, Extractor,
        Quote, RejectedAttempt, Resolver, Retriever, RuleChunk, Source, Synthesizer, Tally,
        Unvalidated,
    };
    use serde_json::{Value, json};
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_partial_json, header, method, path},
    };

    const RULE: &str =
        "Damage dealt by a source with lifelink causes its controller to gain that much life.";

    /// The pipeline with no model: every question is about lifelink, and
    /// the answer cites the lifelink rule. One that asks a price is out of
    /// scope, as the extractor would file it, and one that says "Bolt"
    /// names a card that could be either of two.
    struct Lifelink;
    #[async_trait]
    impl Extractor for Lifelink {
        async fn extract(
            &self,
            q: &Question,
            _p: &Preceding,
            _t: &Tally,
        ) -> Result<Extraction, JudgeError> {
            Ok(Extraction {
                card_spans: if q.text.contains("Bolt") {
                    vec!["Bolt".into()]
                } else {
                    vec![]
                },
                concepts: vec!["lifelink".into()],
                primary: CategoryGuess {
                    category: Category::KeywordAbilities,
                    confidence: Confidence::High,
                },
                secondary: vec![],
                source: if q.text.contains("price") {
                    Source::OutOfScope
                } else {
                    Source::Cr
                },
            })
        }
    }
    #[async_trait]
    impl Resolver for Lifelink {
        async fn resolve(&self, span: &str) -> Result<Resolution, JudgeError> {
            if span == "Bolt" {
                return Ok(Resolution::Ambiguous {
                    query: span.to_owned(),
                    candidates: NonEmpty::from((
                        card(1, "Lightning Bolt"),
                        vec![card(2, "Bolt Bend")],
                    )),
                    via: judge_core::MatchedVia::Fuzzy,
                });
            }
            Ok(Resolution::NotFound {
                query: span.to_owned(),
            })
        }
    }
    fn lifelink_rule() -> Result<RuleChunk, JudgeError> {
        Ok(RuleChunk {
            id: RuleId::try_new("702.15b".to_owned()).map_err(anyhow::Error::from)?,
            parent_id: None,
            subsection: RuleId::try_new("702".to_owned()).map_err(anyhow::Error::from)?,
            heading: "Lifelink".into(),
            body: RULE.into(),
            examples: vec![],
            cr_version: CrVersion::try_new("20260819".to_owned()).map_err(anyhow::Error::from)?,
        })
    }
    #[async_trait]
    impl Retriever for Lifelink {
        async fn retrieve(
            &self,
            _q: &Question,
            _c: &[Card],
            _e: &Extraction,
            _t: &Tally,
        ) -> Result<Context, JudgeError> {
            Ok(Context {
                rules: vec![lifelink_rule()?],
                ..Context::default()
            })
        }
        async fn lookup_rules(&self, _ids: &[RuleId]) -> Result<Vec<RuleChunk>, JudgeError> {
            Ok(vec![lifelink_rule()?])
        }
    }
    #[async_trait]
    impl Synthesizer for Lifelink {
        async fn answer(
            &self,
            _q: &Question,
            _ctx: &mut Context,
            _r: Option<&RejectedAttempt>,
            _t: &Tally,
        ) -> Result<Verdict<Unvalidated>, JudgeError> {
            Ok(Verdict::new(
                "No. Two instances of lifelink are redundant, whoever says otherwise.".into(),
                Confidence::High,
                vec![Citation::Rule {
                    id: RuleId::try_new("702.15b".to_owned()).map_err(anyhow::Error::from)?,
                    quote: Quote::try_new("gain that much life").map_err(anyhow::Error::from)?,
                }],
                Category::KeywordAbilities,
            ))
        }
    }

    /// The role's state over `pool`, replying in conversations of `depth`
    /// calls, as the bot whose user id is 42.
    fn replying(pool: &sqlx::PgPool, depth: &str) -> anyhow::Result<Arc<Data>> {
        replying_while(pool, depth, Availability::open())
    }

    /// [`replying`], open or closed for an upgrade.
    fn replying_while(
        pool: &sqlx::PgPool,
        depth: &str,
        availability: Availability,
    ) -> anyhow::Result<Arc<Data>> {
        hearing(pool, depth, availability, Mentions::On)
    }

    /// [`replying_while`], with `DISCORD_MENTIONS` as `mentions`.
    fn hearing(
        pool: &sqlx::PgPool,
        depth: &str,
        availability: Availability,
        mentions: Mentions,
    ) -> anyhow::Result<Arc<Data>> {
        heard_by(pool, depth, availability, mentions).map(Arc::new)
    }

    /// [`hearing`], before it is shared: a test may still change it.
    fn heard_by(
        pool: &sqlx::PgPool,
        depth: &str,
        availability: Availability,
        mentions: Mentions,
    ) -> anyhow::Result<Data> {
        let stub = Arc::new(Lifelink);
        let me = OnceLock::new();
        let _ = me.set(UserId::new(NonZeroU64::MIN.saturating_add(41)));
        Ok(Data {
            deps: Deps {
                extractor: stub.clone(),
                resolver: stub.clone(),
                retriever: stub.clone(),
                synthesizer: stub,
            },
            store: Arc::new(crate::db::PgCallStore::new(pool.clone())),
            pick_ttl: pick::DEFAULT_TTL,
            permits: Semaphore::new(2),
            judge_role: "Judge".into(),
            history_len: 5,
            symbols: Arc::new(SharedSymbols::default()),
            offer: SourceOffer::upstream(judge_core::Commit::Unknown),
            operator: judge_core::Operator::new(
                judge_core::DiscordUsername::try_new("somejudge").ok(),
                None,
            )
            .for_discord()?,
            cooldowns: None,
            library: PgLibrary::new(pool.clone()),
            registered: AtomicBool::new(false),
            availability,
            locale: Locale::En,
            feed: Feed::default(),
            public_feedback: false,
            reply_depth: ReplyDepth::parse(Some(depth)).map_err(|e| anyhow::anyhow!(e.0))?,
            mentions: mentions.answered(),
            unanswerable: Mutex::default(),
            standing: Kept::default(),
            channels: Kept::default(),
            me,
            reads_all_text: AtomicBool::new(false),
            notices: Cooldowns::new(NOTICE_LIMIT),
        })
    }

    /// User 7's message `id` in channel 300, replying to the bot's message
    /// `to`, whose rating buttons name `rated` when it has any.
    fn reply_message(id: u64, to: u64, content: &str, rated: Option<CallId>) -> Value {
        let buttons = rated.map_or_else(
            || json!([]),
            |call| {
                json!([{ "type": 1, "components": [
                    { "type": 2, "style": 3, "custom_id": format!("rate:{call}:3") },
                ]}])
            },
        );
        json!({
            "id": id.to_string(),
            "channel_id": "300",
            "guild_id": "400",
            "type": 19,
            "content": content,
            "author": { "id": "7", "username": "urza" },
            "mentions": [{ "id": "42", "username": "judgebot", "bot": true }],
            "referenced_message": {
                "id": to.to_string(),
                "author": { "id": "42", "username": "judgebot", "bot": true },
                "components": buttons,
            },
        })
    }

    /// What the test server was sent to `POST /channels/300/messages`.
    async fn posted(server: &MockServer) -> Vec<Value> {
        posted_in(server, 300).await
    }

    /// What the test server was sent to post in `channel`.
    async fn posted_in(server: &MockServer, channel: u64) -> Vec<Value> {
        let to = format!("/channels/{channel}/messages");
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path() == to)
            .filter_map(|r| serde_json::from_slice(&r.body).ok())
            .collect()
    }

    /// How many requests the test server got for `route`, any method.
    async fn asked(server: &MockServer, route: &str) -> usize {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path() == route)
            .count()
    }

    /// The five permissions an answer to a message needs.
    const ALL_FIVE: u64 = 274_877_991_936;
    const EMBED_LINKS: u64 = 1 << 14;
    const READ_MESSAGE_HISTORY: u64 = 1 << 16;
    const SEND_MESSAGES: u64 = 1 << 11;
    const SEND_IN_THREADS: u64 = 1 << 38;

    /// Have `server` say what the bot's permissions in server 400 are read
    /// from: everyone there holds `everyone`, and the bot (user 42) has no
    /// role of its own.
    async fn server_400(server: &MockServer, everyone: u64) {
        Mock::given(method("GET"))
            .and(path("/guilds/400/roles"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "id": "400", "name": "@everyone", "permissions": everyone.to_string() },
            ])))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/guilds/400/members/42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "roles": [] })))
            .mount(server)
            .await;
    }

    /// Have `server` describe `channel`: its `kind`, the channel it is in
    /// when it is a thread, and what it denies everyone.
    async fn channel_denying(
        server: &MockServer,
        channel: u64,
        kind: u8,
        parent: Option<u64>,
        denied: u64,
    ) {
        let overwrites = if kind == 11 {
            json!([])
        } else {
            json!([{ "id": "400", "type": 0, "allow": "0", "deny": denied.to_string() }])
        };
        Mock::given(method("GET"))
            .and(path(format!("/channels/{channel}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": channel.to_string(),
                "type": kind,
                "parent_id": parent.map(|p| p.to_string()),
                "permission_overwrites": overwrites,
            })))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/channels/{channel}/typing")))
            .respond_with(ResponseTemplate::new(204))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/channels/{channel}/messages")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "700" })))
            .mount(server)
            .await;
    }

    /// [`mention_message`], sent in `channel`.
    fn mention_in(channel: u64, id: u64, content: &str) -> Value {
        let mut message = mention_message(id, content);
        if let Some(at) = message.pointer_mut("/channel_id") {
            *at = json!(channel.to_string());
        }
        message
    }

    /// User 7's message `id` in channel 300, which is no reply and has the
    /// bot in its mentions, as Discord sends one whose text names the bot.
    fn mention_message(id: u64, content: &str) -> Value {
        json!({
            "id": id.to_string(),
            "channel_id": "300",
            "guild_id": "400",
            "type": 0,
            "content": content,
            "author": { "id": "7", "username": "urza" },
            "mentions": [{ "id": "42", "username": "judgebot", "bot": true }],
        })
    }

    /// A test server that shows typing and gives each message the bot
    /// posts in channel 300 the next id, from 500.
    async fn channel_300() -> anyhow::Result<(MockServer, Arc<Rest>)> {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/channels/300/typing"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        for n in 500u64..510 {
            Mock::given(method("POST"))
                .and(path("/channels/300/messages"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({ "id": n.to_string() })),
                )
                .up_to_n_times(1)
                .mount(&server)
                .await;
        }
        let rest = Arc::new(Rest::at(
            &server.uri(),
            &ApiKey::from("bot-secret".to_owned()),
        )?);
        Ok((server, rest))
    }

    /// A message that names the bot is a question like `/judge`'s: stored
    /// as a first question, answered under the message with nothing
    /// restated, rated, and replied to like any answer.
    #[sqlx::test(migrations = "./migrations")]
    async fn a_question_asked_by_mention_is_answered_under_it_and_rated(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let (server, rest) = channel_300().await?;
        let data = hearing(&pool, "3", Availability::open(), Mentions::On)?;
        data.on_message(&rest, mention_message(200, "<@42> does lifelink stack?"))
            .await;
        let sent = posted(&server).await;
        let [first] = sent.as_slice() else {
            anyhow::bail!("one message posted, got {sent:?}");
        };
        assert_eq!(
            first.get("content").and_then(Value::as_str),
            Some("No. Two instances of lifelink are redundant, whoever says otherwise."),
            "the question is not restated: Discord shows the message it is under"
        );
        assert_eq!(
            first.pointer("/message_reference/message_id"),
            Some(&json!("200"))
        );
        assert_eq!(first.pointer("/allowed_mentions/parse"), Some(&json!([])));
        let stored: (
            uuid::Uuid,
            i16,
            Option<uuid::Uuid>,
            String,
            String,
            String,
            bool,
        ) = sqlx::query_as(
            "SELECT id, depth, reply_to, question, interface, asker_name, private FROM calls",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            (stored.1, stored.2, stored.3.as_str(), stored.4.as_str()),
            (1, None, "does lifelink stack?", "discord")
        );
        assert_eq!((stored.5.as_str(), stored.6), ("urza", false));
        // A first question is rated: its buttons name the stored call.
        // With replies on, Reply follows the ratings.
        let buttons = first.pointer("/components/0/components");
        let ids: Vec<&str> = buttons
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|b| b.get("custom_id").and_then(Value::as_str))
            .collect();
        let (rates, last) = ids.split_at(ids.len().saturating_sub(1));
        assert!(
            rates.len() == 2
                && rates
                    .iter()
                    .all(|id| id.starts_with(&format!("rate:{}:", stored.0)))
                && last == [format!("reply:{}", stored.0)],
            "{ids:?}"
        );
        let footer = first
            .pointer("/embeds/0/footer/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            footer.starts_with("Confidence: High") && !footer.contains(catalog::EN.reply_note),
            "{footer}"
        );
        assert!(
            first
                .pointer("/embeds/0/description")
                .and_then(Value::as_str)
                .is_some_and(|d| d.contains("702.15b")),
            "{first}"
        );

        // Answered once: a second connection of the bot hears it too.
        data.on_message(&rest, mention_message(200, "<@42> does lifelink stack?"))
            .await;
        assert_eq!(posted(&server).await.len(), 1);

        // The bot's message (500) was recorded as showing the call, so a
        // reply to it is a reply, whether or not it names the bot.
        data.on_message(&rest, reply_message(201, 500, "<@42> are you sure?", None))
            .await;
        let sent = posted(&server).await;
        assert_eq!(sent.len(), 2);
        assert_eq!(
            sent.last()
                .and_then(|m| m.pointer("/components/0/components/0/label")),
            Some(&json!("Reply")),
            "a reply is not rated: Reply is its one button"
        );
        let depths: Vec<i16> = sqlx::query_scalar("SELECT depth FROM calls ORDER BY depth")
            .fetch_all(&pool)
            .await?;
        assert_eq!(depths, [1, 2]);

        // A message that names the bot and says nothing is told how to ask,
        // with no typing shown first.
        let typed = asked(&server, "/channels/300/typing").await;
        data.on_message(&rest, mention_message(202, " <@42> "))
            .await;
        assert_eq!(asked(&server, "/channels/300/typing").await, typed);
        let sent = posted(&server).await;
        assert_eq!(
            sent.last()
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str),
            Some(catalog::EN.mention_empty)
        );
        // Naming the bot in a reply to someone else's message asks a
        // question; so does naming it in a reply to a message of the bot's
        // that shows no call.
        let mut aside = reply_message(203, 150, "<@42> does lifelink stack?", None);
        if let Some(author) = aside.pointer_mut("/referenced_message/author/id") {
            *author = json!("8");
        }
        data.on_message(&rest, aside).await;
        data.on_message(&rest, reply_message(204, 151, "<@42> does it stack?", None))
            .await;
        let depths: Vec<i16> = sqlx::query_scalar("SELECT depth FROM calls ORDER BY depth")
            .fetch_all(&pool)
            .await?;
        assert_eq!(depths, [1, 1, 1, 2]);
        // A message that does not name it is none of its business.
        data.on_message(&rest, mention_message(205, "does lifelink stack?"))
            .await;
        assert_eq!(posted(&server).await.len(), 5);
        Ok(())
    }

    /// `DISCORD_MENTIONS` decides whether any message is answered, and
    /// `JUDGE_REPLY_DEPTH` whether a reply to an answer is one of them: off,
    /// neither a question by mention nor a reply sent as a message is, and
    /// no message is asked of Discord; on without replies, a question is
    /// answered and a reply is not.
    #[sqlx::test(migrations = "./migrations")]
    async fn messages_are_answered_only_where_the_setting_is_on(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let root = stored_answer(&pool).await?;
        let (server, rest) = channel_300().await?;
        // The custom ids on a posted message, by kind.
        let kinds = |m: &Value| -> Vec<String> {
            m.pointer("/components/0/components")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|b| b.get("custom_id").and_then(Value::as_str))
                .filter_map(|id| id.split(':').next().map(str::to_owned))
                .collect()
        };
        // Messages off, replies on: the Reply button is the way to reply.
        let silent = hearing(&pool, "3", Availability::open(), Mentions::Off)?;
        assert!(!silent.hears_messages());
        silent
            .on_message(&rest, mention_message(200, "<@42> does lifelink stack?"))
            .await;
        silent
            .on_message(&rest, reply_message(201, 100, "really?", Some(root)))
            .await;
        assert_eq!(posted(&server).await.len(), 0);
        assert_eq!(counts(&pool).await?, (1, 0), "nothing stored or claimed");

        // Messages on, replies on.
        let both = hearing(&pool, "3", Availability::open(), Mentions::On)?;
        both.on_message(&rest, reply_message(201, 100, "really?", Some(root)))
            .await;
        assert_eq!(posted(&server).await.len(), 1);
        // A reply that also names the bot is still a reply: not rated, and
        // stored under the call it replies to.
        both.on_message(
            &rest,
            reply_message(207, 100, "<@42> are you sure?", Some(root)),
        )
        .await;
        let sent = posted(&server).await;
        assert_eq!(sent.len(), 2);
        assert!(
            sent.iter().all(|m| kinds(m) == ["reply"]),
            "a reply's answer is not rated, and can be replied to: {sent:?}"
        );
        let stored: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM calls WHERE depth = 2 AND reply_to IS NOT NULL",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(stored, 2);

        // Messages on, replies off.
        let mentions = hearing(&pool, "1", Availability::open(), Mentions::On)?;
        assert!(mentions.hears_messages() && both.hears_messages());
        // A reply to an answer is not answered, as with replies off...
        mentions
            .on_message(&rest, reply_message(202, 100, "really?", Some(root)))
            .await;
        assert_eq!(posted(&server).await.len(), 2);
        // ...unless it names the bot: then it is a new question.
        mentions
            .on_message(
                &rest,
                reply_message(203, 100, "<@42> does it stack?", Some(root)),
            )
            .await;
        mentions
            .on_message(&rest, mention_message(204, "<@42> does lifelink stack?"))
            .await;
        let sent = posted(&server).await;
        assert_eq!(sent.len(), 4);
        assert!(
            sent.iter().skip(2).all(|m| kinds(m) == ["rate", "rate"]),
            "both are first questions, rated, with no Reply button: {sent:?}"
        );
        let new: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM calls WHERE depth = 1 AND reply_to IS NULL AND asker_name = 'urza'",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(new, 2);
        // Neither on: nothing is heard, and no connection is asked for.
        let neither = hearing(&pool, "1", Availability::open(), Mentions::Off)?;
        assert!(!neither.hears_messages());
        neither
            .on_message(&rest, mention_message(206, "<@42> does lifelink stack?"))
            .await;
        assert_eq!(posted(&server).await.len(), 4);
        Ok(())
    }

    /// What the test server was sent to `route`, as JSON.
    async fn sent_to(server: &MockServer, route: &str) -> Vec<Value> {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path() == route)
            .filter_map(|r| serde_json::from_slice(&r.body).ok())
            .collect()
    }

    /// A test server that takes interaction `11`'s responses and
    /// follow-ups (application 22, token `t`), each follow-up getting the
    /// next message id from 600.
    async fn interaction_11() -> anyhow::Result<(MockServer, Arc<Rest>)> {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/interactions/11/t/callback"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        for n in 600u64..605 {
            Mock::given(method("POST"))
                .and(path("/webhooks/22/t"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({ "id": n.to_string() })),
                )
                .up_to_n_times(1)
                .mount(&server)
                .await;
        }
        let rest = test_rest(&server)?;
        Ok((server, rest))
    }

    /// What a member who may read and write in a channel holds there: View
    /// Channels, Send Messages, Read Message History.
    const MEMBER: &str = "68608";

    /// A click by user 7 (`urza`) on the button `custom_id` of the bot's
    /// message 100 in channel 300.
    fn click(custom_id: &str) -> anyhow::Result<Interaction> {
        click_by(custom_id, MEMBER)
    }

    /// [`click`], by a member who holds `permissions` in the channel.
    fn click_by(custom_id: &str, permissions: &str) -> anyhow::Result<Interaction> {
        Ok(Interaction::from_value(json!({
            "id": "11", "application_id": "22", "type": 3, "token": "t", "guild_id": "400",
            "channel_id": "300", "locale": "en-US",
            "member": {
                "user": { "id": "7", "username": "urza" }, "roles": [],
                "permissions": permissions,
            },
            "data": { "custom_id": custom_id, "component_type": 2 },
            "message": { "id": "100", "content": "an answer", "flags": 0 },
        }))?)
    }

    /// The reply form for `call`, submitted by user 7 with `text`.
    fn reply_form_submitted(call: CallId, text: &str) -> anyhow::Result<Interaction> {
        reply_form_by(call, text, MEMBER)
    }

    /// [`reply_form_submitted`], by a member who holds `permissions` in the
    /// channel.
    fn reply_form_by(call: CallId, text: &str, permissions: &str) -> anyhow::Result<Interaction> {
        Ok(Interaction::from_value(json!({
            "id": "11", "application_id": "22", "type": 5, "token": "t", "guild_id": "400",
            "channel_id": "300", "locale": "en-US",
            "member": {
                "user": { "id": "7", "username": "urza" }, "roles": [],
                "permissions": permissions,
            },
            "data": {
                "custom_id": Form::reply_id(call),
                "components": [{
                    "type": 18,
                    "component": { "type": 4, "custom_id": "reply", "value": text },
                }],
            },
        }))?)
    }

    /// A submitted rating form for `form`, its comment field holding `text`.
    fn rating_form_submitted(form: FormId, text: &str) -> anyhow::Result<Interaction> {
        rating_form_with(
            &form.to_custom_id(),
            &json!([{
                "type": 18,
                "component": { "type": 4, "custom_id": feedback::COMMENT_FIELD, "value": text },
            }]),
        )
    }

    /// A submitted form with the id `custom_id`, holding `components`.
    fn rating_form_with(custom_id: &str, components: &Value) -> anyhow::Result<Interaction> {
        Ok(Interaction::from_value(json!({
            "id": "11", "application_id": "22", "type": 5, "token": "t", "guild_id": "400",
            "channel_id": "300", "locale": "en-US",
            "member": {
                "user": { "id": "7", "username": "urza" }, "roles": [], "permissions": MEMBER,
            },
            "data": { "custom_id": custom_id, "components": components },
        }))?)
    }

    /// Rating through the buttons, end to end (D50). Correct is recorded on
    /// the click and offers a comment; the comment form changes the comment
    /// alone; an answer's old Partially correct button rates Incorrect, and
    /// asks first when there is a rating; and nothing left on screen from
    /// before a change (a comment button, an open form) can undo it:
    /// neither bring the Correct back, nor replace a rating unasked.
    #[sqlx::test(migrations = "./migrations")]
    async fn a_rating_is_never_changed_by_what_was_left_on_screen(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let root = stored_answer(&pool).await?;
        let (server, rest) = interaction_11().await?;
        // More follow-ups than `interaction_11` answers.
        Mock::given(method("POST"))
            .and(path("/webhooks/22/t"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "699" })))
            .mount(&server)
            .await;
        let data = hearing(&pool, "1", Availability::open(), Mentions::Off)?;
        let ack = Ack::none();
        let on_record = || {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (i16, Option<String>)>(
                    "SELECT score, comment FROM ratings WHERE user_id = '7'",
                )
                .fetch_optional(&pool)
                .await
            }
        };
        let last = |sent: Vec<Value>| sent.last().cloned().unwrap_or_default();
        let content = |v: &Value| {
            v.get("content")
                .or_else(|| v.pointer("/data/content"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let form_id = |score, replace| FormId {
            call: root,
            score,
            replace,
        };

        // Correct: recorded on the click, with Add a comment under it.
        data.dispatch(&rest, &click(&format!("rate:{root}:3"))?, &ack)
            .await;
        let confirmed = last(sent_to(&server, "/webhooks/22/t").await);
        assert_eq!(content(&confirmed), "Recorded your rating: Correct.");
        assert_eq!(
            confirmed.pointer("/components/0/components/0/custom_id"),
            Some(&json!(format!("rate-comment:{root}")))
        );
        assert_eq!(on_record().await?, Some((3, None)));

        // Add a comment opens the Correct form, empty; sending it writes
        // the comment and leaves the rating.
        data.dispatch(&rest, &click(&format!("rate-comment:{root}"))?, &ack)
            .await;
        let form = last(sent_to(&server, "/interactions/11/t/callback").await);
        assert_eq!(form.get("type"), Some(&json!(9)), "a form: {form}");
        assert_eq!(
            form.pointer("/data/custom_id"),
            Some(&json!(format!("rate-form:{root}:3")))
        );
        assert_eq!(form.pointer("/data/components/0/component/value"), None);
        let correct = form_id(Score::Correct, false);
        data.dispatch(
            &rest,
            &rating_form_submitted(correct, " also 702.15b ")?,
            &ack,
        )
        .await;
        let saved = content(&last(sent_to(&server, "/webhooks/22/t").await));
        assert!(saved.starts_with("Saved your comment."), "{saved}");
        assert_eq!(
            on_record().await?,
            Some((3, Some("also 702.15b".to_owned())))
        );
        // Opened again, the form holds the comment, and the button on a
        // second Correct click says Edit.
        data.dispatch(&rest, &click(&format!("rate-comment:{root}"))?, &ack)
            .await;
        let form = last(sent_to(&server, "/interactions/11/t/callback").await);
        assert_eq!(
            form.pointer("/data/components/0/component/value"),
            Some(&json!("also 702.15b"))
        );
        // Opened on a comment, the form may change it (`:r`). The one that
        // opened empty may not: sent again (it was left open elsewhere), it
        // does not write over the comment made since.
        assert_eq!(
            form.pointer("/data/custom_id"),
            Some(&json!(format!("rate-form:{root}:3:r")))
        );
        data.dispatch(
            &rest,
            &rating_form_submitted(correct, "typed into the old form")?,
            &ack,
        )
        .await;
        assert_eq!(
            on_record().await?,
            Some((3, Some("also 702.15b".to_owned()))),
            "not written over"
        );
        let editing = form_id(Score::Correct, true);
        for words in ["also 702.15c", "also 702.15b"] {
            data.dispatch(&rest, &rating_form_submitted(editing, words)?, &ack)
                .await;
            assert_eq!(on_record().await?, Some((3, Some(words.to_owned()))));
        }
        data.dispatch(&rest, &click(&format!("rate:{root}:3"))?, &ack)
            .await;
        let already = last(sent_to(&server, "/interactions/11/t/callback").await);
        assert!(content(&already).contains("Nothing changed"), "{already}");
        assert_eq!(
            already.pointer("/data/components/0/components/0/label"),
            Some(&json!("Edit your comment"))
        );

        // A Replace prompt left over from when the rating was something
        // else ("replace it with Correct?") changes nothing now that Correct
        // is on record: it cannot write a bare Correct over the comment.
        data.dispatch(&rest, &click(&format!("rate-replace:{root}:3"))?, &ack)
            .await;
        let stale = last(sent_to(&server, "/interactions/11/t/callback").await);
        assert_eq!(stale.get("type"), Some(&json!(7)), "in place: {stale}");
        assert!(content(&stale).contains("Nothing changed"), "{stale}");
        assert_eq!(
            on_record().await?,
            Some((3, Some("also 702.15b".to_owned())))
        );

        // The Partially correct button of an answer posted before 3.0 is
        // an Incorrect: with a rating on record it asks, naming the comment.
        data.dispatch(&rest, &click(&format!("rate:{root}:2"))?, &ack)
            .await;
        let prompt = last(sent_to(&server, "/interactions/11/t/callback").await);
        assert_eq!(
            content(&prompt),
            "You already rated this answer **Correct**, with a comment. Replace both with \
             **Incorrect**?"
        );
        assert_eq!(
            prompt.pointer("/data/components/0/components/0/custom_id"),
            Some(&json!(format!("rate-replace:{root}:1")))
        );
        assert_eq!(
            on_record().await?,
            Some((3, Some("also 702.15b".to_owned())))
        );
        // Replace opens the Incorrect form, which may then write over it.
        data.dispatch(&rest, &click(&format!("rate-replace:{root}:1"))?, &ack)
            .await;
        let form = last(sent_to(&server, "/interactions/11/t/callback").await);
        assert_eq!(
            form.pointer("/data/custom_id"),
            Some(&json!(format!("rate-form:{root}:1:r")))
        );
        data.dispatch(
            &rest,
            &rating_form_submitted(form_id(Score::Incorrect, true), "it does stack")?,
            &ack,
        )
        .await;
        let incorrect = Some((1, Some("it does stack".to_owned())));
        assert_eq!(on_record().await?, incorrect);

        // What is still on screen from before cannot undo that. The old
        // Add a comment button opens no form: it says what is on record.
        let forms_before = sent_to(&server, "/interactions/11/t/callback")
            .await
            .iter()
            .filter(|r| r.get("type") == Some(&json!(9)))
            .count();
        data.dispatch(&rest, &click(&format!("rate-comment:{root}"))?, &ack)
            .await;
        let said = last(sent_to(&server, "/interactions/11/t/callback").await);
        assert_eq!(
            content(&said),
            "Nothing changed. Your rating on record: **Incorrect**, with your comment."
        );
        let forms_after = sent_to(&server, "/interactions/11/t/callback")
            .await
            .iter()
            .filter(|r| r.get("type") == Some(&json!(9)))
            .count();
        assert_eq!(
            forms_after, forms_before,
            "no form for a rating that is not Correct"
        );
        // A Correct form left open, sent now: refused, with or without text.
        for text in ["bring it back", ""] {
            data.dispatch(&rest, &rating_form_submitted(correct, text)?, &ack)
                .await;
            let said = content(&last(sent_to(&server, "/webhooks/22/t").await));
            assert!(
                said.contains("on record: **Incorrect**"),
                "{text:?}: {said}"
            );
            assert_eq!(on_record().await?, incorrect, "{text:?}");
        }
        // An Incorrect form opened as a first rating (before any rating
        // was there) does not replace the one made since.
        data.dispatch(
            &rest,
            &rating_form_submitted(form_id(Score::Incorrect, false), "from another device")?,
            &ack,
        )
        .await;
        let said = content(&last(sent_to(&server, "/webhooks/22/t").await));
        assert!(said.contains("Nothing changed"), "{said}");
        assert_eq!(on_record().await?, incorrect);
        // A form a 2.x process opened has the same id and other fields:
        // refused whole, never recorded as an Incorrect with nothing said.
        let older = json!([
            { "type": 18, "component": { "type": 3, "custom_id": "category", "values": ["other"] } },
            { "type": 18, "component": { "type": 4, "custom_id": "wrong", "value": "typed in 2.x" } },
        ]);
        data.dispatch(
            &rest,
            &rating_form_with(&format!("rate-form:{root}:1"), &older)?,
            &ack,
        )
        .await;
        let said = content(&last(sent_to(&server, "/interactions/11/t/callback").await));
        assert!(said.contains("no longer works"), "{said}");
        assert_eq!(on_record().await?, incorrect);
        Ok(())
    }

    /// The Reply button under an answer opens a form, and the reply it
    /// sends is judged as a reply to that answer's call and answered
    /// through the interaction, the reply restated above it. No message is
    /// read and nothing is asked of the channel, so it works where the bot
    /// answers no message (`DISCORD_MENTIONS=false`) and where it holds no
    /// permission.
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reply_through_the_button_needs_no_message(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let root = stored_answer(&pool).await?;
        let (server, rest) = interaction_11().await?;
        let data = hearing(&pool, "3", Availability::open(), Mentions::Off)?;
        let ack = Ack::none();

        data.dispatch(&rest, &click(&format!("reply:{root}"))?, &ack)
            .await;
        let opened = sent_to(&server, "/interactions/11/t/callback").await;
        let [form] = opened.as_slice() else {
            anyhow::bail!("one response, got {opened:?}");
        };
        assert_eq!(form.get("type"), Some(&json!(9)), "a form: {form}");
        assert_eq!(
            form.pointer("/data/custom_id"),
            Some(&json!(format!("reply-form:{root}")))
        );
        assert_eq!(
            form.pointer("/data/components/0/component/max_length"),
            Some(&json!(QUESTION_MAX_CHARS))
        );

        data.dispatch(
            &rest,
            &reply_form_submitted(root, "  my friend says it does ")?,
            &ack,
        )
        .await;
        let responses = sent_to(&server, "/interactions/11/t/callback").await;
        assert_eq!(
            responses.last(),
            Some(&json!({ "type": 5, "data": { "flags": 0 } })),
            "acknowledged for the channel to see"
        );
        let answers = sent_to(&server, "/webhooks/22/t").await;
        let [answer] = answers.as_slice() else {
            anyhow::bail!("one follow-up, got {answers:?}");
        };
        assert_eq!(
            answer.get("content").and_then(Value::as_str),
            Some(
                "<@7> replied: my friend says it does\n\nNo. Two instances of lifelink are \
                 redundant, whoever says otherwise."
            )
        );
        assert_eq!(answer.pointer("/allowed_mentions/parse"), Some(&json!([])));
        let footer = answer
            .pointer("/embeds/0/footer/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(footer.ends_with(catalog::EN.reply_note), "{footer}");
        let stored: (
            uuid::Uuid,
            Option<uuid::Uuid>,
            i16,
            String,
            Option<String>,
            String,
            bool,
        ) = sqlx::query_as(
            "SELECT id, reply_to, depth, thread_id, asker_id, question, private FROM calls \
                 WHERE reply_to IS NOT NULL",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            (stored.1, stored.2, stored.3.as_str(), stored.4.as_deref()),
            (Some(root.into_inner()), 2, "300", Some("7"))
        );
        assert_eq!(
            (stored.5.as_str(), stored.6),
            ("my friend says it does", false)
        );
        // Not rated, and it can be replied to in turn: Reply is its one
        // button, naming the reply's own call.
        assert_eq!(
            answer.pointer("/components/0/components"),
            Some(&json!([{
                "type": 2, "style": 1, "label": "Reply",
                "custom_id": format!("reply:{}", stored.0),
            }]))
        );
        // The follow-up is recorded as showing that call, for a reply sent
        // as a message where those are answered.
        assert_eq!(
            replies::call_shown(&pool, 600).await?,
            Some(CallId::new(stored.0))
        );
        // Nothing was asked of the channel or the server.
        let elsewhere = server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| {
                let p = r.url.path();
                p.starts_with("/channels/") || p.starts_with("/guilds/")
            })
            .count();
        assert_eq!(elsewhere, 0);
        assert_eq!(counts(&pool).await?, (2, 0), "no message was claimed");

        // The reply's answer is replied to in turn, and that answer is the
        // last the conversation may hold: no Reply button under it.
        let second = CallId::new(stored.0);
        data.dispatch(&rest, &reply_form_submitted(second, "are you sure?")?, &ack)
            .await;
        let answers = sent_to(&server, "/webhooks/22/t").await;
        assert_eq!(answers.len(), 2);
        assert_eq!(
            answers.last().and_then(|a| a.get("components")),
            Some(&json!([])),
            "{answers:?}"
        );
        let depth: i16 = sqlx::query_scalar("SELECT max(depth) FROM calls")
            .fetch_one(&pool)
            .await?;
        assert_eq!(depth, 3);
        Ok(())
    }

    /// Where interaction 11's initial responses go.
    const CALLBACK: &str = "/interactions/11/t/callback";

    /// Dispatch `interaction` to `data` and read the one initial response
    /// it sent: its text, its type, and its flags.
    async fn response_to(
        data: &Data,
        rest: &Rest,
        server: &MockServer,
        interaction: &Interaction,
    ) -> anyhow::Result<(String, Option<u64>, Option<u64>)> {
        let before = sent_to(server, CALLBACK).await.len();
        data.dispatch(rest, interaction, &Ack::none()).await;
        let sent = sent_to(server, CALLBACK).await;
        anyhow::ensure!(
            sent.len() == before + 1,
            "one response, got {}",
            sent.len().saturating_sub(before)
        );
        let response = sent.last().ok_or_else(|| anyhow::anyhow!("a response"))?;
        Ok((
            response
                .pointer("/data/content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            response.get("type").and_then(Value::as_u64),
            response.pointer("/data/flags").and_then(Value::as_u64),
        ))
    }

    /// What a reply through the button is refused for costs nothing and is
    /// said to the replier alone: nothing is acknowledged for the channel,
    /// run or stored.
    #[sqlx::test(migrations = "./migrations")]
    async fn a_refused_reply_through_the_button_is_told_privately(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        // View Channels and Read Message History, without Send Messages.
        const VIEW_ONLY: &str = "66560";
        let root = stored_answer(&pool).await?;
        let (server, rest) = interaction_11().await?;
        let private = |text: &str| (text.to_owned(), Some(4), Some(wire::EPHEMERAL));
        let reply_button = format!("reply:{root}");

        // Replies off: an old button says so, and no form opens.
        let off = hearing(&pool, "1", Availability::open(), Mentions::On)?;
        for interaction in [
            click(&reply_button)?,
            reply_form_submitted(root, "really?")?,
        ] {
            assert_eq!(
                response_to(&off, &rest, &server, &interaction).await?,
                private(catalog::EN.replies_off)
            );
        }

        let mut data = heard_by(&pool, "2", Availability::open(), Mentions::Off)?;
        data.cooldowns = Some(Cooldowns::new(UserLimit {
            max: NonZeroU32::MIN,
            window: Duration::from_mins(10),
        }));
        // A member who may not send messages in the channel: the answer
        // would post their text there. Nor one whose permissions Discord
        // did not send. In a thread, sending in threads is what is read.
        for interaction in [
            click_by(&reply_button, VIEW_ONLY)?,
            reply_form_by(root, "really?", VIEW_ONLY)?,
            click_by(&reply_button, "many")?,
            reply_form_by(root, "really?", "many")?,
        ] {
            assert_eq!(
                response_to(&data, &rest, &server, &interaction).await?,
                private(catalog::EN.reply_no_send)
            );
        }
        let mut in_thread = click(&reply_button)?;
        if let Interaction::Component(c) = &mut in_thread {
            c.base.place = Place::Thread;
        }
        assert_eq!(
            response_to(&data, &rest, &server, &in_thread).await?,
            private(catalog::EN.reply_no_send)
        );
        // An administrator may, whatever else is set: the form opens.
        let (_, kind, _) =
            response_to(&data, &rest, &server, &click_by(&reply_button, "8")?).await?;
        assert_eq!(kind, Some(9));
        // An answer that is gone, and one only its asker saw: said before
        // anything is written.
        let gone = CallId::new(uuid::Uuid::from_u128(404));
        let hidden: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO calls (thread_id, interface, question, answer, category, source, cr_version, \
             citations, private) VALUES ('300', 'discord', 'a private one', 'No.', \
             'keyword_abilities', 'cr', '20260819', '[]', true) RETURNING id",
        )
        .fetch_one(&pool)
        .await?;
        for call in [gone, CallId::new(hidden)] {
            assert_eq!(
                response_to(&data, &rest, &server, &click(&format!("reply:{call}"))?).await?,
                private(catalog::EN.reply_not_found)
            );
            assert_eq!(
                response_to(
                    &data,
                    &rest,
                    &server,
                    &reply_form_submitted(call, "really?")?
                )
                .await?,
                private(catalog::EN.reply_not_found)
            );
        }
        // No text, and too much of it.
        assert_eq!(
            response_to(&data, &rest, &server, &reply_form_submitted(root, "   ")?).await?,
            private(catalog::EN.reply_empty)
        );
        let long = "a".repeat(usize::from(QUESTION_MAX_CHARS) + 1);
        assert_eq!(
            response_to(&data, &rest, &server, &reply_form_submitted(root, &long)?).await?,
            private(&(catalog::EN.reply_too_long)(usize::from(
                QUESTION_MAX_CHARS
            )))
        );
        // A form this bot does not open.
        let mut unknown = reply_form_submitted(root, "really?")?;
        if let Interaction::Modal(f) = &mut unknown {
            f.data.custom_id = "reply-form:nonsense".to_owned();
        }
        assert_eq!(
            response_to(&data, &rest, &server, &unknown).await?,
            private(catalog::EN.unknown_button)
        );
        assert_eq!(asked(&server, "/webhooks/22/t").await, 0);
        assert_eq!(counts(&pool).await?, (2, 0), "nothing was run or stored");

        // A reply counts against the member's allowance, like a question:
        // the first is answered, the next is told to wait, privately, and
        // given back so it need not be written again.
        let (_, kind, flags) = response_to(
            &data,
            &rest,
            &server,
            &reply_form_submitted(root, "really?")?,
        )
        .await?;
        assert_eq!((kind, flags), (Some(5), Some(0)), "acknowledged publicly");
        assert_eq!(asked(&server, "/webhooks/22/t").await, 1);
        let (waiting, kind, flags) = response_to(
            &data,
            &rest,
            &server,
            &reply_form_submitted(root, "really, though?")?,
        )
        .await?;
        assert!(
            waiting.contains("this bot's limit per person")
                && waiting.ends_with("Your reply, to send again:\n>>> really, though?"),
            "{waiting}"
        );
        assert_eq!((kind, flags), (Some(4), Some(wire::EPHEMERAL)));
        assert_eq!(asked(&server, "/webhooks/22/t").await, 1);
        // The conversation is full at two: the button on the reply's answer
        // was never sent, and one from before the setting changed is told.
        let reply: uuid::Uuid = sqlx::query_scalar("SELECT id FROM calls WHERE depth = 2")
            .fetch_one(&pool)
            .await?;
        assert_eq!(
            response_to(&data, &rest, &server, &click(&format!("reply:{reply}"))?).await?,
            private(&(catalog::EN.reply_too_deep)(2))
        );
        // Closed for an upgrade: neither the button nor the form is taken.
        let closed = hearing(&pool, "3", Availability::upgrading(), Mentions::Off)?;
        for interaction in [
            click(&reply_button)?,
            reply_form_submitted(root, "really?")?,
        ] {
            assert_eq!(
                response_to(&closed, &rest, &server, &interaction).await?,
                private(catalog::EN.maintenance)
            );
        }
        assert_eq!(counts(&pool).await?, (3, 0));
        Ok(())
    }

    /// A reply's answer that cannot be posted is not left as "thinking…":
    /// the run was paid for, so the channel is told to reply again.
    #[sqlx::test(migrations = "./migrations")]
    async fn an_answer_to_a_reply_that_cannot_be_posted_is_said_so(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let root = stored_answer(&pool).await?;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(CALLBACK))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        // The answer is refused; what is sent after it goes through.
        Mock::given(method("POST"))
            .and(path("/webhooks/22/t"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({ "message": "no" })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/webhooks/22/t"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "600" })))
            .mount(&server)
            .await;
        let rest = test_rest(&server)?;
        let data = hearing(&pool, "3", Availability::open(), Mentions::Off)?;
        data.dispatch(&rest, &reply_form_submitted(root, "really?")?, &Ack::none())
            .await;
        let sent = sent_to(&server, "/webhooks/22/t").await;
        let [answer, said] = sent.as_slice() else {
            anyhow::bail!("the answer, then the note: {sent:?}");
        };
        assert!(
            answer
                .get("content")
                .and_then(Value::as_str)
                .is_some_and(|c| c.starts_with("<@7> replied: really?")),
            "{answer}"
        );
        assert_eq!(
            said.get("content").and_then(Value::as_str),
            Some(catalog::EN.reply_unsent)
        );
        // The reply was run and stored; the note is not recorded as showing it.
        assert_eq!(counts(&pool).await?, (2, 0));
        assert_eq!(replies::call_shown(&pool, 600).await?, None);
        Ok(())
    }

    /// Only an answer the channel sees can be replied to: with replies on,
    /// a public answer's buttons end with Reply and a private one's do not.
    #[sqlx::test(migrations = "./migrations")]
    async fn only_a_public_answer_has_the_reply_button(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let data = hearing(&pool, "3", Availability::open(), Mentions::Off)?;
        let from = judged_in(300, 0, "274877991936")?;
        let q = Question {
            thread_id: "300".into(),
            text: "does lifelink stack?".into(),
        };
        let kinds = |out: Outgoing| -> Vec<String> {
            out.components
                .into_iter()
                .flat_map(custom_ids)
                .map(|id| match id {
                    ButtonAction::Rate { .. } => "rate".to_owned(),
                    ButtonAction::Reply { .. } => "reply".to_owned(),
                    other => format!("{other:?}"),
                })
                .collect()
        };
        let public = data.answer(Locale::En, &q, &from, Audience::Channel).await;
        assert_eq!(kinds(public), ["rate", "rate", "reply"]);
        let private = data.answer(Locale::En, &q, &from, Audience::Private).await;
        assert_eq!(kinds(private), ["rate", "rate"]);
        Ok(())
    }

    /// A reply to the bot's answer is judged as a reply to that answer's
    /// call and answered under the replier's message; a reply to that answer
    /// is found by the record of what the bot posted; each is answered once.
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reply_to_an_answer_is_answered_as_a_reply_to_its_call(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/channels/300/typing"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        // Each message the bot posts gets the next id, from 500.
        for (n, reply_to) in [(500u64, "200"), (501, "201"), (502, "202"), (503, "203")] {
            Mock::given(method("POST"))
                .and(path("/channels/300/messages"))
                .and(header("authorization", "Bot bot-secret"))
                .and(body_partial_json(
                    json!({ "message_reference": { "message_id": reply_to } }),
                ))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({ "id": n.to_string() })),
                )
                .mount(&server)
                .await;
        }
        let rest = Arc::new(Rest::at(
            &server.uri(),
            &ApiKey::from("bot-secret".to_owned()),
        )?);
        let data = replying(&pool, "3")?;
        // The answer replied to: asked on Discord before replies were on, so
        // nothing recorded which message shows it.
        let root: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO calls (thread_id, interface, asker_id, asker_name, question, answer, category, \
             source, cr_version, citations) VALUES ('300', 'discord', '9', 'mishra', 'does lifelink stack?', \
             'No.', 'keyword_abilities', 'cr', '20260819', $1) RETURNING id",
        )
        .bind(json!([{ "kind": "rule", "id": "702.15b", "quote": RULE }]))
        .fetch_one(&pool)
        .await?;
        let root = CallId::new(root);

        // Its rating buttons name the call.
        data.on_message(
            &rest,
            reply_message(200, 100, "my friend says it does", Some(root)),
        )
        .await;
        let sent = posted(&server).await;
        let [first] = sent.as_slice() else {
            anyhow::bail!("one message posted, got {sent:?}");
        };
        assert_eq!(
            first.get("content").and_then(Value::as_str),
            Some("No. Two instances of lifelink are redundant, whoever says otherwise.")
        );
        assert_eq!(
            first.pointer("/message_reference/message_id"),
            Some(&json!("200"))
        );
        assert_eq!(first.pointer("/allowed_mentions/parse"), Some(&json!([])));
        let buttons: Vec<&str> = first
            .pointer("/components/0/components")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|b| b.get("custom_id").and_then(Value::as_str))
            .collect();
        let footer = first
            .pointer("/embeds/0/footer/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(footer.ends_with(catalog::EN.reply_note), "{footer}");
        assert_eq!(
            first.pointer("/embeds/0/description"),
            Some(&json!(catalog::EN.reply_no_citations)),
            "the rule was already cited: {first}"
        );
        let stored: (
            uuid::Uuid,
            Option<uuid::Uuid>,
            i16,
            String,
            Option<String>,
            String,
            bool,
        ) = sqlx::query_as(
            "SELECT id, reply_to, depth, thread_id, asker_id, question, private FROM calls \
                 WHERE reply_to IS NOT NULL",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            buttons,
            [format!("reply:{}", stored.0)],
            "a reply has no rating buttons, and Reply while the conversation may go on"
        );
        assert_eq!(
            (stored.1, stored.2, stored.3.as_str(), stored.4.as_deref()),
            (Some(root.into_inner()), 2, "300", Some("7")),
            "a reply to another user's question, stored as the replier's"
        );
        assert_eq!(
            (stored.5.as_str(), stored.6),
            ("my friend says it does", false)
        );
        // The message the bot posted shows the reply's call.
        assert_eq!(
            replies::call_shown(&pool, 500).await?,
            Some(CallId::new(stored.0))
        );

        // The same message again (the other side of a deploy): not answered twice.
        data.on_message(
            &rest,
            reply_message(200, 100, "my friend says it does", Some(root)),
        )
        .await;
        assert_eq!(posted(&server).await.len(), 1);

        // A reply to the reply's answer: no buttons to read, found by the record.
        data.on_message(&rest, reply_message(201, 500, "<@42> are you sure?", None))
            .await;
        let sent = posted(&server).await;
        assert_eq!(sent.len(), 2);
        assert_eq!(
            sent.last().and_then(|m| m.get("components")),
            Some(&json!([])),
            "the last answer a conversation may hold has no Reply button"
        );
        let (depth, question): (i16, String) =
            sqlx::query_as("SELECT depth, question FROM calls ORDER BY depth DESC LIMIT 1")
                .fetch_one(&pool)
                .await?;
        assert_eq!((depth, question.as_str()), (3, "are you sure?"));

        // The conversation is full at three: said, and nothing run.
        data.on_message(&rest, reply_message(202, 501, "really?", None))
            .await;
        let sent = posted(&server).await;
        assert_eq!(
            sent.last()
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str),
            Some((catalog::EN.reply_too_deep)(3).as_str())
        );
        // A reply whose text Discord withheld is told how to be read.
        data.on_message(&rest, reply_message(203, 100, "", Some(root)))
            .await;
        let sent = posted(&server).await;
        assert_eq!(
            sent.last()
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str),
            Some(catalog::EN.reply_unread)
        );
        assert_eq!(sent.len(), 4);
        let (calls,): (i64,) = sqlx::query_as("SELECT count(*) FROM calls")
            .fetch_one(&pool)
            .await?;
        assert_eq!(calls, 3, "the refused replies stored nothing");

        // Not replies to an answer: a message that shows no call, a reply to
        // someone else, an ordinary message. Nothing is posted or claimed.
        data.on_message(
            &rest,
            reply_message(204, 999, "what about this card?", None),
        )
        .await;
        let mut other = reply_message(205, 100, "hello", Some(root));
        if let Some(author) = other.pointer_mut("/referenced_message/author/id") {
            *author = json!("8");
        }
        data.on_message(&rest, other).await;
        let mut plain = reply_message(206, 100, "hello", Some(root));
        if let Some(kind) = plain.pointer_mut("/type") {
            *kind = json!(0);
        }
        data.on_message(&rest, plain).await;
        assert_eq!(posted(&server).await.len(), 4);
        let (claims,): (i64,) = sqlx::query_as("SELECT count(*) FROM reply_claims")
            .fetch_one(&pool)
            .await?;
        assert_eq!(claims, 4);
        Ok(())
    }

    /// A stored answer to reply to, with the rating buttons' call.
    async fn stored_answer(pool: &sqlx::PgPool) -> anyhow::Result<CallId> {
        let id: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO calls (thread_id, interface, question, answer, category, source, cr_version, \
             citations) VALUES ('300', 'discord', 'does lifelink stack?', 'No.', 'keyword_abilities', \
             'cr', '20260819', $1) RETURNING id",
        )
        .bind(json!([{ "kind": "rule", "id": "702.15b", "quote": RULE }]))
        .fetch_one(pool)
        .await?;
        Ok(CallId::new(id))
    }

    fn test_rest(server: &MockServer) -> anyhow::Result<Arc<Rest>> {
        Ok(Arc::new(Rest::at(
            &server.uri(),
            &ApiKey::from("bot-secret".to_owned()),
        )?))
    }

    /// Stored calls, and reply messages claimed.
    async fn counts(pool: &sqlx::PgPool) -> anyhow::Result<(i64, i64)> {
        let (calls,): (i64,) = sqlx::query_as("SELECT count(*) FROM calls")
            .fetch_one(pool)
            .await?;
        let (claims,): (i64,) = sqlx::query_as("SELECT count(*) FROM reply_claims")
            .fetch_one(pool)
            .await?;
        Ok((calls, claims))
    }

    /// A `/judge` by user 7 in channel `channel` of a server, where the
    /// bot holds `permissions`. A thread (kind 11) is in channel 40.
    fn judged_in(channel: u64, kind: u8, permissions: &str) -> anyhow::Result<Base> {
        let v = json!({
            "id": "11", "application_id": "22", "type": 2, "token": "t", "guild_id": "400",
            "channel_id": channel.to_string(),
            "channel": { "id": channel.to_string(), "type": kind, "parent_id": "40" },
            "app_permissions": permissions,
            "member": { "user": { "id": "7", "username": "urza" }, "roles": [] },
            "data": { "name": "judge" },
        });
        match Interaction::from_value(v)? {
            Interaction::Command(c) => Ok(c.base),
            _ => anyhow::bail!("a command"),
        }
    }

    /// A slash command works where the bot cannot see the channel, and a
    /// reply to its answer there would never reach the bot. The answer says
    /// so, from the permissions the command came with, and the operator is
    /// told once per channel.
    #[sqlx::test(migrations = "./migrations")]
    async fn an_answer_says_where_a_reply_to_it_would_get_no_answer(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        const ALL: &str = "274877991936";
        let q = |text: &str| Question {
            thread_id: "300".into(),
            text: text.into(),
        };
        let footer = |out: &Outgoing| {
            out.embed
                .as_ref()
                .and_then(|e| e.footer.as_ref())
                .map_or_default(|f| f.text.clone())
        };
        let note = catalog::EN.replies_not_here;
        let data = replying(&pool, "3")?;
        // Whether the channel `from` came from is still to be logged.
        let unlogged = |data: &Data, from: &Base| {
            let hears = data.hears_at(from);
            match (hears.unanswered(), from.thread_parent.or(from.channel_id)) {
                (Some((_, lacking)), Some(channel)) => {
                    data.warn_unanswerable(from.guild_id, channel, lacking, "command")
                }
                _ => false,
            }
        };
        // How many channels have been logged.
        let logged = |data: &Data| data.unanswerable.lock().map_or(0, |seen| seen.len());

        // A private answer is shown to its asker alone: nothing to reply
        // to, nothing said, nothing logged.
        let unseen = judged_in(300, 0, "0")?;
        let out = data
            .answer(Locale::En, &q("stack?"), &unseen, Audience::Private)
            .await;
        assert!(!footer(&out).contains(note), "{}", footer(&out));
        // Nor is what a run came to in place of an answer.
        let out = data
            .answer(
                Locale::En,
                &q("what is its price?"),
                &unseen,
                Audience::Channel,
            )
            .await;
        assert!(
            out.content.ends_with(catalog::EN.out_of_scope) && out.embed.is_none(),
            "{}",
            out.content
        );
        assert_eq!(logged(&data), 0, "neither is an answer anyone can reply to");
        // No permissions of its own: the bot cannot see the channel. The
        // first answer there says so and is the one logged.
        let out = data
            .answer(Locale::En, &q("stack?"), &unseen, Audience::Channel)
            .await;
        let text = footer(&out);
        assert!(
            text.starts_with("Confidence: High") && text.ends_with(&format!("\n{note}")),
            "{text}"
        );
        assert!(!out.components.is_empty(), "still rated");
        assert_eq!(logged(&data), 1, "logged by that answer");
        assert!(!unlogged(&data, &unseen), "and once");
        // Another channel is logged for itself, once.
        let other = judged_in(301, 0, "0")?;
        assert!(unlogged(&data, &other));
        assert!(!unlogged(&data, &other));

        // Where the bot can answer, nothing is said or logged: a channel,
        // and a thread, where sending in threads is the permission read.
        for from in [judged_in(302, 0, ALL)?, judged_in(303, 11, "274877989888")?] {
            let out = data
                .answer(Locale::En, &q("stack?"), &from, Audience::Channel)
                .await;
            assert!(!footer(&out).contains(note), "{}", footer(&out));
            assert!(!unlogged(&data, &from));
        }
        assert_eq!(logged(&data), 2);
        // A thread without it is said, and logged as the channel it is in:
        // a second thread of that channel is not logged again.
        let thread = judged_in(304, 11, "84992")?;
        assert_eq!(
            data.hears_at(&thread).unanswered().map(|(_, l)| l.head),
            Some(permissions::Needed::SendMessagesInThreads)
        );
        assert!(unlogged(&data, &thread));
        assert!(!unlogged(&data, &judged_in(305, 11, "84992")?));

        // An answer needs all five: where the bot can see and send but has
        // no Embed Links or Read Message History, a reply gets no answer
        // either, and the answer says so.
        let lesser = judged_in(306, 0, "3072")?;
        let out = data
            .answer(Locale::En, &q("stack?"), &lesser, Audience::Channel)
            .await;
        assert!(
            footer(&out).ends_with(&format!("\n{note}")),
            "{}",
            footer(&out)
        );
        assert_eq!(logged(&data), 4, "logged by that answer");
        assert!(!unlogged(&data, &lesser));
        // A channel is logged once, for itself or for a thread of its own.
        assert!(!unlogged(&data, &judged_in(40, 0, "3072")?));

        // An instance that answers mentions alone: nobody replies to an
        // answer there, so the answer says nothing, and the operator is
        // still told of the channel.
        let mentions = hearing(&pool, "1", Availability::open(), Mentions::On)?;
        let out = mentions
            .answer(Locale::En, &q("stack?"), &unseen, Audience::Channel)
            .await;
        assert!(!footer(&out).contains(note), "{}", footer(&out));
        assert_eq!(logged(&mentions), 1);

        // No message answered: the channel is nobody's concern, and the
        // Reply button works there as anywhere.
        let off = hearing(&pool, "3", Availability::open(), Mentions::Off)?;
        let out = off
            .answer(Locale::En, &q("stack?"), &unseen, Audience::Channel)
            .await;
        assert!(!footer(&out).contains(note), "{}", footer(&out));
        assert_eq!(off.hears_at(&unseen), Hears::Off);
        assert_eq!(logged(&off), 0);
        Ok(())
    }

    /// A message carries no permissions, so the bot works out its own in
    /// the channel before it answers. Lacking any of the five, nothing is
    /// run: the member is told in the channel, where the bot may send
    /// there, and the operator once.
    #[sqlx::test(migrations = "./migrations")]
    async fn a_message_is_not_answered_without_every_permission(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let root = stored_answer(&pool).await?;
        let logged = |data: &Data| {
            data.unanswerable
                .lock()
                .map_or_default(|seen| seen.iter().map(|c| c.get()).collect::<Vec<_>>())
        };
        let text = |m: &Value| {
            m.get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };

        // No Embed Links: the answer would lose its citations.
        let server = MockServer::start().await;
        server_400(&server, ALL_FIVE).await;
        channel_denying(&server, 300, 0, None, EMBED_LINKS).await;
        let rest = test_rest(&server)?;
        let mut data = heard_by(&pool, "3", Availability::open(), Mentions::On)?;
        data.cooldowns = Some(Cooldowns::new(UserLimit {
            max: NonZeroU32::MIN,
            window: Duration::from_mins(10),
        }));
        data.on_message(&rest, mention_message(200, "<@42> does lifelink stack?"))
            .await;
        let sent = posted(&server).await;
        let [first] = sent.as_slice() else {
            anyhow::bail!("one message posted, got {sent:?}");
        };
        assert_eq!(
            text(first),
            "I can't answer a message in this channel. I'm missing these permissions here: Embed \
             Links. A server admin can grant them. `/judge` and the **Reply** button under an \
             answer do not need them."
        );
        assert_eq!(
            first.pointer("/message_reference/message_id"),
            Some(&json!("200")),
            "under the message it is about"
        );
        assert_eq!(first.get("embeds"), Some(&json!([])));
        assert_eq!(logged(&data), [300]);
        // A reply to an answer is told the same. Nothing is asked of
        // Discord again within the minute.
        data.on_message(&rest, reply_message(201, 100, "really?", Some(root)))
            .await;
        assert_eq!(posted(&server).await.len(), 2);
        assert_eq!(asked(&server, "/channels/300").await, 1);
        assert_eq!(asked(&server, "/guilds/400/roles").await, 1);
        assert_eq!(asked(&server, "/guilds/400/members/42").await, 1);
        // A member is told a few times a minute, and no more.
        for id in [202, 203, 204] {
            data.on_message(&rest, mention_message(id, "<@42> does lifelink stack?"))
                .await;
        }
        assert_eq!(posted(&server).await.len(), 3);
        // Nothing was run, typed or stored, each message was claimed, and
        // the member's one question is still theirs to ask.
        assert_eq!(asked(&server, "/channels/300/typing").await, 0);
        assert_eq!(counts(&pool).await?, (1, 5));
        assert_eq!(logged(&data), [300], "logged once");
        assert!(
            data.cooldowns
                .as_ref()
                .is_some_and(|c| c.take(7, Instant::now()).is_ok()),
            "a refused message is not counted"
        );
        // Another channel of the server costs one request: its own.
        channel_denying(&server, 302, 0, None, EMBED_LINKS).await;
        let mut elsewhere = mention_in(302, 205, "<@42> does lifelink stack?");
        if let Some(author) = elsewhere.pointer_mut("/author/id") {
            *author = json!("8");
        }
        data.on_message(&rest, elsewhere).await;
        assert_eq!(posted_in(&server, 302).await.len(), 1);
        assert_eq!(asked(&server, "/channels/302").await, 1);
        assert_eq!(asked(&server, "/guilds/400/roles").await, 1);
        assert_eq!(asked(&server, "/guilds/400/members/42").await, 1);
        assert_eq!(logged(&data).len(), 2);

        // No Read Message History: the bot cannot post under the message,
        // so it names the member, without a ping. The same for a reply.
        let server = MockServer::start().await;
        server_400(&server, ALL_FIVE).await;
        channel_denying(&server, 300, 0, None, READ_MESSAGE_HISTORY).await;
        let rest = test_rest(&server)?;
        let data = hearing(&pool, "3", Availability::open(), Mentions::On)?;
        data.on_message(&rest, mention_message(210, "<@42> does lifelink stack?"))
            .await;
        data.on_message(&rest, reply_message(211, 100, "really?", Some(root)))
            .await;
        let sent = posted(&server).await;
        assert_eq!(sent.len(), 2, "{sent:?}");
        for notice in &sent {
            assert_eq!(
                text(notice),
                "<@7> I can't answer a message in this channel. I'm missing these permissions \
                 here: Read Message History. A server admin can grant them. `/judge` and the \
                 **Reply** button under an answer do not need them."
            );
            assert_eq!(notice.get("message_reference"), None);
            assert_eq!(notice.pointer("/allowed_mentions/parse"), Some(&json!([])));
        }

        // No Send Messages: nothing can be said there. The operator is told.
        let server = MockServer::start().await;
        server_400(&server, ALL_FIVE).await;
        channel_denying(&server, 300, 0, None, SEND_MESSAGES).await;
        let rest = test_rest(&server)?;
        let data = hearing(&pool, "3", Availability::open(), Mentions::On)?;
        data.on_message(&rest, mention_message(220, "<@42> does lifelink stack?"))
            .await;
        assert_eq!(posted(&server).await.len(), 0);
        assert_eq!(asked(&server, "/channels/300/typing").await, 0);
        assert_eq!(logged(&data), [300]);

        // A thread takes the permissions of the channel it is in, and is
        // logged as that channel. A second thread of it asks Discord for
        // itself alone.
        let server = MockServer::start().await;
        server_400(&server, ALL_FIVE).await;
        channel_denying(&server, 300, 0, None, EMBED_LINKS).await;
        channel_denying(&server, 301, 11, Some(300), 0).await;
        channel_denying(&server, 303, 11, Some(300), 0).await;
        let rest = test_rest(&server)?;
        let data = hearing(&pool, "3", Availability::open(), Mentions::On)?;
        data.on_message(&rest, mention_in(301, 230, "<@42> does lifelink stack?"))
            .await;
        let sent = posted_in(&server, 301).await;
        assert!(
            sent.first()
                .is_some_and(|m| text(m).contains("Embed Links"))
                && sent.len() == 1,
            "{sent:?}"
        );
        assert_eq!(logged(&data), [300]);
        data.on_message(&rest, mention_in(303, 231, "<@42> does lifelink stack?"))
            .await;
        assert_eq!(posted_in(&server, 303).await.len(), 1);
        assert_eq!(asked(&server, "/channels/300").await, 1);
        assert_eq!(asked(&server, "/channels/303").await, 1);
        assert_eq!(asked(&server, "/guilds/400/roles").await, 1);
        // In a thread, sending is its own permission: with Send Messages
        // and not Send Messages in Threads, nothing can be said in one.
        let server = MockServer::start().await;
        server_400(&server, ALL_FIVE & !SEND_IN_THREADS).await;
        channel_denying(&server, 300, 0, None, 0).await;
        channel_denying(&server, 301, 11, Some(300), 0).await;
        let rest = test_rest(&server)?;
        let data = hearing(&pool, "3", Availability::open(), Mentions::On)?;
        data.on_message(&rest, mention_in(301, 235, "<@42> does lifelink stack?"))
            .await;
        assert_eq!(posted_in(&server, 301).await.len(), 0);
        assert_eq!(logged(&data), [300]);

        // With all five the message is answered: everyone has none in the
        // server, a role the bot holds grants four, and the channel allows
        // the bot itself the fifth.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/guilds/400/roles"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "id": "400", "name": "@everyone", "permissions": "0" },
                { "id": "900", "name": "judgebot",
                  "permissions": (ALL_FIVE & !EMBED_LINKS).to_string() },
                { "id": "901", "name": "Judge", "permissions": "0" },
            ])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/guilds/400/members/42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "user": { "id": "42", "username": "judgebot", "bot": true },
                "roles": ["900"],
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/channels/300"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "300", "type": 0, "parent_id": null,
                "permission_overwrites": [
                    { "id": "42", "type": 1, "allow": EMBED_LINKS.to_string(), "deny": "0" },
                ],
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/channels/300/typing"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/channels/300/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "700" })))
            .mount(&server)
            .await;
        let rest = test_rest(&server)?;
        let data = hearing(&pool, "3", Availability::open(), Mentions::On)?;
        data.on_message(&rest, mention_message(240, "<@42> does lifelink stack?"))
            .await;
        let sent = posted(&server).await;
        assert!(
            sent.first()
                .is_some_and(|m| text(m).starts_with("No. Two instances of lifelink")),
            "{sent:?}"
        );
        assert_eq!(logged(&data), [0u64; 0]);
        // Answered on what was read, not for want of reading it.
        let now = Instant::now();
        let channel = wire::ChannelId::new(NonZeroU64::MIN.saturating_add(299));
        let guild = GuildId::new(NonZeroU64::MIN.saturating_add(399));
        assert_eq!(
            data.channels
                .get(&channel, now)
                .map(|c| c.permission_overwrites.len()),
            Some(1)
        );
        assert_eq!(
            data.standing.get(&guild, now).map(|s| s.held),
            Some(vec![900])
        );
        // Past the minute Discord is asked again.
        let later = now + PERMISSIONS_FOR;
        assert!(data.channels.get(&channel, later).is_none());
        assert!(data.standing.get(&guild, later).is_none());
        Ok(())
    }

    /// A question asked by mention counts against its asker's allowance,
    /// as `/judge` does.
    #[sqlx::test(migrations = "./migrations")]
    async fn a_question_by_mention_counts_against_the_askers_allowance(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let (server, rest) = channel_300().await?;
        let mut data = heard_by(&pool, "1", Availability::open(), Mentions::On)?;
        let limit = UserLimit {
            max: NonZeroU32::MIN,
            window: Duration::from_mins(10),
        };
        data.cooldowns = Some(Cooldowns::new(limit));
        data.on_message(&rest, mention_message(200, "<@42> does lifelink stack?"))
            .await;
        data.on_message(&rest, mention_message(201, "<@42> and deathtouch?"))
            .await;
        let sent = posted(&server).await;
        let [answer, refused] = sent.as_slice() else {
            anyhow::bail!("two messages posted, got {sent:?}");
        };
        assert!(answer.pointer("/embeds/0").is_some(), "{answer}");
        assert!(
            refused
                .get("content")
                .and_then(Value::as_str)
                .is_some_and(|c| c.starts_with(
                    "You've asked 1 questions in the last 10 minutes, which is this bot's limit \
                     per person. Try again in "
                )),
            "{refused}"
        );
        assert_eq!(refused.get("embeds"), Some(&json!([])));
        assert_eq!(counts(&pool).await?.0, 1, "the second was not judged");
        // What costs nothing to refuse is not counted: user 9's mention
        // with no text leaves their one question to ask.
        let by_9 = |id: u64, content: &str| {
            let mut message = mention_message(id, content);
            if let Some(author) = message.pointer_mut("/author/id") {
                *author = json!("9");
            }
            message
        };
        data.on_message(&rest, by_9(210, "<@42>")).await;
        data.on_message(&rest, by_9(211, "<@42> does lifelink stack?"))
            .await;
        assert_eq!(counts(&pool).await?.0, 2);
        // Another member's question is their own.
        let mut other = mention_message(202, "<@42> does lifelink stack?");
        if let Some(author) = other.pointer_mut("/author/id") {
            *author = json!("8");
        }
        data.on_message(&rest, other).await;
        assert_eq!(counts(&pool).await?.0, 3);
        Ok(())
    }

    /// A card that could be one of several is asked about with buttons, as
    /// for `/judge`: the prompt restates the question, since a click reads
    /// it back from the bot's message, and names the asker, the audience
    /// and its own text in each button.
    #[sqlx::test(migrations = "./migrations")]
    async fn a_question_by_mention_with_an_unclear_card_gets_pick_buttons(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let (server, rest) = channel_300().await?;
        let data = hearing(&pool, "1", Availability::open(), Mentions::On)?;
        data.on_message(
            &rest,
            mention_message(200, "<@42> does Bolt have lifelink?"),
        )
        .await;
        let sent = posted(&server).await;
        let [prompt] = sent.as_slice() else {
            anyhow::bail!("one message posted, got {sent:?}");
        };
        let content = prompt
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            content.starts_with("<@7> asked: does Bolt have lifelink?\n\n"),
            "{content}"
        );
        assert_eq!(
            prompt.pointer("/message_reference/message_id"),
            Some(&json!("200"))
        );
        let read = PickPrompt::parse(Locale::En, content);
        assert_eq!(
            read.as_ref().map(PickPrompt::question),
            Some("does Bolt have lifelink?")
        );
        assert!(
            read.is_some_and(|p| p.lists("Lightning Bolt") && p.lists("Bolt Bend")),
            "{content}"
        );
        let picks: Vec<Pick> = prompt
            .pointer("/components/0/components")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|b| b.get("custom_id").and_then(Value::as_str))
            .filter_map(|id| match ButtonAction::parse(id) {
                Ok(ButtonAction::Pick(p)) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(picks.len(), 2, "{prompt}");
        for p in &picks {
            assert_eq!((p.asker.get(), p.audience), (7, Audience::Channel));
            assert_eq!(p.digest, Digest::of(content));
        }
        assert_eq!(counts(&pool).await?.0, 0, "nothing is stored until a pick");
        Ok(())
    }

    /// Where a reply cannot be answered nothing is run: a process closed for
    /// an upgrade leaves it untouched (another may be open), and a channel
    /// the bot cannot send in costs no model call.
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reply_is_left_alone_where_it_cannot_be_answered(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let root = stored_answer(&pool).await?;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/channels/300/typing"))
            .respond_with(
                ResponseTemplate::new(403)
                    .set_body_json(json!({ "message": "Missing Permissions", "code": 50013 })),
            )
            .mount(&server)
            .await;
        let rest = test_rest(&server)?;
        let message = || reply_message(200, 100, "are you sure?", Some(root));

        let closed = replying_while(&pool, "3", Availability::upgrading())?;
        closed.on_message(&rest, message()).await;
        assert!(
            server
                .received_requests()
                .await
                .unwrap_or_default()
                .is_empty()
        );
        assert_eq!(counts(&pool).await?.1, 0, "left for an open process");

        let open = replying(&pool, "3")?;
        open.on_message(&rest, message()).await;
        assert!(posted(&server).await.is_empty());
        assert_eq!(counts(&pool).await?.0, 1, "nothing was judged or stored");
        // The channel is logged once, however many messages come from it.
        let logged = || open.unanswerable.lock().map_or(0, |seen| seen.len());
        assert_eq!(logged(), 1);
        open.on_message(&rest, reply_message(201, 100, "really?", Some(root)))
            .await;
        assert_eq!(logged(), 1);
        assert_eq!(asked(&server, "/channels/300/typing").await, 2);
        // A reply that gets a note whatever it says shows no typing.
        open.on_message(&rest, reply_message(202, 100, "", Some(root)))
            .await;
        assert_eq!(asked(&server, "/channels/300/typing").await, 2);
        Ok(())
    }

    /// Replying needs a permission sending does not: refused as a reply, the
    /// answer is posted on its own. The nonce is the replier's message, so a
    /// second send cannot make a second message.
    #[sqlx::test(migrations = "./migrations")]
    async fn an_answer_refused_as_a_reply_is_posted_on_its_own(
        pool: sqlx::PgPool,
    ) -> anyhow::Result<()> {
        let root = stored_answer(&pool).await?;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/channels/300/typing"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/channels/300/messages"))
            .and(body_partial_json(
                json!({ "message_reference": { "message_id": "200" } }),
            ))
            .respond_with(ResponseTemplate::new(403).set_body_json(
                json!({ "message": "Cannot reply without permission to read message history", "code": 160_002 }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/channels/300/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "500" })))
            .mount(&server)
            .await;
        let data = replying(&pool, "3")?;
        data.on_message(
            &test_rest(&server)?,
            reply_message(200, 100, "are you sure?", Some(root)),
        )
        .await;
        let sent = posted(&server).await;
        let [first, second] = sent.as_slice() else {
            anyhow::bail!("two sends, got {sent:?}");
        };
        assert!(first.get("message_reference").is_some());
        assert_eq!(second.get("message_reference"), None);
        // On its own nothing shows whose message it answers, so it says:
        // the member is named, and not pinged.
        let text = |m: &Value| {
            m.get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        assert_eq!(text(second), format!("<@7> {}", text(first)));
        assert_eq!(second.pointer("/allowed_mentions/parse"), Some(&json!([])));
        for send in [first, second] {
            assert_eq!(send.get("nonce"), Some(&json!("200")));
            assert_eq!(send.get("enforce_nonce"), Some(&json!(true)));
        }
        assert!(replies::call_shown(&pool, 500).await?.is_some());
        assert_eq!(counts(&pool).await?.0, 2, "judged once");
        Ok(())
    }

    /// Notices are channel messages: a member is sent a few a minute, and a
    /// reply to one is a reply to the answer the refused reply aimed at.
    #[sqlx::test(migrations = "./migrations")]
    async fn notices_are_limited_and_can_be_replied_to(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let root = stored_answer(&pool).await?;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/channels/300/typing"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/channels/300/messages"))
            .and(body_partial_json(
                json!({ "message_reference": { "message_id": "200" } }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "600" })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/channels/300/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "601" })))
            .mount(&server)
            .await;
        let rest = test_rest(&server)?;
        let data = replying(&pool, "3")?;
        // The mention was off: the bot says so, in a message of its own.
        data.on_message(&rest, reply_message(200, 100, "", Some(root)))
            .await;
        let sent = posted(&server).await;
        assert_eq!(
            sent.last()
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str),
            Some(catalog::EN.reply_unread)
        );
        // With every message's text asked for, an empty reply is just empty.
        data.reads_all_text.store(true, Ordering::Relaxed);
        data.on_message(&rest, reply_message(201, 100, "", Some(root)))
            .await;
        let sent = posted(&server).await;
        assert_eq!(
            sent.last()
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str),
            Some(catalog::EN.reply_empty)
        );
        // "Send it again", done by replying to the note (no buttons on it):
        // answered as a reply to the same answer.
        data.on_message(&rest, reply_message(202, 600, "are you sure?", None))
            .await;
        let (parent, depth): (uuid::Uuid, i16) =
            sqlx::query_as("SELECT reply_to, depth FROM calls WHERE reply_to IS NOT NULL")
                .fetch_one(&pool)
                .await?;
        assert_eq!((parent, depth), (root.into_inner(), 2));
        // A third notice, then none: the fourth and fifth empty replies
        // get no message, and nothing else.
        for id in [203, 204, 205] {
            data.on_message(&rest, reply_message(id, 100, "", Some(root)))
                .await;
        }
        let notices = posted(&server)
            .await
            .iter()
            .filter(|m| m.get("content").and_then(Value::as_str) == Some(catalog::EN.reply_empty))
            .count();
        assert_eq!(
            notices, 2,
            "three notices in all, the first of them the unread one"
        );
        assert_eq!(posted(&server).await.len(), 4);
        // Past the limit, what a run came to is still posted: it was paid
        // for. A reply that leaves the rules, then an answer.
        data.on_message(
            &rest,
            reply_message(206, 100, "what is its price?", Some(root)),
        )
        .await;
        let sent = posted(&server).await;
        assert_eq!(
            sent.last()
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str),
            Some(catalog::EN.out_of_scope)
        );
        data.on_message(&rest, reply_message(207, 100, "really?", Some(root)))
            .await;
        assert_eq!(posted(&server).await.len(), 6);
        // Another member has an allowance of their own.
        let mut other = reply_message(208, 100, "", Some(root));
        if let Some(author) = other.pointer_mut("/author/id") {
            *author = json!("8");
        }
        data.on_message(&rest, other).await;
        assert_eq!(posted(&server).await.len(), 7);
        Ok(())
    }

    /// The privileged intent is asked for only when the application has it
    /// enabled: asking without it would end the gateway connection for good.
    #[tokio::test]
    async fn message_content_is_asked_for_only_where_the_application_allows_it()
    -> anyhow::Result<()> {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://nobody@127.0.0.1:1/none")?;
        let cfg = Config::from_vars(vars(&[
            ("DISCORD_TOKEN", "abc"),
            (Config::MESSAGE_CONTENT_ENV, "true"),
        ]))?;
        let both = shard::Intents::GUILD_MESSAGES.with(shard::Intents::MESSAGE_CONTENT);
        for (flags, status, expected) in [
            (0u64, 200, shard::Intents::GUILD_MESSAGES),
            (1 << 19, 200, both),
            (1 << 18, 200, both),
            (1 << 19, 500, shard::Intents::GUILD_MESSAGES),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/applications/@me"))
                .respond_with(ResponseTemplate::new(status).set_body_json(json!({
                    "id": "42", "name": "judge", "verify_key": "ab", "flags": flags,
                })))
                .mount(&server)
                .await;
            let data = replying(&pool, "2")?;
            let got = gateway_intents(&cfg, &data, test_rest(&server)?.as_ref()).await;
            assert_eq!(got, expected, "flags {flags}, status {status}");
            assert_eq!(
                data.reads_all_text.load(Ordering::Relaxed),
                expected == both
            );
        }
        // Replies off: questions by mention need the server's messages and
        // no privileged intent, so there is nothing to check.
        let server = MockServer::start().await;
        let off = replying(&pool, "1")?;
        assert_eq!(
            gateway_intents(&cfg, &off, test_rest(&server)?.as_ref()).await,
            shard::Intents::GUILD_MESSAGES
        );
        // No message answered: nothing is asked of Discord, replies on or
        // off.
        let silent = Config::from_vars(vars(&[
            ("DISCORD_TOKEN", "abc"),
            (Config::MESSAGE_CONTENT_ENV, "true"),
            (Mentions::ENV, "false"),
        ]))?;
        for depth in ["1", "2"] {
            let data = replying(&pool, depth)?;
            assert_eq!(
                gateway_intents(&silent, &data, test_rest(&server)?.as_ref()).await,
                shard::Intents::NONE
            );
        }
        assert!(
            server
                .received_requests()
                .await
                .unwrap_or_default()
                .is_empty()
        );
        Ok(())
    }

    /// Only an answer the channel sees is recorded as showing its call: one
    /// its asker alone sees cannot be replied to, and must not be found.
    #[test]
    fn only_a_public_answer_shows_its_call() {
        let call = CallId::new(uuid::Uuid::from_u128(5));
        let answer = Outgoing {
            call: Some(call),
            ..Outgoing::text("an answer")
        };
        assert_eq!(answer.shown(Audience::Channel), Some(call));
        assert_eq!(answer.shown(Audience::Private), None);
        assert_eq!(Outgoing::text("a notice").shown(Audience::Channel), None);
    }

    /// The privileged intent is asked for only when the operator says so,
    /// and only where replies are on: a reply sent with its mention off is
    /// the one message whose text it adds.
    #[test]
    fn every_messages_text_is_asked_for_only_with_replies() -> anyhow::Result<()> {
        let cfg = |content: Option<&str>| {
            let mut pairs = vec![("DISCORD_TOKEN", "abc")];
            if let Some(v) = content {
                pairs.push((Config::MESSAGE_CONTENT_ENV, v));
            }
            Config::from_vars(vars(&pairs))
        };
        let on = ReplyDepth::parse(Some("2")).map_err(|e| anyhow::anyhow!(e.0))?;
        assert_eq!(
            cfg(None)?.intents(ReplyDepth::OFF),
            shard::Intents::GUILD_MESSAGES
        );
        assert_eq!(
            cfg(Some("true"))?.intents(ReplyDepth::OFF),
            shard::Intents::GUILD_MESSAGES
        );
        assert_eq!(cfg(None)?.intents(on), shard::Intents::GUILD_MESSAGES);
        assert_eq!(
            cfg(Some("false"))?.intents(on),
            shard::Intents::GUILD_MESSAGES
        );
        assert_eq!(
            cfg(Some("true"))?.intents(on),
            shard::Intents::GUILD_MESSAGES.with(shard::Intents::MESSAGE_CONTENT)
        );
        let bad = cfg(Some("maybe")).err().map(|e| e.to_string());
        assert!(
            bad.as_deref()
                .is_some_and(|e| e.contains("DISCORD_MESSAGE_CONTENT must be true or false")),
            "{bad:?}"
        );
        Ok(())
    }

    /// Messages are answered unless the operator turned that off, whatever
    /// replies are, and only then does the bot ask Discord for them. Never
    /// for every message's text on mentions' account: a message that names
    /// the bot comes with its text.
    #[test]
    fn mentions_are_on_unless_turned_off() -> anyhow::Result<()> {
        let cfg = |mentions: Option<&str>| {
            let mut pairs = vec![
                ("DISCORD_TOKEN", "abc"),
                (Config::MESSAGE_CONTENT_ENV, "true"),
            ];
            if let Some(v) = mentions {
                pairs.push((Mentions::ENV, v));
            }
            Config::from_vars(vars(&pairs))
        };
        let on = ReplyDepth::parse(Some("2")).map_err(|e| anyhow::anyhow!(e.0))?;
        let off = ReplyDepth::OFF;
        let all = shard::Intents::GUILD_MESSAGES.with(shard::Intents::MESSAGE_CONTENT);
        for (set, replies, answered, intents) in [
            // Nothing set: mentions, and the messages they arrive as.
            (None, off, true, shard::Intents::GUILD_MESSAGES),
            (None, on, true, all),
            (Some("true"), off, true, shard::Intents::GUILD_MESSAGES),
            (Some("true"), on, true, all),
            (Some("false"), off, false, shard::Intents::NONE),
            // Replies then go through the Reply button: no messages.
            (Some("false"), on, false, shard::Intents::NONE),
        ] {
            let c = cfg(set)?;
            assert_eq!(
                (c.mentions.answered(), c.intents(replies)),
                (answered, intents),
                "{set:?} {replies:?}"
            );
        }
        assert_eq!(cfg(None)?.mentions, Mentions::On);
        // A blank value is unset by the time it is read.
        assert_eq!(Mentions::parse(None)?, Mentions::On);
        let bad = cfg(Some("sometimes")).err().map(|e| e.to_string());
        assert!(
            bad.as_deref()
                .is_some_and(|e| e.contains("DISCORD_MENTIONS must be true or false")),
            "{bad:?}"
        );
        Ok(())
    }

    /// Every initial response goes through [`respond`] (or [`Reply`], in
    /// its own file), which tell the interactions endpoint's [`Ack`]: one
    /// sent any other way would leave Discord's request waiting until
    /// [`endpoint::ACK_WAIT`].
    #[test]
    fn initial_responses_go_through_respond() {
        let call = concat!(".res", "pond(");
        assert_eq!(include_str!("mod.rs").matches(call).count(), 1);
        assert_eq!(include_str!("reply.rs").matches(call).count(), 1);
    }
}
