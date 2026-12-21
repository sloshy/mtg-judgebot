//! `SigV4` for the two AWS endpoints ([`Endpoint::ClaudePlatformOnAws`] and
//! [`Endpoint::Bedrock`]): where the credentials come from and how a request
//! is signed with them.
//!
//! Credentials come from AWS's standard chain (environment, shared profile,
//! SSO, assumed role, container or instance role) through `aws-config`,
//! never from `judge.toml`. The chain sits behind [`AwsCredentials`] so a
//! test can sign with static keys against wiremock and assert the
//! `Authorization` shape without an AWS account. The signature is computed
//! per attempt (it carries its own timestamp); the credentials are fetched
//! once per call. [`DefaultChain`] keeps the last temporary ones, so a fetch
//! that fails (an instance's metadata service out for a moment) does not fail
//! a call while they are still valid. The AWS SDK's clients do that in their
//! identity cache, which nothing here goes through.
//!
//! [`Endpoint::ClaudePlatformOnAws`]: crate::Endpoint::ClaudePlatformOnAws
//! [`Endpoint::Bedrock`]: crate::Endpoint::Bedrock

use std::{
    fmt,
    sync::{Mutex, PoisonError},
    time::SystemTime,
};

use async_trait::async_trait;
use aws_config::{BehaviorVersion, Region};
use aws_credential_types::{
    Credentials,
    provider::{self, ProvideCredentials as _, SharedCredentialsProvider},
};
use aws_sigv4::{
    http_request::{SignableBody, SignableRequest, SigningSettings, sign},
    sign::v4,
};
use judge_llm::LlmError;
use reqwest::header::{HeaderName, HeaderValue};

/// The `endpoint` an [`LlmError::Auth`] from the credential chain names.
const PLATFORM: &str = "aws";

/// The two endpoints `SigV4` signs, each with its service name (the third field
/// of the credential scope, `.../{region}/{service}/aws4_request`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AwsEndpoint {
    /// Claude Platform on AWS: service `aws-external-anthropic`.
    ClaudePlatform,
    /// Claude in Amazon Bedrock (the Messages-shaped endpoint): service
    /// `bedrock-mantle` — not `bedrock`, which is the legacy `InvokeModel`
    /// API's name.
    Bedrock,
}

impl AwsEndpoint {
    /// The `SigV4` service name.
    #[must_use]
    pub const fn service(self) -> &'static str {
        match self {
            AwsEndpoint::ClaudePlatform => "aws-external-anthropic",
            AwsEndpoint::Bedrock => "bedrock-mantle",
        }
    }

    /// The endpoint's name in errors and logs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            AwsEndpoint::ClaudePlatform => "claude-platform-on-aws",
            AwsEndpoint::Bedrock => "bedrock",
        }
    }
}

/// Where `SigV4` credentials come from.
#[async_trait]
pub trait AwsCredentials: Send + Sync + fmt::Debug {
    /// Current credentials (a provider refreshes temporary ones itself).
    ///
    /// # Errors
    /// [`LlmError::Auth`] when the source has none.
    async fn credentials(&self) -> Result<Credentials, LlmError>;
}

/// AWS's default credential chain, resolved lazily on first use so that
/// building an [`crate::Anthropic`] never touches the network or the disk.
pub struct DefaultChain {
    region: String,
    provider: tokio::sync::OnceCell<SharedCredentialsProvider>,
    last: LastFetched,
}

impl DefaultChain {
    /// The chain for `region` (an assumed role talks to that region's STS).
    #[must_use]
    pub fn new(region: impl Into<String>) -> Self {
        Self {
            region: region.into(),
            provider: tokio::sync::OnceCell::new(),
            last: LastFetched::default(),
        }
    }
}

/// The credentials the chain last gave, for when it next fails.
#[derive(Default)]
struct LastFetched(Mutex<Option<Credentials>>);

impl LastFetched {
    /// `fetched`, remembered; or, when the fetch failed or gave credentials
    /// already expired at `now`, the ones remembered, if they carry an expiry
    /// and it is after `now`. Ones with no expiry are not reused: nothing says
    /// they still hold. Nor are any after an error the provider calls
    /// non-recoverable, such as a role it may no longer assume.
    fn settle(&self, fetched: provider::Result, now: SystemTime) -> Result<Credentials, LlmError> {
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let valid = last
            .as_ref()
            .filter(|c| c.expiry().is_some_and(|expiry| expiry > now));
        match (fetched, valid) {
            (Ok(new), Some(kept)) if new.expiry().is_some_and(|expiry| expiry <= now) => {
                tracing::warn!(
                    "AWS gave expired credentials; using the last ones, which are still valid"
                );
                Ok(kept.clone())
            }
            (Ok(new), _) => {
                *last = Some(new.clone());
                Ok(new)
            }
            (Err(e), Some(kept)) if !e.is_non_recoverable() => {
                tracing::warn!(
                    error = %with_causes(&e),
                    "AWS credentials not refreshed; using the last ones, which are still valid"
                );
                Ok(kept.clone())
            }
            (Err(e), _) => Err(LlmError::Auth {
                endpoint: PLATFORM,
                message: e.to_string(),
            }),
        }
    }
}

/// `error` and what caused it: a `CredentialsError` alone says only that
/// loading failed.
fn with_causes(error: &dyn std::error::Error) -> String {
    std::iter::successors(Some(error), |e| e.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}

impl fmt::Debug for DefaultChain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DefaultChain")
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl AwsCredentials for DefaultChain {
    async fn credentials(&self) -> Result<Credentials, LlmError> {
        let provider = self
            .provider
            .get_or_try_init(|| async {
                let config = aws_config::defaults(BehaviorVersion::latest())
                    .region(Region::new(self.region.clone()))
                    .load()
                    .await;
                config.credentials_provider().ok_or_else(|| LlmError::Auth {
                    endpoint: PLATFORM,
                    message: "the default credential chain has no provider".to_owned(),
                })
            })
            .await?;
        let fetched = provider.provide_credentials().await;
        self.last.settle(fetched, SystemTime::now())
    }
}

/// Fixed credentials, for tests against a mock server. Never read from
/// configuration: the operator's keys stay in the platform chain.
#[derive(Clone)]
pub struct StaticCredentials(Credentials);

impl StaticCredentials {
    /// Long-term keys (`session_token: None`) or temporary ones.
    #[must_use]
    pub fn new(
        access_key_id: impl Into<String>,
        secret_access_key: impl Into<String>,
        session_token: Option<String>,
    ) -> Self {
        Self(Credentials::new(
            access_key_id,
            secret_access_key,
            session_token,
            None,
            "static",
        ))
    }
}

impl fmt::Debug for StaticCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaticCredentials")
            .field("access_key_id", &self.0.access_key_id())
            .field("secret", &"<redacted>")
            .finish()
    }
}

#[async_trait]
impl AwsCredentials for StaticCredentials {
    async fn credentials(&self) -> Result<Credentials, LlmError> {
        Ok(self.0.clone())
    }
}

/// Sign `request` in place for `endpoint` in `region`: adds `x-amz-date`,
/// `authorization` and, for temporary credentials, `x-amz-security-token`.
/// Every header already on the request is signed (`host` is derived from
/// the URL), so the request must be complete — body included — before
/// signing; reqwest's own defaults (`accept`, `content-length`) are added
/// later and are not in the signed set, which is what `SignedHeaders`
/// declares.
///
/// # Errors
/// [`LlmError::Auth`] when the request cannot be canonicalised (a header
/// value that is not ASCII, a body that is not in memory — the signature
/// covers the payload, so a streaming body would sign as empty and be
/// rejected upstream with nothing to say why) or the signer rejects its
/// parameters.
pub fn sign_request(
    request: &mut reqwest::Request,
    endpoint: AwsEndpoint,
    region: &str,
    credentials: &Credentials,
    now: SystemTime,
) -> Result<(), LlmError> {
    let auth = |message: String| LlmError::Auth {
        endpoint: endpoint.name(),
        message,
    };
    let headers = request
        .headers()
        .iter()
        .map(|(name, value)| value.to_str().map(|v| (name.as_str(), v)))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| auth(format!("header is not ASCII: {e}")))?;
    let body = match request.body() {
        None => &[][..],
        Some(body) => body
            .as_bytes()
            .ok_or_else(|| auth("the body must be in memory to be signed".to_owned()))?,
    };
    let signable = SignableRequest::new(
        request.method().as_str(),
        request.url().as_str(),
        headers.into_iter(),
        SignableBody::Bytes(body),
    )
    .map_err(|e| auth(e.to_string()))?;
    let identity = credentials.clone().into();
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name(endpoint.service())
        .time(now)
        .settings(SigningSettings::default())
        .build()
        .map_err(|e| auth(e.to_string()))?
        .into();
    let (instructions, _signature) = sign(signable, &params)
        .map_err(|e| auth(e.to_string()))?
        .into_parts();
    let (signed_headers, _query) = instructions.into_parts();
    for header in signed_headers {
        let name =
            HeaderName::from_bytes(header.name().as_bytes()).map_err(|e| auth(e.to_string()))?;
        let mut value = HeaderValue::from_str(header.value()).map_err(|e| auth(e.to_string()))?;
        // The signer marks the session token; the signature is a credential too.
        value.set_sensitive(header.sensitive() || name == reqwest::header::AUTHORIZATION);
        request.headers_mut().insert(name, value);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_names_are_the_documented_ones() {
        assert_eq!(
            AwsEndpoint::ClaudePlatform.service(),
            "aws-external-anthropic"
        );
        assert_eq!(AwsEndpoint::Bedrock.service(), "bedrock-mantle");
    }

    #[test]
    fn a_failed_fetch_falls_back_to_unexpired_credentials_only() {
        use aws_credential_types::provider::error::CredentialsError;
        use std::time::Duration;

        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let expiring = |id: &str, expiry| Credentials::new(id, "secret", None, expiry, "test");
        let failed = || Err(CredentialsError::provider_error("metadata service down"));
        let id = |r: Result<Credentials, LlmError>| r.ok().map(|c| c.access_key_id().to_owned());

        let last = LastFetched::default();
        assert!(matches!(
            last.settle(failed(), now),
            Err(LlmError::Auth { .. })
        ));

        let expiry = now + Duration::from_secs(60);
        for name in ["first", "second"] {
            let fetched = last.settle(Ok(expiring(name, Some(expiry))), now);
            assert_eq!(id(fetched).as_deref(), Some(name));
        }
        assert_eq!(id(last.settle(failed(), now)).as_deref(), Some("second"));
        let stale = last.settle(Ok(expiring("stale", Some(now))), now);
        assert_eq!(id(stale).as_deref(), Some("second"));
        let refused = Err(CredentialsError::non_recoverable("role not assumable"));
        assert!(last.settle(refused, now).is_err());
        assert!(last.settle(failed(), expiry).is_err());

        assert!(last.settle(Ok(expiring("static", None)), now).is_ok());
        assert!(last.settle(failed(), now).is_err());
    }

    #[test]
    fn debug_redacts_the_secret() {
        let c = StaticCredentials::new("AKIDTEST", "very-secret", Some("session-secret".into()));
        let s = format!("{c:?}");
        assert!(
            s.contains("AKIDTEST") && !s.contains("very-secret") && !s.contains("session-secret"),
            "{s}"
        );
        assert!(format!("{:?}", DefaultChain::new("us-east-1")).contains("us-east-1"));
    }

    #[test]
    fn signing_adds_date_token_and_authorization_over_every_header()
    -> Result<(), Box<dyn std::error::Error>> {
        let http = reqwest::Client::new();
        let mut request = http
            .post("http://127.0.0.1:1/anthropic/v1/messages")
            .header("content-type", "application/json")
            .header("anthropic-version", "2023-06-01")
            .body(br#"{"model":"anthropic.claude-opus-5-5"}"#.to_vec())
            .build()?;
        let creds = StaticCredentials::new("AKIDTEST", "secret", Some("tok".into())).0;
        sign_request(
            &mut request,
            AwsEndpoint::Bedrock,
            "us-east-1",
            &creds,
            SystemTime::UNIX_EPOCH,
        )?;
        let h = |n: &str| {
            request
                .headers()
                .get(n)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        };
        assert_eq!(h("x-amz-date"), "19700101T000000Z");
        assert_eq!(h("x-amz-security-token"), "tok");
        let auth = h("authorization");
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDTEST/19700101/us-east-1/bedrock-mantle/aws4_request, SignedHeaders="), "{auth}");
        let signed = auth
            .split("SignedHeaders=")
            .nth(1)
            .and_then(|s| s.split(',').next())
            .unwrap_or_default();
        assert_eq!(
            signed, "anthropic-version;content-type;host;x-amz-date;x-amz-security-token",
            "{auth}"
        );
        let signature = auth.split("Signature=").nth(1).unwrap_or_default();
        assert!(
            signature.len() == 64 && signature.chars().all(|c| c.is_ascii_hexdigit()),
            "{auth}"
        );
        assert!(
            request
                .headers()
                .get("authorization")
                .is_some_and(HeaderValue::is_sensitive)
        );
        assert!(
            request
                .headers()
                .get("x-amz-security-token")
                .is_some_and(HeaderValue::is_sensitive)
        );

        // Long-term keys: no session token header, none in the signed set.
        let mut request = http
            .post("http://127.0.0.1:1/v1/messages")
            .body(Vec::new())
            .build()?;
        let creds = StaticCredentials::new("AKIDTEST", "secret", None).0;
        sign_request(
            &mut request,
            AwsEndpoint::ClaudePlatform,
            "us-west-2",
            &creds,
            SystemTime::UNIX_EPOCH,
        )?;
        assert!(request.headers().get("x-amz-security-token").is_none());
        let auth = request
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(
            auth.contains(
                "/us-west-2/aws-external-anthropic/aws4_request, SignedHeaders=host;x-amz-date,"
            ),
            "{auth}"
        );
        Ok(())
    }
}
