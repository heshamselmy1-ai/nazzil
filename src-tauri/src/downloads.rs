//! The download queue: runs yt-dlp per job, reports progress, supports pause/resume/cancel.

use crate::errors::{self, AppError, AppResult};
use crate::info::{base_args, valid_lang};
use crate::store::{now_ms, HistoryEntry};
use crate::AppState;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Video,
    Audio,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Clip {
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubRequest {
    pub code: String,
    pub auto: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRequest {
    pub url: String,
    pub platform: String,
    pub title: String,
    pub thumbnail: Option<String>,
    pub duration: Option<f64>,
    pub mode: Mode,
    /// Max quality (shorter side in px). None = best available.
    pub quality: Option<u32>,
    pub clip: Option<Clip>,
    #[serde(default)]
    pub subtitles: Vec<SubRequest>,
    /// Prefer H.264 (plays on every device) over higher-resolution AV1/VP9,
    /// unless the user explicitly asked for more than 1080p.
    #[serde(default = "yes")]
    pub compatible: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Running,
    Paused,
    Done,
    Failed,
    Canceled,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: u64,
    pub request: JobRequest,
    pub status: Status,
    /// "starting", "video", "audio", "media", "processing"
    pub stage: String,
    /// 0..=1, None when unknown.
    pub progress: Option<f64>,
    pub downloaded: Option<u64>,
    pub total: Option<u64>,
    pub speed: Option<f64>,
    pub eta: Option<u64>,
    pub filepath: Option<String>,
    pub error: Option<AppError>,
    pub created_at: u64,
    #[serde(skip)]
    pid: Option<u32>,
    #[serde(skip)]
    out_dir: PathBuf,
}

#[derive(Default)]
pub struct Queue {
    pub jobs: Vec<Job>,
    next_id: u64,
}

impl Queue {
    pub fn running(&self) -> usize {
        self.jobs.iter().filter(|j| j.status == Status::Running).count()
    }
    fn get_mut(&mut self, id: u64) -> AppResult<&mut Job> {
        self.jobs.iter_mut().find(|j| j.id == id).ok_or_else(|| AppError::new("not_found", "job not found"))
    }
    pub fn running_pids(&self) -> Vec<u32> {
        self.jobs.iter().filter(|j| j.status == Status::Running).filter_map(|j| j.pid).collect()
    }
}

// ---------- validation & arguments ----------

pub fn validate(req: &mut JobRequest) -> AppResult<()> {
    let (url, platform) = crate::urls::classify(&req.url).ok_or_else(|| AppError::new("unsupported_url", req.url.clone()))?;
    req.url = url;
    req.platform = platform.to_string();
    if let Some(q) = req.quality {
        if !(100..=8000).contains(&q) {
            return Err(AppError::new("invalid_request", "quality"));
        }
    }
    if let Some(c) = &req.clip {
        let bad = !c.start.is_finite() || !c.end.is_finite() || c.start < 0.0 || c.end <= c.start;
        let too_long = req.duration.map(|d| c.start >= d).unwrap_or(false);
        if bad || too_long || c.end - c.start < 0.5 {
            return Err(AppError::new("invalid_clip", format!("{}-{}", c.start, c.end)));
        }
    }
    req.subtitles.retain(|s| valid_lang(&s.code));
    req.subtitles.dedup_by(|a, b| a.code == b.code);
    Ok(())
}

fn fmt_secs_for_ytdlp(s: f64) -> String {
    let v = format!("{:.3}", s);
    v.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// "1h02m05s" style label for file names (no characters that are invalid on Windows).
fn fmt_secs_for_name(s: f64) -> String {
    let t = s.round() as u64;
    let (h, m, sec) = (t / 3600, (t % 3600) / 60, t % 60);
    if h > 0 {
        format!("{h}h{m:02}m{sec:02}s")
    } else {
        format!("{m}m{sec:02}s")
    }
}

pub fn output_template(req: &JobRequest) -> String {
    let mut suffix = String::new();
    if req.mode == Mode::Video && req.quality.is_some() {
        // The size that was actually downloaded (e.g. " [1280x720]"), which can be lower than
        // the one asked for; left out when the site doesn't say.
        suffix.push_str("%(resolution& [{}]|)s");
    }
    if let Some(c) = &req.clip {
        suffix.push_str(&format!(" [{}-{}]", fmt_secs_for_name(c.start), fmt_secs_for_name(c.end)));
    }
    format!("%(title).150B [%(id)s]{suffix}.%(ext)s")
}

pub fn build_args(base: Vec<String>, req: &JobRequest, out_dir: &Path, temp_dir: &Path) -> Vec<String> {
    let mut a = base;
    let push = |a: &mut Vec<String>, items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));

    push(&mut a, &["--newline", "--progress", "--progress-delta", "0.5", "--no-mtime"]);
    a.push("-P".into());
    a.push(out_dir.display().to_string());
    a.push("-P".into());
    a.push(format!("temp:{}", temp_dir.display()));
    a.push("-o".into());
    a.push(output_template(req));
    push(&mut a, &["--print", "after_move:NZF|%(filepath)s"]);
    push(
        &mut a,
        &[
            "--progress-template",
            "download:NZP|%(progress.status)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s|%(progress.fragment_index)s|%(progress.fragment_count)s|%(info.vcodec)s|%(info.acodec)s",
            "--progress-template",
            "postprocess:NZPP|%(progress.status)s|%(progress.postprocessor)s",
        ],
    );

    match req.mode {
        Mode::Video => {
            let res = match req.quality {
                Some(q) => format!("res:{q}"),
                None => "res".to_string(),
            };
            let sort = if req.compatible {
                format!("vcodec:h264,{res},acodec:aac")
            } else {
                format!("{res},vcodec:h264,acodec:aac")
            };
            push(&mut a, &["-f", "bv*+ba/b", "-S"]);
            a.push(sort);
            push(&mut a, &["--merge-output-format", "mp4/mkv"]);
        }
        Mode::Audio => {
            push(&mut a, &["-f", "ba/b", "-x", "--audio-format", "mp3", "--audio-quality", "0", "--embed-metadata"]);
        }
    }

    if let Some(c) = &req.clip {
        a.push("--download-sections".into());
        a.push(format!("*{}-{}", fmt_secs_for_ytdlp(c.start), fmt_secs_for_ytdlp(c.end)));
        if req.mode == Mode::Video {
            a.push("--force-keyframes-at-cuts".into());
        }
    }

    let subs: Vec<&SubRequest> = req.subtitles.iter().filter(|s| valid_lang(&s.code)).collect();
    if !subs.is_empty() {
        a.push("--write-subs".into());
        if subs.iter().any(|s| s.auto) {
            a.push("--write-auto-subs".into());
        }
        a.push("--sub-langs".into());
        a.push(subs.iter().map(|s| s.code.as_str()).collect::<Vec<_>>().join(","));
        push(&mut a, &["--convert-subs", "srt"]);
    }

    a.push("--".into());
    a.push(req.url.clone());
    a
}

// ---------- progress parsing ----------

#[derive(Debug, PartialEq)]
pub enum Line {
    Progress { downloaded: Option<u64>, total: Option<u64>, speed: Option<f64>, eta: Option<u64>, frac: Option<f64>, stage: &'static str },
    PostProcess,
    File(String),
    Other,
}

fn num<T: std::str::FromStr>(s: &str) -> Option<T> {
    let s = s.trim();
    if s.is_empty() || s == "NA" || s == "None" {
        return None;
    }
    s.parse().ok()
}

pub fn parse_line(line: &str) -> Line {
    let line = line.trim_end_matches(['\r', '\n']);
    if let Some(rest) = line.strip_prefix("NZF|") {
        return Line::File(rest.to_string());
    }
    if line.starts_with("NZPP|") {
        return Line::PostProcess;
    }
    if let Some(rest) = line.strip_prefix("NZP|") {
        let p: Vec<&str> = rest.split('|').collect();
        let g = |i: usize| p.get(i).copied().unwrap_or("NA");
        let downloaded: Option<u64> = num::<f64>(g(1)).map(|v| v as u64);
        let total = num::<f64>(g(2)).or_else(|| num::<f64>(g(3))).map(|v| v as u64).filter(|t| *t > 0);
        let speed = num::<f64>(g(4));
        let eta = num::<f64>(g(5)).map(|v| v as u64);
        let frag_i = num::<f64>(g(6));
        let frag_n = num::<f64>(g(7)).filter(|n| *n > 0.0);
        let frac = match (downloaded, total) {
            (Some(d), Some(t)) => Some((d as f64 / t as f64).clamp(0.0, 1.0)),
            _ => match (frag_i, frag_n) {
                (Some(i), Some(n)) => Some((i / n).clamp(0.0, 1.0)),
                _ => None,
            },
        };
        let (v, ac) = (g(8), g(9));
        let stage = if v == "none" {
            "audio"
        } else if ac == "none" {
            "video"
        } else {
            "media"
        };
        return Line::Progress { downloaded, total, speed, eta, frac, stage };
    }
    Line::Other
}

// ---------- queue control ----------

fn emit_job(app: &AppHandle, job: &Job) {
    let _ = app.emit("job-update", job);
}

pub fn add(app: &AppHandle, mut req: JobRequest) -> AppResult<Job> {
    validate(&mut req)?;
    let state = app.state::<AppState>();
    let out_dir = state.download_dir()?;
    let job = {
        let mut q = state.queue.lock().unwrap();
        q.next_id += 1;
        let job = Job {
            id: q.next_id,
            request: req,
            status: Status::Queued,
            stage: String::new(),
            progress: None,
            downloaded: None,
            total: None,
            speed: None,
            eta: None,
            filepath: None,
            error: None,
            created_at: now_ms(),
            pid: None,
            out_dir,
        };
        q.jobs.push(job.clone());
        job
    };
    emit_job(app, &job);
    pump(app);
    Ok(job)
}

/// Starts queued jobs while there is room.
pub fn pump(app: &AppHandle) {
    let state = app.state::<AppState>();
    if !state.engine.is_ready() {
        return;
    }
    let limit = state.settings.lock().unwrap().concurrency.clamp(1, 4) as usize;
    loop {
        let job = {
            let mut q = state.queue.lock().unwrap();
            if q.running() >= limit {
                return;
            }
            if q.running() == 0 && state.engine.has_staged() && state.info_requests() == 0 {
                state.engine.apply_staged();
            }
            // Skip jobs whose previous process is still shutting down (pid not cleared yet).
            let Some(job) = q.jobs.iter_mut().find(|j| j.status == Status::Queued && j.pid.is_none()) else { return };
            job.status = Status::Running;
            job.stage = "starting".into();
            job.error = None;
            job.progress = None;
            job.speed = None;
            job.eta = None;
            job.clone()
        };
        emit_job(app, &job);
        let app2 = app.clone();
        tauri::async_runtime::spawn(async move {
            run(app2.clone(), job).await;
            pump(&app2);
        });
    }
}

fn temp_dir_for(app: &AppHandle, id: u64) -> PathBuf {
    app.state::<AppState>().data_dir.join("tmp").join(format!("job-{id}"))
}

async fn run(app: AppHandle, job: Job) {
    let state = app.state::<AppState>();
    let temp = temp_dir_for(&app, job.id);
    let still_running = || {
        let mut q = state.queue.lock().unwrap();
        q.get_mut(job.id).map(|j| j.status == Status::Running).unwrap_or(false)
    };
    let mut attempt = 0;
    let result = loop {
        let r = execute(&app, &job, &temp).await;
        match &r {
            Err(e) if errors::is_temporary(e) && attempt < errors::RETRY_DELAYS.len() && still_running() => {
                if let Ok(j) = state.queue.lock().unwrap().get_mut(job.id) {
                    j.pid = None;
                }
                tokio::time::sleep(errors::RETRY_DELAYS[attempt]).await;
                attempt += 1;
                // Paused or canceled while waiting: stop here and let the status decide.
                if !still_running() {
                    break r;
                }
            }
            _ => break r,
        }
    };

    // The user may have paused/canceled while it ran: that wins over the process result.
    let final_job = {
        let mut q = state.queue.lock().unwrap();
        let Ok(j) = q.get_mut(job.id) else { return };
        j.pid = None;
        match j.status {
            // Paused, or paused and already resumed (re-queued): keep the partial download.
            Status::Paused | Status::Queued | Status::Done | Status::Failed => {}
            Status::Canceled => {
                let _ = std::fs::remove_dir_all(&temp);
            }
            Status::Running => match result {
                Ok(path) => {
                    j.status = Status::Done;
                    j.progress = Some(1.0);
                    j.stage = String::new();
                    j.speed = None;
                    j.eta = None;
                    j.filepath = Some(path);
                    let _ = std::fs::remove_dir_all(&temp);
                }
                Err(e) => {
                    j.status = Status::Failed;
                    j.speed = None;
                    j.eta = None;
                    j.error = Some(e);
                }
            },
        }
        j.clone()
    };
    if final_job.status == Status::Done {
        if let Some(path) = &final_job.filepath {
            state.add_history(HistoryEntry {
                id: final_job.id,
                title: final_job.request.title.clone(),
                url: final_job.request.url.clone(),
                platform: final_job.request.platform.clone(),
                filepath: path.clone(),
                mode: match final_job.request.mode {
                    Mode::Video => "video".into(),
                    Mode::Audio => "audio".into(),
                },
                thumbnail: final_job.request.thumbnail.clone(),
                finished_at: now_ms(),
            });
            let _ = app.emit("history-changed", ());
        }
    }
    emit_job(&app, &final_job);
}

async fn execute(app: &AppHandle, job: &Job, temp: &Path) -> AppResult<String> {
    let state = app.state::<AppState>();
    std::fs::create_dir_all(&job.out_dir).map_err(|e| AppError::new("write_denied", format!("{}: {e}", job.out_dir.display())))?;
    std::fs::create_dir_all(temp).map_err(|e| AppError::new("io", e.to_string()))?;
    let args = build_args(base_args(&state.engine, &state.cache_dir()), &job.request, &job.out_dir, temp);

    let mut cmd = crate::proc::command(&state.engine.ytdlp());
    state.engine.apply_env(&mut cmd);
    let mut child = cmd.args(&args).spawn().map_err(|e| AppError::new("engine_broken", e.to_string()))?;
    let pid = child.id();
    {
        let mut q = state.queue.lock().unwrap();
        if let Ok(j) = q.get_mut(job.id) {
            j.pid = pid;
            // Paused/canceled before the process even started.
            if j.status != Status::Running {
                if let Some(pid) = pid {
                    crate::proc::kill_tree(pid, true);
                }
            }
        }
    }

    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    // yt-dlp writes download progress to stdout but post-processing progress and
    // errors to stderr, so both streams feed one channel.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Line>();
    let tx_err = tx.clone();
    let stdout_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let _ = tx.send(parse_line(&String::from_utf8_lossy(&buf)));
                }
            }
        }
    });
    let stderr_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut buf = Vec::new();
        let mut tail: Vec<String> = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let l = String::from_utf8_lossy(&buf).trim_end().to_string();
            match parse_line(&l) {
                Line::Other => {
                    if l.starts_with("ERROR:") || tail.len() < 40 {
                        tail.push(l);
                    }
                    if tail.len() > 80 {
                        tail.drain(0..40);
                    }
                }
                parsed => {
                    let _ = tx_err.send(parsed);
                }
            }
        }
        tail.join("\n")
    });

    let mut filepath: Option<String> = None;
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    while let Some(parsed) = rx.recv().await {
        let update = {
            let mut q = state.queue.lock().unwrap();
            let Ok(j) = q.get_mut(job.id) else { continue };
            if let Line::File(p) = &parsed {
                filepath = Some(p.clone());
            }
            if j.status != Status::Running {
                None
            } else {
                match parsed {
                    Line::Progress { downloaded, total, speed, eta, frac, stage } => {
                        j.stage = if j.request.mode == Mode::Audio { "audio".into() } else { stage.to_string() };
                        j.downloaded = downloaded;
                        j.total = total;
                        j.speed = speed;
                        j.eta = eta;
                        j.progress = frac;
                    }
                    Line::PostProcess => {
                        j.stage = "processing".into();
                        j.speed = None;
                        j.eta = None;
                        j.progress = None;
                    }
                    Line::File(_) | Line::Other => {}
                }
                let important = j.stage == "processing" || j.progress == Some(1.0);
                if important || last_emit.elapsed() >= Duration::from_millis(250) {
                    last_emit = Instant::now();
                    Some(j.clone())
                } else {
                    None
                }
            }
        };
        if let Some(j) = update {
            emit_job(app, &j);
        }
    }
    let _ = stdout_task.await;

    let status = child.wait().await.map_err(|e| AppError::new("engine_broken", e.to_string()))?;
    let stderr_text = stderr_task.await.unwrap_or_default();
    if !status.success() {
        return Err(errors::from_ytdlp(&stderr_text));
    }
    match filepath {
        Some(p) if Path::new(&p).exists() => {
            if job.request.mode == Mode::Video {
                drop_extra_audio(&state.engine, &p).await;
            }
            Ok(p)
        }
        Some(p) => Err(AppError::new("unknown", format!("finished but file is missing: {p}"))),
        None => Err(errors::from_ytdlp(&stderr_text)),
    }
}

/// TikTok and Instagram serve video files that already carry sound. Merging one with the best
/// separate audio then leaves two audio tracks, so keep only the last one (the merged-in best
/// audio). Best effort: on any problem the file is left as it is.
async fn drop_extra_audio(engine: &crate::engine::Engine, path: &str) {
    let Ok(probe) = crate::proc::command(&engine.ffprobe())
        .args(["-v", "error", "-select_streams", "a", "-show_entries", "stream=index", "-of", "csv=p=0", path])
        .output()
        .await
    else {
        return;
    };
    let tracks = String::from_utf8_lossy(&probe.stdout).lines().filter(|l| !l.trim().is_empty()).count();
    if tracks <= 1 {
        return;
    }
    let src = Path::new(path);
    let Some(name) = src.file_name().and_then(|n| n.to_str()) else { return };
    // Same folder and extension, so the container stays the same and the rename is instant.
    let tmp = src.with_file_name(format!(".nazzil-fix-{name}"));
    let keep = format!("0:a:{}", tracks - 1);
    let ok = crate::proc::command(&engine.ffmpeg())
        .args(["-v", "error", "-y", "-i", path, "-map", "0:v", "-map", &keep, "-map", "0:s?", "-map_metadata", "0", "-c", "copy"])
        .arg(&tmp)
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !(ok && std::fs::rename(&tmp, src).is_ok()) {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Stops the process of a running job and waits briefly; escalates to a hard kill.
fn stop_process(app: &AppHandle, pid: u32) {
    crate::proc::kill_tree(pid, false);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(4)).await;
        let q = app.state::<AppState>();
        let still = q.queue.lock().unwrap().jobs.iter().any(|j| j.pid == Some(pid));
        // The job still holds the pid, so the process has not been reaped and the id is not reused.
        if still {
            crate::proc::kill_tree(pid, true);
        }
    });
}

pub fn pause(app: &AppHandle, id: u64) -> AppResult<()> {
    let state = app.state::<AppState>();
    let job = {
        let mut q = state.queue.lock().unwrap();
        let j = q.get_mut(id)?;
        match j.status {
            Status::Running => {
                j.status = Status::Paused;
                j.speed = None;
                j.eta = None;
                if let Some(pid) = j.pid {
                    stop_process(app, pid);
                }
            }
            Status::Queued => j.status = Status::Paused,
            _ => return Ok(()),
        }
        j.clone()
    };
    emit_job(app, &job);
    pump(app);
    Ok(())
}

pub fn resume(app: &AppHandle, id: u64) -> AppResult<()> {
    let state = app.state::<AppState>();
    let job = {
        let mut q = state.queue.lock().unwrap();
        let j = q.get_mut(id)?;
        match j.status {
            // A paused job whose process is still shutting down is re-queued and
            // picked up by pump() once the old run has finished.
            Status::Paused | Status::Failed | Status::Canceled => {
                j.status = Status::Queued;
                j.error = None;
            }
            _ => return Ok(()),
        }
        j.clone()
    };
    emit_job(app, &job);
    pump(app);
    Ok(())
}

pub fn cancel(app: &AppHandle, id: u64) -> AppResult<()> {
    let state = app.state::<AppState>();
    let job = {
        let mut q = state.queue.lock().unwrap();
        let j = q.get_mut(id)?;
        match j.status {
            Status::Running => {
                j.status = Status::Canceled;
                if let Some(pid) = j.pid {
                    stop_process(app, pid);
                }
            }
            Status::Queued | Status::Paused | Status::Failed => {
                j.status = Status::Canceled;
                if j.pid.is_none() {
                    let _ = std::fs::remove_dir_all(temp_dir_for(app, id));
                }
            }
            _ => return Ok(()),
        }
        j.speed = None;
        j.eta = None;
        j.clone()
    };
    emit_job(app, &job);
    pump(app);
    Ok(())
}

pub fn remove(app: &AppHandle, id: u64) -> AppResult<()> {
    let state = app.state::<AppState>();
    let mut q = state.queue.lock().unwrap();
    let j = q.get_mut(id)?;
    if matches!(j.status, Status::Running | Status::Queued) || j.pid.is_some() {
        return Err(AppError::new("busy", "stop the download first"));
    }
    if j.status == Status::Paused {
        let _ = std::fs::remove_dir_all(temp_dir_for(app, id));
    }
    q.jobs.retain(|j| j.id != id);
    Ok(())
}

pub fn clear_finished(app: &AppHandle) {
    let state = app.state::<AppState>();
    let mut q = state.queue.lock().unwrap();
    q.jobs.retain(|j| !matches!(j.status, Status::Done | Status::Canceled | Status::Failed) || j.pid.is_some());
}

/// Called when the app quits: stops every running download.
pub fn shutdown(state: &AppState) {
    let pids = state.queue.lock().unwrap().running_pids();
    for pid in pids {
        crate::proc::kill_tree(pid, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> JobRequest {
        JobRequest {
            url: "https://youtu.be/abc".into(),
            platform: String::new(),
            title: "t".into(),
            thumbnail: None,
            duration: Some(100.0),
            mode: Mode::Video,
            quality: Some(720),
            clip: None,
            subtitles: vec![],
            compatible: false,
        }
    }

    #[test]
    fn progress_lines() {
        match parse_line("NZP|downloading|500|1000|NA|2048.5|3|NA|NA|avc1|none\n") {
            Line::Progress { frac, stage, speed, eta, .. } => {
                assert_eq!(frac, Some(0.5));
                assert_eq!(stage, "video");
                assert_eq!(speed, Some(2048.5));
                assert_eq!(eta, Some(3));
            }
            other => panic!("{other:?}"),
        }
        match parse_line("NZP|downloading|10|NA|NA|NA|NA|3|12|none|mp4a") {
            Line::Progress { frac, stage, total, .. } => {
                assert_eq!(frac, Some(0.25));
                assert_eq!(stage, "audio");
                assert_eq!(total, None);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(parse_line("NZF|/x/a b|c.mp4\r\n"), Line::File("/x/a b|c.mp4".into()));
        assert_eq!(parse_line("NZPP|started|Merger"), Line::PostProcess);
        assert_eq!(parse_line("[youtube] abc"), Line::Other);
    }

    #[test]
    fn validation() {
        let mut r = req();
        validate(&mut r).unwrap();
        assert_eq!(r.platform, "youtube");

        let mut r = req();
        r.url = "https://vimeo.com/1".into();
        assert_eq!(validate(&mut r).unwrap_err().code, "unsupported_url");

        for (s, e) in [(10.0, 5.0), (-1.0, 5.0), (100.0, 120.0), (5.0, 5.2), (f64::NAN, 3.0)] {
            let mut r = req();
            r.clip = Some(Clip { start: s, end: e });
            assert_eq!(validate(&mut r).unwrap_err().code, "invalid_clip", "{s}-{e}");
        }
        let mut r = req();
        r.subtitles = vec![SubRequest { code: "en".into(), auto: false }, SubRequest { code: ".*".into(), auto: false }];
        validate(&mut r).unwrap();
        assert_eq!(r.subtitles.len(), 1);
    }

    #[test]
    fn args_video_clip_subs() {
        let mut r = req();
        r.clip = Some(Clip { start: 80.0, end: 165.5 });
        r.subtitles = vec![SubRequest { code: "en".into(), auto: false }, SubRequest { code: "ar".into(), auto: true }];
        let a = build_args(vec![], &r, Path::new("/out"), Path::new("/tmp/j"));
        let s = a.join(" ");
        assert!(s.contains("-S res:720,vcodec:h264,acodec:aac"));
        assert!(s.contains("--download-sections *80-165.5 --force-keyframes-at-cuts"));
        assert!(s.contains("--write-subs --write-auto-subs --sub-langs en,ar --convert-subs srt"));
        assert!(s.contains("temp:/tmp/j"));
        assert_eq!(a[a.len() - 2], "--");
        assert_eq!(a.last().unwrap(), "https://youtu.be/abc");
        assert_eq!(output_template(&r), "%(title).150B [%(id)s]%(resolution& [{}]|)s [1m20s-2m46s].%(ext)s");
    }

    #[test]
    fn args_audio() {
        let mut r = req();
        r.mode = Mode::Audio;
        r.quality = None;
        let s = build_args(vec![], &r, Path::new("/o"), Path::new("/t")).join(" ");
        assert!(s.contains("-f ba/b -x --audio-format mp3"));
        assert!(!s.contains("-S"));
        assert!(!s.contains("--force-keyframes-at-cuts"));
        assert_eq!(output_template(&r), "%(title).150B [%(id)s].%(ext)s");
    }

    #[test]
    fn compatible_sort() {
        let sort = |compatible: bool, quality: Option<u32>| {
            let mut r = req();
            r.compatible = compatible;
            r.quality = quality;
            let a = build_args(vec![], &r, Path::new("/o"), Path::new("/t"));
            a[a.iter().position(|x| x == "-S").unwrap() + 1].clone()
        };
        assert_eq!(sort(true, None), "vcodec:h264,res,acodec:aac");
        assert_eq!(sort(true, Some(720)), "vcodec:h264,res:720,acodec:aac");
        assert_eq!(sort(true, Some(1440)), "vcodec:h264,res:1440,acodec:aac");
        assert_eq!(sort(false, Some(2160)), "res:2160,vcodec:h264,acodec:aac");
        assert_eq!(sort(false, None), "res,vcodec:h264,acodec:aac");
    }
}

/// Real downloads with the installed engine. Run with:
/// NAZZIL_BIN=".../app.nazzil.desktop/bin" cargo test live_ -- --ignored --nocapture --test-threads=1
#[cfg(test)]
mod live_tests {
    use super::*;
    use std::process::Command;

    fn run(req: JobRequest) -> (String, usize) {
        let bin = PathBuf::from(std::env::var("NAZZIL_BIN").expect("NAZZIL_BIN"));
        let engine = crate::engine::Engine::new(bin);
        let root = std::env::temp_dir().join(format!("nazzil-live-{}-{}", std::process::id(), req.url.len() + req.mode as usize * 7 + req.clip.is_some() as usize));
        let _ = std::fs::remove_dir_all(&root);
        let (out, tmp, cache) = (root.join("out"), root.join("tmp"), root.join("cache"));
        std::fs::create_dir_all(&out).unwrap();
        let mut req = req;
        validate(&mut req).unwrap();
        let args = build_args(crate::info::base_args(&engine, &cache), &req, &out, &tmp);
        let mut cmd = Command::new(engine.ytdlp());
        if let Some(ca) = engine.ca_file() {
            cmd.env("SSL_CERT_FILE", ca);
        }
        cmd.args(&args);
        // Same retry as the app: a temporary refusal gets two more tries.
        let mut o = cmd.output().unwrap();
        for delay in errors::RETRY_DELAYS {
            if o.status.success() || !errors::is_temporary(&errors::from_ytdlp(&String::from_utf8_lossy(&o.stderr))) {
                break;
            }
            println!("RETRY after temporary refusal");
            std::thread::sleep(delay);
            o = cmd.output().unwrap();
        }
        let stdout = format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        let mut file = None;
        let mut progress_lines = 0;
        for l in stdout.lines() {
            match parse_line(l) {
                Line::File(p) => file = Some(p),
                Line::Progress { .. } => progress_lines += 1,
                _ => {}
            }
        }
        assert!(o.status.success(), "yt-dlp failed: {}", String::from_utf8_lossy(&o.stderr));
        let file = file.expect("no NZF line");
        assert!(Path::new(&file).is_file(), "missing {file}");
        assert!(std::fs::read_dir(&tmp).map(|d| d.count()).unwrap_or(0) == 0, "temp dir not cleaned");
        (file, progress_lines)
    }

    fn base(url: &str) -> JobRequest {
        JobRequest {
            url: url.into(),
            platform: String::new(),
            title: "t".into(),
            thumbnail: None,
            duration: None,
            mode: Mode::Video,
            quality: None,
            clip: None,
            subtitles: vec![],
            compatible: true,
        }
    }

    #[test]
    #[ignore]
    fn live_youtube_clip_720_with_subs() {
        let mut r = base("https://www.youtube.com/watch?v=jNQXAC9IVRw");
        r.quality = Some(240);
        r.duration = Some(19.0);
        r.clip = Some(Clip { start: 3.0, end: 9.5 });
        r.subtitles = vec![SubRequest { code: "en".into(), auto: false }];
        let (f, n) = run(r);
        println!("FILE {f} progress-lines={n}");
        let srt = Path::new(&f).parent().unwrap().read_dir().unwrap().filter_map(|e| e.ok()).any(|e| e.path().extension().map_or(false, |x| x == "srt"));
        assert!(srt, "subtitle file missing");
    }

    #[test]
    #[ignore]
    fn live_youtube_mp3() {
        let mut r = base("https://www.youtube.com/watch?v=jNQXAC9IVRw");
        r.mode = Mode::Audio;
        let (f, n) = run(r);
        println!("FILE {f} progress-lines={n}");
        assert!(f.ends_with(".mp3"));
    }

    #[test]
    #[ignore]
    fn live_instagram_compatible() {
        // Higher sizes exist only as VP9 here: the H.264 file is 720p and must not be labelled 1080p.
        let mut r = base("https://www.instagram.com/reel/DgNm4qESjcb/?evlk=NTc4MTIwNjQ2YQ==");
        r.quality = Some(1080);
        let (f, n) = run(r);
        println!("FILE {f} progress-lines={n}");
        assert!(f.ends_with(".mp4") && !f.contains("1080"));
    }

    #[test]
    #[ignore]
    fn live_youtube_720_label() {
        let mut r = base("https://www.youtube.com/watch?v=aqz-KE-bpKQ");
        r.quality = Some(720);
        r.clip = Some(Clip { start: 10.0, end: 14.0 });
        let (f, n) = run(r);
        println!("FILE {f} progress-lines={n}");
        assert!(f.contains("[1280x720]"));
    }

    #[test]
    #[ignore]
    fn live_tiktok_single_audio() {
        let (f, _) = run(base("https://www.tiktok.com/@somewhere.505/video/7692474314968337685?is_from_webapp=1&sender_device=pc"));
        let engine = crate::engine::Engine::new(PathBuf::from(std::env::var("NAZZIL_BIN").unwrap()));
        let count = |f: &str| {
            let o = Command::new(engine.ffprobe())
                .args(["-v", "error", "-select_streams", "a", "-show_entries", "stream=index", "-of", "csv=p=0", f])
                .output()
                .unwrap();
            String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.trim().is_empty()).count()
        };
        let before = count(&f);
        tokio::runtime::Runtime::new().unwrap().block_on(drop_extra_audio(&engine, &f));
        let after = count(&f);
        println!("FILE {f} audio tracks {before} -> {after}");
        assert_eq!(after, 1);
        let v = Command::new(engine.ffprobe())
            .args(["-v", "error", "-select_streams", "v", "-show_entries", "stream=codec_name", "-of", "csv=p=0", &f])
            .output()
            .unwrap();
        assert!(!String::from_utf8_lossy(&v.stdout).trim().is_empty(), "video track kept");
    }

    #[test]
    #[ignore]
    fn live_tiktok() {
        let (f, n) = run(base("https://www.tiktok.com/@scout2015/video/6718335390845095173"));
        println!("FILE {f} progress-lines={n}");
        assert!(f.ends_with(".mp4"));
    }

    #[test]
    #[ignore]
    fn live_facebook() {
        let (f, n) = run(base("https://www.facebook.com/watch/?v=10153231379946729"));
        println!("FILE {f} progress-lines={n}");
    }
}
