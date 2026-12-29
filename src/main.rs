mod auth;
mod config;
mod file;

use axum::{
    Router,
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::watch;

struct App {
    auth: auth::Auth,
    path: PathBuf,
    limit: u64,
    updates: watch::Sender<file::Snapshot>,
    stopping: watch::Sender<bool>,
}

fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/data", get(data))
        .route("/ws", get(ws))
        .with_state(app)
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        Some(token.trim())
    } else {
        None
    }
}

fn auth_error(code: StatusCode) -> Response {
    let mut response = code.into_response();
    if code == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, "Bearer".parse().unwrap());
    }
    response
}

async fn data(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if let Err(code) = app.auth.authorize(bearer(&headers).unwrap_or("")).await {
        return auth_error(code);
    }
    match file::read(&app.path, app.limit).await {
        Ok(text) => ([(header::CONTENT_TYPE, "application/json; charset=utf-8")], text.to_string()).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "application/problem+json")],
            serde_json::json!({"type":"about:blank", "title":"An error occurred while processing your request.", "status":500, "detail":error.as_ref()}).to_string(),
        ).into_response(),
    }
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

async fn ws(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    upgrade: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let token = query
        .token
        .as_deref()
        .filter(|t| !t.is_empty())
        .or_else(|| bearer(&headers))
        .unwrap_or("");
    if let Err(code) = app.auth.authorize(token).await {
        return auth_error(code);
    }
    let Ok(upgrade) = upgrade else {
        return (StatusCode::BAD_REQUEST, "Expected a WebSocket request.").into_response();
    };
    upgrade
        .max_message_size(4096)
        .max_frame_size(4096)
        .on_upgrade(move |socket| stream(socket, app))
}

async fn send(socket: &mut WebSocket, snapshot: file::Snapshot) -> bool {
    let text = match snapshot {
        Ok(text) => text.to_string(),
        Err(error) => serde_json::json!({"error":error.as_ref()}).to_string(),
    };
    matches!(
        tokio::time::timeout(
            Duration::from_secs(10),
            socket.send(Message::Text(text.into()))
        )
        .await,
        Ok(Ok(()))
    )
}

async fn stream(mut socket: WebSocket, app: Arc<App>) {
    // Subscribe before reading so an update concurrent with the initial read is not lost.
    let mut updates = app.updates.subscribe();
    let mut stopping = app.stopping.subscribe();
    if *stopping.borrow() {
        return;
    }
    if !send(&mut socket, file::read(&app.path, app.limit).await).await {
        return;
    }
    loop {
        tokio::select! {
            _ = stopping.changed() => {
                let _ = tokio::time::timeout(Duration::from_secs(2), socket.send(Message::Close(None))).await;
                break;
            }
            result = updates.changed() => {
                if result.is_err() { break; }
                let snapshot = updates.borrow_and_update().clone();
                if !send(&mut socket, snapshot).await { break; }
            }
            message = socket.recv() => {
                match message {
                    None | Some(Err(_)) => break,
                    Some(Ok(Message::Close(frame))) => {
                        let _ = tokio::time::timeout(Duration::from_secs(2), socket.send(Message::Close(frame))).await;
                        break;
                    }
                    Some(Ok(Message::Ping(bytes))) => {
                        if !matches!(tokio::time::timeout(Duration::from_secs(2), socket.send(Message::Pong(bytes))).await, Ok(Ok(()))) {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

#[tokio::main(worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "filestreamer=info".into()),
        )
        .init();
    let config = config::Config::load()?;
    let (updates, _) = watch::channel(Err(Arc::from("No snapshot yet.")));
    let _watch = file::start(config.path.clone(), config.max_json_bytes, updates.clone())?;
    let app = Arc::new(App {
        auth: auth::Auth::new(config.issuer, config.audience, config.user)?,
        path: config.path,
        limit: config.max_json_bytes,
        updates,
        stopping: watch::channel(false).0,
    });
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    tracing::info!(address = %listener.local_addr()?, "FileStreamer listening");
    axum::serve(listener, router(app.clone()))
        .with_graceful_shutdown(async move {
            shutdown().await;
            app.stopping.send_replace(true);
        })
        .await?;
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests;
