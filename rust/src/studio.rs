use crate::{media, providers};
use anyhow::{anyhow, Result};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::fs;
use tokio::sync::{broadcast, watch};
use tokio::time::{sleep, Duration};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudioEvent {
    pub project_id: String,
    pub state: String,
    pub note: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub updated: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostEstimate {
    pub currency: String,
    pub total_usd: f64,
    pub video_usd: f64,
    pub llm_usd: f64,
    pub tts_usd: f64,
    pub total_seconds: u32,
    pub scene_count: u32,
    pub estimated_chars: usize,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Scene {
    pub id: String,
    pub title: String,
    pub duration: u32,
    pub prompt: String,
    #[serde(default)]
    pub narration: String,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub thumb: Option<String>,
    #[serde(default)]
    pub dub: Option<String>,
    #[serde(default)]
    pub poll: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub idea: String,
    #[serde(default)]
    pub bible: String,
    pub text_model: String,
    pub model: String,
    pub ratio: String,
    pub resolution: String,
    pub duration: u32,
    pub count: u32,
    pub seed: i64,
    #[serde(default)]
    pub voice: bool,
    #[serde(default)]
    pub voice_id: String,
    #[serde(default)]
    pub subtitles: bool,
    #[serde(default)]
    pub burn_subtitles: bool,
    #[serde(default)]
    pub match_frame: bool,
    #[serde(default)]
    pub reference: bool,
    pub privacy: String,
    pub audience: String,
    #[serde(default)]
    pub publish_at: Option<i64>,
    #[serde(default)]
    pub auto_upload: bool,
    #[serde(default)]
    pub stop_upload: bool,
    pub state: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub final_video: Option<String>,
    #[serde(default)]
    pub srt_file: Option<String>,
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub youtube: Option<String>,
    pub updated: f64,
    pub revision: u64,
    #[serde(default)]
    pub scenes: Vec<Scene>,
}

#[derive(Clone)]
pub struct Studio {
    pub base_dir: PathBuf,
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub lock: Arc<Mutex<()>>,
    pub auth_pending: Arc<Mutex<(bool, String)>>,
    pub shutdown_rx: watch::Receiver<bool>,
    pub events_tx: broadcast::Sender<StudioEvent>,
}

impl Studio {
    pub fn new(base_dir: PathBuf, data_dir: PathBuf, shutdown_rx: watch::Receiver<bool>) -> Self {
        let db_path = data_dir.join("studio.sqlite3");
        let (events_tx, _) = broadcast::channel(128);
        Self {
            base_dir,
            data_dir,
            db_path,
            lock: Arc::new(Mutex::new(())),
            auth_pending: Arc::new(Mutex::new((false, String::new()))),
            shutdown_rx,
            events_tx,
        }
    }

    pub fn is_shutting_down(&self) -> bool {
        *self.shutdown_rx.borrow()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<StudioEvent> {
        self.events_tx.subscribe()
    }

    fn conn(&self) -> Result<Connection> {
        std::fs::create_dir_all(&self.data_dir)?;
        let c = Connection::open(&self.db_path)?;
        c.busy_timeout(Duration::from_secs(10))?;
        Ok(c)
    }

    pub fn initialize(&self) -> Result<()> {
        let _g = self.lock.lock().unwrap();
        let conn = self.conn()?;
        conn.execute(
            "CREATE TABLE IF NOT EXISTS projects (id TEXT PRIMARY KEY, updated REAL, body TEXT)",
            [],
        )?;

        for mut p in self.list_locked(&conn)? {
            if p.state == "rendering" {
                p.state = "queued".into();
                self.save_locked(&conn, &mut p)?;
            } else if p.state == "uploading" {
                p.state = "unknown".into();
                self.save_locked(&conn, &mut p)?;
            }
        }
        Ok(())
    }

    fn list_locked(&self, conn: &Connection) -> Result<Vec<Project>> {
        let mut stmt = conn.prepare("SELECT body FROM projects ORDER BY updated DESC")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut items = Vec::new();
        for r in rows {
            if let Ok(p) = serde_json::from_str::<Project>(&r?) {
                items.push(p);
            }
        }
        Ok(items)
    }

    pub fn list(&self) -> Result<Vec<Project>> {
        let _g = self.lock.lock().unwrap();
        let conn = self.conn()?;
        self.list_locked(&conn)
    }

    pub fn get(&self, pid: &str) -> Result<Project> {
        let _g = self.lock.lock().unwrap();
        let conn = self.conn()?;
        let body: String = conn
            .query_row("SELECT body FROM projects WHERE id = ?1", [pid], |r| r.get(0))
            .map_err(|_| anyhow!("Project not found: {pid}"))?;
        Ok(serde_json::from_str(&body)?)
    }

    fn save_locked(&self, conn: &Connection, p: &mut Project) -> Result<()> {
        p.updated = Utc::now().timestamp_millis() as f64 / 1000.0;
        p.revision += 1;
        let body = serde_json::to_string(p)?;
        conn.execute(
            "INSERT OR REPLACE INTO projects (id, updated, body) VALUES (?1, ?2, ?3)",
            params![p.id, p.updated, body],
        )?;
        let _ = self.events_tx.send(StudioEvent {
            project_id: p.id.clone(),
            state: p.state.clone(),
            note: p.note.clone(),
            error: p.error.clone(),
            updated: p.updated,
        });
        Ok(())
    }

    pub fn save(&self, p: &mut Project) -> Result<()> {
        let _g = self.lock.lock().unwrap();
        let conn = self.conn()?;
        self.save_locked(&conn, p)
    }

    pub fn sha256_file(path: &Path) -> Result<String> {
        let bytes = std::fs::read(path)?;
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        Ok(hex::encode(hasher.finalize()))
    }

    /// Estimates pre-render USD cost using cached OpenRouter pricing where present,
    /// falling back to conservative default rates.
    pub fn estimate_cost(
        scene_count: u32,
        duration_per_scene: u32,
        voice: bool,
        narration_chars: usize,
        video_usd_per_sec: Option<f64>,
        llm_usd_per_request: Option<f64>,
        tts_usd_per_1k_chars: Option<f64>,
    ) -> CostEstimate {
        let count = scene_count.clamp(1, 30);
        let dur = duration_per_scene.clamp(1, 120);
        let total_seconds = count * dur;
        let chars = if narration_chars > 0 {
            narration_chars
        } else {
            // ~14 characters/second speaking pace fallback
            (total_seconds as usize) * 14
        };

        let v_rate = video_usd_per_sec.unwrap_or(0.05);
        let l_rate = llm_usd_per_request.unwrap_or(0.002);
        let t_rate = tts_usd_per_1k_chars.unwrap_or(0.18);

        let video_usd = (total_seconds as f64 * v_rate * 10000.0).round() / 10000.0;
        let llm_usd = (((count + 1) as f64) * l_rate * 10000.0).round() / 10000.0;
        let tts_usd = if voice {
            ((chars as f64 / 1000.0) * t_rate * 10000.0).round() / 10000.0
        } else {
            0.0
        };
        let total_usd = ((video_usd + llm_usd + tts_usd) * 10000.0).round() / 10000.0;

        CostEstimate {
            currency: "USD".into(),
            total_usd,
            video_usd,
            llm_usd,
            tts_usd,
            total_seconds,
            scene_count: count,
            estimated_chars: chars,
            note: "Approximate estimate based on configured/fallback rates; verify live OpenRouter pricing.".into(),
        }
    }

    pub fn defaults(&self) -> Project {
        let cfg = providers::load_settings(&self.base_dir);
        Project {
            id: Uuid::new_v4().simple().to_string(),
            title: String::new(),
            description: String::new(),
            idea: String::new(),
            bible: String::new(),
            text_model: cfg
                .get("OPENROUTER_MODEL")
                .cloned()
                .unwrap_or_else(|| providers::DEFAULT_TEXT_MODEL.into()),
            model: providers::DEFAULT_VIDEO_MODEL.into(),
            ratio: "9:16".into(),
            resolution: "768p".into(),
            duration: 7,
            count: 4,
            seed: rand::random::<i32>().abs() as i64,
            voice: false,
            voice_id: providers::voice_name(cfg.get("ELEVENLABS_VOICE_ID").map(String::as_str)),
            subtitles: true,
            burn_subtitles: false,
            match_frame: false,
            reference: false,
            privacy: "private".into(),
            audience: "default".into(),
            publish_at: None,
            auto_upload: false,
            stop_upload: false,
            state: "draft".into(),
            note: String::new(),
            error: None,
            final_video: None,
            srt_file: None,
            digest: None,
            youtube: None,
            updated: 0.0,
            revision: 0,
            scenes: vec![],
        }
    }

    pub fn view(p: &Project) -> Value {
        let stem = |opt: &Option<String>| {
            opt.as_ref().and_then(|s| {
                Path::new(s)
                    .file_stem()
                    .map(|x| x.to_string_lossy().to_string())
            })
        };
        let scenes: Vec<Value> = p
            .scenes
            .iter()
            .map(|s| {
                let active_file = if p.voice && s.dub.is_some() {
                    &s.dub
                } else {
                    &s.file
                };
                json!({
                    "id": s.id,
                    "title": s.title,
                    "duration": s.duration,
                    "prompt": s.prompt,
                    "narration": s.narration,
                    "thumb": stem(&s.thumb).map(|v| format!("/media/{}/{}/thumb?v={v}", p.id, s.id)),
                    "file": stem(active_file).map(|v| format!("/media/{}/{}/file?v={v}", p.id, s.id)),
                })
            })
            .collect();

        json!({
            "id": p.id,
            "title": p.title,
            "description": p.description,
            "idea": p.idea,
            "bible": p.bible,
            "text_model": p.text_model,
            "model": p.model,
            "ratio": p.ratio,
            "resolution": p.resolution,
            "duration": p.duration,
            "count": p.count,
            "seed": p.seed,
            "voice": p.voice,
            "voice_id": p.voice_id,
            "subtitles": p.subtitles,
            "burn_subtitles": p.burn_subtitles,
            "privacy": p.privacy,
            "audience": p.audience,
            "publish_at": p.publish_at,
            "state": p.state,
            "note": p.note,
            "error": p.error,
            "youtube": p.youtube,
            "final": stem(&p.final_video).map(|v| format!("/media/{}/final/final?v={v}", p.id)),
            "srt": stem(&p.srt_file).map(|v| format!("/media/{}/final/srt?v={v}", p.id)),
            "scenes": scenes
        })
    }

    pub fn apply_scene_updates(p: &mut Project, updates: &[Value]) -> Result<bool> {
        let mut dirty = false;
        for u in updates {
            let sid = u["id"].as_str().unwrap_or_default();
            let Some(scene) = p.scenes.iter_mut().find(|s| s.id == sid) else {
                continue;
            };
            if let Some(title) = u["title"].as_str() {
                scene.title = title.trim().to_string();
            }
            if let Some(prompt) = u["prompt"].as_str() {
                let next = prompt.trim();
                if next != scene.prompt {
                    scene.prompt = next.to_string();
                    scene.file = None;
                    scene.thumb = None;
                    scene.dub = None;
                    scene.poll = None;
                    dirty = true;
                }
            }
            if let Some(dur) = u["duration"].as_u64() {
                let next = (dur as u32).clamp(1, 120);
                if next != scene.duration {
                    scene.duration = next;
                    scene.file = None;
                    scene.thumb = None;
                    scene.dub = None;
                    scene.poll = None;
                    dirty = true;
                }
            }
            if let Some(narr) = u["narration"].as_str() {
                let next = narr.trim();
                if next != scene.narration {
                    scene.narration = next.to_string();
                    scene.dub = None;
                    dirty = true;
                }
            }
        }
        if dirty {
            p.final_video = None;
            p.srt_file = None;
            p.digest = None;
        }
        Ok(dirty)
    }

    pub async fn plan(&self, data: &Value) -> Result<Project> {
        let mut p = self.defaults();
        if let Some(idea) = data["idea"].as_str() {
            p.idea = idea.trim().to_string();
        }
        if let Some(c) = data["count"].as_u64() {
            p.count = (c as u32).clamp(1, 30);
        }
        if let Some(d) = data["duration"].as_u64() {
            p.duration = (d as u32).clamp(1, 120);
        }
        if let Some(m) = data["text_model"].as_str() {
            p.text_model = m.to_string();
        }
        if let Some(m) = data["model"].as_str() {
            p.model = m.to_string();
        }

        let client = providers::openrouter_api(&self.base_dir)?;
        let res = providers::plan_storyboard(&client, data).await?;

        p.title = res["title"].as_str().unwrap_or("Untitled").to_string();
        p.description = res["description"].as_str().unwrap_or_default().to_string();
        p.bible = if res["bible"].is_string() {
            res["bible"].as_str().unwrap_or_default().to_string()
        } else {
            res["bible"].to_string()
        };

        if let Some(arr) = res["scenes"].as_array() {
            p.scenes = arr
                .iter()
                .map(|s| Scene {
                    id: Uuid::new_v4().simple().to_string(),
                    title: s["title"].as_str().unwrap_or("Scene").to_string(),
                    duration: p.duration,
                    prompt: s["prompt"].as_str().unwrap_or_default().to_string(),
                    narration: s["narration"].as_str().unwrap_or_default().to_string(),
                    ..Default::default()
                })
                .collect();
        }

        self.save(&mut p)?;
        Ok(p)
    }

    pub async fn action(&self, pid: &str, body: &Value) -> Result<Project> {
        let mut p = self.get(pid)?;
        let act = body["action"].as_str().unwrap_or_default();

        match act {
            "copy" => {
                let mut copy = p.clone();
                copy.id = Uuid::new_v4().simple().to_string();
                copy.state = if copy.final_video.is_some() {
                    "ready".into()
                } else {
                    "draft".into()
                };
                copy.privacy = "private".into();
                copy.youtube = None;
                copy.digest = None;
                copy.publish_at = None;
                self.save(&mut copy)?;
                Ok(copy)
            }
            "cancel" => {
                if p.state == "uploading" {
                    p.stop_upload = true;
                } else if p.state != "uploaded" && p.state != "unknown" {
                    p.state = "cancelled".into();
                }
                self.save(&mut p)?;
                Ok(p)
            }
            "save" => {
                if let Some(t) = body["title"].as_str() {
                    if t.is_empty() || t.chars().count() > 100 || t.contains('<') || t.contains('>')
                    {
                        return Err(anyhow!("Invalid title (1-100 chars, no < or >)"));
                    }
                    p.title = t.to_string();
                }
                if let Some(d) = body["description"].as_str() {
                    if d.len() > 5000 || d.contains('<') || d.contains('>') {
                        return Err(anyhow!("Invalid description (<=5000 bytes, no < or >)"));
                    }
                    p.description = d.to_string();
                }
                if let Some(v) = body["voice"].as_bool() {
                    p.voice = v;
                }
                if let Some(sub) = body["subtitles"].as_bool() {
                    p.subtitles = sub;
                }
                if let Some(burn) = body["burn_subtitles"].as_bool() {
                    p.burn_subtitles = burn;
                }
                if let Some(vid) = body["voice_id"].as_str() {
                    let next = providers::voice_name(Some(vid));
                    if next != p.voice_id {
                        p.voice_id = next;
                        for s in &mut p.scenes {
                            s.dub = None;
                        }
                        p.final_video = None;
                    }
                }
                if let Some(scenes) = body["scenes"].as_array() {
                    Self::apply_scene_updates(&mut p, scenes)?;
                }
                self.save(&mut p)?;
                Ok(p)
            }
            "generate" | "generate_upload" => {
                let _ = media::ff_tools(&self.base_dir)?;
                p.auto_upload = act == "generate_upload";
                p.stop_upload = false;
                p.error = None;
                p.state = "queued".into();
                self.save(&mut p)?;
                Ok(p)
            }
            "publish" => {
                if p.final_video.is_none() {
                    return Err(anyhow!("No rendered final video to publish"));
                }
                p.stop_upload = false;
                p.state = if p.privacy == "scheduled" {
                    "scheduled".into()
                } else {
                    "upload_queue".into()
                };
                self.save(&mut p)?;
                Ok(p)
            }
            _ => Err(anyhow!("Unknown action: {act}")),
        }
    }

    pub async fn run_render(&self, p: &mut Project) -> Result<()> {
        let client = providers::openrouter_api(&self.base_dir)?;
        let (ffmpeg, ffprobe) = media::ff_tools(&self.base_dir)?;
        let proj_dir = self.data_dir.join(&p.id);
        fs::create_dir_all(&proj_dir).await?;

        let mut clip_paths = Vec::new();
        let mut srt_segments: Vec<(f64, String)> = Vec::new();
        let mut prev_video: Option<PathBuf> = None;

        for idx in 0..p.scenes.len() {
            if self.is_shutting_down() {
                p.state = "queued".into();
                p.note = "Paused for shutdown".into();
                let _ = self.save(p);
                return Ok(());
            }

            let sid = p.scenes[idx].id.clone();
            let mp4 = proj_dir.join(format!("{sid}.mp4"));
            let thumb = proj_dir.join(format!("{sid}.jpg"));

            if p.scenes[idx].file.is_none() {
                let first_frame = if p.match_frame {
                    if let Some(ref prev) = prev_video {
                        let ff = proj_dir.join(format!("{sid}_first.jpg"));
                        media::extract_frame(&ffmpeg, &ffprobe, prev, &ff, true).await?;
                        Some(ff)
                    } else {
                        None
                    }
                } else {
                    None
                };

                let payload = providers::build_video_payload(
                    &p.model,
                    &p.scenes[idx].prompt,
                    &p.bible,
                    p.scenes[idx].duration,
                    &p.ratio,
                    &p.resolution,
                    Some(p.seed + idx as i64),
                    first_frame.as_deref(),
                    None,
                )
                .await?;

                let req_id = Uuid::new_v4().to_string();
                p.scenes[idx].request_id = Some(req_id.clone());
                let resp = client
                    .call_json(
                        "/api/v1/videos",
                        Some(&payload),
                        Some(&[("Idempotency-Key", req_id.as_str())]),
                        true,
                    )
                    .await?;

                let poll_url = resp["polling_url"]
                    .as_str()
                    .ok_or_else(|| anyhow!("Missing polling_url from OpenRouter"))?
                    .to_string();
                p.scenes[idx].poll = Some(poll_url.clone());
                p.note = format!("Generating scene {}/{}", idx + 1, p.scenes.len());
                self.save(p)?;

                let mut done_url = None;
                for _ in 0..720 {
                    if self.is_shutting_down() {
                        p.state = "queued".into();
                        p.note = "Paused for shutdown".into();
                        let _ = self.save(p);
                        return Ok(());
                    }
                    sleep(Duration::from_secs(5)).await;
                    let status = client.call_json(&poll_url, None, None, true).await?;
                    match status["status"].as_str().unwrap_or("") {
                        "completed" => {
                            done_url = status["unsigned_urls"][0].as_str().map(str::to_string);
                            break;
                        }
                        "failed" | "expired" | "cancelled" | "canceled" => {
                            return Err(anyhow!(
                                "Scene generation stopped: {:?}",
                                status["status"]
                            ));
                        }
                        _ => {}
                    }
                }

                let download_url = done_url.ok_or_else(|| anyhow!("Video polling timed out"))?;
                client.download(&download_url, &mp4).await?;
                media::extract_frame(&ffmpeg, &ffprobe, &mp4, &thumb, false).await?;

                p.scenes[idx].file = Some(mp4.to_string_lossy().into_owned());
                p.scenes[idx].thumb = Some(thumb.to_string_lossy().into_owned());
                self.save(p)?;
            }

            let mut active = mp4.clone();
            if p.voice && p.scenes[idx].dub.is_none() {
                if p.scenes[idx].narration.trim().is_empty() {
                    let s_json = serde_json::to_value(&p.scenes[idx])?;
                    p.scenes[idx].narration = providers::narrate_scene(
                        &client,
                        &p.text_model,
                        &s_json,
                        p.scenes[idx].duration as f64,
                    )
                    .await?;
                }
                let dub_path = proj_dir.join(format!("{sid}_dub.mp4"));
                providers::apply_voiceover(
                    &client,
                    &ffmpeg,
                    &ffprobe,
                    &mp4,
                    &dub_path,
                    &p.scenes[idx].narration,
                    Some(&p.voice_id),
                )
                .await?;
                p.scenes[idx].dub = Some(dub_path.to_string_lossy().into_owned());
                active = dub_path;
                self.save(p)?;
            } else if p.voice {
                if let Some(ref dub) = p.scenes[idx].dub {
                    active = PathBuf::from(dub);
                }
            }

            let probed = media::probe(&ffprobe, &active).await?;
            srt_segments.push((probed.duration, p.scenes[idx].narration.clone()));
            prev_video = Some(mp4);
            clip_paths.push(active);
        }

        let final_path = proj_dir.join("final.mp4");
        p.note = "Combining scenes with FFmpeg".into();
        self.save(p)?;
        media::combine_videos(&ffmpeg, &ffprobe, &clip_paths, &final_path).await?;

        if p.subtitles {
            let srt_path = proj_dir.join("final.srt");
            p.note = "Generating subtitles (.srt)".into();
            self.save(p)?;
            media::write_srt(&srt_path, &srt_segments).await?;
            p.srt_file = Some(srt_path.to_string_lossy().into_owned());

            if p.burn_subtitles && !srt_segments.iter().all(|(_, t)| t.trim().is_empty()) {
                p.note = "Burning subtitles into final MP4".into();
                self.save(p)?;
                media::burn_subtitles(&ffmpeg, &final_path, &srt_path, &final_path).await?;
            }
        }

        p.final_video = Some(final_path.to_string_lossy().into_owned());
        p.state = if p.auto_upload {
            if p.privacy == "scheduled" {
                "scheduled".into()
            } else {
                "upload_queue".into()
            }
        } else {
            "ready".into()
        };
        p.note = "Completed".into();
        self.save(p)?;
        Ok(())
    }

    pub async fn run_upload(&self, p: &mut Project) -> Result<()> {
        let final_path = PathBuf::from(
            p.final_video
                .as_deref()
                .ok_or_else(|| anyhow!("Missing final video"))?,
        );
        let digest = Self::sha256_file(&final_path)?;

        for other in self.list()? {
            if other.id != p.id
                && other.digest.as_deref() == Some(&digest)
                && other.youtube.is_some()
            {
                return Err(anyhow!(
                    "Duplicate video detected (already uploaded as {:?})",
                    other.youtube
                ));
            }
        }

        let token = providers::ensure_youtube_token(&self.base_dir, &self.data_dir).await?;
        let made_for_kids = match p.audience.as_str() {
            "yes" => Some(true),
            "no" => Some(false),
            _ => None,
        };

        let pid = p.id.clone();
        let title = p.title.clone();
        let description = p.description.clone();
        let privacy = p.privacy.clone();
        let st_check = self.clone();
        let mut last_pct = 0u64;

        let video_id = providers::upload_video_resumable_chunked(
            &token.access_token,
            &final_path,
            &title,
            &description,
            &privacy,
            made_for_kids,
            |sent, total| {
                let pct = if total > 0 { sent * 100 / total } else { 0 };
                if pct >= last_pct + 10 || pct == 100 {
                    last_pct = pct;
                    p.note = format!("Uploading {pct}% ({sent}/{total} bytes)");
                    let _ = self.save(p);
                }
            },
            || {
                st_check.is_shutting_down()
                    || st_check
                        .get(&pid)
                        .map(|curr| curr.stop_upload)
                        .unwrap_or(false)
            },
        )
        .await?;

        p.digest = Some(digest);
        p.youtube = Some(video_id);
        p.state = "uploaded".into();
        p.note = "Uploaded to YouTube".into();
        self.save(p)?;
        Ok(())
    }

    pub async fn worker_loop(self, kind: &'static str) {
        while !self.is_shutting_down() {
            let next = {
                let items = self.list().unwrap_or_default();
                let now = Utc::now().timestamp();
                items.into_iter().rev().find(|p| match kind {
                    "render" => p.state == "queued",
                    "upload" => {
                        p.state == "upload_queue"
                            || (p.state == "scheduled"
                                && p.publish_at.map(|t| t <= now).unwrap_or(false))
                    }
                    _ => false,
                })
            };

            let Some(mut p) = next else {
                sleep(Duration::from_secs(1)).await;
                continue;
            };

            if kind == "upload" && p.state == "scheduled" {
                let now = Utc::now().timestamp();
                if let Some(t) = p.publish_at {
                    if now - t > 300 {
                        p.state = "ready".into();
                        p.error = Some("Scheduled time missed by more than 5 minutes".into());
                        let _ = self.save(&mut p);
                        continue;
                    }
                }
            }

            p.state = if kind == "render" {
                "rendering".into()
            } else {
                "uploading".into()
            };
            let _ = self.save(&mut p);

            let res = if kind == "render" {
                self.run_render(&mut p).await
            } else {
                self.run_upload(&mut p).await
            };

            if let Err(err) = res {
                p.state = if kind == "upload" {
                    if self.is_shutting_down() || p.stop_upload {
                        "ready".into()
                    } else {
                        "unknown".into()
                    }
                } else {
                    "error".into()
                };
                p.error = Some(err.to_string());
                let _ = self.save(&mut p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_flag_invalidates_only_changed_scene() {
        let (_tx, rx) = watch::channel(false);
        let st = Studio::new(PathBuf::from("."), PathBuf::from("."), rx);
        let mut p = st.defaults();
        p.final_video = Some("final.mp4".into());
        p.srt_file = Some("final.srt".into());
        p.scenes = vec![
            Scene {
                id: "s1".into(),
                title: "One".into(),
                duration: 5,
                prompt: "old prompt".into(),
                narration: "hello".into(),
                file: Some("s1.mp4".into()),
                thumb: Some("s1.jpg".into()),
                dub: Some("s1_dub.mp4".into()),
                ..Default::default()
            },
            Scene {
                id: "s2".into(),
                title: "Two".into(),
                duration: 5,
                prompt: "keep".into(),
                narration: "world".into(),
                file: Some("s2.mp4".into()),
                thumb: Some("s2.jpg".into()),
                dub: Some("s2_dub.mp4".into()),
                ..Default::default()
            },
        ];

        let dirty = Studio::apply_scene_updates(
            &mut p,
            &[json!({ "id": "s1", "narration": "updated narration" })],
        )
        .unwrap();

        assert!(dirty);
        assert!(p.final_video.is_none());
        assert!(p.srt_file.is_none());
        assert_eq!(p.scenes[0].file.as_deref(), Some("s1.mp4"));
        assert!(p.scenes[0].dub.is_none());
        assert_eq!(p.scenes[1].dub.as_deref(), Some("s2_dub.mp4"));
    }

    #[test]
    fn cost_estimate_calculates_video_llm_and_tts() {
        let est = Studio::estimate_cost(4, 7, true, 1000, Some(0.05), Some(0.002), Some(0.18));
        assert_eq!(est.total_seconds, 28);
        assert_eq!(est.video_usd, 1.4);
        assert_eq!(est.llm_usd, 0.01);
        assert_eq!(est.tts_usd, 0.18);
        assert_eq!(est.total_usd, 1.59);
    }
}
