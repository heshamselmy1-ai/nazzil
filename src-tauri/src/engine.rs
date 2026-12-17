//! The download engine: yt-dlp (downloader), ffmpeg (merging, cutting, MP3) and
//! deno (needed by yt-dlp for YouTube). They are downloaded on first launch from
//! their official release pages, verified against published SHA-256 checksums,
//! and yt-dlp/deno are kept up to date automatically.

use crate::config::USER_AGENT;
use crate::errors::{AppError, AppResult};
use crate::store::{load, save};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

pub const EXE: &str = if cfg!(windows) { ".exe" } else { "" };
const UPDATE_INTERVAL_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub ytdlp: Option<String>,
    pub ffmpeg: Option<String>,
    pub deno: Option<String>,
    pub staged_ytdlp: Option<String>,
    pub staged_deno: Option<String>,
    /// Unix seconds of the last update check.
    pub last_check: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    pub ready: bool,
    pub ytdlp: Option<String>,
    pub ffmpeg: Option<String>,
    pub deno: Option<String>,
    pub last_check: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupProgress {
    pub tool: &'static str,
    pub downloaded: u64,
    pub total: Option<u64>,
}

pub type ProgressFn = dyn Fn(SetupProgress) + Send + Sync;

pub struct Engine {
    pub dir: PathBuf,
    manifest: Mutex<Manifest>,
    /// Serializes installs and updates.
    op_lock: tokio::sync::Mutex<()>,
    client: reqwest::Client,
    no_redirect: reqwest::Client,
}

fn net_err(e: reqwest::Error) -> AppError {
    AppError::new("network", e.to_string())
}

fn io_err(e: std::io::Error) -> AppError {
    let code = match e.kind() {
        std::io::ErrorKind::PermissionDenied => "write_denied",
        _ if e.raw_os_error() == Some(28) || e.raw_os_error() == Some(112) => "disk_full",
        _ => "io",
    };
    AppError::new(code, e.to_string())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn ytdlp_asset() -> &'static str {
    if cfg!(target_os = "macos") {
        "yt-dlp_macos"
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        "yt-dlp_arm64.exe"
    } else if cfg!(windows) {
        "yt-dlp.exe"
    } else {
        "yt-dlp_linux"
    }
}

fn deno_asset() -> String {
    let triple = if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "aarch64-apple-darwin"
        } else {
            "x86_64-apple-darwin"
        }
    } else if cfg!(windows) {
        // Deno ships x64 Windows builds only; they run on ARM Windows through emulation.
        "x86_64-pc-windows-msvc"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    };
    format!("deno-{triple}.zip")
}

/// Finds a SHA-256 hex digest in a checksum file. When `filename` is given, only the
/// line that names exactly that file is considered.
pub fn find_sha256(text: &str, filename: Option<&str>) -> Option<String> {
    for line in text.lines() {
        let tokens: Vec<&str> = line
            .split(|c: char| c.is_whitespace())
            .map(|t| t.trim_start_matches('*'))
            .filter(|t| !t.is_empty())
            .collect();
        if let Some(f) = filename {
            if !tokens.iter().any(|t| *t == f || t.ends_with(&format!("/{f}"))) {
                continue;
            }
        }
        if let Some(h) = tokens.iter().find(|t| t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit())) {
            return Some(h.to_ascii_lowercase());
        }
    }
    None
}

#[cfg(unix)]
fn make_executable(p: &Path) -> AppResult<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).map_err(io_err)
}
#[cfg(not(unix))]
fn make_executable(_p: &Path) -> AppResult<()> {
    Ok(())
}

/// "yt-dlp.exe" + "new" -> "yt-dlp.new.exe" (Windows only runs files ending in .exe).
fn variant(p: &Path, tag: &str) -> PathBuf {
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let name = match p.extension().and_then(|e| e.to_str()) {
        Some(ext) => format!("{stem}.{tag}.{ext}"),
        None => format!("{stem}.{tag}"),
    };
    p.with_file_name(name)
}

impl Engine {
    pub fn new(dir: PathBuf) -> Self {
        let manifest = load(&dir.join("manifest.json"));
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .build()
            .expect("http client");
        let no_redirect = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("http client");
        Self { dir, manifest: Mutex::new(manifest), op_lock: tokio::sync::Mutex::new(()), client, no_redirect }
    }

    pub fn ytdlp(&self) -> PathBuf {
        self.dir.join(format!("yt-dlp{EXE}"))
    }
    pub fn ffmpeg_dir(&self) -> PathBuf {
        self.dir.join("ffmpeg")
    }
    pub fn ffmpeg(&self) -> PathBuf {
        self.ffmpeg_dir().join(format!("ffmpeg{EXE}"))
    }
    pub fn ffprobe(&self) -> PathBuf {
        self.ffmpeg_dir().join(format!("ffprobe{EXE}"))
    }
    pub fn deno(&self) -> PathBuf {
        self.dir.join(format!("deno{EXE}"))
    }
    fn ffmpeg_ok(&self) -> bool {
        let d = self.ffmpeg_dir();
        d.join(format!("ffmpeg{EXE}")).is_file() && d.join(format!("ffprobe{EXE}")).is_file()
    }
    fn manifest_path(&self) -> PathBuf {
        self.dir.join("manifest.json")
    }

    /// Certificate authorities for ffmpeg's own HTTPS connections (used when cutting a
    /// part of a video). macOS ships a bundle; on Windows we download Mozilla's bundle.
    pub fn ca_file(&self) -> Option<PathBuf> {
        let system = Path::new("/etc/ssl/cert.pem");
        if cfg!(target_os = "macos") && system.is_file() {
            return Some(system.to_path_buf());
        }
        let own = self.dir.join("cacert.pem");
        own.is_file().then_some(own)
    }

    fn needs_ca_download(&self) -> bool {
        self.ca_file().is_none()
    }

    /// Environment every engine process needs.
    pub fn apply_env(&self, cmd: &mut tokio::process::Command) {
        if let Some(ca) = self.ca_file() {
            cmd.env("SSL_CERT_FILE", ca);
        }
    }

    pub fn is_ready(&self) -> bool {
        self.ytdlp().is_file() && self.deno().is_file() && self.ffmpeg_ok() && !self.needs_ca_download()
    }

    pub fn status(&self) -> EngineStatus {
        let m = self.manifest.lock().unwrap().clone();
        EngineStatus { ready: self.is_ready(), ytdlp: m.ytdlp, ffmpeg: m.ffmpeg, deno: m.deno, last_check: m.last_check }
    }

    fn update_manifest(&self, f: impl FnOnce(&mut Manifest)) {
        let mut m = self.manifest.lock().unwrap();
        f(&mut m);
        if let Err(e) = save(&self.manifest_path(), &*m) {
            eprintln!("could not save engine manifest: {e}");
        }
    }

    pub fn update_due(&self) -> bool {
        unix_now().saturating_sub(self.manifest.lock().unwrap().last_check) >= UPDATE_INTERVAL_SECS
    }

    /// Installs whatever is missing. Safe to call on every launch.
    pub async fn ensure(&self, progress: &ProgressFn) -> AppResult<EngineStatus> {
        let _guard = self.op_lock.lock().await;
        tokio::fs::create_dir_all(&self.dir).await.map_err(io_err)?;
        if !self.ytdlp().is_file() {
            let v = self.install_ytdlp(&self.ytdlp(), progress).await?;
            self.update_manifest(|m| {
                m.ytdlp = Some(v);
                m.staged_ytdlp = None;
                m.last_check = unix_now();
            });
        }
        if !self.ffmpeg_ok() {
            let v = self.install_ffmpeg(progress).await?;
            self.update_manifest(|m| m.ffmpeg = Some(v));
        }
        if !self.deno().is_file() {
            let v = self.install_deno(&self.deno(), progress).await?;
            self.update_manifest(|m| {
                m.deno = Some(v);
                m.staged_deno = None;
            });
        }
        if self.needs_ca_download() {
            let sha = find_sha256(&self.get_text("https://curl.se/ca/cacert.pem.sha256").await?, Some("cacert.pem"))
                .ok_or_else(|| AppError::new("checksum", "no checksum for cacert.pem"))?;
            let tmp = self.dir.join("cacert.pem.download");
            self.download("https://curl.se/ca/cacert.pem", &tmp, &sha, "ffmpeg", progress).await?;
            std::fs::rename(&tmp, self.dir.join("cacert.pem")).map_err(io_err)?;
        }
        Ok(self.status())
    }

    /// Downloads newer yt-dlp/deno versions next to the current ones (".new").
    /// They replace the current ones through [`Engine::apply_staged`] when nothing is running.
    pub async fn check_updates(&self, progress: &ProgressFn) -> AppResult<()> {
        let _guard = self.op_lock.lock().await;
        let (cur_y, staged_y, cur_d, staged_d) = {
            let m = self.manifest.lock().unwrap();
            (m.ytdlp.clone(), m.staged_ytdlp.clone(), m.deno.clone(), m.staged_deno.clone())
        };

        let latest_y = self.latest_tag("yt-dlp/yt-dlp").await?;
        if Some(&latest_y) != cur_y.as_ref() && Some(&latest_y) != staged_y.as_ref() {
            let staged = variant(&self.ytdlp(), "new");
            let v = self.install_ytdlp(&staged, progress).await?;
            self.update_manifest(|m| m.staged_ytdlp = Some(v));
        }

        let latest_d = self.latest_tag("denoland/deno").await?;
        if Some(&latest_d) != cur_d.as_ref() && Some(&latest_d) != staged_d.as_ref() {
            let staged = variant(&self.deno(), "new");
            let v = self.install_deno(&staged, progress).await?;
            self.update_manifest(|m| m.staged_deno = Some(v));
        }

        self.update_manifest(|m| m.last_check = unix_now());
        Ok(())
    }

    pub fn has_staged(&self) -> bool {
        let m = self.manifest.lock().unwrap();
        m.staged_ytdlp.is_some() || m.staged_deno.is_some()
    }

    /// Moves staged updates into place. Call only while no engine process runs.
    /// A file that is still in use (Windows) is simply left for the next attempt.
    pub fn apply_staged(&self) {
        let (sy, sd) = {
            let m = self.manifest.lock().unwrap();
            (m.staged_ytdlp.clone(), m.staged_deno.clone())
        };
        if let Some(v) = sy {
            let staged = variant(&self.ytdlp(), "new");
            if !staged.is_file() {
                self.update_manifest(|m| m.staged_ytdlp = None);
            } else if std::fs::rename(&staged, self.ytdlp()).is_ok() {
                self.update_manifest(|m| {
                    m.ytdlp = Some(v);
                    m.staged_ytdlp = None;
                });
            }
        }
        if let Some(v) = sd {
            let staged = variant(&self.deno(), "new");
            if !staged.is_file() {
                self.update_manifest(|m| m.staged_deno = None);
            } else if std::fs::rename(&staged, self.deno()).is_ok() {
                self.update_manifest(|m| {
                    m.deno = Some(v);
                    m.staged_deno = None;
                });
            }
        }
    }

    // ---------- installers ----------

    async fn install_ytdlp(&self, target: &Path, progress: &ProgressFn) -> AppResult<String> {
        let tag = self.latest_tag("yt-dlp/yt-dlp").await?;
        let base = format!("https://github.com/yt-dlp/yt-dlp/releases/download/{tag}");
        let asset = ytdlp_asset();
        let sums = self.get_text(&format!("{base}/SHA2-256SUMS")).await?;
        let sha = find_sha256(&sums, Some(asset))
            .ok_or_else(|| AppError::new("checksum", format!("no checksum for {asset}")))?;
        let tmp = variant(target, "download");
        self.download(&format!("{base}/{asset}"), &tmp, &sha, "ytdlp", progress).await?;
        make_executable(&tmp)?;
        self.verify_ytdlp(&tmp).await?;
        std::fs::rename(&tmp, target).map_err(io_err)?;
        Ok(tag)
    }

    async fn verify_ytdlp(&self, path: &Path) -> AppResult<()> {
        let mut cmd = crate::proc::command(path);
        cmd.arg("--version");
        let out = tokio::time::timeout(Duration::from_secs(120), cmd.output())
            .await
            .map_err(|_| AppError::new("engine_broken", "yt-dlp --version timed out"))?
            .map_err(|e| AppError::new("engine_broken", e.to_string()))?;
        if !out.status.success() {
            let _ = std::fs::remove_file(path);
            return Err(AppError::new("engine_broken", String::from_utf8_lossy(&out.stderr).to_string()));
        }
        Ok(())
    }

    async fn install_deno(&self, target: &Path, progress: &ProgressFn) -> AppResult<String> {
        let tag = self.latest_tag("denoland/deno").await?;
        let asset = deno_asset();
        let url = format!("https://github.com/denoland/deno/releases/download/{tag}/{asset}");
        let sha = find_sha256(&self.get_text(&format!("{url}.sha256sum")).await?, None)
            .ok_or_else(|| AppError::new("checksum", "no checksum for deno"))?;
        let zip_path = self.dir.join("deno.zip.download");
        self.download(&url, &zip_path, &sha, "deno", progress).await?;
        let tmp = variant(target, "download");
        let name = format!("deno{EXE}");
        let (zp, tp) = (zip_path.clone(), tmp.clone());
        let res = tokio::task::spawn_blocking(move || extract_one(&zp, &name, &tp))
            .await
            .map_err(|e| AppError::new("io", e.to_string()))?;
        let _ = std::fs::remove_file(&zip_path);
        res?;
        make_executable(&tmp)?;
        std::fs::rename(&tmp, target).map_err(io_err)?;
        Ok(tag)
    }

    async fn install_ffmpeg(&self, progress: &ProgressFn) -> AppResult<String> {
        let staging = self.dir.join("ffmpeg.download");
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging).map_err(io_err)?;

        let version = if cfg!(target_os = "macos") {
            let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };
            let mut version = String::new();
            for bin in ["ffmpeg", "ffprobe"] {
                let start = format!("https://ffmpeg.martin-riedl.de/redirect/latest/macos/{arch}/release/{bin}.zip");
                let url = self.redirect_target(&start).await?;
                let sha = find_sha256(&self.get_text(&format!("{url}.sha256")).await?, None)
                    .ok_or_else(|| AppError::new("checksum", format!("no checksum for {bin}")))?;
                let zip_path = self.dir.join(format!("{bin}.zip.download"));
                self.download(&url, &zip_path, &sha, "ffmpeg", progress).await?;
                let (zp, out) = (zip_path.clone(), staging.join(bin));
                let name = bin.to_string();
                let res = tokio::task::spawn_blocking(move || extract_one(&zp, &name, &out))
                    .await
                    .map_err(|e| AppError::new("io", e.to_string()))?;
                let _ = std::fs::remove_file(&zip_path);
                res?;
                make_executable(&staging.join(bin))?;
                // e.g. .../download/macos/arm64/1795207104_9.1/ffmpeg.zip -> "9.1"
                if version.is_empty() {
                    version = url.rsplit('/').nth(1).and_then(|s| s.split('_').nth(1)).unwrap_or("unknown").to_string();
                }
            }
            version
        } else if cfg!(windows) {
            let asset = if cfg!(target_arch = "aarch64") {
                "ffmpeg-master-latest-winarm64-gpl-shared.zip"
            } else {
                "ffmpeg-master-latest-win64-gpl-shared.zip"
            };
            let base = "https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest";
            let sha = find_sha256(&self.get_text(&format!("{base}/checksums.sha256")).await?, Some(asset))
                .ok_or_else(|| AppError::new("checksum", format!("no checksum for {asset}")))?;
            let zip_path = self.dir.join("ffmpeg.zip.download");
            self.download(&format!("{base}/{asset}"), &zip_path, &sha, "ffmpeg", progress).await?;
            let (zp, out) = (zip_path.clone(), staging.clone());
            let res = tokio::task::spawn_blocking(move || extract_windows_ffmpeg(&zp, &out))
                .await
                .map_err(|e| AppError::new("io", e.to_string()))?;
            let _ = std::fs::remove_file(&zip_path);
            res?;
            format!("build {}", &sha[..10])
        } else {
            return Err(AppError::new("unsupported_os", "ffmpeg auto-install is only available on macOS and Windows"));
        };

        let target = self.ffmpeg_dir();
        let _ = std::fs::remove_dir_all(&target);
        std::fs::rename(&staging, &target).map_err(io_err)?;
        Ok(version)
    }

    // ---------- network helpers ----------

    async fn redirect_target(&self, url: &str) -> AppResult<String> {
        let resp = self.no_redirect.get(url).send().await.map_err(net_err)?;
        if !resp.status().is_redirection() {
            return Err(AppError::new("network", format!("{url}: expected a redirect, got {}", resp.status())));
        }
        let loc = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| AppError::new("network", format!("{url}: redirect without location")))?;
        let base = url::Url::parse(url).map_err(|e| AppError::new("network", e.to_string()))?;
        Ok(base.join(loc).map_err(|e| AppError::new("network", e.to_string()))?.to_string())
    }

    /// Latest release tag of a GitHub repository, read from the /releases/latest redirect
    /// (this avoids the GitHub API's rate limit).
    pub async fn latest_tag(&self, repo: &str) -> AppResult<String> {
        let target = self.redirect_target(&format!("https://github.com/{repo}/releases/latest")).await?;
        target
            .split("/releases/tag/")
            .nth(1)
            .map(|t| t.trim_end_matches('/').to_string())
            .filter(|t| !t.is_empty() && !t.contains('/'))
            .ok_or_else(|| AppError::new("network", format!("could not read latest release of {repo}")))
    }

    async fn get_text(&self, url: &str) -> AppResult<String> {
        self.client
            .get(url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(net_err)?
            .text()
            .await
            .map_err(net_err)
    }

    async fn download(&self, url: &str, dest: &Path, sha256: &str, tool: &'static str, progress: &ProgressFn) -> AppResult<()> {
        let resp = self.client.get(url).send().await.and_then(|r| r.error_for_status()).map_err(net_err)?;
        let total = resp.content_length();
        let mut file = tokio::fs::File::create(dest).await.map_err(io_err)?;
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let mut last = Instant::now() - Duration::from_secs(1);
        let mut stream = resp.bytes_stream();
        let result: AppResult<()> = async {
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(net_err)?;
                hasher.update(&chunk);
                file.write_all(&chunk).await.map_err(io_err)?;
                downloaded += chunk.len() as u64;
                if last.elapsed() >= Duration::from_millis(150) {
                    last = Instant::now();
                    progress(SetupProgress { tool, downloaded, total });
                }
            }
            file.flush().await.map_err(io_err)?;
            Ok(())
        }
        .await;
        drop(file);
        if let Err(e) = result {
            let _ = std::fs::remove_file(dest);
            return Err(e);
        }
        progress(SetupProgress { tool, downloaded, total });
        let got = hex::encode(hasher.finalize());
        if !got.eq_ignore_ascii_case(sha256) {
            let _ = std::fs::remove_file(dest);
            return Err(AppError::new("checksum", format!("{url}: expected {sha256}, got {got}")));
        }
        Ok(())
    }
}

fn zip_err(e: zip::result::ZipError) -> AppError {
    AppError::new("io", format!("zip: {e}"))
}

/// Extracts the single file called `name` (at any depth) from a zip archive.
fn extract_one(zip_path: &Path, name: &str, out: &Path) -> AppResult<()> {
    let file = std::fs::File::open(zip_path).map_err(io_err)?;
    let mut archive = zip::ZipArchive::new(file).map_err(zip_err)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(zip_err)?;
        if entry.is_dir() {
            continue;
        }
        let entry_name = entry.name().rsplit('/').next().unwrap_or("").to_string();
        if entry_name == name {
            write_entry(&mut entry, out)?;
            return Ok(());
        }
    }
    Err(AppError::new("io", format!("{name} not found in archive")))
}

/// Copies ffmpeg.exe, ffprobe.exe and the DLLs they need out of a BtbN/yt-dlp FFmpeg build.
fn extract_windows_ffmpeg(zip_path: &Path, out_dir: &Path) -> AppResult<()> {
    let file = std::fs::File::open(zip_path).map_err(io_err)?;
    let mut archive = zip::ZipArchive::new(file).map_err(zip_err)?;
    let mut found = 0;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(zip_err)?;
        if entry.is_dir() || !entry.name().contains("/bin/") {
            continue;
        }
        let file_name = entry.name().rsplit('/').next().unwrap_or("").to_string();
        let lower = file_name.to_ascii_lowercase();
        let wanted = lower == "ffmpeg.exe" || lower == "ffprobe.exe" || lower.ends_with(".dll");
        // Reject anything that could escape the folder.
        if !wanted || file_name.contains("..") || file_name.contains('\\') {
            continue;
        }
        write_entry(&mut entry, &out_dir.join(&file_name))?;
        if lower.ends_with(".exe") {
            found += 1;
        }
    }
    if found < 2 {
        return Err(AppError::new("io", "ffmpeg.exe/ffprobe.exe not found in archive"));
    }
    Ok(())
}

fn write_entry(entry: &mut impl Read, out: &Path) -> AppResult<()> {
    let mut f = std::fs::File::create(out).map_err(io_err)?;
    std::io::copy(entry, &mut f).map_err(io_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::find_sha256;

    #[test]
    fn finds_checksums() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let sums = format!("{a}  yt-dlp\n{b}  yt-dlp_macos\n");
        assert_eq!(find_sha256(&sums, Some("yt-dlp_macos")), Some(b.clone()));
        assert_eq!(find_sha256(&sums, Some("yt-dlp")), Some(a.clone()));
        assert_eq!(find_sha256(&sums, Some("yt-dlp.exe")), None);
        assert_eq!(find_sha256(&format!("{b}  *deno.zip"), None), Some(b.clone()));
        let ps = format!("Algorithm Hash Path\n--------- ---- ----\nSHA256 {} C:\\x\\deno.zip", b.to_uppercase());
        assert_eq!(find_sha256(&ps, None), Some(b));
    }
}
