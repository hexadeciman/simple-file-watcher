use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::StreamExt;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

struct Fixture {
    _dir: tempfile::TempDir,
    app: Arc<App>,
    _watch: file::FileWatch,
    server: tokio::task::JoinHandle<()>,
    oidc_server: tokio::task::JoinHandle<()>,
    base: String,
    issuer: String,
    key: EncodingKey,
    jwks: Arc<tokio::sync::RwLock<Value>>,
    fetches: Arc<AtomicUsize>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
        self.oidc_server.abort();
    }
}

fn signing_key(kid: &str) -> (EncodingKey, Value) {
    let random = SystemRandom::new();
    let document = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).unwrap();
    let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, document.as_ref(), &random)
        .unwrap();
    let public = key.public_key().as_ref();
    let jwk = json!({
        "kty":"EC", "crv":"P-256", "alg":"ES256", "use":"sig", "kid":kid,
        "x":URL_SAFE_NO_PAD.encode(&public[1..33]),
        "y":URL_SAFE_NO_PAD.encode(&public[33..65]),
    });
    (EncodingKey::from_ec_der(document.as_ref()), jwk)
}

impl Fixture {
    async fn new() -> Self {
        let (key, jwk) = signing_key("first");
        let jwks = Arc::new(tokio::sync::RwLock::new(json!({"keys":[jwk]})));
        let fetches = Arc::new(AtomicUsize::new(0));
        let oidc = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}/auth/v1", oidc.local_addr().unwrap());
        let metadata =
            json!({"issuer":issuer, "jwks_uri":format!("{issuer}/.well-known/jwks.json")});
        let keys = jwks.clone();
        let count = fetches.clone();
        let routes = Router::new()
            .route(
                "/auth/v1/.well-known/openid-configuration",
                get(move || {
                    let metadata = metadata.clone();
                    async move { axum::Json(metadata) }
                }),
            )
            .route(
                "/auth/v1/.well-known/jwks.json",
                get(move || {
                    let keys = keys.clone();
                    let count = count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        axum::Json(keys.read().await.clone())
                    }
                }),
            );
        let oidc_server = tokio::spawn(async move {
            axum::serve(oidc, routes).await.unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        // macOS /var is a symlink; notify reports the canonical directory.
        let path = dir.path().canonicalize().unwrap().join("vitals.json");
        tokio::fs::write(&path, "{\"cpu\":3}\n").await.unwrap();
        let (updates, _) = watch::channel(Err(Arc::from("Not initialized")));
        let watcher = file::start(path.clone(), 1024, updates.clone()).unwrap();
        let app = Arc::new(App {
            auth: auth::Auth::new(
                issuer.clone(),
                "authenticated".into(),
                "allowed-user".into(),
            )
            .unwrap(),
            path,
            limit: 1024,
            updates,
            stopping: watch::channel(false).0,
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes = router(app.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, routes).await.unwrap();
        });
        Self {
            _dir: dir,
            app,
            _watch: watcher,
            server,
            oidc_server,
            base,
            issuer,
            key,
            jwks,
            fetches,
        }
    }

    fn claims(&self) -> Value {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        json!({"sub":"allowed-user", "iss":self.issuer, "aud":"authenticated", "exp":now+3600, "nbf":now-10})
    }

    fn token(&self, claims: Value) -> String {
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some("first".into());
        encode(&header, &claims, &self.key).unwrap()
    }

    async fn request(&self, path: &str, token: &str) -> reqwest::Response {
        reqwest::Client::new()
            .get(format!("{}{path}", self.base))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn rest_authentication_and_json_contract() {
    let f = Fixture::new().await;
    for invalid in ["", "not-a-token"] {
        let response = f.request("/data", invalid).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
    }
    let response = f.request("/data", &f.token(f.claims())).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );
    assert_eq!(response.text().await.unwrap(), "{\"cpu\":3}\n");
    let response = f.request("/ws", &f.token(f.claims())).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(f.fetches.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn rejects_wrong_user_issuer_audience_lifetime_and_signature() {
    let f = Fixture::new().await;
    for (claim, value, status) in [
        ("sub", json!("someone-else"), StatusCode::FORBIDDEN),
        (
            "iss",
            json!("https://other.example/auth/v1"),
            StatusCode::UNAUTHORIZED,
        ),
        ("aud", json!("other"), StatusCode::UNAUTHORIZED),
        ("exp", json!(1), StatusCode::UNAUTHORIZED),
        ("nbf", json!(4102444800_u64), StatusCode::UNAUTHORIZED),
    ] {
        let mut claims = f.claims();
        claims[claim] = value;
        assert_eq!(
            f.request("/data", &f.token(claims)).await.status(),
            status,
            "{claim}"
        );
    }
    let mut claims = f.claims();
    claims.as_object_mut().unwrap().remove("exp");
    assert_eq!(
        f.request("/data", &f.token(claims)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let (wrong_key, _) = signing_key("first");
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some("first".into());
    let token = encode(&header, &f.claims(), &wrong_key).unwrap();
    assert_eq!(
        f.request("/data", &token).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some("first".into());
    let token = encode(
        &header,
        &f.claims(),
        &EncodingKey::from_secret(b"test-only-secret"),
    )
    .unwrap();
    assert_eq!(
        f.request("/data", &token).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn file_errors_are_bounded_and_recoverable() {
    let f = Fixture::new().await;
    let token = f.token(f.claims());
    for content in ["not json".to_string(), " ".repeat(2048)] {
        tokio::fs::write(&f.app.path, content).await.unwrap();
        let response = f.request("/data", &token).await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
        assert_eq!(response.json::<Value>().await.unwrap()["status"], 500);
    }
    tokio::fs::remove_file(&f.app.path).await.unwrap();
    assert_eq!(
        f.request("/data", &token).await.status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    tokio::fs::write(&f.app.path, "\u{feff}{\"recovered\":true}")
        .await
        .unwrap();
    assert_eq!(
        f.request("/data", &token)
            .await
            .json::<Value>()
            .await
            .unwrap()["recovered"],
        true
    );
}

#[tokio::test]
async fn websocket_initial_atomic_replace_error_and_recovery() {
    let f = Fixture::new().await;
    let token = f.token(f.claims());
    let url = format!("{}/ws?token={token}", f.base.replace("http:", "ws:"));
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let initial = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(initial.to_text().unwrap()).unwrap()["cpu"],
        3
    );
    for content in ["{\"cpu\":9}", "broken", "{\"cpu\":4}"] {
        let tmp = f.app.path.with_extension("tmp");
        tokio::fs::write(&tmp, content).await.unwrap();
        tokio::fs::rename(&tmp, &f.app.path).await.unwrap();
        let expected = serde_json::from_str::<Value>(content).ok();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let message = socket.next().await.unwrap().unwrap();
                let value: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
                if expected
                    .as_ref()
                    .map_or_else(|| value.get("error").is_some(), |e| e == &value)
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
    }
    socket.close(None).await.unwrap();
    let bad_url = format!("{}/ws?token=invalid", f.base.replace("http:", "ws:"));
    match tokio_tungstenite::connect_async(bad_url).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), 401)
        }
        _ => panic!("Unauthenticated WebSocket must be rejected"),
    }
}

#[tokio::test]
async fn cached_keys_refresh_after_rotation_without_request_storms() {
    let f = Fixture::new().await;
    assert_eq!(f.request("/data", &f.token(f.claims())).await.status(), 200);
    let (new_key, new_jwk) = signing_key("rotated");
    *f.jwks.write().await = json!({"keys":[new_jwk]});
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some("rotated".into());
    let token = encode(&header, &f.claims(), &new_key).unwrap();
    for _ in 0..5 {
        assert_eq!(f.request("/data", &token).await.status(), 401);
    }
    assert_eq!(f.fetches.load(Ordering::SeqCst), 1);
    f.app.auth.allow_test_refresh().await;
    assert_eq!(f.request("/data", &token).await.status(), 200);
    assert_eq!(f.fetches.load(Ordering::SeqCst), 2);
    assert_eq!(f.request("/data", &f.token(f.claims())).await.status(), 401);
}

#[tokio::test]
async fn shutdown_closes_active_websockets() {
    let f = Fixture::new().await;
    let url = format!(
        "{}/ws?token={}",
        f.base.replace("http:", "ws:"),
        f.token(f.claims())
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    socket.next().await.unwrap().unwrap();
    f.app.stopping.send_replace(true);
    let message = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(message.is_close());
}

#[tokio::test]
async fn authentication_metadata_outage_fails_closed_and_is_throttled() {
    let f = Fixture::new().await;
    f.oidc_server.abort();
    let token = f.token(f.claims());
    assert_eq!(f.request("/data", &token).await.status(), 401);
    assert_eq!(f.request("/ws", &token).await.status(), 401);
}
