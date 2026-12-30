use anyhow::{anyhow, Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use futures_util::StreamExt;
use reqwest::redirect::Policy;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use url::Url;

pub const ALLOWED_ORIGINS: &[&str] = &[
    "https://openrouter.ai",
    "https://us.openrouter.ai",
    "https://eu.openrouter.ai",
];

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("{message}")]
    Http { message: String, code: Option<u16> },
}

#[derive(Clone)]
pub struct OpenRouterClient {
    key: String,
    origin: String,
    http: Client,
    http_video: Client,
}

impl OpenRouterClient {
    pub fn new(key: String, origin: Option<String>) -> Result<Self> {
        let origin = origin
            .unwrap_or_else(|| "https://openrouter.ai".to_string())
            .trim_end_matches('/')
            .to_string();
        if !ALLOWED_ORIGINS.contains(&origin.as_str()) {
            return Err(anyhow!("OpenRouter origin not allowed: {origin}"));
        }

        let http = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(90))
            .build()?;

        let http_video = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(150))
            .build()?;

        Ok(Self {
            key,
            origin,
            http,
            http_video,
        })
    }

    pub fn redact(&self, text: &str) -> String {
        if self.key.is_empty() {
            text.to_string()
        } else {
            text.replace(&self.key, "[REDACTED]")
        }
    }

    pub fn validate_url(&self, endpoint: &str, video: bool) -> Result<String> {
        let full = if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
            endpoint.to_string()
        } else {
            format!("{}{}", self.origin, endpoint)
        };
        let parsed = Url::parse(&full)?;
        let origin = format!(
            "{}://{}",
            parsed.scheme(),
            parsed.host_str().unwrap_or_default()
        );
        if !ALLOWED_ORIGINS.contains(&origin.as_str()) {
            return Err(anyhow!("Blocked URL origin: {origin}"));
        }
        let path = parsed.path();
        if !path.starts_with("/api/v1/") {
            return Err(anyhow!("Blocked URL path: {path}"));
        }
        if video && !path.starts_with("/api/v1/videos/") && path != "/api/v1/videos" {
            return Err(anyhow!("Blocked video URL path: {path}"));
        }
        Ok(full)
    }

    pub async fn call_json(
        &self,
        endpoint: &str,
        payload: Option<&Value>,
        extra_headers: Option<&[(&str, &str)]>,
        video: bool,
    ) -> Result<Value> {
        let url = self.validate_url(endpoint, video)?;
        let client = if video { &self.http_video } else { &self.http };
        let mut req = if let Some(body) = payload {
            client.post(&url).json(body)
        } else {
            client.get(&url)
        };

        req = req
            .bearer_auth(&self.key)
            .header("Content-Type", "application/json")
            .header("X-Title", "YouTube Automation Studio");

        if let Some(headers) = extra_headers {
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
        }

        let resp = req
            .send()
            .await
            .map_err(|e| anyhow!("{}", self.redact(&e.to_string())))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();

        if !status.is_success() {
            return Err(ApiError::Http {
                message: self.redact(&format!("HTTP {}: {}", status.as_u16(), text)),
                code: Some(status.as_u16()),
            }
            .into());
        }

        serde_json::from_str(&text)
            .map_err(|e| anyhow!("Invalid JSON from OpenRouter: {}", self.redact(&e.to_string())))
    }

    pub async fn call_bytes(
        &self,
        endpoint: &str,
        payload: &Value,
        accept: &str,
    ) -> Result<Vec<u8>> {
        let url = self.validate_url(endpoint, false)?;
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.key)
            .header("Content-Type", "application/json")
            .header("Accept", accept)
            .header("X-Title", "YouTube Automation Studio")
            .json(payload)
            .send()
            .await
            .map_err(|e| anyhow!("{}", self.redact(&e.to_string())))?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(ApiError::Http {
                message: self.redact(&format!("HTTP {}: {}", status.as_u16(), text)),
                code: Some(status.as_u16()),
            }
            .into());
        }

        Ok(resp.bytes().await?.to_vec())
    }

    pub async fn download(&self, url: &str, target: &Path) -> Result<()> {
        let validated = self.validate_url(url, true)?;
        let resp = self
            .http_video
            .get(&validated)
            .bearer_auth(&self.key)
            .header("X-Title", "YouTube Automation Studio")
            .send()
            .await
            .map_err(|e| anyhow!("{}", self.redact(&e.to_string())))?;

        if !resp.status().is_success() {
            return Err(anyhow!("Video download failed: HTTP {}", resp.status()));
        }

        if let Some(ct) = resp.headers().get(reqwest::header::CONTENT_TYPE) {
            if ct.to_str().unwrap_or_default().contains("application/json") {
                return Err(anyhow!("Unexpected JSON response while downloading video"));
            }
        }

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).await?;
        }

        let part = target.with_extension("part");
        let mut file = fs::File::create(&part).await?;
        let mut stream = resp.bytes_stream();
        let mut total = 0usize;

        while let Some(chunk) = stream.next().await {
            let data = chunk?;
            total += data.len();
            file.write_all(&data).await?;
        }
        file.flush().await?;
        drop(file);

        if total < 32 {
            let _ = fs::remove_file(&part).await;
            return Err(anyhow!("Downloaded video is too small ({total} bytes)"));
        }

        fs::rename(&part, target).await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeInfo {
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub has_audio: bool,
}

pub fn ff_tools(base_dir: &Path) -> Result<(PathBuf, PathBuf)> {
    let find = |env_key: &str, name: &str| -> Result<PathBuf> {
        if let Ok(val) = std::env::var(env_key) {
            let p = PathBuf::from(val);
            if p.exists() {
                return Ok(p);
            }
        }
        let exe = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        };
        let local = base_dir.join(&exe);
        if local.exists() {
            return Ok(local);
        }
        Ok(PathBuf::from(name))
    };

    Ok((find("FFMPEG_PATH", "ffmpeg")?, find("FFPROBE_PATH", "ffprobe")?))
}

pub async fn run_process(bin: &Path, args: &[String], cwd: Option<&Path>) -> Result<String> {
    let mut cmd = Command::new(bin);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }

    let out = cmd
        .output()
        .await
        .with_context(|| format!("Failed to run {}", bin.display()))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail = if stderr.len() > 1300 {
            &stderr[stderr.len() - 1300..]
        } else {
            &stderr
        };
        return Err(anyhow!("Process failed ({}): {}", out.status, tail));
    }

    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

pub async fn probe(ffprobe: &Path, path: &Path) -> Result<ProbeInfo> {
    let args = vec![
        "-v".into(),
        "error".into(),
        "-show_format".into(),
        "-show_streams".into(),
        "-of".into(),
        "json".into(),
        path.to_string_lossy().into_owned(),
    ];
    let out = run_process(ffprobe, &args, None).await?;
    let json: Value = serde_json::from_str(&out)?;

    let streams = json["streams"].as_array().cloned().unwrap_or_default();
    let mut width = 0u32;
    let mut height = 0u32;
    let mut has_audio = false;

    for s in &streams {
        match s["codec_type"].as_str() {
            Some("video") if width == 0 => {
                width = s["width"].as_u64().unwrap_or(0) as u32;
                height = s["height"].as_u64().unwrap_or(0) as u32;
            }
            Some("audio") => has_audio = true,
            _ => {}
        }
    }

    let duration = json["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);

    Ok(ProbeInfo {
        width,
        height,
        duration,
        has_audio,
    })
}

pub async fn extract_frame(
    ffmpeg: &Path,
    ffprobe: &Path,
    video: &Path,
    target: &Path,
    last: bool,
) -> Result<()> {
    let info = probe(ffprobe, video).await?;
    let max_dim = 960.0;
    let scale = (max_dim / info.width.max(info.height).max(1) as f64).min(1.0);
    let out_w = (((info.width as f64 * scale).round() as u32) / 2 * 2).max(2);
    let out_h = (((info.height as f64 * scale).round() as u32) / 2 * 2).max(2);

    let positions: Vec<f64> = if last {
        vec![(info.duration - 0.15).max(0.0), info.duration / 2.0, 0.0]
    } else {
        vec![info.duration / 2.0, 0.0]
    };

    for pos in positions {
        let args = vec![
            "-y".into(),
            "-loglevel".into(),
            "error".into(),
            "-ss".into(),
            format!("{pos:.3}"),
            "-i".into(),
            video.to_string_lossy().into_owned(),
            "-frames:v".into(),
            "1".into(),
            "-vf".into(),
            format!("scale={out_w}:{out_h}"),
            "-q:v".into(),
            "3".into(),
            target.to_string_lossy().into_owned(),
        ];
        if run_process(ffmpeg, &args, None).await.is_ok() {
            if let Ok(meta) = fs::metadata(target).await {
                if meta.len() > 100 {
                    return Ok(());
                }
            }
        }
    }

    Err(anyhow!("Could not extract frame from {}", video.display()))
}

pub async fn combine_videos(
    ffmpeg: &Path,
    ffprobe: &Path,
    paths: &[PathBuf],
    target: &Path,
) -> Result<()> {
    if paths.is_empty() {
        return Err(anyhow!("No clips to combine"));
    }

    let first = probe(ffprobe, &paths[0]).await?;
    let w = (first.width / 2 * 2).max(2);
    let h = (first.height / 2 * 2).max(2);

    let work_dir = target
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("_combine_tmp");
    fs::create_dir_all(&work_dir).await?;

    let mut concat_lines = Vec::new();

    for (idx, path) in paths.iter().enumerate() {
        let info = probe(ffprobe, path).await?;
        let out_clip = work_dir.join(format!("clip_{idx:04}.mp4"));

        let mut args = vec![
            "-y".into(),
            "-loglevel".into(),
            "error".into(),
            "-i".into(),
            path.to_string_lossy().into_owned(),
        ];

        if !info.has_audio {
            args.extend([
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                "anullsrc=r=48000:cl=stereo".into(),
                "-map".into(),
                "0:v:0".into(),
                "-map".into(),
                "1:a:0".into(),
            ]);
        } else {
            args.extend(["-map".into(), "0:v:0".into(), "-map".into(), "0:a:0".into()]);
        }

        let vf = format!(
            "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:black,setsar=1,fps=30"
        );
        args.extend([
            "-vf".into(),
            vf,
            "-t".into(),
            format!("{:.6}", info.duration),
            "-c:v".into(),
            "libx264".into(),
            "-preset".into(),
            "veryfast".into(),
            "-crf".into(),
            "20".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-c:a".into(),
            "aac".into(),
            "-strict".into(),
            "experimental".into(),
            "-ar".into(),
            "48000".into(),
            "-ac".into(),
            "2".into(),
            "-b:a".into(),
            "160k".into(),
        ]);

        if info.has_audio {
            args.extend(["-af".into(), "apad".into()]);
        }

        args.push(out_clip.to_string_lossy().into_owned());
        run_process(ffmpeg, &args, None).await?;
        concat_lines.push(format!(
            "file '{}'",
            out_clip.file_name().unwrap().to_string_lossy()
        ));
    }

    let concat_txt = work_dir.join("concat.txt");
    fs::write(&concat_txt, concat_lines.join("\n")).await?;

    let args = vec![
        "-y".into(),
        "-loglevel".into(),
        "error".into(),
        "-f".into(),
        "concat".into(),
        "-i".into(),
        concat_txt.to_string_lossy().into_owned(),
        "-c".into(),
        "copy".into(),
        "-movflags".into(),
        "+faststart".into(),
        target.to_string_lossy().into_owned(),
    ];
    run_process(ffmpeg, &args, Some(&work_dir)).await?;
    let _ = fs::remove_dir_all(&work_dir).await;
    Ok(())
}

// ---------- Subtitle (.srt) Generation & Burn-in ----------

pub fn format_srt_timestamp(seconds: f64) -> String {
    let total_ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let hrs = total_ms / 3_600_000;
    let mins = (total_ms % 3_600_000) / 60_000;
    let secs = (total_ms % 60_000) / 1000;
    let ms = total_ms % 1000;
    format!("{hrs:02}:{mins:02}:{secs:02},{ms:03}")
}

/// Builds SRT content from `(duration_secs, text)` segments.
pub fn build_srt(segments: &[(f64, String)]) -> String {
    let mut cursor = 0.0f64;
    let mut idx = 1usize;
    let mut blocks = Vec::new();

    for (dur, text) in segments {
        let trimmed = text.trim();
        let d = (*dur).max(0.0);
        if !trimmed.is_empty() && d > 0.0 {
            let start = format_srt_timestamp(cursor);
            let end = format_srt_timestamp(cursor + d);
            blocks.push(format!("{idx}\n{start} --> {end}\n{trimmed}"));
            idx += 1;
        }
        cursor += d;
    }

    if blocks.is_empty() {
        String::new()
    } else {
        blocks.join("\n\n") + "\n"
    }
}

pub async fn write_srt(target: &Path, segments: &[(f64, String)]) -> Result<()> {
    let content = build_srt(segments);
    fs::write(target, content).await?;
    Ok(())
}

/// Burns an `.srt` file into `source` MP4 using FFmpeg's `subtitles` filter.
pub async fn burn_subtitles(ffmpeg: &Path, source: &Path, srt_path: &Path, target: &Path) -> Result<()> {
    let srt_filename = srt_path
        .file_name()
        .ok_or_else(|| anyhow!("Invalid SRT filename"))?
        .to_string_lossy();
    let cwd = srt_path.parent();
    let style = "Fontsize=20,PrimaryColour=&H00FFFFFF,OutlineColour=&H00000000,BorderStyle=1,Outline=2";
    let vf = format!("subtitles='{srt_filename}':force_style='{style}'");

    let tmp = target.with_extension("sub.tmp.mp4");
    let args = vec![
        "-y".into(),
        "-loglevel".into(),
        "error".into(),
        "-i".into(),
        source.to_string_lossy().into_owned(),
        "-vf".into(),
        vf,
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        "veryfast".into(),
        "-crf".into(),
        "20".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-c:a".into(),
        "copy".into(),
        "-movflags".into(),
        "+faststart".into(),
        tmp.to_string_lossy().into_owned(),
    ];
    run_process(ffmpeg, &args, cwd).await?;
    fs::rename(&tmp, target).await?;
    Ok(())
}

pub async fn image_data_uri(path: &Path) -> Result<String> {
    let bytes = fs::read(path).await?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(anyhow!("Image exceeds 8 MB limit"));
    }
    let mime = match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "png" => "image/png",
        "webp" => "image/webp",
        _ => "image/jpeg",
    };
    Ok(format!("data:{mime};base64,{}", BASE64.encode(bytes)))
}

pub fn text_video_supported(model: &Value) -> bool {
    let out_mods = model["architecture"]["output_modalities"]
        .as_array()
        .or_else(|| model["output_modalities"].as_array());
    if let Some(mods) = out_mods {
        mods.iter().any(|m| m.as_str() == Some("video"))
    } else {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_hides_api_key() {
        let client = OpenRouterClient::new("sk-secret-123".into(), None).unwrap();
        assert_eq!(
            client.redact("error using sk-secret-123 here"),
            "error using [REDACTED] here"
        );
    }

    #[test]
    fn validate_url_blocks_unlisted_origins_and_paths() {
        let client = OpenRouterClient::new("sk-test".into(), None).unwrap();
        assert!(client.validate_url("/api/v1/videos", true).is_ok());
        assert!(client
            .validate_url("https://evil.example/api/v1/videos", true)
            .is_err());
        assert!(client.validate_url("/api/v1/chat/completions", true).is_err());
        assert!(client.validate_url("/other/path", false).is_err());
    }

    #[test]
    fn srt_formatting_matches_subrip_spec() {
        assert_eq!(format_srt_timestamp(0.0), "00:00:00,000");
        assert_eq!(format_srt_timestamp(65.25), "00:01:05,250");
        let srt = build_srt(&[
            (5.0, "Hello world".into()),
            (3.5, "  ".into()),
            (4.2, "Second line".into()),
        ]);
        assert!(srt.contains("1\n00:00:00,000 --> 00:00:05,000\nHello world"));
        assert!(srt.contains("2\n00:00:08,500 --> 00:00:12,700\nSecond line"));
    }
}
