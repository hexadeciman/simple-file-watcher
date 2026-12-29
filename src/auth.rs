use axum::http::StatusCode;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const REFRESH_INTERVAL: Duration = Duration::from_secs(3600);
const RETRY_INTERVAL: Duration = Duration::from_secs(60);
const MAX_METADATA_BYTES: usize = 256 * 1024;

struct Cache {
    keys: JwkSet,
    refreshed: Option<Instant>,
    attempted: Option<Instant>,
}

pub struct Auth {
    client: reqwest::Client,
    issuer: String,
    audience: String,
    user: String,
    cache: Mutex<Cache>,
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
}

impl Auth {
    #[cfg(test)]
    pub async fn allow_test_refresh(&self) {
        self.cache.lock().await.attempted = None;
    }

    pub fn new(issuer: String, audience: String, user: String) -> anyhow::Result<Self> {
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            issuer,
            audience,
            user,
            cache: Mutex::new(Cache {
                keys: JwkSet { keys: vec![] },
                refreshed: None,
                attempted: None,
            }),
        })
    }

    async fn fetch_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> anyhow::Result<T> {
        let mut response = self.client.get(url).send().await?.error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            anyhow::ensure!(
                bytes.len() + chunk.len() <= MAX_METADATA_BYTES,
                "Authentication metadata too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn refresh(&self) -> anyhow::Result<JwkSet> {
        let metadata: Discovery = self
            .fetch_json(&format!("{}/.well-known/openid-configuration", self.issuer))
            .await?;
        anyhow::ensure!(metadata.issuer == self.issuer, "Unexpected OIDC issuer");
        let issuer = reqwest::Url::parse(&self.issuer)?;
        let keys_url = reqwest::Url::parse(&metadata.jwks_uri)?;
        anyhow::ensure!(
            keys_url.origin() == issuer.origin()
                && keys_url.username().is_empty()
                && keys_url.password().is_none(),
            "Unexpected JWKS origin"
        );
        let keys: JwkSet = self.fetch_json(&metadata.jwks_uri).await?;
        anyhow::ensure!(!keys.keys.is_empty(), "Empty JWKS");
        Ok(keys)
    }

    pub async fn authorize(&self, token: &str) -> Result<(), StatusCode> {
        let unauthorized = StatusCode::UNAUTHORIZED;
        if token.len() > 16 * 1024 {
            return Err(unauthorized);
        }
        let header = decode_header(token).map_err(|_| unauthorized)?;
        if !matches!(header.alg, Algorithm::RS256 | Algorithm::ES256) {
            return Err(unauthorized);
        }
        let kid = header
            .kid
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or(unauthorized)?;
        let mut cache = self.cache.lock().await;
        let stale = cache
            .refreshed
            .is_none_or(|at| at.elapsed() >= REFRESH_INTERVAL);
        let unknown = cache.keys.find(kid).is_none();
        if stale || unknown {
            if cache
                .attempted
                .is_none_or(|at| at.elapsed() >= RETRY_INTERVAL)
            {
                cache.attempted = Some(Instant::now());
                match self.refresh().await {
                    Ok(keys) => {
                        cache.keys = keys;
                        cache.refreshed = Some(Instant::now());
                    }
                    Err(_) => {
                        // Do not log tokens, keys, request URLs or credentials.
                        tracing::warn!("Unable to refresh authentication metadata");
                        return Err(unauthorized);
                    }
                }
            } else if stale {
                return Err(unauthorized);
            }
        }
        let jwk = cache.keys.find(kid).ok_or(unauthorized)?;
        if jwk
            .common
            .public_key_use
            .as_ref()
            .is_some_and(|usage| *usage != jsonwebtoken::jwk::PublicKeyUse::Signature)
        {
            return Err(unauthorized);
        }
        if jwk
            .common
            .key_algorithm
            .as_ref()
            .is_some_and(|alg| format!("{alg:?}") != format!("{:?}", header.alg))
        {
            return Err(unauthorized);
        }
        let key = DecodingKey::from_jwk(jwk).map_err(|_| unauthorized)?;
        drop(cache);
        let mut validation = Validation::new(header.alg);
        validation.set_issuer(&[&self.issuer]);
        validation.set_audience(&[&self.audience]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.validate_nbf = true;
        validation.leeway = 300; // Match ASP.NET's default clock skew.
        let claims = decode::<Claims>(token, &key, &validation)
            .map_err(|_| unauthorized)?
            .claims;
        if claims.sub != self.user {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }
}
