//! The axum layer: shared state, routes and handlers. Everything that can be
//! pure lives in [`crate::shape`]; this file is the glue.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    sync::Arc,
    time::Duration,
};

use anyhow::Context as _;
use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, FromRequest, FromRequestParts, Request, State},
    http::{HeaderMap, StatusCode, request::Parts},
    response::{IntoResponse as _, Response},
    routing::{any, get, post},
};
use judge_bot::discord::render;
use judge_bot::ingest::runs::FreshnessReader;
use judge_bot::maintenance::{self, Availability};
use judge_bot::reply::NotAdmitted;
use judge_bot::run;
use judge_bot::shutdown::Shutdown;
use judge_core::{
    About, CallId, CallStore, Deps, Freshness, HistoryScope, Locale, NetworkOperator, Origin,
    Preceding, Question, ReplyDepth, ReplyRefused, ReplyTo, SourceOffer,
};
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

use crate::{
    catalog,
    config::{ApiConfig, CLIENT_IP_HEADER, ClientIpSource},
    feed::{self, PublicCalls},
    interfaces::Interfaces,
    limit::RateLimiter,
    rating::{self, Rateable},
    shape::{self, ApiReply, JudgeRequest},
    stats::{self, PublicStats, StatsAbout},
};

/// How long a request waits for a free judge slot before replying "busy".
/// Web clients have no 3 s deadline, so this is more patient than Discord.
pub const ACQUIRE_WAIT: Duration = Duration::from_secs(10);

/// A readiness check `GET /api/health` runs: the database, in production.
///
/// A trait rather than a `PgPool` so the routes stay testable without one and
/// so the probe is whatever the binary wires (a container healthcheck wants
/// "can this process serve a question", which for the API means "can it
/// reach Postgres").
#[async_trait::async_trait]
pub trait Probe: Send + Sync {
    /// `Ok` when the dependency answers; the error text is returned to the
    /// caller, so it should name the dependency and not leak credentials.
    async fn probe(&self) -> Result<(), String>;
}

/// How long the database probe waits, pool acquisition included. Shorter than
/// a container healthcheck's timeout, so a saturated pool reads as "slow", not
/// as a killed check.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Fails while the process is closed for a major upgrade's migration
/// ([`judge_bot::maintenance`]), so a deploy does not count it as up.
pub struct Maintenance(pub Availability);

#[async_trait::async_trait]
impl Probe for Maintenance {
    async fn probe(&self) -> Result<(), String> {
        if self.0.is_open() {
            Ok(())
        } else {
            Err("maintenance: migrating the schema for a major upgrade".to_owned())
        }
    }
}

#[async_trait::async_trait]
impl Probe for sqlx::PgPool {
    async fn probe(&self) -> Result<(), String> {
        let query = sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(self);
        match tokio::time::timeout(PROBE_TIMEOUT, query).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(format!("database: {e}")),
            Err(_) => Err(format!(
                "database: no answer within {}s",
                PROBE_TIMEOUT.as_secs()
            )),
        }
    }
}

/// What `GET /api/about` reports about the data: the CR release loaded and
/// the last refresh. A trait for the same reason as [`Probe`]: the routes are
/// tested without a database.
#[async_trait::async_trait]
pub trait DataStatus: Send + Sync {
    /// The data's freshness, or `None` when it cannot be read; never an
    /// error, so the source offer is served whatever the database does.
    async fn freshness(&self) -> Option<Freshness>;
}

#[async_trait::async_trait]
impl DataStatus for FreshnessReader {
    async fn freshness(&self) -> Option<Freshness> {
        self.read().await
    }
}

/// Shared state behind every route.
pub struct App {
    deps: Deps,
    store: Arc<dyn CallStore>,
    permits: Arc<Semaphore>,
    limiter: RateLimiter,
    history_len: usize,
    client_ip: ClientIpSource,
    probe: Option<Arc<dyn Probe>>,
    /// What `GET /api/about` says about where this instance's source is.
    offer: SourceOffer,
    /// Whom `GET /api/about` (and so the page) tells users to write to.
    operator: NetworkOperator,
    /// What `GET /api/about` says about the data; `None` serves it as null.
    data: Option<Arc<dyn DataStatus>>,
    /// Open, or closed for a major upgrade's migration.
    availability: Availability,
    /// The instance's language (`JUDGE_LOCALE`), for a caller whose own has
    /// no catalog.
    locale: Locale,
    /// The public feed's reads, when the feed is served.
    public_calls: Option<Arc<dyn PublicCalls>>,
    /// The feed reads' own per-address window ([`feed::READ_LIMIT`]).
    reads: RateLimiter,
    /// The public dashboard, when it is served (beside the feed).
    public_stats: Option<Arc<dyn PublicStats>>,
    /// The dashboard's own per-address window ([`stats::READ_LIMIT`]).
    stats_reads: RateLimiter,
    /// The dashboard reads running at once, across every address
    /// ([`stats::CONCURRENCY`]).
    stats_slots: Arc<Semaphore>,
    /// Which calls the web may rate, when `POST /api/calls/{id}/feedback`
    /// is served.
    rateable: Option<Arc<dyn Rateable>>,
    /// The ratings' own per-address window ([`rating::LIMIT`]).
    ratings: RateLimiter,
    /// Whether raters' comments are shown on the public pages
    /// (`JUDGE_PUBLIC_FEEDBACK`), which a rater is told.
    public_feedback: bool,
    /// Replies to `POST /api/judge`, where they are on: how long a
    /// conversation may be (`JUDGE_REPLY_DEPTH`), and which calls the web
    /// may reply to.
    replies: Option<(ReplyDepth, Arc<dyn Rateable>)>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("permits", &self.permits.available_permits())
            .field("limiter", &self.limiter)
            .finish_non_exhaustive()
    }
}

impl App {
    /// Wire the shared state.
    #[must_use]
    pub fn new(
        deps: Deps,
        store: Arc<dyn CallStore>,
        cfg: &ApiConfig,
        offer: SourceOffer,
        operator: NetworkOperator,
    ) -> Self {
        Self {
            deps,
            store,
            permits: Arc::new(Semaphore::new(cfg.max_concurrent)),
            limiter: RateLimiter::new(cfg.rate_limit, cfg.rate_window),
            history_len: cfg.history_len,
            client_ip: cfg.client_ip,
            probe: None,
            offer,
            operator,
            data: None,
            availability: Availability::open(),
            locale: Locale::default(),
            public_calls: None,
            reads: RateLimiter::new(feed::READ_LIMIT, feed::READ_WINDOW),
            public_stats: None,
            stats_reads: RateLimiter::new(stats::READ_LIMIT, stats::READ_WINDOW),
            stats_slots: Arc::new(Semaphore::new(stats::CONCURRENCY)),
            rateable: None,
            ratings: RateLimiter::new(rating::LIMIT, rating::WINDOW),
            public_feedback: false,
            replies: None,
        }
    }

    /// Let `POST /api/judge` take a `reply_to`, in conversations up to
    /// `depth` calls long (`JUDGE_REPLY_DEPTH`), of calls `shown` says the
    /// web may see. Off unless set. The two come together: there is no
    /// replying from the web without the check on what it may read.
    #[must_use]
    pub fn with_replies(mut self, depth: ReplyDepth, shown: Arc<dyn Rateable>) -> Self {
        self.replies = Some((depth, shown));
        self
    }

    /// How long a conversation may be here; 1 where replies are off.
    fn reply_depth(&self) -> ReplyDepth {
        self.replies
            .as_ref()
            .map_or(ReplyDepth::OFF, |(depth, _)| *depth)
    }

    /// The conversation a reply from the web to `call` would continue,
    /// admitted: replies are on, every call of the conversation is one the
    /// web may see (public, and within the feed's window when there is a
    /// feed; the reply's answer restates it), and it has room. What the web
    /// may not see is not found, whatever else is true of it.
    async fn reply_to(&self, call: CallId, thread_id: &str) -> Result<ReplyTo, NotAdmitted> {
        let Some((depth, shown)) = &self.replies else {
            return Err(ReplyRefused::Off.into());
        };
        if !depth.enabled() {
            return Err(ReplyRefused::Off.into());
        }
        let chain = self
            .store
            .chain(call)
            .await?
            .ok_or(ReplyRefused::NotFound)?;
        if !shown.visible(&chain.calls()).await? {
            return Err(ReplyRefused::NotFound.into());
        }
        Ok(depth.admit(chain, &Origin::Web, thread_id)?)
    }

    /// Tell raters their comments are shown on the public pages
    /// (`JUDGE_PUBLIC_FEEDBACK=true`).
    #[must_use]
    pub const fn with_public_feedback(mut self, shown: bool) -> Self {
        self.public_feedback = shown;
        self
    }

    /// Whether raters' comments are shown publicly.
    pub(crate) const fn public_feedback(&self) -> bool {
        self.public_feedback
    }

    /// Serve `POST /api/calls/{id}/feedback` beside `POST /api/judge`, for
    /// the calls `rateable` admits.
    #[must_use]
    pub fn with_ratings(mut self, rateable: Arc<dyn Rateable>) -> Self {
        self.rateable = Some(rateable);
        self
    }

    /// Which calls the web may rate, when ratings are served.
    pub(crate) fn rateable(&self) -> Option<Arc<dyn Rateable>> {
        self.rateable.clone()
    }

    /// Count a rating from `ip`; `false` when its window is used up.
    pub(crate) fn allow_rating(&self, ip: IpAddr) -> bool {
        self.ratings.allow(ip)
    }

    /// The call store.
    pub(crate) fn store(&self) -> &Arc<dyn CallStore> {
        &self.store
    }

    /// Serve the public feed (`GET /api/feed`, `GET /api/calls/{id}`) from
    /// `calls`, where the web page is served.
    #[must_use]
    pub fn with_public_calls(mut self, calls: Arc<dyn PublicCalls>) -> Self {
        self.public_calls = Some(calls);
        self
    }

    /// Serve the public dashboard (`GET /api/stats`) from `reads`, where
    /// the web page is served.
    #[must_use]
    pub fn with_public_stats(mut self, reads: Arc<dyn PublicStats>) -> Self {
        self.public_stats = Some(reads);
        self
    }

    /// The dashboard, when it is served.
    pub(crate) fn public_stats(&self) -> Option<Arc<dyn PublicStats>> {
        self.public_stats.clone()
    }

    /// Count a dashboard read from `ip`; `false` when its window is used up.
    pub(crate) fn allow_stats(&self, ip: IpAddr) -> bool {
        self.stats_reads.allow(ip)
    }

    /// A dashboard slot, waiting up to [`stats::SLOT_WAIT`]; `None` when
    /// every slot stayed taken.
    pub(crate) async fn stats_slot(&self) -> Option<OwnedSemaphorePermit> {
        tokio::time::timeout(
            stats::SLOT_WAIT,
            Arc::clone(&self.stats_slots).acquire_owned(),
        )
        .await
        .ok()
        .and_then(Result::ok)
    }

    /// The instance's language.
    pub(crate) const fn locale(&self) -> Locale {
        self.locale
    }

    /// The feed's reads, when it is served.
    pub(crate) fn public_calls(&self) -> Option<Arc<dyn PublicCalls>> {
        self.public_calls.clone()
    }

    /// Whether the instance is open (not migrating a major upgrade).
    pub(crate) fn is_open(&self) -> bool {
        self.availability.is_open()
    }

    /// What the rate limiters bucket on.
    pub(crate) const fn client_ip_source(&self) -> ClientIpSource {
        self.client_ip
    }

    /// Count a feed read from `ip`; `false` when its window is used up.
    pub(crate) fn allow_read(&self, ip: IpAddr) -> bool {
        self.reads.allow(ip)
    }

    /// Answer a caller whose language has no catalog in `locale`
    /// (`JUDGE_LOCALE`).
    #[must_use]
    pub const fn with_locale(mut self, locale: Locale) -> Self {
        self.locale = locale;
        self
    }

    /// Answer questions only while `availability` is open, and the
    /// maintenance reply otherwise.
    #[must_use]
    pub fn with_availability(mut self, availability: Availability) -> Self {
        self.availability = availability;
        self
    }

    /// Make `GET /api/health` check `probe` (the database) instead of only
    /// answering that the process is up.
    #[must_use]
    pub fn with_probe(mut self, probe: Arc<dyn Probe>) -> Self {
        self.probe = Some(probe);
        self
    }

    /// Make `GET /api/about` report the data's freshness from `data` (the
    /// run record, in production) instead of null.
    #[must_use]
    pub fn with_data_status(mut self, data: Arc<dyn DataStatus>) -> Self {
        self.data = Some(data);
        self
    }

    /// The judge slots, to share with another interface in this process
    /// (the MCP transport), so that both together stay under `JUDGE_CONCURRENCY`.
    #[must_use]
    pub fn permits(&self) -> Arc<Semaphore> {
        Arc::clone(&self.permits)
    }

    /// A judge slot, waiting up to [`ACQUIRE_WAIT`] for one; `None` means "busy".
    /// Owned, so the run can hold it past a request that goes away.
    async fn acquire(&self) -> Option<OwnedSemaphorePermit> {
        match tokio::time::timeout(ACQUIRE_WAIT, Arc::clone(&self.permits).acquire_owned()).await {
            Ok(Ok(p)) => Some(p),
            // The semaphore is never closed; a timeout is the only real `None`.
            Ok(Err(_)) | Err(_) => None,
        }
    }

    /// Run the pipeline for `q` and shape the reply. Mirrors the Discord
    /// adapter's flow (history → judge → persist) minus rating buttons.
    async fn answer(
        &self,
        locale: Locale,
        q: &Question,
        reply: Option<ReplyTo>,
        ip: IpAddr,
        slot: OwnedSemaphorePermit,
    ) -> ApiReply {
        // A reply is read in the light of the conversation it continues,
        // not of whatever else the session asked.
        let preceding = match reply {
            Some(to) => Preceding::Reply(to),
            None => Preceding::Thread(
                match self
                    .store
                    .history(&q.thread_id, self.history_len, HistoryScope::Public)
                    .await
                {
                    Ok(h) => h,
                    Err(e) => {
                        tracing::warn!(
                            error = format_args!("{e:#}"),
                            "session history unavailable; judging without it"
                        );
                        vec![]
                    }
                },
            ),
        };
        let replying = preceding.reply().is_some();
        // The stored call feeds session history and the prior-call retrieval
        // source; web calls arrive unrated, exactly like an unrated Discord
        // call. A store failure only costs those.
        let ran = run::run(&self.deps, &self.store, q, &Origin::Web, preceding, slot).await;
        tracing::info!(
            %ip,
            thread = %q.thread_id,
            reply = replying,
            elapsed_ms = ran.elapsed.as_millis(),
            usd = format_args!("{:.4}", ran.cost.usd()),
            worst_case = ran.cost.is_estimate(),
            llm_calls = ran.model_calls,
            outcome = %ran.outcome,
            "POST /api/judge"
        );
        match ran.result {
            Ok(v) => shape::answer(locale, &v, ran.context.as_ref(), ran.call),
            Err(e) => {
                // The line above classifies the outcome; a genuine failure also
                // needs its cause, or the operator sees `outcome=upstream` and
                // nothing else. `thread` correlates this with that line — the
                // IP is deliberately not repeated here, because unlike the
                // metadata above, `{e:#}` can carry fragments of the question.
                if e.is_operator_failure() {
                    tracing::warn!(thread = %q.thread_id, error = format_args!("{e:#}"), "judge failed");
                }
                shape::error(locale, &e)
            }
        }
    }
}

/// The routes `interfaces` asks for: `POST /api/judge` for
/// [`Interface::Api`](crate::Interface::Api), and the built web client as the
/// router's fallback for [`Web`](crate::Interface::Web) (unknown paths get
/// `index.html`, so a client-side route refresh still loads the app). An
/// interface left off is simply not mounted: its paths fall through to
/// whatever is left, which is a 404 with no web client and the page's own SPA
/// fallback with one. The startup log is where an operator reads why.
///
/// `GET /api/health` is unconditional: it reports on the process, not on a
/// interface, and the container healthcheck has to reach it whatever else is
/// switched off.
///
/// The MCP router ([`crate::mcp::router`]) is merged *into* this one, so the
/// web fallback wins and the token gate stays on `/mcp` alone.
pub fn router(app: Arc<App>, interfaces: &Interfaces, web_dist: &Path) -> Router {
    // `/about` sits beside `/health`, outside the opt-in set: the source
    // offer is owed on every interface, and the page reads it from here.
    let mut router = Router::new()
        .route("/api/health", get(health))
        .route("/api/about", get(about));
    if interfaces.api() {
        router = router.route("/api/judge", post(judge_route));
        if app.rateable.is_some() {
            router = router.route(
                "/api/calls/{id}/feedback",
                post(rating::feedback_route).layer(DefaultBodyLimit::max(rating::BODY_LIMIT)),
            );
        }
    }
    if interfaces.web() {
        if app.public_calls.is_some() {
            router = router
                .route("/api/feed", get(feed::feed_route))
                .route("/api/calls/{id}", get(feed::call_route));
        }
        if app.public_stats.is_some() {
            router = router.route("/api/stats", get(stats::stats_route));
        }
        // An endpoint that is not served is a JSON 404, not the page: the
        // page's fallback below would answer it with `index.html`. The
        // admin pages and their API exist on the admin listener only
        // (`--admin`, D37), so here they are a 404 too, never the page.
        router = router
            .route("/api/{*rest}", any(api_not_found))
            .route("/admin", any(api_not_found))
            .route("/admin/", any(api_not_found))
            .route("/admin/{*rest}", any(api_not_found));
        // `fallback`, not `not_found_service`: the page's own routes
        // (`/feed`, `/calls/<id>`) are pages, served 200, so a link to one
        // unfurls and is crawled as a page rather than a missing one.
        let files = ServeDir::new(web_dist).fallback(ServeFile::new(web_dist.join("index.html")));
        router = router.fallback_service(files);
    }
    router.with_state(app)
}

/// Bind `cfg.addr`. Separate from [`serve_on`] so a process binds before it
/// starts anything else (the Discord gateway), and a taken address fails
/// first.
///
/// # Errors
/// Binding the address.
pub async fn bind(cfg: &ApiConfig) -> anyhow::Result<tokio::net::TcpListener> {
    let listener = tokio::net::TcpListener::bind(cfg.addr)
        .await
        .with_context(|| format!("bind {}", cfg.addr))?;
    tracing::info!(addr = %cfg.addr, "HTTP adapter listening");
    Ok(listener)
}

/// Reserve `addr` without listening on it: a connection to it is refused
/// until [`listen`], but an address another process listens on fails here,
/// as it does in [`bind`].
///
/// # Errors
/// Binding the address.
pub fn reserve(addr: SocketAddr) -> anyhow::Result<tokio::net::TcpSocket> {
    let socket = if addr.is_ipv4() {
        tokio::net::TcpSocket::new_v4()
    } else {
        tokio::net::TcpSocket::new_v6()
    }
    .context("open a socket")?;
    // As `TcpListener::bind` does on Unix, so a restart can rebind at once.
    socket.set_reuseaddr(true).context("set SO_REUSEADDR")?;
    socket.bind(addr).with_context(|| format!("bind {addr}"))?;
    Ok(socket)
}

/// Start listening on a socket from [`reserve`].
///
/// # Errors
/// The kernel refused to listen on it.
pub fn listen(socket: tokio::net::TcpSocket) -> anyhow::Result<tokio::net::TcpListener> {
    let listener = socket.listen(1024).context("listen")?;
    if let Ok(addr) = listener.local_addr() {
        tracing::info!(%addr, "HTTP adapter listening");
    }
    Ok(listener)
}

/// Serve `router` on `listener` until the accept loop fails, or until
/// `shutdown` is requested and the requests in flight have been answered.
///
/// On the request the listener closes, so a new connection is refused
/// (behind the `edge` proxy or the tunnel, the dial goes on to the other
/// instance's address), and each open connection is closed once its current
/// request is answered. A request still open at the drain's limit is cut
/// off with the process.
///
/// # Errors
/// A fatal accept-loop error.
pub async fn serve_on(
    listener: tokio::net::TcpListener,
    router: Router,
    shutdown: &Shutdown,
) -> anyhow::Result<()> {
    let stopping = shutdown.clone();
    let serving = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move { stopping.requested().await });
    tokio::select! {
        served = serving => {
            served.context("serve HTTP")?;
            if shutdown.is_requested() {
                tracing::info!("HTTP: every request in flight was answered");
            }
            Ok(())
        }
        () = shutdown.limit_passed() => {
            tracing::warn!(
                limit_secs = shutdown.limit().as_secs(),
                "HTTP: requests still open at the drain's limit; they end with the process"
            );
            Ok(())
        }
    }
}

/// `200 ok` when the process can serve, `503` naming the failed dependency
/// when it cannot; a container healthcheck or a load balancer reads the
/// status, a human reads the body. Without a probe it only says the process
/// is up.
async fn health(State(app): State<Arc<App>>) -> (StatusCode, String) {
    match &app.probe {
        None => (StatusCode::OK, "ok".to_owned()),
        Some(p) => match p.probe().await {
            Ok(()) => (StatusCode::OK, "ok".to_owned()),
            Err(why) => {
                tracing::warn!(%why, "health probe failed");
                (StatusCode::SERVICE_UNAVAILABLE, why)
            }
        },
    }
}

/// `GET /api/about`: the source offer and what this listener serves.
#[derive(Debug, Serialize)]
struct AboutReply {
    #[serde(flatten)]
    about: About,
    /// Whether the public feed is served here (`/feed`, `GET /api/feed`).
    feed: bool,
    /// Whether answers may be rated here (`POST /api/calls/{id}/feedback`).
    ratings: bool,
    /// Whether raters' comments are shown on the public pages
    /// (`JUDGE_PUBLIC_FEEDBACK`), so the form can say so.
    public_feedback: bool,
    /// The public dashboard (`/dashboard`, `GET /api/stats`) and what it
    /// shows beyond the counts; `null` when it is not served here.
    stats: Option<StatsAbout>,
    /// How many calls a conversation may hold, the first question counted
    /// (`JUDGE_REPLY_DEPTH`): `POST /api/judge` takes a `reply_to` naming
    /// a call whose `depth` is below this. 1 means replies are off.
    reply_depth: ReplyDepth,
}

/// The source offer as JSON (`judge_core::About`): repository, commit,
/// licence, copyright, the operator's support address, the notice in one
/// string, and the data's freshness (null when it cannot be read: the offer
/// is served whatever the database does); and whether the feed is served.
async fn about(State(app): State<Arc<App>>) -> Json<AboutReply> {
    let freshness = match &app.data {
        Some(d) => d.freshness().await,
        None => None,
    };
    Json(AboutReply {
        about: app
            .offer
            .about(app.operator.operator(), freshness, app.locale),
        feed: app.public_calls.is_some(),
        ratings: app.rateable.is_some(),
        public_feedback: app.public_feedback,
        stats: app
            .public_stats
            .as_ref()
            .map(|s| StatsAbout::of(s.disclosure())),
        reply_depth: app.reply_depth(),
    })
}

/// An `/api/` path nothing here serves.
async fn api_not_found(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let locale = shape::request_locale(
        None,
        headers
            .get(axum::http::header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok()),
        app.locale,
    );
    (
        StatusCode::NOT_FOUND,
        Json(ApiReply::Error {
            message: catalog::messages(locale).not_routed.to_owned(),
        }),
    )
        .into_response()
}

/// The peer address, when the server was started with connect info (tests
/// drive the router directly and have none). Infallible by construction.
pub(crate) struct PeerAddr(pub(crate) Option<SocketAddr>);

impl<S: Send + Sync> FromRequestParts<S> for PeerAddr {
    type Rejection = std::convert::Infallible;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        std::future::ready(Ok(Self(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0),
        )))
    }
}

/// The `POST /api/judge` body. A body axum's `Json` cannot read (not JSON,
/// the wrong `Content-Type`, the wrong shape, too large) keeps axum's status
/// but is answered as an [`ApiReply::Error`], so every reply from the route
/// is JSON tagged by `kind`. Its message is the catalog's `unreadable`, in
/// the language `Accept-Language` and `JUDGE_LOCALE` choose (the body's
/// `locale` could not be read).
struct JudgeBody(JudgeRequest);

impl FromRequest<Arc<App>> for JudgeBody {
    type Rejection = (StatusCode, Json<ApiReply>);

    async fn from_request(req: Request, app: &Arc<App>) -> Result<Self, Self::Rejection> {
        let locale = header_locale(req.headers(), app.locale);
        match Json::<JudgeRequest>::from_request(req, app).await {
            Ok(Json(body)) => Ok(Self(body)),
            Err(e) => Err((
                e.status(),
                Json(ApiReply::Error {
                    message: (catalog::messages(locale).unreadable)(&e.body_text()),
                }),
            )),
        }
    }
}

/// The language of a reply to a request whose body could not be read:
/// `Accept-Language`, then `instance` (`JUDGE_LOCALE`).
pub(crate) fn header_locale(headers: &HeaderMap, instance: Locale) -> Locale {
    shape::request_locale(
        None,
        headers
            .get(axum::http::header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok()),
        instance,
    )
}

async fn judge_route(
    State(app): State<Arc<App>>,
    PeerAddr(peer): PeerAddr,
    headers: HeaderMap,
    JudgeBody(req): JudgeBody,
) -> Response {
    let locale = shape::request_locale(
        req.locale.as_deref(),
        headers
            .get(axum::http::header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok()),
        app.locale,
    );
    let m = catalog::messages(locale);
    if let Err(message) = shape::validate(locale, &req) {
        return (StatusCode::BAD_REQUEST, Json(ApiReply::Error { message })).into_response();
    }
    // Before the rate limit: a maintenance reply costs the caller nothing.
    if !app.availability.is_open() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(
                axum::http::header::RETRY_AFTER,
                maintenance::RETRY_AFTER.as_secs().to_string(),
            )],
            Json(ApiReply::Maintenance {
                message: m.maintenance.to_owned(),
                retry_after_secs: maintenance::RETRY_AFTER.as_secs(),
            }),
        )
            .into_response();
    }
    let ip = client_ip(&headers, peer, app.client_ip);
    if !app.limiter.allow(ip) {
        tracing::info!(%ip, "rate limited");
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(ApiReply::RateLimited {
                message: m.rate_limited.to_owned(),
            }),
        )
            .into_response();
    }
    // No session id still gets an answer, just no follow-up history.
    let session = req.session_id.unwrap_or_else(Uuid::new_v4);
    let q = Question {
        thread_id: format!("web:{session}"),
        text: shape::question_text(&req),
    };
    // After the rate limit (it reads the store) and before a judge slot
    // (a refused reply never needed one).
    let reply = match req.reply_to {
        None => None,
        Some(call) => match app.reply_to(CallId::new(call), &q.thread_id).await {
            Ok(to) => Some(to),
            Err(NotAdmitted::Refused(refused)) => {
                let (status, reply) = shape::reply_refused(locale, refused);
                return (status, Json(reply)).into_response();
            }
            Err(NotAdmitted::Store(e)) => {
                tracing::warn!(
                    error = format_args!("{e:#}"),
                    "a reply's conversation could not be read"
                );
                let message = render::error(locale, &e);
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ApiReply::Error { message }),
                )
                    .into_response();
            }
        },
    };
    let Some(slot) = app.acquire().await else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(ApiReply::Busy {
                message: m.busy.to_owned(),
            }),
        )
            .into_response();
    };
    let answered = app.answer(locale, &q, reply, ip, slot).await;
    (StatusCode::OK, Json(answered)).into_response()
}

/// The address rate limiting buckets on: `CF-Connecting-IP` behind Cloudflare,
/// [`CLIENT_IP_HEADER`] behind the bundled public site or the operator's own
/// proxy, otherwise the peer address (loopback if the connect info is
/// missing, as in tests).
///
/// `X-Forwarded-For` is deliberately never consulted. Cloudflare *appends* the
/// connecting address to a client-supplied header instead of replacing it, so
/// its first hop is chosen by the caller; bucketing on that would let anyone
/// mint a fresh allowance per request against a paid endpoint. A missing or
/// unreadable header falls back to the peer, which over-counts (everything
/// behind the proxy shares one bucket) rather than under-counting.
///
/// The proxy's header is read only when exactly one copy arrived, from a
/// peer on a loopback or private address ([`on_local_network`]): a proxy
/// that appended its copy to the caller's leaves two, and a caller arriving
/// from a public address of its own is not behind a proxy. That check is
/// only as good as the peer address: where Docker rewrites the source (its
/// userland proxy for IPv6, rootless Docker, Docker Desktop) every caller
/// arrives from a private gateway address. Which *route* the request took
/// is beyond what the process can see, so the routes themselves must strip
/// the header (`proxy/Caddyfile`).
pub(crate) fn client_ip(
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    source: ClientIpSource,
) -> IpAddr {
    let read = |v: &axum::http::HeaderValue| {
        v.to_str()
            .ok()
            .and_then(|v| v.trim().parse::<IpAddr>().ok())
    };
    let trusted = match source {
        ClientIpSource::PeerAddr => None,
        ClientIpSource::CloudflareConnectingIp => headers.get("cf-connecting-ip").and_then(read),
        ClientIpSource::ProxyHeader => {
            let mut copies = headers.get_all(CLIENT_IP_HEADER).iter();
            match (peer, copies.next(), copies.next()) {
                (Some(p), Some(one), None) if on_local_network(p.ip()) => read(one),
                _ => None,
            }
        }
    };
    match (trusted, peer) {
        (Some(ip), _) => ip,
        (None, Some(p)) => p.ip(),
        (None, None) => IpAddr::V4(Ipv4Addr::LOCALHOST),
    }
}

/// Whether a peer could be a proxy beside the process: loopback (a proxy
/// on the host), a private or link-local address (another container on
/// the compose network, a machine on the LAN), the shared address space
/// (100.64.0.0/10, as overlay networks such as Tailscale use) or an IPv6
/// unique local address. A public address is a caller that reached the
/// listener without a proxy, whatever header it sends; a private one may
/// still be any caller once Docker has rewritten the source.
fn on_local_network(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interfaces::Interface;
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt as _;
    use judge_core::{
        CallId, Card, CardId, Category, CategoryGuess, Confidence, Context, CrVersion, Extraction,
        Extractor, Face, Interface as Asked, JudgeError, Layout, MatchedVia, Outcome, Qa,
        Resolution, Resolver, Retriever, RuleChunk, RuleId, RunRecord, Score, Source, Synthesizer,
        Tally, Unvalidated, Validated, Verdict,
    };
    use nonempty::{NonEmpty, nonempty};
    use std::sync::Mutex;
    use tower::ServiceExt as _;

    const RULE_BODY: &str =
        "Damage dealt by a source with lifelink causes its controller to gain that much life.";

    fn card(n: u128, name: &str) -> Card {
        Card {
            id: CardId::new(Uuid::from_u128(n)),
            name: name.into(),
            layout: Layout::Normal,
            faces: NonEmpty::new(Face {
                name: name.into(),
                oracle_text: String::new(),
                mana_cost: String::new(),
                stats: None,
                color_indicator: judge_core::Colors::default(),
                type_line: "Creature".into(),
            }),
            color_identity: None,
            release: judge_core::Release::Released,
        }
    }

    /// Emits one span per `[[…]]` in the text plus "urza" if it appears bare.
    struct StubExtractor;
    #[async_trait]
    impl Extractor for StubExtractor {
        async fn extract(
            &self,
            q: &Question,
            _h: &judge_core::Preceding,
            _t: &Tally,
        ) -> Result<Extraction, JudgeError> {
            let mut spans = vec![];
            if let Some(start) = q.text.find("[[")
                && let Some(len) = q.text.get(start..).and_then(|s| s.find("]]"))
                && let Some(s) = q.text.get(start..start + len + 2)
            {
                spans.push(s.to_owned());
            }
            if q.text.contains("urza") {
                spans.push("urza".to_owned());
            }
            Ok(Extraction {
                card_spans: spans,
                concepts: vec![],
                primary: CategoryGuess {
                    category: Category::KeywordAbilities,
                    confidence: Confidence::High,
                },
                secondary: vec![],
                source: Source::Cr,
            })
        }
    }

    /// `[[Name]]` resolves; the bare span "urza" is ambiguous.
    struct StubResolver;
    #[async_trait]
    impl Resolver for StubResolver {
        async fn resolve(&self, span: &str) -> Result<Resolution, JudgeError> {
            if let Some(name) = span.strip_prefix("[[").and_then(|s| s.strip_suffix("]]")) {
                return Ok(Resolution::Resolved {
                    card: card(1, name),
                    via: MatchedVia::Bracket,
                });
            }
            Ok(Resolution::Ambiguous {
                query: span.to_owned(),
                candidates: NonEmpty::from((card(2, "Urza's Tower"), vec![card(3, "Urza's Mine")])),
                via: MatchedVia::ShortName,
            })
        }
    }

    struct StubRetriever;
    #[async_trait]
    impl Retriever for StubRetriever {
        async fn retrieve(
            &self,
            _q: &Question,
            _c: &[Card],
            _e: &Extraction,
            _tally: &judge_core::Tally,
        ) -> Result<Context, JudgeError> {
            Ok(Context {
                rules: vec![RuleChunk {
                    id: RuleId::try_new("702.15b".to_owned()).map_err(anyhow::Error::from)?,
                    parent_id: None,
                    subsection: RuleId::try_new("702".to_owned()).map_err(anyhow::Error::from)?,
                    heading: "Lifelink".into(),
                    body: RULE_BODY.into(),
                    examples: vec![],
                    cr_version: CrVersion::try_new("20260819".to_owned())
                        .map_err(anyhow::Error::from)?,
                }],
                ..Context::default()
            })
        }
        async fn lookup_rules(&self, _ids: &[RuleId]) -> Result<Vec<RuleChunk>, JudgeError> {
            Ok(vec![])
        }
    }

    struct StubSynth;
    #[async_trait]
    impl Synthesizer for StubSynth {
        async fn answer(
            &self,
            _q: &Question,
            _ctx: &mut Context,
            _rejected: Option<&judge_core::RejectedAttempt>,
            _t: &Tally,
        ) -> Result<Verdict<Unvalidated>, JudgeError> {
            let id = RuleId::try_new("702.15b".to_owned()).map_err(anyhow::Error::from)?;
            Ok(Verdict::new(
                "Two instances of lifelink are redundant: you gain the life once.".into(),
                Confidence::High,
                vec![judge_core::Citation::Rule {
                    id,
                    quote: judge_core::Quote::try_new("gain that much life")
                        .map_err(anyhow::Error::from)?,
                }],
                Category::KeywordAbilities,
            ))
        }
    }

    /// Records persisted questions and runs; returns no history.
    #[derive(Default)]
    struct StubStore {
        persisted: Mutex<Vec<String>>,
        runs: Mutex<Vec<RunRecord>>,
    }
    #[async_trait]
    impl CallStore for StubStore {
        async fn persist(
            &self,
            q: &Question,
            _origin: &Origin,
            _v: &Verdict<Validated>,
            _ctx: &Context,
            _t: &Tally,
        ) -> Result<CallId, JudgeError> {
            if let Ok(mut p) = self.persisted.lock() {
                p.push(q.text.clone());
            }
            Ok(CallId::new(Uuid::from_u128(9)))
        }
        async fn rate(
            &self,
            _call: CallId,
            _rater: &judge_core::Rater,
            _rating: &judge_core::Rating,
        ) -> Result<judge_core::Rated, JudgeError> {
            Ok(judge_core::Rated::Recorded)
        }
        async fn comment(
            &self,
            _call: CallId,
            _rater: &judge_core::Rater,
            _score: Score,
            _comment: Option<&judge_core::FeedbackText>,
            _replace: bool,
        ) -> Result<judge_core::Commented, JudgeError> {
            Ok(judge_core::Commented::Unchanged)
        }
        async fn earlier_rating(
            &self,
            _call: CallId,
            _rater: judge_core::RaterId,
        ) -> Result<Option<judge_core::Earlier>, JudgeError> {
            Ok(None)
        }
        async fn rate_if_new(
            &self,
            _call: CallId,
            _rater: &judge_core::Rater,
            _rating: &judge_core::Rating,
        ) -> Result<judge_core::RatedNew, JudgeError> {
            Ok(judge_core::RatedNew::Recorded)
        }
        async fn history(
            &self,
            _thread: &str,
            _n: usize,
            _scope: HistoryScope,
        ) -> Result<Vec<Qa>, JudgeError> {
            Ok(vec![])
        }
        /// Call 1 is a question that cited the lifelink rule; calls 5 and 8
        /// are replies to it; call 6 is private; nothing else is stored.
        async fn chain(
            &self,
            c: judge_core::CallId,
        ) -> Result<Option<judge_core::Chain>, JudgeError> {
            let turn = |n: u128| -> Result<judge_core::Turn, JudgeError> {
                Ok(judge_core::Turn {
                    call: CallId::new(Uuid::from_u128(n)),
                    question: format!("question {n}"),
                    answer: format!("answer {n}"),
                    citations: vec![judge_core::Citation::Rule {
                        id: RuleId::try_new("702.15b".to_owned()).map_err(anyhow::Error::from)?,
                        quote: judge_core::Quote::try_new(RULE_BODY)
                            .map_err(anyhow::Error::from)?,
                    }],
                })
            };
            let chain = |turns, private| judge_core::Chain::new(turns, vec![], private, "t".into());
            Ok(match c.into_inner().as_u128() {
                1 => Some(chain(NonEmpty::new(turn(1)?), false)),
                n @ (5 | 8) => Some(chain(NonEmpty::from((turn(1)?, vec![turn(n)?])), false)),
                6 => Some(chain(NonEmpty::new(turn(6)?), true)),
                _ => None,
            })
        }
        async fn forget_user(&self, _user: &str) -> Result<judge_core::Forgotten, JudgeError> {
            Ok(judge_core::Forgotten::default())
        }
        async fn record_failure(
            &self,
            _failed: &judge_core::FailedCall,
        ) -> Result<judge_core::FailedCallId, JudgeError> {
            Ok(judge_core::FailedCallId(1))
        }
        async fn record_run(&self, run: &RunRecord) -> Result<(), JudgeError> {
            if let Ok(mut r) = self.runs.lock() {
                r.push(run.clone());
            }
            Ok(())
        }
    }

    type Res = Result<(), Box<dyn std::error::Error>>;

    fn test_app(rate_limit: u32) -> (Router, Arc<StubStore>) {
        test_app_with_dist(rate_limit, Path::new("does-not-exist"))
    }

    fn stub_deps() -> Deps {
        Deps {
            extractor: Arc::new(StubExtractor),
            resolver: Arc::new(StubResolver),
            retriever: Arc::new(StubRetriever),
            synthesizer: Arc::new(StubSynth),
        }
    }

    fn test_app_with_dist(rate_limit: u32, dist: &Path) -> (Router, Arc<StubStore>) {
        test_app_serving(
            rate_limit,
            dist,
            &Interfaces::of(&nonempty![Interface::Api, Interface::Web]),
        )
    }

    fn test_app_serving(
        rate_limit: u32,
        dist: &Path,
        interfaces: &Interfaces,
    ) -> (Router, Arc<StubStore>) {
        let store = Arc::new(StubStore::default());
        let cfg = test_cfg(rate_limit, dist);
        let app = Arc::new(App::new(
            stub_deps(),
            Arc::clone(&store) as Arc<dyn CallStore>,
            &cfg,
            SourceOffer::upstream(judge_core::Commit::Unknown),
            test_operator(),
        ));
        (router(app, interfaces, &cfg.web_dist), store)
    }

    /// A support address and no Discord username: all the network roles demand.
    fn test_operator() -> NetworkOperator {
        #[expect(
            clippy::expect_used,
            reason = "a fixture built from a constant in a test"
        )]
        judge_core::Operator::new(
            None,
            judge_core::SupportEmail::try_new("judge@example.org").ok(),
        )
        .for_network()
        .expect("the address is set")
    }

    fn test_cfg(rate_limit: u32, dist: &Path) -> ApiConfig {
        ApiConfig {
            addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            web_dist: dist.to_path_buf(),
            max_concurrent: 2,
            history_len: 5,
            rate_limit,
            rate_window: Duration::from_mins(5),
            client_ip: ClientIpSource::PeerAddr,
            mcp_token: None,
            mcp_admin_token: None,
            mcp_hosts: vec![],
            mcp_judge_limit: ApiConfig::DEFAULT_MCP_JUDGE_LIMIT,
            mcp_judge_window: ApiConfig::DEFAULT_MCP_JUDGE_WINDOW,
        }
    }

    async fn post_judge(
        router: Router,
        body: &str,
    ) -> Result<(StatusCode, serde_json::Value), Box<dyn std::error::Error>> {
        let req = Request::post("/api/judge")
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))?;
        let res = router.oneshot(req).await?;
        let status = res.status();
        let bytes = res.into_body().collect().await?.to_bytes();
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        Ok((status, json))
    }

    /// The runs recorded, once `n` have been: a run is recorded after its
    /// reply is sent, so a test waits for it (up to a second).
    async fn runs(store: &StubStore, n: usize) -> Vec<RunRecord> {
        let read = || {
            store
                .runs
                .lock()
                .map_or_else(|e| e.into_inner().clone(), |r| r.clone())
        };
        for _ in 0..100 {
            if read().len() >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        read()
    }

    fn persisted(store: &StubStore) -> Vec<String> {
        store
            .persisted
            .lock()
            .map_or_else(|e| e.into_inner().clone(), |p| p.clone())
    }

    /// A reply is in the asker's language (the body's `locale`, then
    /// `Accept-Language`), then the instance's (`JUDGE_LOCALE`), with the
    /// stub locale standing in for a second one.
    #[tokio::test]
    async fn a_reply_is_in_the_askers_language_then_the_instances() -> Res {
        let blank = |locale: Option<&str>| match locale {
            Some(l) => format!(r#"{{"question":" ","locale":"{l}"}}"#),
            None => r#"{"question":" "}"#.to_owned(),
        };
        let message = |j: &serde_json::Value| {
            j.get("message")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        let english = catalog::EN.question_empty.to_owned();
        let stub = catalog::STUB.question_empty.to_owned();
        for (instance, body, accept, want) in [
            (Locale::En, None, None, &english),
            (Locale::En, Some("qps"), None, &stub),
            (Locale::En, Some("fr"), Some("de, qps-ploc;q=0.5"), &stub),
            (Locale::En, None, Some("qps;q=0, fr"), &english),
            (Locale::Stub, None, None, &stub),
            (Locale::Stub, Some("en-GB"), None, &english),
            (Locale::Stub, None, Some("en"), &english),
        ] {
            let store = Arc::new(StubStore::default());
            let cfg = test_cfg(10, Path::new("does-not-exist"));
            let app = App::new(
                stub_deps(),
                store as Arc<dyn CallStore>,
                &cfg,
                SourceOffer::upstream(judge_core::Commit::Unknown),
                test_operator(),
            )
            .with_locale(instance);
            let router = router(
                Arc::new(app),
                &Interfaces::of(&nonempty![Interface::Api]),
                &cfg.web_dist,
            );
            let mut req = Request::post("/api/judge").header("content-type", "application/json");
            if let Some(accept) = accept {
                req = req.header("accept-language", accept);
            }
            let res = router.oneshot(req.body(Body::from(blank(body)))?).await?;
            assert_eq!(res.status(), StatusCode::BAD_REQUEST);
            let bytes = res.into_body().collect().await?.to_bytes();
            let j: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(
                message(&j).as_ref(),
                Some(want),
                "{instance} {body:?} {accept:?}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_plain_question_is_answered_and_persisted() -> Res {
        let (router, store) = test_app(10);
        let (status, j) = post_judge(router, r#"{"question":"does lifelink stack?"}"#).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(j.get("kind").and_then(|k| k.as_str()), Some("answer"));
        assert_eq!(
            j.get("cr_version").and_then(|k| k.as_str()),
            Some("20260819")
        );
        assert!(
            j.pointer("/citations/0/url")
                .and_then(|u| u.as_str())
                .is_some_and(|u| u.contains("yawgatog")),
            "{j}"
        );
        assert_eq!(persisted(&store), vec!["does lifelink stack?".to_owned()]);
        assert_eq!(
            j.get("call"),
            Some(&serde_json::json!(Uuid::from_u128(9))),
            "the stored call's id, to rate it: {j}"
        );
        let runs = runs(&store, 1).await;
        let [run] = runs.as_slice() else {
            return Err(format!("one run recorded, got {runs:?}").into());
        };
        assert_eq!((run.interface, run.private), (Asked::Web, false));
        assert_eq!(run.outcome, Outcome::Answered);
        assert_eq!(
            run.left,
            judge_core::Left::Call(CallId::new(Uuid::from_u128(9)))
        );
        Ok(())
    }

    /// The question API with replies allowed in conversations of `depth`
    /// calls, of the calls [`OneRateable`] says the public pages show.
    fn reply_app(depth: &str) -> Result<(Router, Arc<StubStore>), Box<dyn std::error::Error>> {
        let store = Arc::new(StubStore::default());
        let cfg = test_cfg(10, Path::new("does-not-exist"));
        let app = App::new(
            stub_deps(),
            Arc::clone(&store) as Arc<dyn CallStore>,
            &cfg,
            SourceOffer::upstream(judge_core::Commit::Unknown),
            test_operator(),
        )
        .with_ratings(Arc::new(OneRateable))
        .with_replies(
            ReplyDepth::parse(Some(depth)).map_err(|e| e.0)?,
            Arc::new(OneRateable),
        );
        let interfaces = Interfaces::of(&nonempty![Interface::Api]);
        Ok((router(Arc::new(app), &interfaces, &cfg.web_dist), store))
    }

    fn reply_body(to: u128) -> String {
        format!(
            r#"{{"question":"even with two instances?","reply_to":"{}"}}"#,
            Uuid::from_u128(to)
        )
    }

    /// A reply is answered from the conversation it continues: it names the
    /// call it replies to, sits one deeper, and repeats no citation.
    #[tokio::test]
    async fn a_reply_is_answered_under_the_call_it_replies_to() -> Res {
        let (router, store) = reply_app("2")?;
        let (status, j) = post_judge(router.clone(), &reply_body(1)).await?;
        assert_eq!(status, StatusCode::OK, "{j}");
        assert_eq!(kind(&j), Some("answer"));
        assert_eq!(
            j.get("reply_to"),
            Some(&serde_json::json!(Uuid::from_u128(1)))
        );
        assert_eq!(j.get("depth"), Some(&serde_json::json!(2)));
        assert_eq!(
            j.get("citations"),
            Some(&serde_json::json!([])),
            "what the conversation already cites is not repeated: {j}"
        );
        assert_eq!(
            persisted(&store),
            vec!["even with two instances?".to_owned()]
        );
        // A question of its own is at depth 1 and replies to nothing.
        let (_, j) = post_judge(router.clone(), r#"{"question":"does lifelink stack?"}"#).await?;
        assert_eq!(j.get("depth"), Some(&serde_json::json!(1)));
        assert_eq!(j.get("reply_to"), None);
        assert_eq!(
            j.pointer("/citations/0/quote").and_then(|q| q.as_str()),
            Some("gain that much life")
        );
        let (_, about) = get_json(&router, "/api/about").await?;
        assert_eq!(about.get("reply_depth"), Some(&serde_json::json!(2)));
        Ok(())
    }

    /// A reply that may not be made is refused before it takes a judge
    /// slot or runs anything, each way saying why.
    #[tokio::test]
    async fn a_reply_that_is_not_admitted_runs_nothing() -> Res {
        let message =
            |j: &serde_json::Value| j.get("message").and_then(|v| v.as_str()).map(str::to_owned);
        // Replies off: the default.
        let (off, store) = test_app(10);
        let (status, j) = post_judge(off.clone(), &reply_body(1)).await?;
        assert_eq!((status, kind(&j)), (StatusCode::BAD_REQUEST, Some("error")));
        assert_eq!(
            message(&j).as_deref(),
            Some(judge_bot::discord::catalog::EN.replies_off)
        );
        let (_, about) = get_json(&off, "/api/about").await?;
        assert_eq!(about.get("reply_depth"), Some(&serde_json::json!(1)));
        assert!(persisted(&store).is_empty());

        // The conversation is full.
        let (two, store) = reply_app("2")?;
        let (status, j) = post_judge(two.clone(), &reply_body(5)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{j}");
        assert!(
            message(&j).is_some_and(|m| m.contains("its limit (2 questions")),
            "{j}"
        );
        // No such call, a private one, and one whose conversation the
        // public pages do not show whole (with room left or not): the same
        // 404, which says nothing about a call the web may not see.
        let (three, _) = reply_app("3")?;
        for (router, to) in [(&two, 7), (&two, 6), (&three, 8), (&two, 8)] {
            let (status, j) = post_judge(router.clone(), &reply_body(to)).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{to}: {j}");
            assert_eq!(
                message(&j).as_deref(),
                Some(judge_bot::discord::catalog::EN.reply_not_found),
                "{to}"
            );
        }
        // Not a call id at all is an unreadable body.
        let (status, _) = post_judge(two, r#"{"question":"q","reply_to":"the last one"}"#).await?;
        assert!(status.is_client_error(), "{status}");
        assert!(persisted(&store).is_empty());
        assert!(runs(&store, 0).await.is_empty(), "nothing ran");
        Ok(())
    }

    /// A question that leaves no call (an ambiguous card) is still a run.
    #[tokio::test]
    async fn a_run_is_recorded_whatever_its_outcome() -> Res {
        let (router, store) = test_app(10);
        let (status, _) = post_judge(router, r#"{"question":"can urza block?"}"#).await?;
        assert_eq!(status, StatusCode::OK);
        let runs = runs(&store, 1).await;
        let [run] = runs.as_slice() else {
            return Err(format!("one run recorded, got {runs:?}").into());
        };
        assert_eq!(run.outcome, Outcome::Ambiguous);
        assert_eq!(run.left, judge_core::Left::Nothing);
        assert!(persisted(&store).is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn an_ambiguous_span_offers_choices_and_a_pin_resolves_it() -> Res {
        let (router, store) = test_app(10);
        let (status, j) = post_judge(router.clone(), r#"{"question":"can urza block?"}"#).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(j.get("kind").and_then(|k| k.as_str()), Some("ambiguous"));
        let choices = j
            .pointer("/spans/0/choices")
            .and_then(|c| c.as_array())
            .map_or_default(|c| c.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>());
        assert_eq!(choices, vec!["Urza's Tower", "Urza's Mine"]);
        // Nothing is persisted for an ambiguous outcome.
        assert!(persisted(&store).is_empty());

        // The client re-asks with the pick pinned.
        let body =
            r#"{"question":"can urza block?","pins":[{"span":"urza","name":"Urza's Tower"}]}"#;
        let (status, j) = post_judge(router, body).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            j.get("kind").and_then(|k| k.as_str()),
            Some("answer"),
            "{j}"
        );
        assert_eq!(
            persisted(&store),
            vec!["can [[Urza's Tower]] block?".to_owned()]
        );
        Ok(())
    }

    #[tokio::test]
    async fn requests_beyond_the_rate_limit_get_429() -> Res {
        let (router, _) = test_app(1);
        let (status, _) =
            post_judge(router.clone(), r#"{"question":"does lifelink stack?"}"#).await?;
        assert_eq!(status, StatusCode::OK);
        let (status, j) = post_judge(router, r#"{"question":"does lifelink stack?"}"#).await?;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(j.get("kind").and_then(|k| k.as_str()), Some("rate_limited"));
        Ok(())
    }

    #[tokio::test]
    async fn invalid_requests_get_400_without_using_the_rate_window() -> Res {
        let (router, _) = test_app(1);
        let (status, j) = post_judge(router.clone(), r#"{"question":"  "}"#).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(j.get("kind").and_then(|k| k.as_str()), Some("error"));
        // The invalid request did not consume the single slot in the window.
        let (status, _) = post_judge(router, r#"{"question":"does lifelink stack?"}"#).await?;
        assert_eq!(status, StatusCode::OK);
        Ok(())
    }

    /// A body axum cannot read keeps axum's status but is a JSON `error`
    /// reply, and like any invalid request spends none of the rate window.
    #[tokio::test]
    async fn unreadable_bodies_get_json_errors_with_axums_status() -> Res {
        let (router, _) = test_app(1);
        let too_large = format!(r#"{{"question":"{}"}}"#, "a".repeat(3 * 1024 * 1024));
        for (content_type, body, status, says) in [
            (
                "application/json",
                "{not json",
                StatusCode::BAD_REQUEST,
                "parse",
            ),
            (
                "application/json",
                "{}",
                StatusCode::UNPROCESSABLE_ENTITY,
                "missing field `question`",
            ),
            (
                "application/json",
                r#"{"question":"q","session_id":"not-a-uuid"}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "session_id",
            ),
            (
                "text/plain",
                r#"{"question":"q"}"#,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Content-Type",
            ),
            (
                "application/json",
                too_large.as_str(),
                StatusCode::PAYLOAD_TOO_LARGE,
                "length limit",
            ),
        ] {
            let req = Request::post("/api/judge")
                .header("content-type", content_type)
                .body(Body::from(body.to_owned()))?;
            let res = router.clone().oneshot(req).await?;
            assert_eq!(res.status(), status, "{content_type} {body:.40}");
            let bytes = res.into_body().collect().await?.to_bytes();
            let j: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(j.get("kind").and_then(|k| k.as_str()), Some("error"), "{j}");
            assert!(
                j.get("message")
                    .and_then(|m| m.as_str())
                    .is_some_and(|m| m.contains(says)),
                "{j}"
            );
        }
        let (status, _) = post_judge(router, r#"{"question":"does lifelink stack?"}"#).await?;
        assert_eq!(status, StatusCode::OK);
        Ok(())
    }

    /// The token gate is scoped to `/mcp` by merge order: the web routes and
    /// the SPA fallback stay open, every method on `/mcp` is gated, and
    /// without the MCP router `/mcp` is just another SPA path.
    #[tokio::test]
    async fn the_mcp_gate_covers_only_mcp() -> Res {
        use axum::http::Method;
        const TOKEN: &str = "0123456789abcdef0123456789abcdef";
        // A real dist dir, so the SPA fallback answers 200 and proves it survived the merge.
        let dist = std::env::temp_dir().join(format!("judge-api-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dist)?;
        std::fs::write(
            dist.join("index.html"),
            "<!doctype html><title>judge</title>",
        )?;
        let (web, _) = test_app_with_dist(10, &dist);
        let (bare_web, _) = test_app_with_dist(10, &dist);
        let router = web.merge(crate::mcp::gated(crate::mcp::tests::Echo, TOKEN, None));
        let send = |router: Router, method: Method, path: &str, auth: Option<&str>| {
            let mut req = Request::builder().method(method).uri(path);
            if let Some(a) = auth {
                req = req.header("authorization", a);
            }
            let req = req.body(Body::empty());
            async move { Ok::<_, Box<dyn std::error::Error>>(router.oneshot(req?).await?.status()) }
        };
        // `/` is answered by the fallback (`ServeDir`) alone: a router that lost
        // it in the merge would 404 here.
        assert_eq!(
            send(bare_web, Method::GET, "/", None).await?,
            StatusCode::OK,
            "unmerged web fallback"
        );
        assert_eq!(
            send(router.clone(), Method::GET, "/api/health", None).await?,
            StatusCode::OK
        );
        assert_eq!(
            send(router.clone(), Method::GET, "/", None).await?,
            StatusCode::OK,
            "web fallback survived the merge"
        );
        for method in [Method::POST, Method::GET, Method::DELETE, Method::OPTIONS] {
            assert_eq!(
                send(router.clone(), method.clone(), "/mcp", None).await?,
                StatusCode::UNAUTHORIZED,
                "{method}"
            );
        }
        let bearer = format!("Bearer {TOKEN}");
        assert_eq!(
            send(router.clone(), Method::POST, "/mcp", Some(&bearer)).await?,
            StatusCode::OK
        );
        assert_eq!(
            send(router, Method::DELETE, "/mcp", Some(&bearer)).await?,
            StatusCode::OK
        );
        let (bare, _) = test_app(10);
        assert_ne!(
            send(bare, Method::POST, "/mcp", None).await?,
            StatusCode::UNAUTHORIZED,
            "no token configured: no gate"
        );
        Ok(())
    }

    /// The point of the opt-in: an interface nobody named is not mounted, and the
    /// paths behind it are not answered by something else standing in.
    #[tokio::test]
    async fn an_interface_left_off_is_not_mounted() -> Res {
        let dist = std::env::temp_dir().join(format!("judge-api-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dist)?;
        std::fs::write(
            dist.join("index.html"),
            "<!doctype html><title>judge</title>",
        )?;

        // --api alone: the question route answers and the page is absent, even
        // though WEB_DIST points at a real build.
        let (api_only, _) =
            test_app_serving(10, &dist, &Interfaces::of(&nonempty![Interface::Api]));
        let (status, j) =
            post_judge(api_only.clone(), r#"{"question":"does lifelink stack?"}"#).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(j.get("kind").and_then(|k| k.as_str()), Some("answer"));
        let res = api_only
            .oneshot(Request::get("/").body(Body::empty())?)
            .await?;
        assert_eq!(
            res.status(),
            StatusCode::NOT_FOUND,
            "a built page must not be served without --web"
        );

        // --web alone: the page is served and the route that spends money is
        // not routed at all.
        let (web_only, store) =
            test_app_serving(10, &dist, &Interfaces::of(&nonempty![Interface::Web]));
        let res = web_only
            .clone()
            .oneshot(Request::get("/").body(Body::empty())?)
            .await?;
        assert_eq!(res.status(), StatusCode::OK);
        let (status, _) = post_judge(web_only, r#"{"question":"does lifelink stack?"}"#).await?;
        assert_ne!(
            status,
            StatusCode::OK,
            "POST /api/judge must not be answered without --api"
        );
        assert!(persisted(&store).is_empty());
        std::fs::remove_dir_all(&dist)?;
        Ok(())
    }

    /// The admin pages and their API exist on the admin listener only: the
    /// network roles' listener answers them 404 (JSON, never the page),
    /// whatever token a request carries and whatever interfaces are on.
    #[tokio::test]
    async fn the_admin_routes_are_not_on_the_main_listener() -> Res {
        let dist = std::env::temp_dir().join(format!("judge-api-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dist)?;
        std::fs::write(
            dist.join("index.html"),
            "<!doctype html><title>judge</title>",
        )?;
        for set in [
            nonempty![Interface::Api, Interface::Web],
            nonempty![Interface::Api],
            nonempty![Interface::Web, Interface::Mcp],
        ] {
            let (router, _) = test_app_serving(10, &dist, &Interfaces::of(&set));
            for path in [
                "/admin",
                "/admin/",
                "/admin/calls/x",
                "/admin/api/calls",
                "/admin/api/usage",
            ] {
                let req = Request::get(path)
                    .header("authorization", "Bearer 0123456789abcdef0123456789abcdef")
                    .body(Body::empty())?;
                let res = router.clone().oneshot(req).await?;
                assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path} on {set:?}");
                let bytes = res.into_body().collect().await?.to_bytes();
                assert!(
                    !String::from_utf8_lossy(&bytes).contains("<title>"),
                    "{path} served the page"
                );
            }
        }
        std::fs::remove_dir_all(&dist)?;
        Ok(())
    }

    /// `/api/health` is not an interface: the compose healthcheck and the
    /// tunnel's readiness read it whatever the operator switched off.
    #[tokio::test]
    async fn health_is_served_whatever_is_switched_off() -> Res {
        for set in [
            nonempty![Interface::Api],
            nonempty![Interface::Web],
            nonempty![Interface::Mcp],
        ] {
            let (router, _) =
                test_app_serving(10, Path::new("does-not-exist"), &Interfaces::of(&set));
            let res = router
                .oneshot(Request::get("/api/health").body(Body::empty())?)
                .await?;
            assert_eq!(res.status(), StatusCode::OK);
        }
        Ok(())
    }

    /// The source offer is owed on every interface, so `/api/about` sits beside
    /// `/api/health` outside the opt-in set, and carries what the offer
    /// holds: the repository, the commit and its link, and the notice.
    #[tokio::test]
    async fn about_is_served_whatever_is_switched_off_and_carries_the_offer() -> Res {
        for set in [
            nonempty![Interface::Api],
            nonempty![Interface::Web],
            nonempty![Interface::Mcp],
        ] {
            let (router, _) =
                test_app_serving(10, Path::new("does-not-exist"), &Interfaces::of(&set));
            let res = router
                .oneshot(Request::get("/api/about").body(Body::empty())?)
                .await?;
            assert_eq!(res.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(res.into_body(), 4096).await?;
            let j: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(
                j.get("repository"),
                Some(&serde_json::json!(judge_core::source::DEFAULT_REPOSITORY))
            );
            assert_eq!(j.get("commit"), Some(&serde_json::Value::Null));
            assert_eq!(
                j.get("license"),
                Some(&serde_json::json!("AGPL-3.0-or-later"))
            );
            assert_eq!(
                j.get("operator_email"),
                Some(&serde_json::json!("judge@example.org"))
            );
            assert_eq!(j.get("operator_discord"), Some(&serde_json::Value::Null));
            assert!(
                j.get("notice")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|n| n.contains(judge_core::source::COPYRIGHT)
                        && n.contains("judge@example.org")),
                "{j}"
            );
        }
        Ok(())
    }

    /// Serves one public call (id 1) and a page holding it.
    struct StubFeed;

    fn stub_entry() -> judge_bot::feed::Entry {
        judge_bot::feed::Entry {
            id: CallId::new(Uuid::from_u128(1)),
            asked_at: "2026-10-18T12:00:00Z".into(),
            asked: judge_bot::feed::Asked::Discord,
            asker: Some("alice".into()),
            question: "does trample stack?".into(),
            answer: "No.".into(),
            confidence: Confidence::High,
            source: Source::Cr,
            cr_version: "20260819".into(),
            citations: vec![],
            cards: vec![],
            ratings: judge_bot::feed::Ratings {
                judge: Some(Score::Incorrect),
                web: judge_bot::feed::Counts {
                    correct: 0,
                    incorrect: 2,
                },
                ..judge_bot::feed::Ratings::default()
            },
            comments: None,
            retired: None,
            depth: judge_core::Depth::ROOT,
            reply_to: None,
            replies: 1,
        }
    }

    /// A public reply (id 3) to [`stub_entry`].
    fn stub_reply() -> judge_bot::feed::Entry {
        judge_bot::feed::Entry {
            id: CallId::new(Uuid::from_u128(3)),
            question: "not even with two instances?".into(),
            depth: judge_core::Depth::ROOT.next(),
            reply_to: Some(judge_bot::feed::Parent {
                id: CallId::new(Uuid::from_u128(1)),
                question: Some("does trample stack?".into()),
            }),
            replies: 0,
            ..stub_entry()
        }
    }

    #[async_trait]
    impl PublicCalls for StubFeed {
        async fn page(
            &self,
            _filter: &judge_bot::feed::Filter,
            after: Option<judge_bot::feed::Cursor>,
        ) -> Result<judge_bot::feed::Page, JudgeError> {
            Ok(judge_bot::feed::Page {
                entries: if after.is_none() {
                    vec![stub_entry()]
                } else {
                    vec![]
                },
                next: after
                    .is_none()
                    .then(|| "1.00000000000000000000000000000001".parse().ok())
                    .flatten(),
                names: judge_bot::feed::Names::default(),
            })
        }

        async fn call(&self, id: CallId) -> Result<Option<judge_bot::feed::Thread>, JudgeError> {
            let names = judge_bot::feed::Names::default();
            Ok(if id == CallId::new(Uuid::from_u128(1)) {
                Some(judge_bot::feed::Thread {
                    entry: stub_entry(),
                    earlier: vec![],
                    later: vec![stub_reply()],
                    names,
                })
            } else if id == CallId::new(Uuid::from_u128(3)) {
                Some(judge_bot::feed::Thread {
                    entry: stub_reply(),
                    earlier: vec![stub_entry()],
                    later: vec![],
                    names,
                })
            } else {
                None
            })
        }
    }

    /// The web page with the feed served from [`StubFeed`] (or not), open
    /// or closed for an upgrade.
    fn feed_app(feed: bool, availability: Availability) -> Router {
        let store = Arc::new(StubStore::default());
        let cfg = test_cfg(10, Path::new("does-not-exist"));
        let app = App::new(
            stub_deps(),
            store as Arc<dyn CallStore>,
            &cfg,
            SourceOffer::upstream(judge_core::Commit::Unknown),
            test_operator(),
        )
        .with_availability(availability);
        let app = if feed {
            app.with_public_calls(Arc::new(StubFeed))
        } else {
            app
        };
        router(
            Arc::new(app),
            &Interfaces::of(&nonempty![Interface::Web]),
            Path::new("does-not-exist"),
        )
    }

    async fn get_json(
        router: &Router,
        path: &str,
    ) -> Result<(StatusCode, serde_json::Value), Box<dyn std::error::Error>> {
        let res = router
            .clone()
            .oneshot(Request::get(path).body(Body::empty())?)
            .await?;
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 16).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    fn kind(j: &serde_json::Value) -> Option<&str> {
        j.get("kind").and_then(serde_json::Value::as_str)
    }

    #[tokio::test]
    async fn the_feed_pages_and_a_call_has_its_own_address() -> Res {
        let app = feed_app(true, Availability::open());
        let (status, j) = get_json(&app, "/api/feed").await?;
        assert_eq!(status, StatusCode::OK, "{j}");
        let first = j.pointer("/entries/0").ok_or("an entry")?;
        assert_eq!(first.get("interface"), Some(&serde_json::json!("discord")));
        assert_eq!(first.get("asker"), Some(&serde_json::json!("alice")));
        assert_eq!(
            first.pointer("/ratings/judge"),
            Some(&serde_json::json!("incorrect"))
        );
        assert_eq!(
            first.pointer("/ratings/web/incorrect"),
            Some(&serde_json::json!(2)),
            "the web's counts sent apart: {first}"
        );
        assert_eq!(
            first.pointer("/ratings/discord/incorrect"),
            Some(&serde_json::json!(0))
        );
        assert!(first.get("comments").is_none(), "no comments unless shown");
        assert!(
            first.pointer("/ratings/web/partial").is_none(),
            "two verdicts: {first}"
        );
        assert!(first.get("asker_id").is_none(), "{first}");
        let next = j
            .get("next")
            .and_then(serde_json::Value::as_str)
            .ok_or("next")?;
        let (status, j) = get_json(
            &app,
            &format!("/api/feed?cursor={next}&interface=discord&user=@alice"),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{j}");
        assert_eq!(j.get("next"), Some(&serde_json::Value::Null));

        let one = Uuid::from_u128(1);
        let (status, j) = get_json(&app, &format!("/api/calls/{one}")).await?;
        assert_eq!(status, StatusCode::OK, "{j}");
        assert_eq!(j.get("id"), Some(&serde_json::json!(one)));
        for missing in [Uuid::from_u128(2).to_string(), "not-a-call".to_owned()] {
            let (status, j) = get_json(&app, &format!("/api/calls/{missing}")).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
            assert_eq!(kind(&j), Some("error"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_feed_query_that_does_not_read_is_a_400() -> Res {
        let app = feed_app(true, Availability::open());
        let long = format!("q={}", "x".repeat(judge_bot::feed::MAX_SEARCH_CHARS + 1));
        for q in [
            "cursor=nope",
            "interface=telegram",
            "user=not%20a%20name",
            "user=@@alice",
            "cursor=1.2.3",
            long.as_str(),
        ] {
            let (status, j) = get_json(&app, &format!("/api/feed?{q}")).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{q}: {j}");
            assert_eq!(kind(&j), Some("error"), "{q}");
        }
        Ok(())
    }

    /// `JUDGE_FEED=false` (no reader): no endpoints, a JSON 404 rather than
    /// the page, and `/api/about` says so.
    #[tokio::test]
    async fn a_feed_turned_off_is_not_served_and_about_says_so() -> Res {
        for on in [true, false] {
            let app = feed_app(on, Availability::open());
            let (_, about) = get_json(&app, "/api/about").await?;
            assert_eq!(about.get("feed"), Some(&serde_json::json!(on)));
            assert!(
                about.get("repository").is_some(),
                "the offer is flattened in"
            );
            if !on {
                for path in [
                    "/api/feed",
                    "/api/calls/00000000-0000-0000-0000-000000000001",
                ] {
                    let (status, j) = get_json(&app, path).await?;
                    assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
                    assert_eq!(kind(&j), Some("error"), "{path}");
                }
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn feed_reads_wait_out_an_upgrade_and_have_their_own_limit() -> Res {
        let closed = feed_app(true, Availability::upgrading());
        let (status, j) = get_json(&closed, "/api/feed").await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(kind(&j), Some("maintenance"));

        // The question limit is 10 here; reads are counted apart.
        let app = feed_app(true, Availability::open());
        for _ in 0..crate::feed::READ_LIMIT {
            assert_eq!(get_json(&app, "/api/feed").await?.0, StatusCode::OK);
        }
        let (status, j) = get_json(&app, "/api/calls/00000000-0000-0000-0000-000000000001").await?;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(kind(&j), Some("rate_limited"));
        Ok(())
    }

    /// A call's page carries the rest of its conversation: what it follows
    /// and what replies to it, each entry naming what it replies to.
    #[tokio::test]
    async fn a_calls_page_carries_its_conversation() -> Res {
        let app = feed_app(true, Availability::open());
        let one = Uuid::from_u128(1);
        let (status, j) = get_json(&app, &format!("/api/calls/{one}")).await?;
        assert_eq!(status, StatusCode::OK, "{j}");
        assert_eq!(j.get("depth"), Some(&serde_json::json!(1)));
        assert_eq!(j.get("replies"), Some(&serde_json::json!(1)));
        assert_eq!(j.get("reply_to"), None, "a question replies to nothing");
        assert_eq!(j.get("earlier"), Some(&serde_json::json!([])));
        assert_eq!(
            j.pointer("/later/0/reply_to"),
            Some(&serde_json::json!({ "id": one, "question": "does trample stack?" }))
        );
        let (status, j) = get_json(&app, &format!("/api/calls/{}", Uuid::from_u128(3))).await?;
        assert_eq!(status, StatusCode::OK, "{j}");
        assert_eq!(j.get("depth"), Some(&serde_json::json!(2)));
        assert_eq!(j.pointer("/reply_to/id"), Some(&serde_json::json!(one)));
        assert_eq!(j.pointer("/earlier/0/id"), Some(&serde_json::json!(one)));
        assert_eq!(j.get("later"), Some(&serde_json::json!([])));
        // The feed's entries carry the same fields.
        let (_, feed) = get_json(&app, "/api/feed").await?;
        assert_eq!(
            feed.pointer("/entries/0/depth"),
            Some(&serde_json::json!(1))
        );
        Ok(())
    }

    /// A dashboard that resolves its span against a fixed today and
    /// remembers the last query, showing cost and models as told.
    struct StubStats {
        disclosure: judge_bot::db::stats::Disclosure,
        last: Mutex<Option<judge_bot::db::stats::PublicQuery>>,
    }

    #[async_trait]
    impl PublicStats for StubStats {
        fn disclosure(&self) -> judge_bot::db::stats::Disclosure {
            self.disclosure
        }

        async fn dashboard(
            &self,
            q: &judge_bot::db::stats::PublicQuery,
        ) -> Result<judge_bot::db::stats::Dashboard, judge_bot::db::stats::StatsError> {
            use judge_bot::db::stats::{Dashboard, Date, RatingMix};
            let today = Date::parse("2026-10-20").ok_or_else(|| {
                judge_bot::db::stats::StatsError::Store(JudgeError::Upstream(anyhow::anyhow!(
                    "today"
                )))
            })?;
            let range = q.span.resolve(today)?;
            *self
                .last
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(q.clone());
            Ok(Dashboard {
                from: range.from().to_string(),
                to: range.to().to_string(),
                window_days: None,
                questions: 0,
                askers: 0,
                interfaces: vec![],
                by_day: vec![],
                outcomes: None,
                ratings: RatingMix::default(),
                categories: vec![],
                cards: vec![],
                top_askers: vec![],
                cost: None,
                models: None,
            })
        }
    }

    /// The web page with the dashboard served from a [`StubStats`] showing
    /// what `disclosure` says (or not served), open or closed.
    fn stats_app(
        disclosure: Option<judge_bot::db::stats::Disclosure>,
        availability: Availability,
    ) -> (Router, Option<Arc<StubStats>>) {
        let store = Arc::new(StubStore::default());
        let cfg = test_cfg(10, Path::new("does-not-exist"));
        let app = App::new(
            stub_deps(),
            store as Arc<dyn CallStore>,
            &cfg,
            SourceOffer::upstream(judge_core::Commit::Unknown),
            test_operator(),
        )
        .with_availability(availability)
        .with_public_calls(Arc::new(StubFeed));
        let stub = disclosure.map(|disclosure| {
            Arc::new(StubStats {
                disclosure,
                last: Mutex::new(None),
            })
        });
        let app = match &stub {
            Some(s) => app.with_public_stats(Arc::clone(s) as Arc<dyn PublicStats>),
            None => app,
        };
        (
            router(
                Arc::new(app),
                &Interfaces::of(&nonempty![Interface::Web]),
                Path::new("does-not-exist"),
            ),
            stub,
        )
    }

    fn disclosure(cost: bool, models: bool) -> judge_bot::db::stats::Disclosure {
        judge_bot::db::stats::Disclosure::parse(
            Some(if cost { "true" } else { "false" }),
            Some(if models { "true" } else { "false" }),
        )
        .unwrap_or_default()
    }

    /// `/api/about` says whether the dashboard is served and what it shows;
    /// unserved, `/api/stats` is the JSON 404.
    #[tokio::test]
    async fn about_says_which_public_stats_exist() -> Res {
        for (served, expect) in [
            (None, serde_json::Value::Null),
            (
                Some(disclosure(false, false)),
                serde_json::json!({"cost": false, "models": false}),
            ),
            (
                Some(disclosure(true, false)),
                serde_json::json!({"cost": true, "models": false}),
            ),
            (
                Some(disclosure(false, true)),
                serde_json::json!({"cost": false, "models": true}),
            ),
        ] {
            let (app, _) = stats_app(served, Availability::open());
            let (_, about) = get_json(&app, "/api/about").await?;
            assert_eq!(about.get("stats"), Some(&expect));
            let (status, j) = get_json(&app, "/api/stats").await?;
            if served.is_some() {
                assert_eq!(status, StatusCode::OK, "{j}");
                assert_eq!(j.get("to"), Some(&serde_json::json!("2026-10-20")));
                assert_eq!(j.get("from"), Some(&serde_json::json!("2026-09-21")));
            } else {
                assert_eq!(status, StatusCode::NOT_FOUND);
                assert_eq!(kind(&j), Some("error"));
            }
        }
        Ok(())
    }

    /// A model filter where models are not shown is refused, not ignored;
    /// shown, it reaches the report. Every other parameter is checked.
    #[tokio::test]
    async fn the_model_filter_needs_public_models_and_bad_queries_are_400s() -> Res {
        let (hidden, _) = stats_app(Some(disclosure(true, false)), Availability::open());
        let (status, j) = get_json(&hidden, "/api/stats?model=claude-opus-5-6").await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{j}");
        assert_eq!(kind(&j), Some("error"));

        let (shown, stub) = stats_app(Some(disclosure(false, true)), Availability::open());
        let (status, j) = get_json(
            &shown,
            "/api/stats?model=claude-opus-5-6&interface=discord&user=@alice&from=2026-10-01&to=2026-10-10",
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{j}");
        let last = stub
            .as_ref()
            .and_then(|s| s.last.lock().ok().and_then(|l| l.clone()))
            .ok_or("a query reached the report")?;
        assert!(last.model.is_some());
        assert_eq!(last.asked, Some(judge_bot::feed::Asked::Discord));
        assert_eq!(last.user.as_ref().map(AsRef::<str>::as_ref), Some("alice"));
        assert_eq!(j.get("from"), Some(&serde_json::json!("2026-10-01")));

        for q in [
            "from=2026-02-30",
            "to=yesterday",
            "days=0",
            "days=367",
            "days=many",
            "from=2026-10-10&to=2026-10-01",
            "from=2025-01-01&to=2026-10-01",
            "interface=telegram",
            "user=not%20a%20name",
            "user=@@alice",
        ] {
            let (status, j) = get_json(&shown, &format!("/api/stats?{q}")).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{q}: {j}");
            assert_eq!(kind(&j), Some("error"), "{q}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn stats_reads_wait_out_an_upgrade_and_have_their_own_limit() -> Res {
        let (closed, _) = stats_app(Some(disclosure(false, false)), Availability::upgrading());
        let (status, j) = get_json(&closed, "/api/stats").await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(kind(&j), Some("maintenance"));

        let (app, _) = stats_app(Some(disclosure(false, false)), Availability::open());
        for _ in 0..crate::stats::READ_LIMIT {
            assert_eq!(get_json(&app, "/api/stats").await?.0, StatusCode::OK);
        }
        let (status, j) = get_json(&app, "/api/stats").await?;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(kind(&j), Some("rate_limited"));
        // The feed's reads are counted apart.
        assert_eq!(get_json(&app, "/api/feed").await?.0, StatusCode::OK);
        Ok(())
    }

    /// End to end over a database: one public call and one private, each
    /// with a run. Cost and model fields are absent unless their setting is
    /// on, and never count the private call.
    #[sqlx::test(migrator = "judge_bot::MIGRATOR")]
    async fn the_endpoint_sends_cost_and_models_only_when_set(pool: sqlx::PgPool) -> Res {
        for private in [false, true] {
            let call: Uuid = sqlx::query_scalar(
                "INSERT INTO calls (thread_id, interface, private, question, answer, category, \
                 source, confidence, cr_version) VALUES ('t', 'mcp', $1, 'q', 'a', 'combat', 'cr', \
                 'high', '20260819') RETURNING id",
            )
            .bind(private)
            .fetch_one(&pool)
            .await?;
            let run: Uuid = sqlx::query_scalar(
                "INSERT INTO judge_runs (started_at, interface, private, outcome, retried, \
                 tool_round, call_id) VALUES (now(), 'mcp', $1, 'answered', false, false, $2) \
                 RETURNING id",
            )
            .bind(private)
            .bind(call)
            .fetch_one(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO judge_run_charges (run_id, seq, stage, provider, model, input_tokens, \
                 output_tokens, cache_read_tokens, cache_write_tokens, micro_usd, cost_estimated) \
                 VALUES ($1, 0, 'synthesis', 'anthropic', $2, 1, 1, 0, 0, $3, false)",
            )
            .bind(run)
            .bind(if private {
                "secret-model"
            } else {
                "claude-opus-5-6"
            })
            .bind(if private { 9_000_000_i64 } else { 20_000 })
            .execute(&pool)
            .await?;
        }
        for (cost, models) in [(false, false), (true, false), (false, true), (true, true)] {
            let shown = disclosure(cost, models);
            let store = Arc::new(StubStore::default());
            let cfg = test_cfg(10, Path::new("does-not-exist"));
            let app = App::new(
                stub_deps(),
                store as Arc<dyn CallStore>,
                &cfg,
                SourceOffer::upstream(judge_core::Commit::Unknown),
                test_operator(),
            )
            .with_public_stats(Arc::new(crate::stats::PgPublicStats::new(
                pool.clone(),
                None,
                shown,
            )));
            let app = router(
                Arc::new(app),
                &Interfaces::of(&nonempty![Interface::Web]),
                Path::new("does-not-exist"),
            );
            let (status, j) = get_json(&app, "/api/stats?days=7").await?;
            assert_eq!(status, StatusCode::OK, "{j}");
            assert_eq!(j.get("questions"), Some(&serde_json::json!(1)), "{j}");
            assert_eq!(j.get("cost").is_some(), cost, "{j}");
            assert_eq!(j.get("models").is_some(), models, "{j}");
            assert!(!j.to_string().contains("secret-model"), "{j}");
            if cost {
                assert_eq!(
                    j.pointer("/cost/usd"),
                    Some(&serde_json::json!(0.02)),
                    "{j}"
                );
            }
            let (status, _) = get_json(&app, "/api/stats?model=secret-model").await?;
            assert_eq!(
                status,
                if models {
                    StatusCode::OK
                } else {
                    StatusCode::BAD_REQUEST
                }
            );
        }
        Ok(())
    }

    /// Keeps each rater's rating, as the database's upsert does.
    #[derive(Default)]
    struct RatingStore {
        ratings: Mutex<Vec<(CallId, judge_core::Rater, judge_core::Rating)>>,
        /// Reads miss every rating, as a read can that loses a race to a
        /// write from the same session.
        stale_reads: bool,
    }

    impl RatingStore {
        fn of(
            &self,
            call: CallId,
            id: judge_core::RaterId,
        ) -> Option<(judge_core::Rater, judge_core::Rating)> {
            self.ratings
                .lock()
                .ok()?
                .iter()
                .find(|(c, r, _)| *c == call && r.id() == id)
                .map(|(_, r, g)| (r.clone(), g.clone()))
        }
    }

    /// A stored rating as a read gives it.
    fn earlier(rating: &judge_core::Rating) -> judge_core::Earlier {
        judge_core::Earlier {
            score: rating.score,
            comment: rating.comment.as_ref().map(ToString::to_string),
        }
    }

    #[async_trait]
    impl CallStore for RatingStore {
        async fn comment(
            &self,
            call: CallId,
            rater: &judge_core::Rater,
            score: Score,
            comment: Option<&judge_core::FeedbackText>,
            replace: bool,
        ) -> Result<judge_core::Commented, JudgeError> {
            use judge_core::Commented;
            let mut all = self
                .ratings
                .lock()
                .map_err(|_| JudgeError::Upstream(anyhow::anyhow!("poisoned")))?;
            let Some((_, _, on_record)) = all
                .iter_mut()
                .find(|(c, r, _)| *c == call && r.id() == rater.id())
            else {
                return Ok(Commented::Refused(None));
            };
            if on_record.score != score {
                return Ok(Commented::Refused(Some(earlier(on_record))));
            }
            let done = match (&on_record.comment, comment) {
                (None, None) => return Ok(Commented::Unchanged),
                (Some(old), Some(new)) if old == new => return Ok(Commented::Set),
                (Some(_), _) if !replace => {
                    return Ok(Commented::Refused(Some(earlier(on_record))));
                }
                (_, Some(_)) => Commented::Set,
                (Some(_), None) => Commented::Removed,
            };
            on_record.comment = comment.cloned();
            Ok(done)
        }
        async fn persist(
            &self,
            _q: &Question,
            _origin: &Origin,
            _v: &Verdict<Validated>,
            _ctx: &Context,
            _t: &Tally,
        ) -> Result<CallId, JudgeError> {
            Err(JudgeError::Upstream(anyhow::anyhow!("unused")))
        }
        async fn rate(
            &self,
            call: CallId,
            rater: &judge_core::Rater,
            rating: &judge_core::Rating,
        ) -> Result<judge_core::Rated, JudgeError> {
            let mut all = self
                .ratings
                .lock()
                .map_err(|_| JudgeError::Upstream(anyhow::anyhow!("poisoned")))?;
            all.retain(|(c, r, _)| !(*c == call && r.id() == rater.id()));
            all.push((call, rater.clone(), rating.clone()));
            Ok(judge_core::Rated::Recorded)
        }
        async fn earlier_rating(
            &self,
            call: CallId,
            rater: judge_core::RaterId,
        ) -> Result<Option<judge_core::Earlier>, JudgeError> {
            if self.stale_reads {
                return Ok(None);
            }
            Ok(self.of(call, rater).map(|(_, g)| earlier(&g)))
        }
        async fn rate_if_new(
            &self,
            call: CallId,
            rater: &judge_core::Rater,
            rating: &judge_core::Rating,
        ) -> Result<judge_core::RatedNew, JudgeError> {
            if let Some((_, g)) = self.of(call, rater.id()) {
                return Ok(judge_core::RatedNew::Taken(earlier(&g)));
            }
            self.rate(call, rater, rating).await?;
            Ok(judge_core::RatedNew::Recorded)
        }
        async fn history(
            &self,
            _thread: &str,
            _n: usize,
            _scope: HistoryScope,
        ) -> Result<Vec<Qa>, JudgeError> {
            Ok(vec![])
        }
        async fn chain(
            &self,
            _c: judge_core::CallId,
        ) -> Result<Option<judge_core::Chain>, JudgeError> {
            Ok(None)
        }
        async fn forget_user(&self, _user: &str) -> Result<judge_core::Forgotten, JudgeError> {
            Ok(judge_core::Forgotten::default())
        }
        async fn record_failure(
            &self,
            _failed: &judge_core::FailedCall,
        ) -> Result<judge_core::FailedCallId, JudgeError> {
            Ok(judge_core::FailedCallId(1))
        }
        async fn record_run(&self, _run: &RunRecord) -> Result<(), JudgeError> {
            Ok(())
        }
    }

    /// Call 1 is public and in the window; nothing else is.
    struct OneRateable;
    #[async_trait]
    impl crate::rating::Rateable for OneRateable {
        async fn rateable(&self, id: CallId) -> Result<bool, JudgeError> {
            Ok(id == CallId::new(Uuid::from_u128(1)))
        }
        async fn visible(&self, ids: &[CallId]) -> Result<bool, JudgeError> {
            // Calls 1 and 5 are on the public pages; call 8 is not.
            Ok(ids
                .iter()
                .all(|id| matches!(id.into_inner().as_u128(), 1 | 5)))
        }
    }

    const ONE: &str = "/api/calls/00000000-0000-0000-0000-000000000001/feedback";
    const SESSION: &str = "11111111-1111-1111-1111-111111111111";

    fn rating_app(
        availability: Availability,
        client_ip: ClientIpSource,
        interfaces: &[Interface],
    ) -> (Router, Arc<RatingStore>) {
        rating_app_over(
            RatingStore::default(),
            availability,
            client_ip,
            interfaces,
            false,
        )
    }

    fn rating_app_over(
        store: RatingStore,
        availability: Availability,
        client_ip: ClientIpSource,
        interfaces: &[Interface],
        public_feedback: bool,
    ) -> (Router, Arc<RatingStore>) {
        let store = Arc::new(store);
        let mut cfg = test_cfg(10, Path::new("does-not-exist"));
        cfg.client_ip = client_ip;
        let app = App::new(
            stub_deps(),
            Arc::clone(&store) as Arc<dyn CallStore>,
            &cfg,
            SourceOffer::upstream(judge_core::Commit::Unknown),
            test_operator(),
        )
        .with_availability(availability)
        .with_ratings(Arc::new(OneRateable))
        .with_public_feedback(public_feedback);
        let set = NonEmpty::from_vec(interfaces.to_vec()).unwrap_or(nonempty![Interface::Api]);
        (
            router(Arc::new(app), &Interfaces::of(&set), &cfg.web_dist),
            store,
        )
    }

    async fn post_rating(
        router: &Router,
        path: &str,
        body: &serde_json::Value,
        headers: &[(&str, &str)],
    ) -> Result<(StatusCode, serde_json::Value), Box<dyn std::error::Error>> {
        let mut req = Request::post(path).header("content-type", "application/json");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let res = router
            .clone()
            .oneshot(req.body(Body::from(body.to_string()))?)
            .await?;
        let status = res.status();
        let bytes = res.into_body().collect().await?.to_bytes();
        Ok((status, serde_json::from_slice(&bytes).unwrap_or_default()))
    }

    fn web_rater() -> judge_core::RaterId {
        judge_core::RaterId::Web(Uuid::from_u128(0x1111_1111_1111_1111_1111_1111_1111_1111))
    }

    /// The server decides when a rating replaces another: without
    /// `replace: true` an earlier rating is a 409 and nothing is written,
    /// whatever the client did; a bare Correct over Correct changes
    /// nothing, and a comment added to it is a change to confirm.
    #[tokio::test]
    async fn a_web_rating_replaces_another_only_when_confirmed() -> Res {
        let (app, store) = rating_app(
            Availability::open(),
            ClientIpSource::PeerAddr,
            &[Interface::Api],
        );
        let call = CallId::new(Uuid::from_u128(1));
        let incorrect = serde_json::json!({
            "session_id": SESSION, "score": "incorrect",
            "comment": "  Not Bob. ", "name": "Jaya",
        });
        let (status, j) =
            post_rating(&app, ONE, &incorrect, &[("user-agent", "TestBrowser/1")]).await?;
        assert_eq!(status, StatusCode::OK, "{j}");
        assert_eq!(kind(&j), Some("rated"));
        assert_eq!(j.get("replaced"), Some(&serde_json::Value::Null));
        let (rater, rating) = store.of(call, web_rater()).ok_or("stored")?;
        let judge_core::Rater::Web {
            name,
            ip,
            user_agent,
            ..
        } = rater
        else {
            return Err("a web rater".into());
        };
        assert_eq!(name.map(|n| n.to_string()).as_deref(), Some("Jaya"));
        assert_eq!(ip, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert_eq!(
            user_agent.as_ref().map(judge_core::UserAgent::as_str),
            Some("TestBrowser/1")
        );
        assert_eq!(
            rating.comment.as_ref().map(ToString::to_string).as_deref(),
            Some("Not Bob.")
        );

        let correct = serde_json::json!({"session_id": SESSION, "score": "correct"});
        let (status, j) = post_rating(&app, ONE, &correct, &[]).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{j}");
        assert_eq!(kind(&j), Some("confirm"));
        assert_eq!(
            j.pointer("/earlier/score"),
            Some(&serde_json::json!("incorrect"))
        );
        assert_eq!(
            j.pointer("/earlier/commented"),
            Some(&serde_json::json!(true)),
            "replacing it would drop the comment: {j}"
        );
        assert_eq!(
            store.of(call, web_rater()).map(|(_, g)| g.score),
            Some(Score::Incorrect),
            "a confirmation writes nothing"
        );

        let replace =
            serde_json::json!({"session_id": SESSION, "score": "correct", "replace": true});
        let (status, j) = post_rating(&app, ONE, &replace, &[]).await?;
        assert_eq!(status, StatusCode::OK, "{j}");
        assert_eq!(j.get("replaced"), Some(&serde_json::json!("incorrect")));
        assert_eq!(
            store.of(call, web_rater()).map(|(_, g)| g.score),
            Some(Score::Correct)
        );
        // Correct again with nothing to add or take off: no write,
        // confirmed or not.
        for body in [&correct, &replace] {
            let (status, j) = post_rating(&app, ONE, body, &[]).await?;
            assert_eq!(
                (status, kind(&j)),
                (StatusCode::OK, Some("already_rated")),
                "{body}"
            );
        }
        // A comment for that Correct, which has none, replaces nothing: it
        // is written without a confirmation, onto the rating as it stands.
        let add = |comment: &str, replace: bool| {
            serde_json::json!({
                "session_id": SESSION, "score": "correct",
                "comment": comment, "replace": replace,
            })
        };
        let (status, j) = post_rating(&app, ONE, &add("also 702.19b", false), &[]).await?;
        assert_eq!((status, kind(&j)), (StatusCode::OK, Some("rated")), "{j}");
        assert_eq!(j.get("replaced"), Some(&serde_json::Value::Null));
        let stored = || {
            store
                .of(call, web_rater())
                .map(|(_, g)| (g.score, g.comment.map(|c| c.to_string())))
        };
        assert_eq!(
            stored(),
            Some((Score::Correct, Some("also 702.19b".to_owned())))
        );
        // The same words again (a retry) replace nothing: no question.
        let (status, j) = post_rating(&app, ONE, &add("also 702.19b", false), &[]).await?;
        assert_eq!((status, kind(&j)), (StatusCode::OK, Some("rated")), "{j}");
        // Another comment over it is a change: asked about, then written.
        let (status, j) = post_rating(&app, ONE, &add("and 702.19c", false), &[]).await?;
        assert_eq!(
            (status, kind(&j)),
            (StatusCode::CONFLICT, Some("confirm")),
            "{j}"
        );
        assert_eq!(
            j.pointer("/earlier/commented"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(
            stored(),
            Some((Score::Correct, Some("also 702.19b".to_owned()))),
            "nothing written unconfirmed"
        );
        let (status, j) = post_rating(&app, ONE, &add("and 702.19c", true), &[]).await?;
        assert_eq!((status, kind(&j)), (StatusCode::OK, Some("rated")), "{j}");
        assert_eq!(
            stored(),
            Some((Score::Correct, Some("and 702.19c".to_owned())))
        );
        // A bare Correct after it does not drop the comment…
        let (status, j) = post_rating(&app, ONE, &correct, &[]).await?;
        assert_eq!((status, kind(&j)), (StatusCode::OK, Some("already_rated")));
        assert_eq!(
            stored(),
            Some((Score::Correct, Some("and 702.19c".to_owned())))
        );
        // …nor does one that only confirms (a Replace answered late, after
        // the comment was written): it names no comment to take off.
        let (status, j) = post_rating(&app, ONE, &replace, &[]).await?;
        assert_eq!(
            (status, kind(&j)),
            (StatusCode::OK, Some("already_rated")),
            "{j}"
        );
        // A blank comment unconfirmed changes nothing either.
        let (status, j) = post_rating(&app, ONE, &add("  ", false), &[]).await?;
        assert_eq!(
            (status, kind(&j)),
            (StatusCode::OK, Some("already_rated")),
            "{j}"
        );
        assert_eq!(
            stored(),
            Some((Score::Correct, Some("and 702.19c".to_owned())))
        );
        // A comment is taken back by saying so: blank, and confirmed.
        let (status, j) = post_rating(&app, ONE, &add("", true), &[]).await?;
        assert_eq!((status, kind(&j)), (StatusCode::OK, Some("rated")), "{j}");
        assert_eq!(stored(), Some((Score::Correct, None)));
        Ok(())
    }

    /// Two requests from one session racing past the read: the second's
    /// write refuses to replace the first's, and the reply is the
    /// confirmation it would have had. Correct over Correct stays
    /// `already_rated`.
    #[tokio::test]
    async fn a_racing_rating_is_confirmed_not_written_over() -> Res {
        let (app, store) = rating_app_over(
            RatingStore {
                stale_reads: true,
                ..RatingStore::default()
            },
            Availability::open(),
            ClientIpSource::PeerAddr,
            &[Interface::Api],
            false,
        );
        let call = CallId::new(Uuid::from_u128(1));
        let incorrect = serde_json::json!({
            "session_id": SESSION, "score": "incorrect",
        });
        assert_eq!(
            post_rating(&app, ONE, &incorrect, &[]).await?.0,
            StatusCode::OK
        );
        let correct = serde_json::json!({"session_id": SESSION, "score": "correct"});
        let (status, j) = post_rating(&app, ONE, &correct, &[]).await?;
        assert_eq!(
            (status, kind(&j)),
            (StatusCode::CONFLICT, Some("confirm")),
            "{j}"
        );
        assert_eq!(
            store.of(call, web_rater()).map(|(_, g)| g.score),
            Some(Score::Incorrect),
            "nothing written over"
        );
        let replace =
            serde_json::json!({"session_id": SESSION, "score": "correct", "replace": true});
        assert_eq!(
            post_rating(&app, ONE, &replace, &[]).await?.0,
            StatusCode::OK
        );
        let (status, j) = post_rating(&app, ONE, &correct, &[]).await?;
        assert_eq!(
            (status, kind(&j)),
            (StatusCode::OK, Some("already_rated")),
            "{j}"
        );
        // Comments race the same way: of two sent for the same bare Correct,
        // the second is asked about, not written over the first.
        let comment = |text: &str| serde_json::json!({"session_id": SESSION, "score": "correct", "comment": text});
        let (status, j) = post_rating(&app, ONE, &comment("also 702.19b"), &[]).await?;
        assert_eq!((status, kind(&j)), (StatusCode::OK, Some("rated")), "{j}");
        let (status, j) = post_rating(&app, ONE, &comment("and 702.19c"), &[]).await?;
        assert_eq!(
            (status, kind(&j)),
            (StatusCode::CONFLICT, Some("confirm")),
            "{j}"
        );
        assert_eq!(
            store
                .of(call, web_rater())
                .and_then(|(_, g)| g.comment)
                .map(|c| c.to_string())
                .as_deref(),
            Some("also 702.19b")
        );
        // A confirmed replace found by the write, not the read, says what it
        // replaced.
        let back = serde_json::json!({
            "session_id": SESSION, "score": "incorrect", "replace": true,
        });
        let (status, j) = post_rating(&app, ONE, &back, &[]).await?;
        assert_eq!(status, StatusCode::OK, "{j}");
        assert_eq!(j.get("replaced"), Some(&serde_json::json!("correct")));
        Ok(())
    }

    /// With comments shown publicly, a rater who wrote one is told so, and
    /// the page can say it before they write one. A rating without a
    /// comment has nothing to show.
    #[tokio::test]
    async fn a_rater_is_told_when_comments_are_public() -> Res {
        for public in [false, true] {
            let (app, _) = rating_app_over(
                RatingStore::default(),
                Availability::open(),
                ClientIpSource::PeerAddr,
                &[Interface::Api],
                public,
            );
            let (_, about) = get_json(&app, "/api/about").await?;
            assert_eq!(
                about.get("public_feedback"),
                Some(&serde_json::json!(public))
            );
            // A first rating with a comment, then the comment changed: each
            // says the comment is public when it is.
            for (score, comment, replace) in [
                ("correct", None, false),
                ("incorrect", Some("it does stack"), true),
                ("incorrect", Some("see 702.19b"), true),
                ("correct", Some("also 702.19b"), true),
                ("correct", Some("and 702.19c"), true),
            ] {
                let body = serde_json::json!({
                    "session_id": SESSION, "score": score,
                    "comment": comment, "replace": replace,
                });
                let (status, j) = post_rating(&app, ONE, &body, &[]).await?;
                assert_eq!(status, StatusCode::OK, "{j}");
                let message = j
                    .get("message")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                assert_eq!(
                    message.contains("public page"),
                    public && comment.is_some(),
                    "{message}"
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_web_rating_that_does_not_read_is_a_400() -> Res {
        let (app, store) = rating_app(
            Availability::open(),
            ClientIpSource::PeerAddr,
            &[Interface::Api],
        );
        for body in [
            // What 2.x took: a third verdict, a category and two texts.
            serde_json::json!({"session_id": SESSION, "score": "partial"}),
            serde_json::json!({"session_id": SESSION, "score": "incorrect", "category": "other"}),
            serde_json::json!({"session_id": SESSION, "score": "incorrect", "wrong": "x"}),
            serde_json::json!({"session_id": SESSION, "score": "incorrect", "right": "x"}),
            // A name signs a comment.
            serde_json::json!({"session_id": SESSION, "score": "correct", "name": "Jaya"}),
            serde_json::json!({"session_id": SESSION, "score": "incorrect", "name": "Jaya",
                               "comment": "  "}),
            serde_json::json!({"session_id": SESSION, "score": "incorrect",
                               "comment": "x".repeat(2001)}),
            serde_json::json!({"session_id": SESSION, "score": "correct",
                               "comment": "a\u{0}b"}),
            serde_json::json!({"session_id": SESSION, "score": "incorrect", "comment": "x",
                               "name": "n".repeat(101)}),
            serde_json::json!({"session_id": SESSION, "score": "correct", "confirm": true}),
            serde_json::json!({"session_id": "not-a-uuid", "score": "correct"}),
            serde_json::json!({"session_id": SESSION, "score": "great"}),
            serde_json::json!({"score": "correct"}),
        ] {
            let (status, j) = post_rating(&app, ONE, &body, &[]).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {j}");
            assert_eq!(kind(&j), Some("error"), "{body}");
        }
        assert!(
            store
                .of(CallId::new(Uuid::from_u128(1)), web_rater())
                .is_none()
        );
        let huge = serde_json::json!({"session_id": SESSION, "score": "correct",
                                      "locale": "x".repeat(crate::rating::BODY_LIMIT)});
        let (status, _) = post_rating(&app, ONE, &huge, &[]).await?;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        Ok(())
    }

    /// A call the public may not read is one 404, whatever the reason; an
    /// upgrade is a 503; and ratings have a window of their own.
    #[tokio::test]
    async fn a_web_rating_is_refused_where_the_call_is_not_public() -> Res {
        let (app, _) = rating_app(
            Availability::open(),
            ClientIpSource::PeerAddr,
            &[Interface::Api],
        );
        let body = serde_json::json!({"session_id": SESSION, "score": "correct"});
        for path in [
            "/api/calls/00000000-0000-0000-0000-000000000002/feedback",
            "/api/calls/not-a-call/feedback",
        ] {
            let (status, j) = post_rating(&app, path, &body, &[]).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {j}");
        }
        let (closed, _) = rating_app(
            Availability::upgrading(),
            ClientIpSource::PeerAddr,
            &[Interface::Api],
        );
        let (status, j) = post_rating(&closed, ONE, &body, &[]).await?;
        assert_eq!(
            (status, kind(&j)),
            (StatusCode::SERVICE_UNAVAILABLE, Some("maintenance"))
        );

        let (app, _) = rating_app(
            Availability::open(),
            ClientIpSource::PeerAddr,
            &[Interface::Api],
        );
        for n in 0..crate::rating::LIMIT {
            let session = Uuid::from_u128(u128::from(n) + 100);
            let one = serde_json::json!({"session_id": session, "score": "correct"});
            assert_eq!(post_rating(&app, ONE, &one, &[]).await?.0, StatusCode::OK);
        }
        let (status, j) = post_rating(&app, ONE, &body, &[]).await?;
        assert_eq!(
            (status, kind(&j)),
            (StatusCode::TOO_MANY_REQUESTS, Some("rate_limited"))
        );
        // The questions' own window is untouched by ratings.
        let (status, _) = post_judge(app, r#"{"question":"does lifelink stack?"}"#).await?;
        assert_ne!(status, StatusCode::TOO_MANY_REQUESTS);
        Ok(())
    }

    /// The stored address is the one every limiter buckets on: behind
    /// Cloudflare, `CF-Connecting-IP`; never `X-Forwarded-For`.
    #[tokio::test]
    async fn a_web_rating_stores_the_address_the_limiters_trust() -> Res {
        let body = serde_json::json!({"session_id": SESSION, "score": "correct"});
        let call = CallId::new(Uuid::from_u128(1));
        let (cf, store) = rating_app(
            Availability::open(),
            ClientIpSource::CloudflareConnectingIp,
            &[Interface::Api],
        );
        post_rating(
            &cf,
            ONE,
            &body,
            &[
                ("cf-connecting-ip", "203.0.113.9"),
                ("x-forwarded-for", "198.51.100.1"),
            ],
        )
        .await?;
        let ip = |store: &RatingStore| match store.of(call, web_rater()) {
            Some((judge_core::Rater::Web { ip, .. }, _)) => ip,
            _ => None,
        };
        assert_eq!(ip(&store), "203.0.113.9".parse().ok());
        let (peer, store) = rating_app(
            Availability::open(),
            ClientIpSource::PeerAddr,
            &[Interface::Api],
        );
        post_rating(
            &peer,
            ONE,
            &body,
            &[
                ("x-forwarded-for", "198.51.100.1"),
                ("cf-connecting-ip", "203.0.113.9"),
            ],
        )
        .await?;
        assert_eq!(ip(&store), Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        Ok(())
    }

    /// Rating sits beside `POST /api/judge`: not served without `--api`.
    #[tokio::test]
    async fn ratings_are_served_with_the_questions() -> Res {
        let (web_only, _) = rating_app(
            Availability::open(),
            ClientIpSource::PeerAddr,
            &[Interface::Web],
        );
        let body = serde_json::json!({"session_id": SESSION, "score": "correct"});
        let (status, _) = post_rating(&web_only, ONE, &body, &[]).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        Ok(())
    }

    /// `freshness` is what the data status read, and null when it read
    /// nothing; the offer around it is served either way.
    #[tokio::test]
    async fn about_carries_the_freshness_or_null() -> Res {
        struct Fixed(Option<Freshness>);
        #[async_trait]
        impl DataStatus for Fixed {
            async fn freshness(&self) -> Option<Freshness> {
                self.0.clone()
            }
        }
        let fresh = Freshness {
            cr_version: Some(judge_core::CrVersion::try_new("20260925".to_owned())?),
            refreshed_secs_ago: Some(10_800),
            last_refresh_failed: true,
        };
        for (status, want) in [
            (
                Some(fresh),
                serde_json::json!({
                    "cr_version": "20260925",
                    "refreshed_secs_ago": 10_800,
                    "last_refresh_failed": true,
                }),
            ),
            (None, serde_json::Value::Null),
        ] {
            let app = Arc::new(
                App::new(
                    stub_deps(),
                    Arc::new(StubStore::default()),
                    &test_cfg(10, Path::new("does-not-exist")),
                    SourceOffer::upstream(judge_core::Commit::Unknown),
                    test_operator(),
                )
                .with_data_status(Arc::new(Fixed(status))),
            );
            let router = router(
                app,
                &Interfaces::of(&nonempty![Interface::Api]),
                Path::new("does-not-exist"),
            );
            let res = router
                .oneshot(Request::get("/api/about").body(Body::empty())?)
                .await?;
            assert_eq!(res.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(res.into_body(), 4096).await?;
            let j: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(j.get("freshness"), Some(&want), "{j}");
            assert!(j.get("notice").is_some(), "{j}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn health_answers_ok() -> Res {
        let (router, _) = test_app(10);
        let req = Request::get("/api/health").body(Body::empty())?;
        let res = router.oneshot(req).await?;
        assert_eq!(res.status(), StatusCode::OK);
        Ok(())
    }

    /// A probe decides the status: a failing dependency is 503 with its name
    /// in the body, so a healthcheck flips and an operator can read why.
    #[tokio::test]
    async fn health_reports_the_probe() -> Res {
        struct Fixed(Result<(), String>);
        #[async_trait]
        impl Probe for Fixed {
            async fn probe(&self) -> Result<(), String> {
                self.0.clone()
            }
        }
        for (probe, status, body) in [
            (Ok(()), StatusCode::OK, "ok"),
            (
                Err("database: connection refused".to_owned()),
                StatusCode::SERVICE_UNAVAILABLE,
                "database: connection refused",
            ),
        ] {
            let app = Arc::new(
                App::new(
                    stub_deps(),
                    Arc::new(StubStore::default()),
                    &test_cfg(10, Path::new("does-not-exist")),
                    SourceOffer::upstream(judge_core::Commit::Unknown),
                    test_operator(),
                )
                .with_probe(Arc::new(Fixed(probe))),
            );
            let router = router(
                app,
                &Interfaces::of(&nonempty![Interface::Api]),
                Path::new("does-not-exist"),
            );
            let res = router
                .oneshot(Request::get("/api/health").body(Body::empty())?)
                .await?;
            assert_eq!(res.status(), status);
            let bytes = axum::body::to_bytes(res.into_body(), 1024).await?;
            assert_eq!(std::str::from_utf8(&bytes)?, body);
        }
        Ok(())
    }

    /// While a major upgrade migrates, a question gets the maintenance reply
    /// (503, `Retry-After`), runs nothing, is stored nowhere and costs no
    /// rate allowance, and `/api/health` fails; once open, all is as before.
    #[tokio::test]
    async fn a_closed_instance_answers_with_maintenance_and_fails_health() -> Res {
        let store = Arc::new(StubStore::default());
        let availability = judge_bot::maintenance::Availability::upgrading();
        let app = Arc::new(
            App::new(
                stub_deps(),
                Arc::clone(&store) as Arc<dyn CallStore>,
                &test_cfg(1, Path::new("does-not-exist")),
                SourceOffer::upstream(judge_core::Commit::Unknown),
                test_operator(),
            )
            .with_probe(Arc::new(Maintenance(availability.clone())))
            .with_availability(availability.clone()),
        );
        let router = router(
            app,
            &Interfaces::of(&nonempty![Interface::Api]),
            Path::new("does-not-exist"),
        );
        let ask = || {
            Request::post("/api/judge")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"question":"does bolt kill bob?"}"#))
        };
        for _ in 0..3 {
            let res = router.clone().oneshot(ask()?).await?;
            assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(
                res.headers()
                    .get("retry-after")
                    .map(axum::http::HeaderValue::as_bytes),
                Some(&b"30"[..])
            );
            let bytes = axum::body::to_bytes(res.into_body(), 4096).await?;
            let body: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(body.get("kind"), Some(&"maintenance".into()), "{body}");
            assert_eq!(body.get("retry_after_secs"), Some(&30.into()));
        }
        assert!(persisted(&store).is_empty());
        let health = router
            .clone()
            .oneshot(Request::get("/api/health").body(Body::empty())?)
            .await?;
        assert_eq!(health.status(), StatusCode::SERVICE_UNAVAILABLE);
        availability.set_open();
        let health = router
            .clone()
            .oneshot(Request::get("/api/health").body(Body::empty())?)
            .await?;
        assert_eq!(health.status(), StatusCode::OK);
        // Open, and the maintenance replies took none of the one-a-window allowance.
        let res = router.oneshot(ask()?).await?;
        assert_eq!(res.status(), StatusCode::OK);
        Ok(())
    }

    #[test]
    fn client_ip_prefers_the_peer_unless_cloudflare_is_the_ingress() -> Res {
        use ClientIpSource::{CloudflareConnectingIp as Cf, PeerAddr};
        let mut headers = HeaderMap::new();
        let peer: SocketAddr = "203.0.113.9:44210".parse()?;
        assert_eq!(client_ip(&headers, Some(peer), PeerAddr), peer.ip());
        headers.insert("cf-connecting-ip", "198.51.100.7".parse()?);
        // The header only counts when the operator opted in.
        assert_eq!(client_ip(&headers, Some(peer), PeerAddr), peer.ip());
        assert_eq!(
            client_ip(&headers, Some(peer), Cf),
            "198.51.100.7".parse::<IpAddr>()?
        );
        // A garbage header falls back to the peer; no peer falls back to loopback.
        headers.insert("cf-connecting-ip", "not-an-ip".parse()?);
        assert_eq!(client_ip(&headers, Some(peer), Cf), peer.ip());
        assert_eq!(
            client_ip(&HeaderMap::new(), None, Cf),
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        );
        Ok(())
    }

    #[test]
    fn a_forged_x_forwarded_for_cannot_pick_the_rate_limit_bucket() -> Res {
        // Cloudflare appends to a caller-supplied X-Forwarded-For instead of
        // replacing it, so its first hop is whatever the caller wrote. Honouring
        // it would hand every request a fresh bucket against a paid endpoint.
        use ClientIpSource::{CloudflareConnectingIp as Cf, PeerAddr};
        let peer: SocketAddr = "203.0.113.9:44210".parse()?;
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "1.2.3.4, 203.0.113.9".parse()?);
        assert_eq!(client_ip(&headers, Some(peer), PeerAddr), peer.ip());
        assert_eq!(client_ip(&headers, Some(peer), Cf), peer.ip());
        // Even alongside a genuine CF-Connecting-IP, the forged header loses.
        headers.insert("cf-connecting-ip", "198.51.100.7".parse()?);
        assert_eq!(
            client_ip(&headers, Some(peer), Cf),
            "198.51.100.7".parse::<IpAddr>()?
        );
        Ok(())
    }

    /// `API_CLIENT_IP=proxy`: the header the bundled public site sets
    /// counts only in that mode, only from a peer beside the process, and
    /// only as a single copy. Anything else is the caller's word and falls
    /// back to the peer.
    #[test]
    fn the_proxy_header_counts_only_from_a_local_proxy_in_proxy_mode() -> Res {
        use ClientIpSource::{CloudflareConnectingIp as Cf, PeerAddr, ProxyHeader as Proxy};
        let edge: SocketAddr = "172.18.0.5:51000".parse()?;
        let client: IpAddr = "198.51.100.7".parse()?;
        let mut headers = HeaderMap::new();
        headers.insert(CLIENT_IP_HEADER, " 198.51.100.7 ".parse()?);
        assert_eq!(client_ip(&headers, Some(edge), Proxy), client);
        // The other modes never read it: a caller who sends it through the
        // tunnel or straight to the listener chooses nothing.
        assert_eq!(client_ip(&headers, Some(edge), PeerAddr), edge.ip());
        assert_eq!(client_ip(&headers, Some(edge), Cf), edge.ip());
        // Nor does proxy mode read Cloudflare's header or X-Forwarded-For.
        let mut others = HeaderMap::new();
        others.insert("cf-connecting-ip", "203.0.113.50".parse()?);
        others.insert("x-forwarded-for", "203.0.113.51".parse()?);
        assert_eq!(client_ip(&others, Some(edge), Proxy), edge.ip());
        // A proxy beside the process: on the host, the compose network, the
        // LAN, an overlay network.
        for local in [
            "127.0.0.1:1",
            "10.1.2.3:1",
            "192.168.1.50:1",
            "169.254.0.9:1",
            "100.101.102.103:1",
            "[::1]:1",
            "[fd7a:115c:a1e0::1]:1",
            "[fe80::1]:1",
            "[::ffff:172.18.0.5]:1",
        ] {
            let peer: SocketAddr = local.parse()?;
            assert_eq!(client_ip(&headers, Some(peer), Proxy), client, "{local}");
        }
        // A caller on a public address reached the listener without a
        // proxy, so the header is its own invention.
        for public in [
            "203.0.113.9:44210",
            "8.8.8.8:1",
            "100.128.0.1:1",
            "[2001:db8::1]:1",
            "[::ffff:8.8.8.8]:1",
        ] {
            let peer: SocketAddr = public.parse()?;
            assert_eq!(
                client_ip(&headers, Some(peer), Proxy),
                peer.ip(),
                "{public}"
            );
        }
        // No connect info: nothing to vouch for the header.
        assert_eq!(
            client_ip(&headers, None, Proxy),
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        );
        // A proxy that appended its copy to the caller's leaves two.
        headers.append(CLIENT_IP_HEADER, "192.0.2.1".parse()?);
        assert_eq!(client_ip(&headers, Some(edge), Proxy), edge.ip());
        // A list or garbage in one copy is not an address.
        for bad in [
            "198.51.100.7, 192.0.2.1",
            "not-an-ip",
            "198.51.100.7:443",
            "",
        ] {
            let mut one = HeaderMap::new();
            one.insert(CLIENT_IP_HEADER, bad.parse()?);
            assert_eq!(client_ip(&one, Some(edge), Proxy), edge.ip(), "{bad:?}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_shutdown_answers_the_request_in_flight_and_refuses_new_ones() -> Res {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let (began, in_handler) = tokio::sync::oneshot::channel::<()>();
        let began = Arc::new(Mutex::new(Some(began)));
        let slow = get(move || {
            let began = Arc::clone(&began);
            async move {
                if let Some(tx) = began.lock().ok().and_then(|mut b| b.take()) {
                    let _ = tx.send(());
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
                "done"
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let shutdown = Shutdown::new(Duration::from_secs(10));
        let serving = tokio::spawn({
            let s = shutdown.clone();
            async move { serve_on(listener, Router::new().route("/slow", slow), &s).await }
        });
        let mut conn = tokio::net::TcpStream::connect(addr).await?;
        conn.write_all(b"GET /slow HTTP/1.1\r\nHost: test\r\n\r\n")
            .await?;
        in_handler.await?;
        shutdown.request("test");
        // The request in flight is answered, and its connection closed after it.
        let mut reply = String::new();
        tokio::time::timeout(Duration::from_secs(5), conn.read_to_string(&mut reply)).await??;
        assert!(
            reply.starts_with("HTTP/1.1 200") && reply.ends_with("done"),
            "{reply}"
        );
        tokio::time::timeout(Duration::from_secs(5), serving).await???;
        assert!(
            tokio::net::TcpStream::connect(addr).await.is_err(),
            "the listener is closed"
        );
        Ok(())
    }
}
