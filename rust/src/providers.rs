use crate::media::{self, OpenRouterClient};
use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use rand::RngCore;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::sleep;
use url::Url;

pub const DEFAULT_TEXT_MODEL: &str = "google/gemini-2.5-flash-lite";
pub const DEFAULT_VIDEO_MODEL: &str = "heygen/heygen-video-1";
pub const DEFAULT_VOICE: &str = "george";
pub const SPEECH_MODEL: &str = "elevenlabs/eleven-v3";
pub const UPLOAD_CHUNK_SIZE: usize = 2 * 1024 * 1024; // 2 MB chunks (multiple of 256 KB)
pub const UPLOAD_MAX_RETRIES: u32 = 4;

pub const YOUTUBE_SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/youtube.upload",
    "https://www.googleapis.com/auth/youtube.readonly",
];

pub const YOUTUBE_ANALYTICS_SCOPE: &str = "https://www.googleapis.com/auth/yt-analytics.readonly";

pub const VOICES: &[(&str, &str)] = &[
    ("adam", "Adam"),
    ("alice", "Alice"),
    ("bella", "Bella"),
    ("bill", "Bill"),
    ("brian", "Brian"),
    ("callum", "Callum"),
    ("charlie", "Charlie"),
    ("chris", "Chris"),
    ("daniel", "Daniel"),
    ("eric", "Eric"),
    ("george", "George"),
    ("harry", "Harry"),
    ("jessica", "Jessica"),
    ("laura", "Laura"),
    ("liam", "Liam"),
    ("lily", "Lily"),
    ("matilda", "Matilda"),
    ("river", "River"),
    ("roger", "Roger"),
    ("sarah", "Sarah"),
    ("will", "Will"),
];

pub fn voice_name(value: Option<&str>) -> String {
    match value.map(str::trim) {
        None | Some("") | Some("JBFqnCBsd6RMkjVDRZzb") => DEFAULT_VOICE.to_string(),
        Some(v) => {
            let lower = v.to_lowercase();
            if VOICES.iter().any(|(k, _)| *k == lower) {
                lower
            } else {
                v.to_string()
            }
        }
    }
}

pub fn load_settings(base_dir: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let candidates = [
        base_dir.parent().map(|p| p.join(".env")),
        Some(base_dir.join(".env")),
    ];
    for path in candidates.into_iter().flatten() {
        if let Ok(iter) = dotenvy::from_path_iter(&path) {
            for item in iter.flatten() {
                map.insert(item.0, item.1);
            }
        }
    }
    for (k, v) in std::env::vars() {
        map.insert(k, v);
    }
    map
}

pub fn openrouter_api(base_dir: &Path) -> Result<OpenRouterClient> {
    let cfg = load_settings(base_dir);
    let key = cfg.get("OPENROUTER_API_KEY").cloned().unwrap_or_default();
    let origin = cfg.get("OPENROUTER_API_ORIGIN").cloned();
    OpenRouterClient::new(key, origin)
}

pub async fn fetch_models(base_dir: &Path, data_dir: &Path, refresh: bool) -> Result<Value> {
    let cache_path = data_dir.join("models.json");
    if !refresh && cache_path.exists() {
        if let Ok(raw) = fs::read_to_string(&cache_path).await {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                return Ok(v);
            }
        }
    }

    if !refresh {
        return Ok(json!({
            "video": [{ "id": DEFAULT_VIDEO_MODEL, "name": DEFAULT_VIDEO_MODEL }],
            "text": [{ "id": DEFAULT_TEXT_MODEL, "name": DEFAULT_TEXT_MODEL }]
        }));
    }

    let client = openrouter_api(base_dir)?;
    let video_raw = client
        .call_json("/api/v1/videos/models", None, None, true)
        .await?;
    let text_raw = client
        .call_json("/api/v1/models?output_modalities=text", None, None, false)
        .await?;

    let video_list: Vec<Value> = video_raw["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(media::text_video_supported)
        .collect();

    let text_list: Vec<Value> = text_raw["data"].as_array().cloned().unwrap_or_default();

    let result = json!({ "video": video_list, "text": text_list });
    fs::create_dir_all(data_dir).await?;
    fs::write(&cache_path, serde_json::to_string_pretty(&result)?).await?;
    Ok(result)
}

pub async fn chat_json(
    client: &OpenRouterClient,
    model: &str,
    instructions: &str,
    data: &Value,
) -> Result<Value> {
    let payload = json!({
        "model": model,
        "max_tokens": 16000,
        "response_format": { "type": "json_object" },
        "messages": [
            { "role": "system", "content": instructions },
            { "role": "user", "content": serde_json::to_string(data)? }
        ]
    });
    let resp = client
        .call_json("/api/v1/chat/completions", Some(&payload), None, false)
        .await?;
    let content = resp["choices"][0]["message"]["content"]
        .as_str()
        .ok_or_else(|| anyhow!("Missing message content from OpenRouter"))?;
    Ok(serde_json::from_str(content)?)
}

pub async fn plan_storyboard(client: &OpenRouterClient, options: &Value) -> Result<Value> {
    let model = options["text_model"].as_str().unwrap_or(DEFAULT_TEXT_MODEL);
    let instructions = "You are a YouTube storyboard planner. Return strictly JSON with keys: \
        title (<=100 chars, no < or >), description (<=5000 bytes, no < or >), bible (character & style guide), \
        and scenes (array of exact requested count, each with title, prompt, narration).";
    chat_json(client, model, instructions, options).await
}

pub async fn narrate_scene(
    client: &OpenRouterClient,
    text_model: &str,
    scene: &Value,
    duration: f64,
) -> Result<String> {
    let instructions = format!(
        "Return JSON {{\"narration\": \"...\"}} containing one natural spoken voiceover fitting ~{duration:.1} seconds."
    );
    let res = chat_json(client, text_model, &instructions, scene).await?;
    Ok(res["narration"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string())
}

pub async fn build_video_payload(
    model: &str,
    prompt: &str,
    bible: &str,
    duration: u32,
    ratio: &str,
    resolution: &str,
    seed: Option<i64>,
    first_frame: Option<&Path>,
    anchor_ref: Option<&Path>,
) -> Result<Value> {
    let full_prompt = if bible.is_empty() {
        prompt.to_string()
    } else {
        format!("{prompt}\n\nCharacter & visual continuity:\n{bible}")
    };

    let mut payload = json!({
        "model": model,
        "prompt": full_prompt,
        "duration": duration,
        "aspect_ratio": ratio,
        "resolution": resolution,
        "generate_audio": true
    });

    if let Some(s) = seed {
        payload["seed"] = json!(s);
    }

    if let Some(frame) = first_frame {
        let uri = media::image_data_uri(frame).await?;
        payload["frame_images"] = json!([{ "type": "first_frame", "image": uri }]);
    } else if let Some(anchor) = anchor_ref {
        let uri = media::image_data_uri(anchor).await?;
        payload["input_references"] = json!([uri]);
    }

    Ok(payload)
}

pub async fn apply_voiceover(
    client: &OpenRouterClient,
    ffmpeg: &Path,
    ffprobe: &Path,
    source: &Path,
    target: &Path,
    text: &str,
    voice_id: Option<&str>,
) -> Result<()> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > 5000 {
        return Err(anyhow!("Voiceover text must be 1-5000 characters"));
    }

    let payload = json!({
        "model": SPEECH_MODEL,
        "input": text,
        "voice": voice_name(voice_id),
        "response_format": "mp3"
    });
    let audio_bytes = client
        .call_bytes("/api/v1/audio/speech", &payload, "audio/mpeg")
        .await?;

    let mp3_path = target.with_extension("voice.mp3");
    fs::write(&mp3_path, &audio_bytes).await?;

    let vid_info = media::probe(ffprobe, source).await?;
    let dur_out = media::run_process(
        ffprobe,
        &[
            "-v".into(),
            "error".into(),
            "-show_entries".into(),
            "format=duration".into(),
            "-of".into(),
            "csv=p=0".into(),
            mp3_path.to_string_lossy().into_owned(),
        ],
        None,
    )
    .await?;
    let voice_dur: f64 = dur_out.trim().parse().unwrap_or(0.0);
    let rate = if vid_info.duration > 0.0 && voice_dur > vid_info.duration {
        voice_dur / vid_info.duration
    } else {
        1.0
    };

    if rate > 1.45 {
        let _ = fs::remove_file(&mp3_path).await;
        return Err(anyhow!(
            "Voiceover too long ({rate:.2}x speedup required; max allowed is 1.45x)"
        ));
    }

    let (filter, map_audio) = if vid_info.has_audio {
        (
            format!(
                "[1:a]atempo={rate:.6},apad[voice];[0:a]volume=0.18,apad[bed];[bed][voice]amix=inputs=2,volume=1.65[mix]"
            ),
            "[mix]",
        )
    } else {
        (format!("[1:a]atempo={rate:.6},apad[voice]"), "[voice]")
    };

    let tmp_target = target.with_extension("tmp.mp4");
    let args = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-i".into(),
        source.to_string_lossy().into_owned(),
        "-i".into(),
        mp3_path.to_string_lossy().into_owned(),
        "-filter_complex".into(),
        filter,
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        map_audio.into(),
        "-t".into(),
        format!("{:.6}", vid_info.duration),
        "-c:v".into(),
        "copy".into(),
        "-c:a".into(),
        "aac".into(),
        "-strict".into(),
        "experimental".into(),
        "-ar".into(),
        "48000".into(),
        tmp_target.to_string_lossy().into_owned(),
    ];

    media::run_process(ffmpeg, &args, None).await?;
    let _ = fs::remove_file(&mp3_path).await;
    fs::rename(&tmp_target, target).await?;
    Ok(())
}

// ---------- YouTube OAuth2 PKCE & Auto-Refresh ----------

#[derive(Debug, Clone)]
pub struct ClientSecret {
    pub client_id: String,
    pub client_secret: String,
    pub auth_uri: String,
    pub token_uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct YouTubeToken {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub token_uri: Option<String>,
}

pub fn find_client_secret(base_dir: &Path) -> Result<ClientSecret> {
    let mut matches = Vec::new();
    for entry in std::fs::read_dir(base_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("client_secret") && name.ends_with(".json") {
            matches.push(entry.path());
        }
    }
    if matches.is_empty() {
        return Err(anyhow!(
            "No client_secret*.json found in {}",
            base_dir.display()
        ));
    }
    if matches.len() > 1 {
        return Err(anyhow!(
            "Multiple client_secret*.json files found; keep only one"
        ));
    }

    let raw = std::fs::read_to_string(&matches[0])?;
    let parsed: Value = serde_json::from_str(&raw)?;
    let cfg = parsed
        .get("installed")
        .or_else(|| parsed.get("web"))
        .ok_or_else(|| anyhow!("client_secret JSON must contain 'installed' or 'web'"))?;

    Ok(ClientSecret {
        client_id: cfg["client_id"]
            .as_str()
            .ok_or_else(|| anyhow!("Missing client_id"))?
            .to_string(),
        client_secret: cfg["client_secret"].as_str().unwrap_or_default().to_string(),
        auth_uri: cfg["auth_uri"]
            .as_str()
            .unwrap_or("https://accounts.google.com/o/oauth2/v2/auth")
            .to_string(),
        token_uri: cfg["token_uri"]
            .as_str()
            .unwrap_or("https://oauth2.googleapis.com/token")
            .to_string(),
    })
}

fn generate_pkce_pair() -> (String, String, String) {
    let mut verifier_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut verifier_bytes);
    let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);

    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(hasher.finalize());

    let mut state_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut state_bytes);
    let state = URL_SAFE_NO_PAD.encode(state_bytes);

    (verifier, challenge, state)
}

fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
}

async fn save_token_atomic(data_dir: &Path, token: &YouTubeToken) -> Result<()> {
    fs::create_dir_all(data_dir).await?;
    let target = data_dir.join("youtube.json");
    let tmp = data_dir.join("youtube.json.tmp");
    let body = serde_json::to_string_pretty(token)?;
    fs::write(&tmp, body).await?;
    fs::rename(&tmp, &target).await?;
    Ok(())
}

pub async fn connect_youtube_oauth_pkce(base_dir: &Path, data_dir: &Path) -> Result<YouTubeToken> {
    let secret = find_client_secret(base_dir)?;
    let (verifier, challenge, expected_state) = generate_pkce_pair();

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/");

    let scope_str = format!("{} {}", YOUTUBE_SCOPES.join(" "), YOUTUBE_ANALYTICS_SCOPE);
    let mut auth_url = Url::parse(&secret.auth_uri)?;
    auth_url
        .query_pairs_mut()
        .append_pair("client_id", &secret.client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", &scope_str)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "select_account consent")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &expected_state);

    let url_str = auth_url.to_string();
    println!("Open this URL to authorize YouTube:\n{url_str}");
    open_browser(&url_str);

    let (code, recv_state) = tokio::time::timeout(Duration::from_secs(240), async {
        loop {
            let (mut socket, _) = listener.accept().await?;
            let mut buf = [0u8; 8192];
            let n = socket.read(&mut buf).await?;
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let path = first_line.split_whitespace().nth(1).unwrap_or("/");
            if path.starts_with("/favicon") {
                continue;
            }

            let parsed = Url::parse(&format!("http://127.0.0.1:{port}{path}"))?;
            let mut code = None;
            let mut state = None;
            let mut oauth_err = None;
            for (k, v) in parsed.query_pairs() {
                match k.as_ref() {
                    "code" => code = Some(v.to_string()),
                    "state" => state = Some(v.to_string()),
                    "error" => oauth_err = Some(v.to_string()),
                    _ => {}
                }
            }

            let html = if oauth_err.is_some() || code.is_none() {
                "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
                 <h2>Authorization cancelled or failed.</h2><p>You may close this tab.</p>"
            } else {
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
                 <h2>YouTube connected!</h2><p>You may close this tab and return to Studio.</p>"
            };
            let _ = socket.write_all(html.as_bytes()).await;
            let _ = socket.shutdown().await;

            if let Some(err) = oauth_err {
                return Err(anyhow!("Google OAuth error: {err}"));
            }
            if let Some(c) = code {
                return Ok((c, state.unwrap_or_default()));
            }
        }
    })
    .await
    .map_err(|_| anyhow!("YouTube OAuth timed out after 240 seconds"))??;

    if recv_state != expected_state {
        return Err(anyhow!("OAuth state mismatch (possible CSRF)"));
    }

    let http = Client::new();
    let resp = http
        .post(&secret.token_uri)
        .form(&[
            ("client_id", secret.client_id.as_str()),
            ("client_secret", secret.client_secret.as_str()),
            ("code", code.as_str()),
            ("code_verifier", verifier.as_str()),
            ("grant_type", "authorization_code"),
            ("redirect_uri", redirect_uri.as_str()),
        ])
        .send()
        .await?;

    let status = resp.status();
    let body: Value = resp.json().await?;
    if !status.is_success() {
        return Err(anyhow!("Token exchange failed ({status}): {body}"));
    }

    let refresh_token = body["refresh_token"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| {
            anyhow!("Google did not return a refresh_token; revoke app access and reconnect")
        })?;
    let granted_scope = body["scope"].as_str().unwrap_or_default().to_string();
    for required in YOUTUBE_SCOPES {
        if !granted_scope.contains(required) {
            return Err(anyhow!("Missing required YouTube scope: {required}"));
        }
    }

    let expires_in = body["expires_in"].as_i64().unwrap_or(3600);
    let token = YouTubeToken {
        access_token: body["access_token"]
            .as_str()
            .ok_or_else(|| anyhow!("Missing access_token"))?
            .to_string(),
        refresh_token: Some(refresh_token),
        token_type: body["token_type"].as_str().map(str::to_string),
        scope: Some(granted_scope),
        expires_at: Some(Utc::now().timestamp() + expires_in),
        client_id: Some(secret.client_id),
        client_secret: Some(secret.client_secret),
        token_uri: Some(secret.token_uri),
    };

    save_token_atomic(data_dir, &token).await?;
    Ok(token)
}

pub async fn load_youtube_token(data_dir: &Path) -> Option<YouTubeToken> {
    let path: PathBuf = data_dir.join("youtube.json");
    let raw = fs::read_to_string(path).await.ok()?;
    serde_json::from_str(&raw).ok()
}

pub async fn ensure_youtube_token(base_dir: &Path, data_dir: &Path) -> Result<YouTubeToken> {
    let mut token = load_youtube_token(data_dir)
        .await
        .ok_or_else(|| anyhow!("YouTube account not connected (missing youtube.json)"))?;

    let now = Utc::now().timestamp();
    let needs_refresh = token.expires_at.map(|exp| exp <= now + 60).unwrap_or(true);
    if !needs_refresh {
        return Ok(token);
    }

    let refresh_token = token
        .refresh_token
        .clone()
        .ok_or_else(|| anyhow!("Cannot refresh token: missing refresh_token"))?;

    let (client_id, client_secret, token_uri) = match (&token.client_id, &token.client_secret) {
        (Some(id), Some(sec)) => (
            id.clone(),
            sec.clone(),
            token
                .token_uri
                .clone()
                .unwrap_or_else(|| "https://oauth2.googleapis.com/token".into()),
        ),
        _ => {
            let cs = find_client_secret(base_dir)?;
            (cs.client_id, cs.client_secret, cs.token_uri)
        }
    };

    let http = Client::new();
    let resp = http
        .post(&token_uri)
        .form(&[
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("refresh_token", refresh_token.as_str()),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .await?;

    let status = resp.status();
    let body: Value = resp.json().await?;
    if !status.is_success() {
        return Err(anyhow!(
            "Failed to refresh YouTube token ({status}): {body}"
        ));
    }

    token.access_token = body["access_token"]
        .as_str()
        .ok_or_else(|| anyhow!("Refresh response missing access_token"))?
        .to_string();
    let expires_in = body["expires_in"].as_i64().unwrap_or(3600);
    token.expires_at = Some(Utc::now().timestamp() + expires_in);
    token.client_id = Some(client_id);
    token.client_secret = Some(client_secret);
    token.token_uri = Some(token_uri);

    save_token_atomic(data_dir, &token).await?;
    Ok(token)
}

pub fn youtube_api_key(base_dir: &Path) -> Option<String> {
    let cfg = load_settings(base_dir);
    if let Some(k) = cfg.get("YOUTUBE_API_KEY") {
        if !k.trim().is_empty() {
            return Some(k.trim().to_string());
        }
    }
    let key_file = base_dir.join("youtube-apikey.txt");
    std::fs::read_to_string(key_file)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub async fn channel_page(
    base_dir: &Path,
    data_dir: &Path,
    page_token: Option<&str>,
) -> Result<Value> {
    let cfg = load_settings(base_dir);
    let token = ensure_youtube_token(base_dir, data_dir).await.ok();
    let api_key = youtube_api_key(base_dir);
    let channel_id = cfg.get("YOUTUBE_CHANNEL_ID").cloned().unwrap_or_default();

    let http = Client::new();
    let mut req = if !channel_id.is_empty() && token.is_none() {
        http.get("https://youtube.googleapis.com/youtube/v3/channels")
            .query(&[
                ("part", "snippet,statistics,contentDetails"),
                ("id", &channel_id),
            ])
    } else {
        http.get("https://youtube.googleapis.com/youtube/v3/channels")
            .query(&[
                ("part", "snippet,statistics,contentDetails"),
                ("mine", "true"),
            ])
    };

    if let Some(ref t) = token {
        req = req.bearer_auth(&t.access_token);
    }
    if let Some(ref k) = api_key {
        req = req.header("X-Goog-Api-Key", k);
    }

    let ch_json: Value = req.send().await?.error_for_status()?.json().await?;
    let item = ch_json["items"]
        .as_array()
        .and_then(|a| a.first())
        .ok_or_else(|| anyhow!("No YouTube channel found"))?;

    let uploads_id = item["contentDetails"]["relatedPlaylists"]["uploads"]
        .as_str()
        .unwrap_or_default();

    let mut pl_req = http
        .get("https://youtube.googleapis.com/youtube/v3/playlistItems")
        .query(&[
            ("part", "snippet,contentDetails"),
            ("playlistId", uploads_id),
            ("maxResults", "50"),
        ]);
    if let Some(p) = page_token {
        pl_req = pl_req.query(&[("pageToken", p)]);
    }
    if let Some(ref t) = token {
        pl_req = pl_req.bearer_auth(&t.access_token);
    }
    if let Some(ref k) = api_key {
        pl_req = pl_req.header("X-Goog-Api-Key", k);
    }

    let pl_json: Value = pl_req.send().await?.error_for_status()?.json().await?;
    Ok(json!({
        "channel": item["snippet"],
        "stats": item["statistics"],
        "own": token.is_some(),
        "videos": pl_json["items"],
        "next": pl_json["nextPageToken"]
    }))
}

fn parse_uploaded_end(range_header: &str) -> Option<u64> {
    // Format: "bytes=0-2097151"
    range_header
        .split('-')
        .nth(1)
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|end| end + 1)
}

/// Chunked resumable upload (2 MB chunks) with exponential backoff and cancellation check.
pub async fn upload_video_resumable_chunked<F, G>(
    access_token: &str,
    file_path: &Path,
    title: &str,
    description: &str,
    privacy: &str,
    made_for_kids: Option<bool>,
    mut on_progress: F,
    mut should_cancel: G,
) -> Result<String>
where
    F: FnMut(u64, u64),
    G: FnMut() -> bool,
{
    let status_privacy = if privacy == "scheduled" {
        "public"
    } else {
        privacy
    };

    let mut status_obj = json!({ "privacyStatus": status_privacy });
    if let Some(kids) = made_for_kids {
        status_obj["selfDeclaredMadeForKids"] = json!(kids);
    }

    let meta = json!({
        "snippet": {
            "title": title,
            "description": description
        },
        "status": status_obj
    });

    let total_size = fs::metadata(file_path).await?.len();
    if total_size == 0 {
        return Err(anyhow!("Cannot upload empty video file"));
    }

    let http = Client::builder().timeout(Duration::from_secs(120)).build()?;

    let init = http
        .post("https://www.googleapis.com/upload/youtube/v3/videos")
        .query(&[
            ("uploadType", "resumable"),
            ("part", "snippet,status"),
            ("notifySubscribers", "false"),
        ])
        .bearer_auth(access_token)
        .header("X-Upload-Content-Type", "video/mp4")
        .header("X-Upload-Content-Length", total_size)
        .json(&meta)
        .send()
        .await?
        .error_for_status()?;

    let upload_url = init
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| anyhow!("Missing resumable upload Location header"))?
        .to_string();

    let mut file = fs::File::open(file_path).await?;
    let mut offset: u64 = 0;
    let mut buf = vec![0u8; UPLOAD_CHUNK_SIZE];

    while offset < total_size {
        if should_cancel() {
            return Err(anyhow!("Upload cancelled by user or shutdown"));
        }

        file.seek(SeekFrom::Start(offset)).await?;
        let to_read = ((total_size - offset) as usize).min(UPLOAD_CHUNK_SIZE);
        let read_n = file.read_exact(&mut buf[..to_read]).await?;
        let end = offset + read_n as u64 - 1;
        let content_range = format!("bytes {offset}-{end}/{total_size}");
        let chunk = buf[..read_n].to_vec();

        let mut attempt = 0u32;
        loop {
            let resp = http
                .put(&upload_url)
                .header("Content-Type", "video/mp4")
                .header("Content-Length", read_n)
                .header("Content-Range", &content_range)
                .body(chunk.clone())
                .send()
                .await;

            match resp {
                Ok(r) if r.status().as_u16() == 308 => {
                    if let Some(range) = r.headers().get("range").and_then(|v| v.to_str().ok()) {
                        if let Some(next_off) = parse_uploaded_end(range) {
                            offset = next_off;
                        } else {
                            offset = end + 1;
                        }
                    } else {
                        offset = end + 1;
                    }
                    on_progress(offset, total_size);
                    break;
                }
                Ok(r) if r.status().is_success() => {
                    on_progress(total_size, total_size);
                    let body: Value = r.json().await?;
                    return body["id"]
                        .as_str()
                        .map(str::to_string)
                        .ok_or_else(|| anyhow!("YouTube upload response missing video id"));
                }
                Ok(r) if r.status().is_server_error() && attempt < UPLOAD_MAX_RETRIES => {
                    attempt += 1;
                    let backoff = Duration::from_secs(2u64.pow(attempt));
                    sleep(backoff).await;
                }
                Ok(r) => {
                    let status = r.status();
                    let text = r.text().await.unwrap_or_default();
                    return Err(anyhow!("YouTube upload failed (HTTP {status}): {text}"));
                }
                Err(_) if attempt < UPLOAD_MAX_RETRIES => {
                    attempt += 1;
                    let backoff = Duration::from_secs(2u64.pow(attempt));
                    sleep(backoff).await;
                }
                Err(e) => {
                    return Err(anyhow!("YouTube upload network error after retries: {e}"));
                }
            }
        }
    }

    Err(anyhow!("Upload loop ended without completion response"))
}


/// Fetches channel analytics from YouTube Analytics API v2 (`views`, `estimatedMinutesWatched`,
/// `averageViewDuration`, `averageViewPercentage`, `likes`, `subscribersGained`).
pub async fn fetch_channel_analytics(
    base_dir: &Path,
    data_dir: &Path,
    start_date: Option<&str>,
    end_date: Option<&str>,
    dimension: &str,
) -> Result<Value> {
    let token = ensure_youtube_token(base_dir, data_dir).await?;
    let today = Utc::now().date_naive();
    let end = end_date
        .map(str::to_string)
        .unwrap_or_else(|| today.format("%Y-%m-%d").to_string());
    let start = start_date
        .map(str::to_string)
        .unwrap_or_else(|| (today - chrono::Duration::days(28)).format("%Y-%m-%d").to_string());

    let dim = if dimension == "video" { "video" } else { "day" };
    let sort = if dim == "video" { "-views" } else { "day" };
    let metrics = "views,estimatedMinutesWatched,averageViewDuration,averageViewPercentage,likes,subscribersGained";

    let http = Client::builder().timeout(Duration::from_secs(30)).build()?;
    let mut req = http
        .get("https://youtubeanalytics.googleapis.com/v2/reports")
        .bearer_auth(&token.access_token)
        .query(&[
            ("ids", "channel==MINE"),
            ("startDate", start.as_str()),
            ("endDate", end.as_str()),
            ("metrics", metrics),
            ("dimensions", dim),
            ("sort", sort),
        ]);
    if dim == "video" {
        req = req.query(&[("maxResults", "25")]);
    }

    let resp = req.send().await?;
    let status = resp.status();
    let body: Value = resp.json().await?;
    if !status.is_success() {
        return Err(anyhow!(
            "YouTube Analytics API error ({status}): {body}"
        ));
    }

    Ok(json!({
        "start_date": start,
        "end_date": end,
        "dimension": dim,
        "column_headers": body["columnHeaders"],
        "rows": body["rows"].as_array().cloned().unwrap_or_default(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_name_normalization() {
        assert_eq!(voice_name(None), "george");
        assert_eq!(voice_name(Some("")), "george");
        assert_eq!(voice_name(Some("JBFqnCBsd6RMkjVDRZzb")), "george");
        assert_eq!(voice_name(Some("Alice")), "alice");
        assert_eq!(voice_name(Some("custom_voice_id")), "custom_voice_id");
    }

    #[test]
    fn range_header_parsing() {
        assert_eq!(parse_uploaded_end("bytes=0-2097151"), Some(2_097_152));
        assert_eq!(parse_uploaded_end("bytes=0-0"), Some(1));
        assert_eq!(parse_uploaded_end("invalid"), None);
    }
}
