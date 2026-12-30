mod media;
mod providers;
mod security;
mod studio;

use axum::{
    body::Body,
    extract::{Path as AxumPath, Query, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse, Json, Response,
    },
    routing::{get, post},
    Router,
};
use futures_util::stream::Stream;
use regex::Regex;
use rust_embed::RustEmbed;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use studio::Studio;
use tokio::fs;
use tokio::sync::watch;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt as _;
use tower::ServiceExt;
use tower_http::services::ServeFile;

#[derive(RustEmbed)]
#[folder = "assets/"]
struct EmbeddedAssets;

#[derive(Clone)]
struct AppState {
    studio: Studio,
    trusted_hosts: Arc<HashSet<String>>,
    api_token: Option<String>,
}

fn extract_token_from_request(req: &Request) -> Option<String> {
    if let Some(auth) = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(tok) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
        {
            return Some(tok.trim().to_string());
        }
    }
    if let Some(tok) = req
        .headers()
        .get("X-Studio-Token")
        .and_then(|v| v.to_str().ok())
    {
        return Some(tok.trim().to_string());
    }
    if let Some(q) = req.uri().query() {
        for pair in q.split('&') {
            if let Some(val) = pair.strip_prefix("token=") {
                return Some(val.to_string());
            }
        }
    }
    None
}

async fn protect_local_service(
    State(app): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(host) = req
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
    {
        if !security::is_host_trusted(host, &app.trusted_hosts) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": format!("Untrusted Host header: {host}") })),
            )
                .into_response();
        }
    }

    let path = req.uri().path();
    if let Some(ref expected) = app.api_token {
        if path.starts_with("/api/") || path.starts_with("/media/") {
            let provided = extract_token_from_request(&req).unwrap_or_default();
            if !security::constant_time_eq(&provided, expected) {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": "Invalid or missing STUDIO_API_TOKEN" })),
                )
                    .into_response();
            }
        }
    }

    if req.method() == axum::http::Method::POST {
        let headers: &HeaderMap = req.headers();
        let has_studio = headers
            .get("X-Studio")
            .and_then(|v| v.to_str().ok())
            .map(|v| v == "1")
            .unwrap_or(false);
        let is_json = headers
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.contains("application/json"))
            .unwrap_or(false);

        if !has_studio || !is_json {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "Missing X-Studio: 1 or JSON content type" })),
            )
                .into_response();
        }
    }

    next.run(req).await
}

fn resolve_workspace_data_dir(
    st: &Studio,
    headers: &HeaderMap,
    q: &HashMap<String, String>,
) -> Result<(String, PathBuf), Response> {
    let raw = headers
        .get("X-Workspace")
        .and_then(|v| v.to_str().ok())
        .or_else(|| q.get("workspace").map(String::as_str));
    let Some(ws) = security::sanitize_workspace(raw) else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid workspace name (use [a-zA-Z0-9_-]{1,40})" })),
        )
            .into_response());
    };
    let dir = security::workspace_dir(&st.data_dir, &ws);
    Ok((ws, dir))
}

/// Serves `templates/index.html` override on disk if present, otherwise serves the embedded UI.
async fn index(State(app): State<AppState>) -> Response {
    if let Ok(html) = fs::read_to_string(app.studio.base_dir.join("templates/index.html")).await {
        return Html(html).into_response();
    }
    match EmbeddedAssets::get("index.html") {
        Some(file) => {
            let body = std::str::from_utf8(file.data.as_ref())
                .unwrap_or("<h1>Embedded UI error</h1>")
                .to_string();
            Html(body).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Serves static files compiled into the binary via `rust-embed`.
async fn serve_embedded_asset(AxumPath(path): AxumPath<String>) -> Response {
    match EmbeddedAssets::get(&path) {
        Some(content) => {
            let mime = mime_guess::from_path(&path).first_or_octet_stream();
            (
                [(axum::http::header::CONTENT_TYPE, mime.as_ref().to_string())],
                content.data.into_owned(),
            )
                .into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn stream_media(
    State(app): State<AppState>,
    AxumPath((pid, sid, field)): AxumPath<(String, String, String)>,
    req: Request<Body>,
) -> Response {
    let Ok(p) = app.studio.get(&pid) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let target = match field.as_str() {
        "final" => p.final_video,
        "srt" => p.srt_file,
        _ => p
            .scenes
            .into_iter()
            .find(|s| s.id == sid)
            .and_then(|s| match field.as_str() {
                "file" => s.file,
                "thumb" => s.thumb,
                "dub" => s.dub,
                _ => None,
            }),
    };

    let Some(path_str) = target else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = PathBuf::from(path_str);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if !matches!(ext.as_str(), "mp4" | "jpg" | "jpeg" | "png" | "webp" | "srt") {
        return StatusCode::NOT_FOUND.into_response();
    }

    match ServeFile::new(path).oneshot(req).await {
        Ok(res) => res.into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn api_events(
    State(app): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = app.studio.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|msg| match msg {
        Ok(ev) => {
            let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into());
            Some(Ok(Event::default().event("project").data(data)))
        }
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn api_estimate(Json(body): Json<Value>) -> Response {
    let count = body["count"].as_u64().unwrap_or(4) as u32;
    let duration = body["duration"].as_u64().unwrap_or(7) as u32;
    let voice = body["voice"].as_bool().unwrap_or(false);
    let narration_chars = body["narration_chars"].as_u64().unwrap_or(0) as usize;
    let video_rate = body["video_usd_per_sec"].as_f64();
    let llm_rate = body["llm_usd_per_request"].as_f64();
    let tts_rate = body["tts_usd_per_1k_chars"].as_f64();

    let est = Studio::estimate_cost(
        count,
        duration,
        voice,
        narration_chars,
        video_rate,
        llm_rate,
        tts_rate,
    );
    Json(est).into_response()
}

async fn api_workspaces_get(State(app): State<AppState>) -> Response {
    Json(json!({ "workspaces": security::list_workspaces(&app.studio.data_dir) })).into_response()
}

async fn api_workspaces_post(State(app): State<AppState>, Json(body): Json<Value>) -> Response {
    let Some(ws) = security::sanitize_workspace(body["name"].as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid workspace name (use [a-zA-Z0-9_-]{1,40})" })),
        )
            .into_response();
    };
    let dir = security::workspace_dir(&app.studio.data_dir, &ws);
    if let Err(e) = fs::create_dir_all(&dir).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response();
    }
    Json(json!({
        "workspace": ws,
        "workspaces": security::list_workspaces(&app.studio.data_dir)
    }))
    .into_response()
}

async fn api_state(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (ws, ws_dir) = match resolve_workspace_data_dir(&app.studio, &headers, &q) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let cfg = providers::load_settings(&app.studio.base_dir);
    let projects: Vec<Value> = app
        .studio
        .list()
        .unwrap_or_default()
        .iter()
        .map(Studio::view)
        .collect();
    let (pending, auth_err) = app.studio.auth_pending.lock().unwrap().clone();
    let connected = ws_dir.join("youtube.json").exists();

    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "workspace": ws,
        "auth_required": app.api_token.is_some(),
        "projects": projects,
        "connected": connected,
        "auth": { "pending": pending, "error": auth_err },
        "openrouter": cfg.get("OPENROUTER_API_KEY").map(|s| !s.is_empty()).unwrap_or(false),
        "api_key": providers::youtube_api_key(&app.studio.base_dir).is_some(),
        "channel_id": cfg.get("YOUTUBE_CHANNEL_ID").cloned().unwrap_or_default(),
    }))
    .into_response()
}

async fn api_options_get(State(app): State<AppState>) -> Response {
    api_options_inner(app.studio, false).await
}

async fn api_options_post(State(app): State<AppState>) -> Response {
    api_options_inner(app.studio, true).await
}

async fn api_options_inner(st: Studio, refresh: bool) -> Response {
    match providers::fetch_models(&st.base_dir, &st.data_dir, refresh).await {
        Ok(models) => {
            let voices: Vec<Value> = providers::VOICES
                .iter()
                .map(|(id, name)| json!({ "id": id, "name": name }))
                .collect();
            Json(json!({
                "defaults": Studio::view(&st.defaults()),
                "models": models,
                "voices": voices,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_settings(State(app): State<AppState>, Json(body): Json<Value>) -> Response {
    let allowed = [
        "OPENROUTER_API_KEY",
        "YOUTUBE_CHANNEL_ID",
        "YOUTUBE_API_KEY",
        "ELEVENLABS_VOICE_ID",
        "OPENROUTER_MODEL",
    ];
    let re = Regex::new(r"^[\w./:@+-]+$").unwrap();
    let env_path = app.studio.base_dir.join(".env");
    let mut lines: Vec<String> = fs::read_to_string(&env_path)
        .await
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();

    for key in allowed {
        if let Some(val) = body[key].as_str() {
            let val = val.trim();
            if val.len() > 300 || (!val.is_empty() && !re.is_match(val)) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("Invalid value for {key}") })),
                )
                    .into_response();
            }
            lines.retain(|l| !l.starts_with(&format!("{key}=")));
            lines.push(format!("{key}={val}"));
        }
    }

    if let Err(e) = fs::write(&env_path, lines.join("\n") + "\n").await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    Json(json!({ "ok": true })).into_response()
}

async fn api_plan(State(app): State<AppState>, Json(body): Json<Value>) -> Response {
    match app.studio.plan(&body).await {
        Ok(p) => Json(Studio::view(&p)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_project(
    State(app): State<AppState>,
    AxumPath(pid): AxumPath<String>,
    Json(body): Json<Value>,
) -> Response {
    let pending = app.studio.auth_pending.lock().unwrap().0;
    let act = body["action"].as_str().unwrap_or("");
    if pending && matches!(act, "publish" | "generate" | "generate_upload") {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "YouTube OAuth connection in progress" })),
        )
            .into_response();
    }

    match app.studio.action(&pid, &body).await {
        Ok(p) => Json(Studio::view(&p)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_connect(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (ws, ws_dir) = match resolve_workspace_data_dir(&app.studio, &headers, &q) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    if let Ok(items) = app.studio.list() {
        let busy_upload = items.iter().any(|p| {
            matches!(p.state.as_str(), "scheduled" | "upload_queue" | "uploading")
                || (matches!(p.state.as_str(), "queued" | "rendering")
                    && (p.privacy == "scheduled" || p.auto_upload))
        });
        if busy_upload {
            return (
                StatusCode::CONFLICT,
                Json(json!({ "error": "Cannot connect YouTube while uploads are queued or scheduled" })),
            )
                .into_response();
        }
    }

    {
        let mut auth = app.studio.auth_pending.lock().unwrap();
        if auth.0 {
            return (
                StatusCode::CONFLICT,
                Json(json!({ "error": "OAuth connection already in progress" })),
            )
                .into_response();
        }
        *auth = (true, String::new());
    }

    let st_bg = app.studio.clone();
    tokio::spawn(async move {
        let res = providers::connect_youtube_oauth_pkce(&st_bg.base_dir, &ws_dir).await;
        let mut auth = st_bg.auth_pending.lock().unwrap();
        match res {
            Ok(_) => *auth = (false, String::new()),
            Err(e) => *auth = (false, e.to_string()),
        }
    });

    Json(json!({ "pending": true, "workspace": ws })).into_response()
}

async fn api_channel(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (_ws, ws_dir) = match resolve_workspace_data_dir(&app.studio, &headers, &q) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let page = q.get("page").map(String::as_str);
    match providers::channel_page(&app.studio.base_dir, &ws_dir, page).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

/// Fetches channel analytics (`views`, `estimatedMinutesWatched`, `averageViewDuration`,
/// `averageViewPercentage`, `likes`, `subscribersGained`) via YouTube Analytics API v2.
async fn api_analytics(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (_ws, ws_dir) = match resolve_workspace_data_dir(&app.studio, &headers, &q) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let start = q.get("start_date").map(String::as_str);
    let end = q.get("end_date").map(String::as_str);
    let by = q.get("by").map(String::as_str).unwrap_or("day");

    match providers::fetch_channel_analytics(&app.studio.base_dir, &ws_dir, start, end, by).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn shutdown_signal(tx: watch::Sender<bool>) {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    println!("Shutdown signal received — pausing workers...");
    let _ = tx.send(true);
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let base_dir = std::env::current_dir()?;
    let data_dir = std::env::var("STUDIO_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| base_dir.join("studio_data"));
    let port: u16 = std::env::var("STUDIO_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5077);

    let cfg = providers::load_settings(&base_dir);
    let api_token = cfg
        .get("STUDIO_API_TOKEN")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let st = Studio::new(base_dir, data_dir, shutdown_rx);
    st.initialize()?;

    let render_handle = tokio::spawn(st.clone().worker_loop("render"));
    let upload_handle = tokio::spawn(st.clone().worker_loop("upload"));

    let state = AppState {
        studio: st,
        trusted_hosts: Arc::new(security::trusted_hosts()),
        api_token,
    };

    let app = Router::new()
        .route("/", get(index))
        .route("/assets/*path", get(serve_embedded_asset))
        .route("/media/:pid/:sid/:field", get(stream_media))
        .route("/api/events", get(api_events))
        .route("/api/estimate", post(api_estimate))
        .route(
            "/api/workspaces",
            get(api_workspaces_get).post(api_workspaces_post),
        )
        .route("/api/state", get(api_state))
        .route("/api/options", get(api_options_get).post(api_options_post))
        .route("/api/settings", post(api_settings))
        .route("/api/plan", post(api_plan))
        .route("/api/project/:pid", post(api_project))
        .route("/api/connect", post(api_connect))
        .route("/api/channel", get(api_channel))
        .route("/api/analytics", get(api_analytics))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            protect_local_service,
        ))
        .with_state(state);

    let addr = format!("0.0.0.0:{port}");
    println!("YouTube Automation Studio (Rust v1.0.0) listening on http://localhost:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(shutdown_tx))
        .await?;

    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let _ = render_handle.await;
        let _ = upload_handle.await;
    })
    .await;
    Ok(())
}
