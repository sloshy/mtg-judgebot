//! Everything the HTTP adapter reads from the environment. Which interfaces
//! it opens comes from the command line instead ([`crate::interfaces`]);
//! [`ApiConfig::check`] is where the two have to agree.

use std::{fmt, net::SocketAddr, path::PathBuf, time::Duration};

use anyhow::Context as _;
use judge_bot::admin::{ADMIN_TOKEN_ENV, MCP_TOKEN_ENV, McpAdminToken, bearer_token, distinct};
use judge_llm::ApiKey;
use nonempty::NonEmpty;

use crate::interfaces::{Interface, Interfaces};

/// Configuration for the HTTP adapter.
#[derive(Clone, Debug)]
pub struct ApiConfig {
    /// Listen address (`API_ADDR`).
    pub addr: SocketAddr,
    /// Directory holding the built web client (`WEB_DIST`).
    pub web_dist: PathBuf,
    /// Most `judge()` runs in flight at once (`JUDGE_CONCURRENCY`, shared
    /// default with the Discord adapter).
    pub max_concurrent: usize,
    /// Session Q&A pairs handed to `judge()` as history.
    pub history_len: usize,
    /// Questions allowed per IP per window (`API_RATE_LIMIT`).
    pub rate_limit: u32,
    /// The rate-limit window (`API_RATE_WINDOW_SECS`).
    pub rate_window: Duration,
    /// Where the rate-limit bucket key comes from (`API_CLIENT_IP`).
    pub client_ip: ClientIpSource,
    /// Bearer token gating the MCP transport at `/mcp` (`MCP_TOKEN`). The
    /// endpoint also needs [`Interface::Mcp`]; the token is the credential,
    /// not the switch. Redacted in `Debug`.
    pub mcp_token: Option<ApiKey>,
    /// The second `/mcp` token (`MCP_ADMIN_TOKEN`), which also reaches the
    /// admin tools; checked to differ from `MCP_TOKEN` and `ADMIN_TOKEN`.
    /// Off unless set.
    pub mcp_admin_token: Option<McpAdminToken>,
    /// Hostnames the MCP transport accepts in `Host` (`MCP_ALLOWED_HOSTS`,
    /// comma-separated); empty keeps rmcp's loopback-only default.
    pub mcp_hosts: Vec<String>,
    /// `judge` runs allowed through `/mcp` per window (`MCP_JUDGE_LIMIT`).
    pub mcp_judge_limit: u32,
    /// That window (`MCP_JUDGE_WINDOW_SECS`).
    pub mcp_judge_window: Duration,
}

/// Which address the per-IP rate limiter buckets on.
///
/// This is an enum rather than a "trust the proxy" flag because the obvious
/// flag encodes a state that is never safe: Cloudflare *appends* to a
/// client-supplied `X-Forwarded-For` rather than overwriting it, so the first
/// hop is attacker-chosen and any deployment trusting it hands every caller
/// its own rate-limit bucket — and `/api/judge` spends real money per request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientIpSource {
    /// The socket peer address. Correct for direct connections, and the only
    /// safe default: an untrusted header can never influence it.
    PeerAddr,
    /// `CF-Connecting-IP`, which Cloudflare overwrites on every request and
    /// clients cannot forge. Correct only when Cloudflare is the sole ingress
    /// — as with a tunnel, where no other path to the origin exists.
    CloudflareConnectingIp,
    /// [`CLIENT_IP_HEADER`], which the bundled public site (the compose
    /// `edge` service) or the operator's own reverse proxy sets to the
    /// address it was dialled from, overwriting any copy the caller sent.
    /// The `proxy` service's tunnel and admin sites remove it; its `:8788`
    /// site, the host's `127.0.0.1:8787`, passes it on. Correct only while
    /// that proxy is the one public route to the listener. The header is
    /// read only from a peer on a loopback or private address, which keeps
    /// a caller that reaches the listener from a public address of its own
    /// from choosing it; where Docker rewrites the source (its userland
    /// proxy, rootless Docker, Docker Desktop) every caller arrives from a
    /// private gateway and this check passes them all.
    ProxyHeader,
}

/// The header [`ClientIpSource::ProxyHeader`] reads: judgebot's own, so no
/// proxy or CDN sets it by default and a caller's copy is never mistaken for
/// one a trusted proxy wrote. Lower case, as `http` stores names.
pub const CLIENT_IP_HEADER: &str = "x-judgebot-client-ip";

/// `API_CLIENT_IP`.
pub const CLIENT_IP_ENV: &str = "API_CLIENT_IP";

impl ClientIpSource {
    /// Every value, in the order `API_CLIENT_IP` documents them.
    pub const ALL: [Self; 3] = [
        Self::PeerAddr,
        Self::CloudflareConnectingIp,
        Self::ProxyHeader,
    ];

    /// The `API_CLIENT_IP` value that names it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::PeerAddr => "peer",
            Self::CloudflareConnectingIp => "cloudflare",
            Self::ProxyHeader => "proxy",
        }
    }

    /// Read an `API_CLIENT_IP` value; unset or blank is [`Self::PeerAddr`].
    ///
    /// # Errors
    /// Any other value: it fails rather than falling back, since a typo
    /// for a header mode would otherwise put every visitor in one bucket
    /// unnoticed.
    pub fn parse(value: Option<&str>) -> anyhow::Result<Self> {
        let value = value.map(str::trim).filter(|v| !v.is_empty());
        let Some(v) = value else {
            return Ok(Self::PeerAddr);
        };
        Self::ALL
            .into_iter()
            .find(|s| s.name() == v)
            .ok_or_else(|| {
                anyhow::anyhow!("{CLIENT_IP_ENV} must be peer, cloudflare or proxy, got {v:?}")
            })
    }
}

impl ApiConfig {
    /// `API_ADDR` default.
    pub const DEFAULT_ADDR: &'static str = "0.0.0.0:8787";
    /// `WEB_DIST` default.
    pub const DEFAULT_WEB_DIST: &'static str = "web/dist";
    /// `JUDGE_CONCURRENCY` default (same as the Discord adapter).
    pub const DEFAULT_CONCURRENCY: usize = 2;
    /// Session history length.
    pub const DEFAULT_HISTORY: usize = 5;
    /// `API_RATE_LIMIT` default: questions per IP per window. Kept low because
    /// every question is real Anthropic spend (~$0.10 at gold-run prices).
    pub const DEFAULT_RATE_LIMIT: u32 = 4;
    /// `API_RATE_WINDOW_SECS` default.
    pub const DEFAULT_RATE_WINDOW: Duration = Duration::from_mins(5);
    /// Shortest `MCP_TOKEN` accepted, in bytes: the endpoint reaches paid
    /// tools, and a guessable token is worse than none.
    pub const MIN_MCP_TOKEN_BYTES: usize = judge_bot::admin::MIN_TOKEN_BYTES;
    /// `MCP_JUDGE_LIMIT` default: `judge` runs per window through `/mcp`.
    /// The token is one identity, so this is the most a leak can cost, in
    /// pipeline runs (about $0.10 each), on top of `JUDGE_MAX_USD`.
    pub const DEFAULT_MCP_JUDGE_LIMIT: u32 = 20;
    /// `MCP_JUDGE_WINDOW_SECS` default.
    pub const DEFAULT_MCP_JUDGE_WINDOW: Duration = Duration::from_hours(1);

    /// Build from a variable lookup. Blank values count as unset; every
    /// variable has a default, so an empty environment is valid.
    ///
    /// # Errors
    /// A malformed `API_ADDR`, `JUDGE_CONCURRENCY`, `API_RATE_LIMIT`,
    /// `API_RATE_WINDOW_SECS` or `API_CLIENT_IP`, a short `MCP_TOKEN` or
    /// `MCP_ADMIN_TOKEN`, or two of `MCP_TOKEN`, `MCP_ADMIN_TOKEN` and
    /// `ADMIN_TOKEN` equal.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let var = |k: &str| {
            get(k)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let addr = var("API_ADDR")
            .unwrap_or_else(|| Self::DEFAULT_ADDR.to_owned())
            .parse::<SocketAddr>()
            .context("API_ADDR must be a socket address such as 0.0.0.0:8787")?;
        let web_dist =
            PathBuf::from(var("WEB_DIST").unwrap_or_else(|| Self::DEFAULT_WEB_DIST.to_owned()));
        let max_concurrent = parse_min(var("JUDGE_CONCURRENCY"), "JUDGE_CONCURRENCY", 1usize)?
            .unwrap_or(Self::DEFAULT_CONCURRENCY);
        let rate_limit = parse_min(var("API_RATE_LIMIT"), "API_RATE_LIMIT", 1u32)?
            .unwrap_or(Self::DEFAULT_RATE_LIMIT);
        let rate_window = parse_min(var("API_RATE_WINDOW_SECS"), "API_RATE_WINDOW_SECS", 1u64)?
            .map_or(Self::DEFAULT_RATE_WINDOW, Duration::from_secs);
        let client_ip = ClientIpSource::parse(var(CLIENT_IP_ENV).as_deref())?;
        // A token may be given as `<NAME>_FILE` (judge_llm::env).
        let token = |k: &str| -> anyhow::Result<Option<String>> {
            Ok(judge_llm::env::secret(k, &get)?
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty()))
        };
        // Each token travels in an HTTP header: anything a client cannot
        // send would mount an endpoint that is 401 forever.
        let mcp_token = match token(MCP_TOKEN_ENV)? {
            None => None,
            Some(t) => {
                let key = bearer_token(MCP_TOKEN_ENV, &t)?;
                distinct(
                    MCP_TOKEN_ENV,
                    &t,
                    ADMIN_TOKEN_ENV,
                    token(ADMIN_TOKEN_ENV)?.as_deref(),
                )?;
                Some(key)
            }
        };
        let mcp_admin_token = McpAdminToken::from_vars(&get)?;
        let mcp_judge_limit = parse_min(var("MCP_JUDGE_LIMIT"), "MCP_JUDGE_LIMIT", 1u32)?
            .unwrap_or(Self::DEFAULT_MCP_JUDGE_LIMIT);
        let mcp_judge_window =
            parse_min(var("MCP_JUDGE_WINDOW_SECS"), "MCP_JUDGE_WINDOW_SECS", 1u64)?
                .map_or(Self::DEFAULT_MCP_JUDGE_WINDOW, Duration::from_secs);
        let mcp_hosts = var("MCP_ALLOWED_HOSTS").map_or_default(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .map(str::to_owned)
                .collect()
        });
        Ok(Self {
            addr,
            web_dist,
            max_concurrent,
            history_len: Self::DEFAULT_HISTORY,
            rate_limit,
            rate_window,
            client_ip,
            mcp_token,
            mcp_admin_token,
            mcp_hosts,
            mcp_judge_limit,
            mcp_judge_window,
        })
    }

    /// Refuse a launch the environment cannot satisfy, before anything binds
    /// a port. Every interface is checked, and every requirement it does not
    /// meet is returned, not just the first.
    ///
    /// Only the interfaces that *cannot work* are refused — an interface the
    /// operator named that has no credential or nothing to serve. The mirror
    /// cases (an `MCP_TOKEN` with no `--mcp`) are startup warnings instead
    /// ([`crate::Network::warnings`]): refusing there would take a working
    /// web page down over a variable that exposes nothing.
    ///
    /// # Errors
    /// [`Refused`]: `--mcp` without `MCP_TOKEN`, `--web` pointed at a
    /// directory holding no `index.html`, or both.
    pub fn check(&self, interfaces: &Interfaces) -> Result<(), Refused> {
        let mut unmet = vec![];
        // One arm per interface, so a new one has to say what it requires.
        for interface in interfaces.iter() {
            match interface {
                Interface::Api => {}
                Interface::Web => {
                    // ServeDir is lazy, so without this a --web launch that
                    // cannot find the build starts cleanly and 404s every page.
                    let index = self.web_dist.join("index.html");
                    if !index.is_file() {
                        unmet.push(Unmet::WebBuild { index });
                    }
                }
                Interface::Mcp => {
                    if self.mcp_token.is_none() {
                        unmet.push(Unmet::McpToken);
                    }
                }
            }
        }
        NonEmpty::from_vec(unmet).map_or(Ok(()), |u| Err(Refused(u)))
    }
}

/// One requirement of a named interface that the environment does not meet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unmet {
    /// `--web` with no built page where `WEB_DIST` points.
    WebBuild {
        /// The `index.html` that is missing.
        index: PathBuf,
    },
    /// `--mcp` with no `MCP_TOKEN`.
    McpToken,
}

impl fmt::Display for Unmet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WebBuild { index } => write!(
                f,
                "{} was given but {} does not exist. Build the page \
                 (`npm --prefix web run build`) or point WEB_DIST at the \
                 built directory.",
                Interface::Web.flag(),
                index.display()
            ),
            Self::McpToken => write!(
                f,
                "{} was given but MCP_TOKEN is not set. The MCP tools reach the \
                 judge pipeline and the agent sessions, so there is no anonymous \
                 mode: set MCP_TOKEN (`openssl rand -base64 32`, at least {} \
                 characters) or drop {}.",
                Interface::Mcp.flag(),
                ApiConfig::MIN_MCP_TOKEN_BYTES,
                Interface::Mcp.flag()
            ),
        }
    }
}

/// Every requirement [`ApiConfig::check`] found unmet: at least one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused(pub NonEmpty<Unmet>);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lines: Vec<String> = self.0.iter().map(ToString::to_string).collect();
        f.write_str(&lines.join("\n"))
    }
}

impl std::error::Error for Refused {}

/// Parse an optional integer variable, requiring at least `min`.
fn parse_min<T>(value: Option<String>, name: &str, min: T) -> anyhow::Result<Option<T>>
where
    T: std::str::FromStr + PartialOrd + Copy + std::fmt::Display,
{
    value
        .map(|v| {
            v.parse::<T>()
                .ok()
                .filter(|n| *n >= min)
                .with_context(|| format!("{name} must be an integer >= {min}, got {v:?}"))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nonempty::nonempty;
    use std::collections::HashMap;

    fn serving(interfaces: &nonempty::NonEmpty<Interface>) -> Interfaces {
        Interfaces::of(interfaces)
    }

    fn cfg_with(pairs: &[(&str, &str)]) -> Option<ApiConfig> {
        ApiConfig::from_vars(vars(pairs)).ok()
    }

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn empty_environment_gets_defaults() {
        let cfg = ApiConfig::from_vars(vars(&[])).ok();
        let cfg = cfg.as_ref();
        assert_eq!(
            cfg.map(|c| c.addr.to_string()),
            Some(ApiConfig::DEFAULT_ADDR.to_owned())
        );
        assert_eq!(
            cfg.map(|c| c.web_dist.clone()),
            Some(PathBuf::from("web/dist"))
        );
        assert_eq!(
            cfg.map(|c| c.max_concurrent),
            Some(ApiConfig::DEFAULT_CONCURRENCY)
        );
        assert_eq!(
            cfg.map(|c| c.rate_limit),
            Some(ApiConfig::DEFAULT_RATE_LIMIT)
        );
        assert_eq!(
            cfg.map(|c| c.rate_window),
            Some(ApiConfig::DEFAULT_RATE_WINDOW)
        );
        assert_eq!(cfg.map(|c| c.client_ip), Some(ClientIpSource::PeerAddr));
        assert_eq!(cfg.map(|c| c.mcp_token.is_none()), Some(true));
        assert_eq!(cfg.map(|c| c.mcp_hosts.clone()), Some(vec![]));
    }

    #[test]
    fn the_mcp_token_must_be_long_and_header_safe_and_hosts_are_a_list() {
        for bad in [
            "short",
            "0123456789abcdef0123456789 abcdef",
            "0123456789abcdef0123456789abcdé",
        ] {
            let r = ApiConfig::from_vars(vars(&[("MCP_TOKEN", bad)]));
            assert!(
                r.as_ref()
                    .is_err_and(|e| format!("{e:#}").contains("MCP_TOKEN")),
                "{bad:?}: {r:?}"
            );
        }
        let cfg = ApiConfig::from_vars(vars(&[
            ("MCP_TOKEN", "0123456789abcdef0123456789abcdef"),
            ("MCP_ALLOWED_HOSTS", "judge.example.com, localhost,"),
        ]))
        .ok();
        assert_eq!(
            cfg.as_ref()
                .map(|c| c.mcp_token.as_ref().map(ApiKey::expose)),
            Some(Some("0123456789abcdef0123456789abcdef"))
        );
        assert!(
            cfg.as_ref()
                .is_some_and(|c| !format!("{c:?}").contains("0123456789abcdef")),
            "the token must not reach a Debug rendering of the config"
        );
        assert_eq!(
            cfg.as_ref().map(|c| c.mcp_hosts.clone()),
            Some(vec!["judge.example.com".to_owned(), "localhost".to_owned()])
        );
        assert_eq!(
            cfg.as_ref().map(|c| c.mcp_judge_limit),
            Some(ApiConfig::DEFAULT_MCP_JUDGE_LIMIT)
        );
        assert_eq!(
            cfg.map(|c| c.mcp_judge_window),
            Some(ApiConfig::DEFAULT_MCP_JUDGE_WINDOW)
        );
        let r = ApiConfig::from_vars(vars(&[("MCP_JUDGE_LIMIT", "0")]));
        assert!(
            r.as_ref()
                .is_err_and(|e| format!("{e:#}").contains("MCP_JUDGE_LIMIT")),
            "{r:?}"
        );
    }

    /// `MCP_ADMIN_TOKEN` is checked as `MCP_TOKEN` is, and no two of the
    /// three tokens may be equal.
    #[test]
    fn the_admin_token_is_checked_and_every_token_is_its_own() {
        let other = "fedcba9876543210fedcba9876543210";
        let cfg = cfg_with(&[("MCP_TOKEN", A_TOKEN), ("MCP_ADMIN_TOKEN", other)]);
        assert_eq!(
            cfg.as_ref()
                .and_then(|c| c.mcp_admin_token.as_ref().map(|t| t.expose().to_owned())),
            Some(other.to_owned())
        );
        for (pairs, needle) in [
            (
                vec![("MCP_TOKEN", A_TOKEN), ("MCP_ADMIN_TOKEN", A_TOKEN)],
                "MCP_ADMIN_TOKEN must differ from MCP_TOKEN",
            ),
            (
                vec![("MCP_TOKEN", A_TOKEN), ("ADMIN_TOKEN", A_TOKEN)],
                "MCP_TOKEN must differ from ADMIN_TOKEN",
            ),
            (
                vec![("MCP_ADMIN_TOKEN", A_TOKEN), ("ADMIN_TOKEN", A_TOKEN)],
                "MCP_ADMIN_TOKEN must differ from ADMIN_TOKEN",
            ),
            (
                vec![("MCP_ADMIN_TOKEN", "short")],
                "MCP_ADMIN_TOKEN must be at least",
            ),
        ] {
            let r = ApiConfig::from_vars(vars(&pairs));
            assert!(
                r.as_ref().is_err_and(|e| format!("{e:#}").contains(needle)),
                "{pairs:?}: {r:?}"
            );
        }
    }

    #[test]
    fn explicit_values_parse_and_blank_counts_as_unset() {
        let cfg = ApiConfig::from_vars(vars(&[
            ("API_ADDR", "127.0.0.1:9000"),
            ("WEB_DIST", "/srv/web"),
            ("JUDGE_CONCURRENCY", "4"),
            ("API_RATE_LIMIT", "10"),
            ("API_RATE_WINDOW_SECS", "60"),
            ("API_CLIENT_IP", "cloudflare"),
        ]))
        .ok();
        let cfg = cfg.as_ref();
        assert_eq!(
            cfg.map(|c| c.addr.to_string()),
            Some("127.0.0.1:9000".to_owned())
        );
        assert_eq!(
            cfg.map(|c| c.web_dist.clone()),
            Some(PathBuf::from("/srv/web"))
        );
        assert_eq!(cfg.map(|c| c.max_concurrent), Some(4));
        assert_eq!(cfg.map(|c| c.rate_limit), Some(10));
        assert_eq!(cfg.map(|c| c.rate_window), Some(Duration::from_mins(1)));
        assert_eq!(
            cfg.map(|c| c.client_ip),
            Some(ClientIpSource::CloudflareConnectingIp)
        );

        let cfg = ApiConfig::from_vars(vars(&[("API_RATE_LIMIT", "  ")])).ok();
        assert_eq!(
            cfg.map(|c| c.rate_limit),
            Some(ApiConfig::DEFAULT_RATE_LIMIT)
        );
    }

    /// Each mode is spelled one way, and a value that names none fails
    /// rather than falling back to one.
    #[test]
    fn every_client_ip_mode_parses_from_its_own_name() {
        for mode in ClientIpSource::ALL {
            let cfg = ApiConfig::from_vars(vars(&[("API_CLIENT_IP", mode.name())])).ok();
            assert_eq!(cfg.map(|c| c.client_ip), Some(mode), "{}", mode.name());
        }
        assert_eq!(
            ClientIpSource::parse(Some(" proxy ")).ok(),
            Some(ClientIpSource::ProxyHeader)
        );
        assert_eq!(
            ClientIpSource::parse(Some("")).ok(),
            Some(ClientIpSource::PeerAddr)
        );
        for bad in ["Proxy", "x-forwarded-for", "header", "cloudflare,proxy"] {
            let r = ClientIpSource::parse(Some(bad));
            assert!(
                r.as_ref()
                    .is_err_and(|e| format!("{e:#}").contains("peer, cloudflare or proxy")),
                "{bad}: {r:?}"
            );
        }
    }

    #[test]
    fn malformed_values_are_rejected_with_the_variable_name() {
        for bad in [
            ("API_ADDR", "not-an-addr"),
            ("JUDGE_CONCURRENCY", "0"),
            ("API_RATE_LIMIT", "-1"),
            ("API_RATE_WINDOW_SECS", "soon"),
            ("API_CLIENT_IP", "maybe"),
        ] {
            let r = ApiConfig::from_vars(vars(&[bad]));
            assert!(
                r.as_ref().is_err_and(|e| format!("{e:#}").contains(bad.0)),
                "{bad:?}: {r:?}"
            );
        }
    }

    const A_TOKEN: &str = "0123456789abcdef0123456789abcdef";

    /// `--mcp` names an interface that cannot open without a token, so it is
    /// refused. The mirror case — a token with no `--mcp` — is deliberately
    /// *not* an error: it serves nothing and exposes nothing, and refusing
    /// would take the web page down with it. The binary warns instead.
    #[test]
    fn the_mcp_flag_needs_a_token_but_a_token_alone_is_allowed() {
        let with_token = cfg_with(&[("MCP_TOKEN", A_TOKEN)]);
        let without = cfg_with(&[]);

        assert!(
            with_token
                .as_ref()
                .is_some_and(|c| c.check(&serving(&nonempty![Interface::Api])).is_ok()),
            "a token with no --mcp must start"
        );

        let r = without
            .as_ref()
            .map(|c| c.check(&serving(&nonempty![Interface::Mcp])));
        assert!(
            r.as_ref().is_some_and(|r| r
                .as_ref()
                .is_err_and(|e| format!("{e:#}").contains("MCP_TOKEN"))),
            "--mcp without MCP_TOKEN: {r:?}"
        );

        assert!(with_token.as_ref().is_some_and(|c| {
            c.check(&serving(&nonempty![Interface::Api, Interface::Mcp]))
                .is_ok()
        }));
        assert!(
            without
                .as_ref()
                .is_some_and(|c| c.check(&serving(&nonempty![Interface::Api])).is_ok())
        );
    }

    /// Every unmet requirement comes back, not the first.
    #[test]
    fn every_unmet_requirement_is_returned() {
        let cfg = cfg_with(&[("WEB_DIST", "definitely-not-a-directory")]);
        let r = cfg.as_ref().map(|c| {
            c.check(&serving(&nonempty![
                Interface::Mcp,
                Interface::Web,
                Interface::Api
            ]))
        });
        let unmet = r
            .and_then(Result::err)
            .map(|Refused(u)| u.into_iter().collect::<Vec<_>>());
        assert_eq!(
            unmet,
            Some(vec![
                Unmet::WebBuild {
                    index: PathBuf::from("definitely-not-a-directory/index.html")
                },
                Unmet::McpToken,
            ])
        );
    }

    /// `ServeDir` is lazy, so without this check a `--web` launch pointed at
    /// nothing starts cleanly and 404s every page.
    #[test]
    fn web_without_a_built_page_is_refused_and_only_when_web_is_on() {
        let missing = cfg_with(&[("WEB_DIST", "definitely-not-a-directory")]);
        let r = missing
            .as_ref()
            .map(|c| c.check(&serving(&nonempty![Interface::Web])));
        assert!(
            r.as_ref().is_some_and(|r| r.as_ref().is_err_and(|e| {
                let text = format!("{e:#}");
                text.contains("--web") && text.contains("index.html")
            })),
            "{r:?}"
        );
        // The same configuration is fine when nobody asked for the page: the
        // image sets WEB_DIST unconditionally, so reading it either way would
        // make `--api` alone refuse to start.
        assert!(
            missing
                .as_ref()
                .is_some_and(|c| c.check(&serving(&nonempty![Interface::Api])).is_ok())
        );

        let dist = std::env::temp_dir().join(format!("judge-api-cfg-{}", std::process::id()));
        let built = std::fs::create_dir_all(&dist)
            .and_then(|()| std::fs::write(dist.join("index.html"), "<!doctype html>"))
            .is_ok();
        assert!(built, "could not stage a web build in {}", dist.display());
        let cfg = cfg_with(&[("WEB_DIST", &dist.to_string_lossy())]);
        assert!(
            cfg.as_ref()
                .is_some_and(|c| c.check(&serving(&nonempty![Interface::Web])).is_ok())
        );
        let _ = std::fs::remove_dir_all(&dist);
    }
}
