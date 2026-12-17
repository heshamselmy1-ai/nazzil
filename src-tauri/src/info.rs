//! Reads a video's details (title, available qualities, subtitles) before downloading.

use crate::engine::Engine;
use crate::errors::{self, AppError, AppResult};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleTrack {
    pub code: String,
    pub name: Option<String>,
    /// Automatically generated captions (YouTube).
    pub auto: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoInfo {
    pub url: String,
    pub platform: String,
    pub id: String,
    pub title: String,
    pub uploader: Option<String>,
    pub thumbnail: Option<String>,
    pub duration: Option<f64>,
    /// Available video qualities, as the shorter side in pixels (1080, 720, ...), highest first.
    pub qualities: Vec<u32>,
    /// The subset of `qualities` that exists as H.264 (or as a plain file of unknown codec,
    /// which on these sites is H.264): what plays on every device.
    pub compatible_qualities: Vec<u32>,
    pub has_video: bool,
    pub subtitles: Vec<SubtitleTrack>,
}

/// Arguments shared by every yt-dlp run.
pub fn base_args(engine: &Engine, cache_dir: &Path) -> Vec<String> {
    vec![
        "--ignore-config".into(),
        "--no-playlist".into(),
        "--color".into(),
        "no_color".into(),
        "--js-runtimes".into(),
        format!("deno:{}", engine.deno().display()),
        "--ffmpeg-location".into(),
        engine.ffmpeg_dir().display().to_string(),
        "--cache-dir".into(),
        cache_dir.display().to_string(),
        "--socket-timeout".into(),
        "30".into(),
        "--retries".into(),
        "5".into(),
        "--fragment-retries".into(),
        "10".into(),
    ]
}

pub async fn fetch(engine: &Engine, cache_dir: &Path, url: &str, platform: &str) -> AppResult<VideoInfo> {
    let mut attempt = 0;
    loop {
        match fetch_once(engine, cache_dir, url, platform).await {
            Err(e) if errors::is_temporary(&e) && attempt < errors::RETRY_DELAYS.len() => {
                tokio::time::sleep(errors::RETRY_DELAYS[attempt]).await;
                attempt += 1;
            }
            r => return r,
        }
    }
}

async fn fetch_once(engine: &Engine, cache_dir: &Path, url: &str, platform: &str) -> AppResult<VideoInfo> {
    let mut cmd = crate::proc::command(&engine.ytdlp());
    engine.apply_env(&mut cmd);
    cmd.args(base_args(engine, cache_dir)).args(["-J", "--", url]);
    let out = tokio::time::timeout(Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| AppError::new("timeout", "reading video details took too long"))?
        .map_err(|e| AppError::new("engine_broken", e.to_string()))?;
    if !out.status.success() {
        return Err(errors::from_ytdlp(&String::from_utf8_lossy(&out.stderr)));
    }
    let json: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| AppError::new("unknown", format!("unexpected engine output: {e}")))?;
    parse(&json, url, platform)
}

fn short_side(f: &Value) -> Option<u32> {
    let h = f.get("height").and_then(Value::as_u64);
    let w = f.get("width").and_then(Value::as_u64);
    match (w, h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some(w.min(h) as u32),
        (None, Some(h)) if h > 0 => Some(h as u32),
        _ => None,
    }
}

fn is_video(f: &Value) -> bool {
    match f.get("vcodec").and_then(Value::as_str) {
        Some("none") => false,
        Some(_) => true,
        // Unknown codec: trust the resolution fields.
        None => f.get("height").and_then(Value::as_u64).is_some(),
    }
}

fn is_compatible(f: &Value) -> bool {
    match f.get("vcodec").and_then(Value::as_str) {
        Some(c) => {
            let c = c.to_ascii_lowercase();
            c.starts_with("avc") || c.starts_with("h264")
        }
        None => true,
    }
}

fn quality_list<'a>(formats: impl Iterator<Item = &'a Value>) -> Vec<u32> {
    let mut q: Vec<u32> = formats.filter(|f| is_video(f)).filter_map(short_side).map(bucket).collect();
    q.sort_unstable_by(|a, b| b.cmp(a));
    q.dedup();
    q
}

/// Snaps odd sizes (e.g. 1012 or 576) to the nearest common label below it so the list stays short.
fn bucket(px: u32) -> u32 {
    const STEPS: [u32; 9] = [4320, 2160, 1440, 1080, 720, 480, 360, 240, 144];
    for s in STEPS {
        if px + 8 >= s {
            return s;
        }
    }
    px
}

pub fn parse(json: &Value, url: &str, platform: &str) -> AppResult<VideoInfo> {
    let kind = json.get("_type").and_then(Value::as_str).unwrap_or("video");
    if kind == "playlist" || kind == "multi_video" {
        return Err(AppError::new("playlist", "playlists are not supported"));
    }
    if json.get("is_live").and_then(Value::as_bool) == Some(true) {
        return Err(AppError::new("live", "live streams are not supported"));
    }
    let empty = Vec::new();
    let formats = json.get("formats").and_then(Value::as_array).unwrap_or(&empty);

    let mut qualities = quality_list(formats.iter());
    let mut compatible_qualities = quality_list(formats.iter().filter(|f| is_compatible(f)));
    if qualities.is_empty() {
        if let Some(q) = short_side(json) {
            qualities.push(bucket(q));
            if is_compatible(json) {
                compatible_qualities.push(bucket(q));
            }
        }
    }
    let has_video = !qualities.is_empty()
        || formats.iter().any(is_video)
        || (formats.is_empty() && json.get("vcodec").and_then(Value::as_str) != Some("none"));

    let mut subtitles = Vec::new();
    if let Some(subs) = json.get("subtitles").and_then(Value::as_object) {
        for (code, tracks) in subs {
            if code == "live_chat" || !valid_lang(code) {
                continue;
            }
            let name = tracks.get(0).and_then(|t| t.get("name")).and_then(Value::as_str).map(String::from);
            subtitles.push(SubtitleTrack { code: code.clone(), name, auto: false });
        }
    }
    // YouTube offers machine translations into ~150 languages; only keep the useful ones.
    if let Some(auto) = json.get("automatic_captions").and_then(Value::as_object) {
        let original = json.get("language").and_then(Value::as_str).unwrap_or("");
        let mut wanted: Vec<String> = Vec::new();
        for c in [format!("{original}-orig"), original.to_string(), "ar".into(), "en".into()] {
            if !c.is_empty() && c != "-orig" && !wanted.contains(&c) {
                wanted.push(c);
            }
        }
        for code in wanted {
            let base = code.trim_end_matches("-orig");
            let already = subtitles.iter().any(|s| s.code == base || s.code.starts_with(&format!("{base}-")));
            if auto.contains_key(&code) && valid_lang(&code) && !already {
                subtitles.push(SubtitleTrack { code, name: None, auto: true });
            }
        }
    }

    let str_field = |k: &str| json.get(k).and_then(Value::as_str).map(String::from);
    let title = str_field("title").filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "video".to_string());
    Ok(VideoInfo {
        url: url.to_string(),
        platform: platform.to_string(),
        id: str_field("id").unwrap_or_default(),
        title,
        uploader: str_field("uploader").or_else(|| str_field("channel")),
        thumbnail: str_field("thumbnail").filter(|t| t.starts_with("https://")),
        duration: json.get("duration").and_then(Value::as_f64).filter(|d| *d > 0.0),
        qualities,
        compatible_qualities,
        has_video,
        subtitles,
    })
}

/// Language codes are passed to yt-dlp as patterns, so only allow plain codes.
pub fn valid_lang(code: &str) -> bool {
    !code.is_empty() && code.len() <= 20 && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_youtube_like() {
        let j = json!({
            "id": "abc", "title": "Test", "duration": 635.0, "language": "en",
            "thumbnail": "https://i.ytimg.com/x.jpg",
            "formats": [
                {"vcodec": "none", "acodec": "opus"},
                {"vcodec": "avc1", "width": 1920, "height": 1080},
                {"vcodec": "vp9", "width": 3840, "height": 2160},
                {"vcodec": "avc1", "width": 1280, "height": 720},
                {"vcodec": "avc1", "width": 1280, "height": 720}
            ],
            "subtitles": {"de": [{"name": "German"}], "live_chat": [{}]},
            "automatic_captions": {"en-orig": [{}], "en": [{}], "ar": [{}], "fr": [{}]}
        });
        let i = parse(&j, "u", "youtube").unwrap();
        assert_eq!(i.qualities, vec![2160, 1080, 720]);
        assert_eq!(i.compatible_qualities, vec![1080, 720]);
        assert!(i.has_video);
        let codes: Vec<_> = i.subtitles.iter().map(|s| (s.code.as_str(), s.auto)).collect();
        assert_eq!(codes, vec![("de", false), ("en-orig", true), ("ar", true)]);
    }

    #[test]
    fn vertical_and_odd_sizes() {
        let j = json!({"id": "1", "title": "t", "formats": [
            {"vcodec": "h264", "width": 576, "height": 1024},
            {"vcodec": "h265", "width": 720, "height": 1280}
        ]});
        assert_eq!(parse(&j, "u", "tiktok").unwrap().qualities, vec![720, 480]);
    }

    #[test]
    fn height_only_and_playlist() {
        let j = json!({"id": "1", "title": "", "formats": [{"height": 720}, {"vcodec": "none"}]});
        let i = parse(&j, "u", "facebook").unwrap();
        assert_eq!(i.qualities, vec![720]);
        assert_eq!(i.title, "video");
        assert_eq!(parse(&json!({"_type": "playlist"}), "u", "youtube").unwrap_err().code, "playlist");
        assert_eq!(parse(&json!({"is_live": true}), "u", "youtube").unwrap_err().code, "live");
    }

    #[test]
    fn instagram_like() {
        // Plain files with no codec or size, plus VP9-only higher resolutions.
        let j = json!({"id": "1", "title": "t", "formats": [
            {"format_id": "1", "ext": "mp4"},
            {"vcodec": "none", "acodec": "mp4a.40.5"},
            {"vcodec": "vp09.00.31.08", "width": 720, "height": 1280},
            {"vcodec": "vp09.00.40.08", "width": 1080, "height": 1920}
        ]});
        let i = parse(&j, "u", "instagram").unwrap();
        assert_eq!(i.qualities, vec![1080, 720]);
        assert!(i.compatible_qualities.is_empty());
        assert!(i.has_video);
    }

    #[test]
    fn lang_codes() {
        assert!(valid_lang("en-US"));
        assert!(valid_lang("zh_Hans"));
        assert!(!valid_lang("en|.*"));
        assert!(!valid_lang(""));
    }
}
