use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::{get, post};
use futures_util::{SinkExt, StreamExt};
use harness_core::HarnessRuntime;
use harness_core::provider::Message;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const EMBEDDED_UI_HTML: &str = include_str!("web/index.html");

struct DaemonState {
    runtime: Arc<HarnessRuntime>,
    auth_token: String,
}

#[derive(Deserialize)]
struct RunRequest {
    task: String,
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    version: &'static str,
    profile: String,
    model: String,
    tools: Vec<String>,
}

#[derive(Deserialize)]
struct WsQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientWsMsg {
    Run { task: String },
    Cancel,
    Clear,
    Ping,
}

/// Start the hardened local HTTP/WebSocket daemon with the embedded Web-UI.
///
/// Security defaults:
/// - Binds strictly to `127.0.0.1` unless explicitly overridden in config/CLI.
/// - Requires Bearer token authentication on `/api/*` and `/ws`.
/// - Constant-time token comparison.
/// - Bounded request body size (`daemon.max_body_bytes`).
/// - No wildcard `Access-Control-Allow-Origin: *`.
/// - Isolated per-connection conversation history & cancellation token.
pub async fn serve(runtime: Arc<HarnessRuntime>) -> Result<(), Box<dyn std::error::Error>> {
    let auth_token = runtime
        .config
        .daemon
        .auth_token
        .clone()
        .or_else(|| {
            std::env::var("HARNESS_AUTH_TOKEN")
                .ok()
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| format!("hrn_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()));

    let bind = runtime.config.daemon.bind.clone();
    let port = runtime.config.daemon.port;
    let max_body = runtime.config.daemon.max_body_bytes;

    let state = Arc::new(DaemonState {
        runtime: Arc::clone(&runtime),
        auth_token: auth_token.clone(),
    });

    let app = Router::new()
        .route("/", get(ui_handler))
        .route("/health", get(health_handler))
        .route("/api/run", post(api_run_handler))
        .route("/api/sessions", get(api_sessions_handler))
        .route("/ws", get(ws_upgrade_handler))
        .layer(DefaultBodyLimit::max(max_body))
        .with_state(state);

    let addr: SocketAddr = format!("{bind}:{port}").parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;

    println!("Harness daemon v{}", env!("CARGO_PKG_VERSION"));
    println!(
        "  Profile:  {} ({})",
        runtime.profile_name, runtime.profile.model
    );
    println!("  Web-UI:   http://{addr}/");
    println!("  API:      http://{addr}/api/run");
    println!("  WS:       ws://{addr}/ws");
    println!("  Token:    {auth_token}");
    println!("  Tip:      open http://{addr}/#token={auth_token}");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    Ok(())
}

async fn ui_handler() -> Response {
    let mut res = Html(EMBEDDED_UI_HTML).into_response();
    res.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self' ws: wss:;",
        ),
    );
    res
}

async fn health_handler(State(state): State<Arc<DaemonState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        profile: state.runtime.profile_name.clone(),
        model: state.runtime.profile.model.clone(),
        tools: state.runtime.tools.names(),
    })
}

async fn api_run_handler(
    State(state): State<Arc<DaemonState>>,
    headers: HeaderMap,
    Json(payload): Json<RunRequest>,
) -> Response {
    if !is_authorized_headers(&headers, &state.auth_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Unauthorized: missing or invalid Bearer token" })),
        )
            .into_response();
    }

    if payload.task.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Field 'task' must not be empty" })),
        )
            .into_response();
    }

    match state
        .runtime
        .run(&payload.task, CancellationToken::new())
        .await
    {
        Ok((result, _)) => (StatusCode::OK, Json(result)).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn api_sessions_handler(
    State(state): State<Arc<DaemonState>>,
    headers: HeaderMap,
) -> Response {
    if !is_authorized_headers(&headers, &state.auth_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Unauthorized" })),
        )
            .into_response();
    }

    match state.runtime.store.list_sessions(30) {
        Ok(sessions) => (StatusCode::OK, Json(sessions)).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn ws_upgrade_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<DaemonState>>,
    headers: HeaderMap,
    Query(query): Query<WsQuery>,
) -> Response {
    let token_ok = is_authorized_headers(&headers, &state.auth_token)
        || query
            .token
            .as_deref()
            .is_some_and(|t| constant_time_eq(t, &state.auth_token));

    if !token_ok {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }

    let runtime = Arc::clone(&state.runtime);
    ws.on_upgrade(move |socket| handle_ws_connection(socket, runtime))
}

async fn handle_ws_connection(socket: WebSocket, runtime: Arc<HarnessRuntime>) {
    let (ws_tx, mut ws_rx) = socket.split();
    let ws_tx = Arc::new(Mutex::new(ws_tx));

    let init_msg = serde_json::json!({
        "type": "hello",
        "version": env!("CARGO_PKG_VERSION"),
        "profile": runtime.profile_name,
        "model": runtime.profile.model,
        "tools": runtime.tools.names(),
    });
    let _ = ws_tx
        .lock()
        .await
        .send(WsMessage::Text(init_msg.to_string().into()))
        .await;

    // Isolated per-WebSocket-connection state (never shared with other clients!)
    let history: Arc<Mutex<Vec<Message>>> = Arc::new(Mutex::new(Vec::new()));
    let active_cancel: Arc<Mutex<Option<CancellationToken>>> = Arc::new(Mutex::new(None));

    // Forward live EventBus events to this WebSocket client
    let mut event_rx = runtime.bus.subscribe();
    let ws_tx_events = Arc::clone(&ws_tx);
    let forwarder = tokio::spawn(async move {
        while let Ok(ev) = event_rx.recv().await {
            if let Ok(json) = serde_json::to_string(&ev) {
                if ws_tx_events
                    .lock()
                    .await
                    .send(WsMessage::Text(json.into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    });

    while let Some(Ok(frame)) = ws_rx.next().await {
        let WsMessage::Text(text) = frame else {
            continue;
        };
        let Ok(msg) = serde_json::from_str::<ClientWsMsg>(&text) else {
            continue;
        };

        match msg {
            ClientWsMsg::Ping => {
                let _ = ws_tx
                    .lock()
                    .await
                    .send(WsMessage::Text(r#"{"type":"pong"}"#.into()))
                    .await;
            }
            ClientWsMsg::Clear => {
                history.lock().await.clear();
                let _ = ws_tx
                    .lock()
                    .await
                    .send(WsMessage::Text(r#"{"type":"cleared"}"#.into()))
                    .await;
            }
            ClientWsMsg::Cancel => {
                if let Some(tok) = active_cancel.lock().await.take() {
                    tok.cancel();
                }
            }
            ClientWsMsg::Run { task } => {
                let cancel = CancellationToken::new();
                *active_cancel.lock().await = Some(cancel.clone());

                let rt = Arc::clone(&runtime);
                let hist = Arc::clone(&history);
                let tx = Arc::clone(&ws_tx);
                let cancel_slot = Arc::clone(&active_cancel);

                tokio::spawn(async move {
                    let prior = hist.lock().await.clone();
                    match rt.run_with_history(&task, prior, cancel).await {
                        Ok((result, state)) => {
                            *hist.lock().await = state.messages;
                            let done = serde_json::json!({
                                "type": "run_complete",
                                "result": result,
                            });
                            let _ = tx
                                .lock()
                                .await
                                .send(WsMessage::Text(done.to_string().into()))
                                .await;
                        }
                        Err(err) => {
                            let err_msg = serde_json::json!({
                                "type": "run_error",
                                "message": err.to_string(),
                            });
                            let _ = tx
                                .lock()
                                .await
                                .send(WsMessage::Text(err_msg.to_string().into()))
                                .await;
                        }
                    }
                    *cancel_slot.lock().await = None;
                });
            }
        }
    }

    if let Some(tok) = active_cancel.lock().await.take() {
        tok.cancel();
    }
    forwarder.abort();
}

fn is_authorized_headers(headers: &HeaderMap, expected_token: &str) -> bool {
    let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let Some(provided) = auth.strip_prefix("Bearer ") else {
        return false;
    };
    constant_time_eq(provided, expected_token)
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    println!("\nShutting down harness daemon...");
}
