//! Discord's REST API, the calls the bot makes ([`wire`] types in and out).
//!
//! Two kinds of route:
//! * An interaction's own: the initial response
//!   (`POST /interactions/{id}/{token}/callback`) and the follow-ups and edits
//!   (`/webhooks/{application}/{token}…`). The token in the path is the
//!   credential, so these send no bot token, and Discord counts them apart
//!   from the bot's global limit.
//! * The bot's: the application, its emoji, the command registration, a
//!   server's roles, a member's and a channel, sent with
//!   `Authorization: Bot …`.
//!
//! A 429 is waited out and sent again ([`RETRIES`], each wait at most
//! [`MAX_RETRY_WAIT`]): Discord refused it unprocessed. Nothing else is
//! retried here, because a request that may have been processed must not be
//! sent twice (a reply, an emoji), and each caller decides what a failure
//! means. No error or log line holds a token: reqwest's errors are stripped
//! of their URL.

use std::{sync::OnceLock, time::Duration};

use judge_llm::ApiKey;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{
    permissions::Permissions,
    wire::{
        ApplicationId, Body, ChannelId, ChannelMessage, CommandDef, Created, EmojiId, GuildId,
        InteractionId, MessageId, OverwriteId, Response, RoleId, Token, UserId,
    },
};

/// Discord's API, version 10.
pub const API_BASE: &str = "https://discord.com/api/v10";

/// How often a 429 is sent again before it is an error.
pub const RETRIES: u32 = 3;
/// The longest a 429 is waited out; a longer `retry_after` is an error.
pub const MAX_RETRY_WAIT: Duration = Duration::from_secs(10);
/// The same for a [`Rest::patient`] client (a batch, not a reply).
pub const PATIENT_RETRY_WAIT: Duration = Duration::from_secs(90);
/// How long a connection may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a request may take, start to finish.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// A failed call.
#[derive(Debug, thiserror::Error)]
pub enum RestError {
    /// No answer: the connection, the timeout, or a body that did not read.
    /// The URL is stripped (it may hold an interaction token).
    #[error("Discord could not be reached: {0}")]
    Transport(reqwest::Error),
    /// Discord answered with an error.
    #[error("Discord answered {status}: {message}")]
    Status {
        /// The HTTP status.
        status: u16,
        /// Discord's `message` and `code`, or the start of the body.
        message: String,
    },
    /// Discord's answer is not what the route returns.
    #[error("Discord's answer did not read: {0}")]
    Decode(serde_json::Error),
    /// The bot token cannot be a header value (a control character in it).
    #[error("the bot token holds a character a header cannot carry")]
    BadToken,
    /// A bot route was called before the application's id is known.
    #[error("the application's id is not known yet")]
    NoApplication,
}

impl RestError {
    fn transport(e: reqwest::Error) -> Self {
        Self::Transport(e.without_url())
    }
}

/// The application, as `GET /applications/@me` returns it.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Application {
    /// Its id.
    pub id: ApplicationId,
    /// Its name.
    pub name: String,
    /// The Ed25519 key interactions posted to the endpoint are signed with
    /// (64 hex digits).
    pub verify_key: String,
    /// Its Interactions Endpoint URL, when one is set.
    #[serde(default)]
    pub interactions_endpoint_url: Option<String>,
    /// Its public flags, which say which privileged intents it may ask for.
    #[serde(default)]
    pub flags: u64,
}

impl Application {
    /// `GATEWAY_MESSAGE_CONTENT` (`1 << 18`, a verified application approved
    /// for it) or `GATEWAY_MESSAGE_CONTENT_LIMITED` (`1 << 19`, the switch
    /// in the Developer Portal for one in under 100 servers).
    const MESSAGE_CONTENT: u64 = (1 << 18) | (1 << 19);

    /// Whether Message Content Intent is enabled for the application, so
    /// that identifying with it is not refused (close 4014).
    #[must_use]
    pub const fn may_read_message_content(&self) -> bool {
        self.flags & Self::MESSAGE_CONTENT != 0
    }
}

/// An application emoji.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Emoji {
    /// Its id.
    pub id: EmojiId,
    /// Its name.
    pub name: String,
}

/// A server role.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Role {
    /// Its id. The `@everyone` role's is the server's.
    pub id: RoleId,
    /// Its name.
    pub name: String,
    /// What it grants across the server.
    #[serde(default)]
    pub permissions: Permissions,
}

/// A member of a server, as far as the bot reads one: the roles they hold,
/// without `@everyone`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct GuildMember {
    /// Their roles.
    #[serde(default)]
    pub roles: Vec<RoleId>,
}

/// A channel or a thread, as far as the bot reads one: what its own
/// permissions there are worked out from.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Channel {
    /// Its type (10 to 12 are threads).
    #[serde(rename = "type")]
    pub kind: u64,
    /// The channel a thread is in, or a channel's category.
    #[serde(default)]
    pub parent_id: Option<ChannelId>,
    /// The exceptions it makes to the server's permissions. A thread has
    /// none of its own: its channel's apply.
    #[serde(default)]
    pub permission_overwrites: Vec<ChannelOverwrite>,
}

/// One of a channel's exceptions to the server's permissions.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct ChannelOverwrite {
    /// The role or the member it is for.
    pub id: OverwriteId,
    /// What it grants there.
    pub allow: Permissions,
    /// What it takes away there.
    pub deny: Permissions,
}

/// Who a request is sent as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Auth {
    /// The bot's token.
    Bot,
    /// Nobody: the path holds an interaction's token.
    Interaction,
}

/// The client: the bot's token, and its application's id once known.
pub struct Rest {
    client: reqwest::Client,
    base: String,
    token: ApiKey,
    application: OnceLock<ApplicationId>,
    /// The longest 429 waited out.
    max_wait: Duration,
}

impl std::fmt::Debug for Rest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rest")
            .field("base", &self.base)
            .field("application", &self.application.get())
            .finish_non_exhaustive()
    }
}

impl Rest {
    /// A client for Discord's API, as the bot whose token is `token`.
    ///
    /// # Errors
    /// The HTTP client could not be built.
    pub fn new(token: &ApiKey) -> anyhow::Result<Self> {
        Self::at(API_BASE, token)
    }

    /// A client for the API at `base` (a test server).
    ///
    /// # Errors
    /// The HTTP client could not be built.
    pub fn at(base: &str, token: &ApiKey) -> anyhow::Result<Self> {
        let agent = format!(
            "DiscordBot ({}, {})",
            env!("CARGO_PKG_REPOSITORY"),
            env!("CARGO_PKG_VERSION")
        );
        let client = reqwest::Client::builder()
            .user_agent(agent)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            // Discord does not redirect its API; a redirect's URL (which may
            // hold a token) would only reach reqwest's own logs.
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            client,
            base: base.trim_end_matches('/').to_owned(),
            token: token.clone(),
            application: OnceLock::new(),
            max_wait: MAX_RETRY_WAIT,
        })
    }

    /// The client, waiting out a 429 of up to [`PATIENT_RETRY_WAIT`]: for a
    /// batch (the emoji upload), where no one waits on an answer.
    #[must_use]
    pub fn patient(mut self) -> Self {
        self.max_wait = PATIENT_RETRY_WAIT;
        self
    }

    /// The application's id, once [`Self::application`] has read it (or it
    /// was set).
    #[must_use]
    pub fn application_id(&self) -> Option<ApplicationId> {
        self.application.get().copied()
    }

    /// Say which application the token belongs to, for the bot routes.
    pub fn set_application_id(&self, id: ApplicationId) {
        let _ = self.application.set(id);
    }

    async fn send<B: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        auth: Auth,
        body: Option<&B>,
    ) -> Result<Vec<u8>, RestError> {
        let url = format!("{}{path}", self.base);
        let mut tries = 0;
        loop {
            let mut req = self.client.request(method.clone(), &url);
            if auth == Auth::Bot {
                // Sensitive: left out of any `Debug` of the request.
                let mut value =
                    reqwest::header::HeaderValue::try_from(format!("Bot {}", self.token.expose()))
                        .map_err(|_| RestError::BadToken)?;
                value.set_sensitive(true);
                req = req.header(reqwest::header::AUTHORIZATION, value);
            }
            if let Some(b) = body {
                req = req.json(b);
            } else if method == Method::POST {
                // Discord's edge refuses a POST with no length (411), and
                // an empty body is sent with none unless it is said.
                req = req.header(reqwest::header::CONTENT_LENGTH, 0);
            }
            let resp = req.send().await.map_err(RestError::transport)?;
            let status = resp.status();
            let header_wait = retry_after_header(&resp);
            let bytes = resp.bytes().await.map_err(RestError::transport)?;
            if status.is_success() {
                return Ok(bytes.to_vec());
            }
            if status == StatusCode::TOO_MANY_REQUESTS && tries < RETRIES {
                let wait = retry_after_body(&bytes).or(header_wait);
                if let Some(wait) = wait.filter(|w| *w <= self.max_wait) {
                    tries += 1;
                    tracing::warn!(
                        route = route(path),
                        wait_ms = wait.as_millis(),
                        "Discord rate-limited a request; sending it again after the wait"
                    );
                    tokio::time::sleep(wait).await;
                    continue;
                }
            }
            return Err(RestError::Status {
                status: status.as_u16(),
                message: error_message(&bytes),
            });
        }
    }

    async fn json<T: DeserializeOwned, B: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        auth: Auth,
        body: Option<&B>,
    ) -> Result<T, RestError> {
        let bytes = self.send(method, path, auth, body).await?;
        serde_json::from_slice(&bytes).map_err(RestError::Decode)
    }

    fn app(&self) -> Result<ApplicationId, RestError> {
        self.application_id().ok_or(RestError::NoApplication)
    }

    /// An interaction's initial response.
    ///
    /// # Errors
    /// [`RestError`].
    pub async fn respond(
        &self,
        id: InteractionId,
        token: &Token,
        response: &Response,
    ) -> Result<(), RestError> {
        let path = format!("/interactions/{id}/{}/callback", token.expose());
        self.send(Method::POST, &path, Auth::Interaction, Some(response))
            .await
            .map(drop)
    }

    /// A follow-up message to an interaction.
    ///
    /// # Errors
    /// [`RestError`].
    pub async fn followup(
        &self,
        application: ApplicationId,
        token: &Token,
        body: &Body,
    ) -> Result<(), RestError> {
        self.followup_created(application, token, body)
            .await
            .map(drop)
    }

    /// [`Self::followup`], returning the message's id as Discord's reply
    /// names it: after a deferral that is the response the follow-up filled
    /// in. `None` when the reply does not read; the message was sent.
    ///
    /// # Errors
    /// [`RestError`].
    pub async fn followup_created(
        &self,
        application: ApplicationId,
        token: &Token,
        body: &Body,
    ) -> Result<Option<MessageId>, RestError> {
        let path = format!("/webhooks/{application}/{}", token.expose());
        let sent = self
            .send(Method::POST, &path, Auth::Interaction, Some(body))
            .await?;
        Ok(serde_json::from_slice::<Created>(&sent).ok().map(|m| m.id))
    }

    /// Post `message` to `channel` as the bot, in reply to another message.
    /// Unlike an interaction's responses this needs the bot to be allowed
    /// to send messages in the channel.
    ///
    /// # Errors
    /// [`RestError`]: a 403 when it may not post there.
    pub async fn create_message(
        &self,
        channel: ChannelId,
        message: &ChannelMessage,
    ) -> Result<MessageId, RestError> {
        let path = format!("/channels/{channel}/messages");
        let created: Created = self
            .json(Method::POST, &path, Auth::Bot, Some(message))
            .await?;
        Ok(created.id)
    }

    /// Show "judgebot is typing…" in `channel` for the next ten seconds, or
    /// until its next message.
    ///
    /// # Errors
    /// [`RestError`].
    pub async fn trigger_typing(&self, channel: ChannelId) -> Result<(), RestError> {
        let path = format!("/channels/{channel}/typing");
        self.send::<()>(Method::POST, &path, Auth::Bot, None)
            .await
            .map(drop)
    }

    /// Edit an interaction's initial response (the deferred "thinking…", or
    /// the message a click updated).
    ///
    /// # Errors
    /// [`RestError`].
    pub async fn edit_original(
        &self,
        application: ApplicationId,
        token: &Token,
        body: &Body,
    ) -> Result<(), RestError> {
        let path = format!(
            "/webhooks/{application}/{}/messages/@original",
            token.expose()
        );
        self.send(Method::PATCH, &path, Auth::Interaction, Some(body))
            .await
            .map(drop)
    }

    /// The application the token belongs to; its id is kept for the bot
    /// routes.
    ///
    /// # Errors
    /// [`RestError`].
    pub async fn application(&self) -> Result<Application, RestError> {
        let app: Application = self
            .json(Method::GET, "/applications/@me", Auth::Bot, None::<&()>)
            .await?;
        self.set_application_id(app.id);
        Ok(app)
    }

    /// Read the application's id if it is not known yet.
    ///
    /// # Errors
    /// [`RestError`].
    pub async fn ensure_application_id(&self) -> Result<ApplicationId, RestError> {
        match self.application_id() {
            Some(id) => Ok(id),
            None => self.application().await.map(|a| a.id),
        }
    }

    /// The application's emoji.
    ///
    /// # Errors
    /// [`RestError`].
    pub async fn application_emojis(&self) -> Result<Vec<Emoji>, RestError> {
        #[derive(Deserialize)]
        struct Listed {
            items: Vec<Emoji>,
        }
        let path = format!("/applications/{}/emojis", self.app()?);
        let listed: Listed = self
            .json(Method::GET, &path, Auth::Bot, None::<&()>)
            .await?;
        Ok(listed.items)
    }

    /// Upload an application emoji: `image` is a `data:image/png;base64,…` URI.
    ///
    /// # Errors
    /// [`RestError`].
    pub async fn create_application_emoji(&self, name: &str, image: &str) -> Result<(), RestError> {
        let path = format!("/applications/{}/emojis", self.app()?);
        let body = serde_json::json!({ "name": name, "image": image });
        self.send(Method::POST, &path, Auth::Bot, Some(&body))
            .await
            .map(drop)
    }

    /// Replace the registered slash commands with `commands`: in `guild`, or
    /// globally.
    ///
    /// # Errors
    /// [`RestError`].
    pub async fn set_commands(
        &self,
        guild: Option<GuildId>,
        commands: &[CommandDef],
    ) -> Result<(), RestError> {
        let app = self.app()?;
        let path = match guild {
            Some(g) => format!("/applications/{app}/guilds/{g}/commands"),
            None => format!("/applications/{app}/commands"),
        };
        self.send(Method::PUT, &path, Auth::Bot, Some(commands))
            .await
            .map(drop)
    }

    /// A server's roles.
    ///
    /// # Errors
    /// [`RestError`].
    pub async fn guild_roles(&self, guild: GuildId) -> Result<Vec<Role>, RestError> {
        self.json(
            Method::GET,
            &format!("/guilds/{guild}/roles"),
            Auth::Bot,
            None::<&()>,
        )
        .await
    }

    /// A member of a server: the bot itself, for the roles it holds there.
    ///
    /// # Errors
    /// [`RestError`].
    pub async fn guild_member(
        &self,
        guild: GuildId,
        user: UserId,
    ) -> Result<GuildMember, RestError> {
        self.json(
            Method::GET,
            &format!("/guilds/{guild}/members/{user}"),
            Auth::Bot,
            None::<&()>,
        )
        .await
    }

    /// A channel or a thread.
    ///
    /// # Errors
    /// [`RestError`]: a 403 where the bot cannot see it.
    pub async fn channel(&self, channel: ChannelId) -> Result<Channel, RestError> {
        self.json(
            Method::GET,
            &format!("/channels/{channel}"),
            Auth::Bot,
            None::<&()>,
        )
        .await
    }
}

/// A path with its ids and tokens left out, for a log line.
fn route(path: &str) -> String {
    path.split('/')
        .map(|part| {
            if part.len() > 16 || part.chars().any(|c| c.is_ascii_digit()) {
                "…"
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// The wait a 429's JSON names (`retry_after`, seconds).
fn retry_after_body(body: &[u8]) -> Option<Duration> {
    #[derive(Deserialize)]
    struct Limited {
        retry_after: f64,
    }
    let l: Limited = serde_json::from_slice(body).ok()?;
    Duration::try_from_secs_f64(l.retry_after).ok()
}

/// The wait a 429's `Retry-After` header names (seconds).
fn retry_after_header(resp: &reqwest::Response) -> Option<Duration> {
    let v = resp.headers().get(reqwest::header::RETRY_AFTER)?;
    let secs: f64 = v.to_str().ok()?.trim().parse().ok()?;
    Duration::try_from_secs_f64(secs).ok()
}

/// What an error body says: Discord's `message` (and `code`), or its start.
fn error_message(body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct Failed {
        message: String,
        #[serde(default)]
        code: Option<u64>,
    }
    match serde_json::from_slice::<Failed>(body) {
        Ok(Failed {
            message,
            code: Some(code),
        }) => format!("{message} ({code})"),
        Ok(Failed {
            message,
            code: None,
        }) => message,
        Err(_) => String::from_utf8_lossy(body).chars().take(200).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discord::wire::Body;
    use serde_json::json;
    use std::num::NonZeroU64;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, header, header_exists, method, path},
    };

    fn id<T: From<NonZeroU64>>(n: u64) -> T {
        T::from(NonZeroU64::new(n).unwrap_or(NonZeroU64::MIN))
    }

    fn token() -> Token {
        serde_json::from_value(json!("itok")).unwrap_or_else(|_| unreachable!("a string"))
    }

    fn rest(server: &MockServer) -> Rest {
        Rest::at(&server.uri(), &ApiKey::from("bot-secret".to_owned()))
            .unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[tokio::test]
    async fn interaction_routes_send_no_bot_token() -> anyhow::Result<()> {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/interactions/7/itok/callback"))
            .and(body_json(json!({"type": 5, "data": {"flags": 64}})))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/webhooks/8/itok/messages/@original"))
            .and(body_json(json!({"content": "done"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "1"})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(header_exists("authorization"))
            .respond_with(ResponseTemplate::new(418))
            .expect(0)
            .mount(&server)
            .await;
        let r = rest(&server);
        r.respond(id(7), &token(), &Response::Defer { ephemeral: true })
            .await?;
        r.edit_original(id(8), &token(), &Body::default().content("done"))
            .await?;
        Ok(())
    }

    /// A reply's answer is a channel message sent as the bot, and the
    /// typing indicator a POST with no body, which says so in its length.
    #[tokio::test]
    async fn channel_routes_send_the_token_and_an_empty_post_says_its_length() -> anyhow::Result<()>
    {
        use crate::discord::wire::ChannelMessage;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/channels/300/typing"))
            .and(header("authorization", "Bot bot-secret"))
            .and(header("content-length", "0"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/channels/300/messages"))
            .and(header("authorization", "Bot bot-secret"))
            .and(body_json(json!({
                "content": "No.",
                "allowed_mentions": { "parse": [], "users": [], "roles": [] },
                "message_reference": { "message_id": "200", "fail_if_not_exists": false },
                "nonce": "200",
                "enforce_nonce": true,
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "500" })))
            .expect(1)
            .mount(&server)
            .await;
        let r = rest(&server);
        r.trigger_typing(id(300)).await?;
        let sent = r
            .create_message(
                id(300),
                &ChannelMessage::reply(id(200), Body::default().content("No.")),
            )
            .await?;
        assert_eq!(sent, id(500));
        Ok(())
    }

    #[tokio::test]
    async fn bot_routes_learn_the_application_and_send_the_token() -> anyhow::Result<()> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/applications/@me"))
            .and(header("authorization", "Bot bot-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "42", "name": "judge", "verify_key": "ab", "flags": 0
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/applications/42/emojis"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{"id": "5", "name": "mana_w", "animated": false}]
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/applications/42/guilds/9/commands"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .expect(1)
            .mount(&server)
            .await;
        let r = rest(&server);
        assert!(matches!(
            r.application_emojis().await,
            Err(RestError::NoApplication)
        ));
        let app = r.application().await?;
        assert_eq!((app.id.get(), app.interactions_endpoint_url), (42, None));
        let emoji = r.application_emojis().await?;
        assert_eq!(
            emoji,
            [Emoji {
                id: id(5),
                name: "mana_w".into()
            }]
        );
        r.set_commands(Some(id(9)), &[]).await?;
        assert_eq!(r.ensure_application_id().await?.get(), 42);
        Ok(())
    }

    #[tokio::test]
    async fn a_429_is_waited_out_and_an_error_says_what_discord_said() -> anyhow::Result<()> {
        let server = MockServer::start().await;
        Mock::given(path("/guilds/3/roles"))
            .respond_with(ResponseTemplate::new(429).set_body_json(
                json!({"message": "slow down", "retry_after": 0.05, "global": false}),
            ))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(path("/guilds/3/roles"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!([{"id": "6", "name": "Judge", "color": 0}])),
            )
            .mount(&server)
            .await;
        Mock::given(path("/interactions/7/itok/callback"))
            .respond_with(
                ResponseTemplate::new(404)
                    .set_body_json(json!({"message": "Unknown interaction", "code": 10062})),
            )
            .mount(&server)
            .await;
        let r = rest(&server);
        let roles = r.guild_roles(id(3)).await?;
        assert_eq!(roles.first().map(|r| r.name.as_str()), Some("Judge"));
        let err = r
            .respond(id(7), &token(), &Response::Acknowledge)
            .await
            .err()
            .map(|e| e.to_string());
        assert_eq!(
            err.as_deref(),
            Some("Discord answered 404: Unknown interaction (10062)")
        );
        Ok(())
    }

    /// What the bot's permissions in a channel are worked out from, read as
    /// Discord sends it: permissions as decimal strings, a thread with no
    /// overwrites of its own.
    #[tokio::test]
    async fn a_channel_its_roles_and_a_member_are_read() -> anyhow::Result<()> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/channels/300"))
            .and(header("authorization", "Bot bot-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "300", "type": 0, "guild_id": "3", "parent_id": null, "name": "rules",
                "permission_overwrites": [
                    { "id": "3", "type": 0, "allow": "0", "deny": "65536" },
                    { "id": "42", "type": 1, "allow": "65536", "deny": "0" },
                ],
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/channels/301"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "id": "301", "type": 11, "parent_id": "300" })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/guilds/3/roles"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "id": "3", "name": "@everyone", "permissions": "3072" },
                { "id": "6", "name": "Judge", "permissions": "8" },
            ])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/guilds/3/members/42"))
            .and(header("authorization", "Bot bot-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "user": { "id": "42", "username": "judgebot" }, "roles": ["6"], "nick": null,
            })))
            .mount(&server)
            .await;
        let r = rest(&server);
        let channel = r.channel(id(300)).await?;
        assert_eq!((channel.kind, channel.parent_id), (0, None));
        assert_eq!(
            channel.permission_overwrites,
            [
                ChannelOverwrite {
                    id: id(3),
                    allow: Permissions::from_bits(0),
                    deny: Permissions::from_bits(65536),
                },
                ChannelOverwrite {
                    id: id(42),
                    allow: Permissions::from_bits(65536),
                    deny: Permissions::from_bits(0),
                },
            ]
        );
        let thread = r.channel(id(301)).await?;
        assert_eq!((thread.kind, thread.parent_id), (11, Some(id(300))));
        assert_eq!(thread.permission_overwrites, []);
        let roles = r.guild_roles(id(3)).await?;
        assert_eq!(
            roles.iter().map(|r| r.permissions).collect::<Vec<_>>(),
            [Permissions::from_bits(3072), Permissions::from_bits(8)]
        );
        assert_eq!(r.guild_member(id(3), id(42)).await?.roles, [id(6)]);
        Ok(())
    }

    #[tokio::test]
    async fn no_error_holds_a_token() {
        // Nothing listens on port 9: the request fails before it is sent.
        let r = Rest::at("http://127.0.0.1:9", &ApiKey::from("bot-secret".to_owned()))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let err = r
            .respond(id(7), &token(), &Response::Acknowledge)
            .await
            .err()
            .map_or_default(|e| format!("{e} {e:?}"));
        assert!(!err.is_empty());
        assert!(
            !err.contains("itok") && !err.contains("bot-secret"),
            "{err}"
        );
        assert_eq!(
            route("/webhooks/123/aVeryLongInteractionToken/messages/@original"),
            "/webhooks/…/…/messages/@original"
        );
    }
}
