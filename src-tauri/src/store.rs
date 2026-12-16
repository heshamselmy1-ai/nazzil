//! Settings and download history, saved as JSON in the app's data folder.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const HISTORY_LIMIT: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// Folder downloads are saved to. Empty means the system Downloads folder.
    pub download_dir: String,
    /// How many downloads run at the same time (1-4).
    pub concurrency: u8,
    /// "auto", "ar" or "en".
    pub language: String,
    /// "system", "light" or "dark".
    pub theme: String,
    /// Offer to download a supported link found on the clipboard.
    pub auto_paste: bool,
    /// The user accepted the responsibility notice on first launch.
    pub accepted_notice: bool,
    /// Prefer H.264 video that plays on every device.
    pub compatible_formats: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_dir: String::new(),
            concurrency: 2,
            language: "auto".into(),
            theme: "system".into(),
            auto_paste: true,
            accepted_notice: false,
            compatible_formats: true,
        }
    }
}

impl Settings {
    pub fn sanitized(mut self) -> Self {
        self.concurrency = self.concurrency.clamp(1, 4);
        if !matches!(self.language.as_str(), "auto" | "ar" | "en") {
            self.language = "auto".into();
        }
        if !matches!(self.theme.as_str(), "system" | "light" | "dark") {
            self.theme = "system".into();
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub id: u64,
    pub title: String,
    pub url: String,
    pub platform: String,
    pub filepath: String,
    pub mode: String,
    pub thumbnail: Option<String>,
    /// Unix time in milliseconds.
    pub finished_at: u64,
}

pub fn load<T: DeserializeOwned + Default>(path: &Path) -> T {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            // Keep the damaged file for inspection instead of silently overwriting it.
            eprintln!("could not read {}: {e}", path.display());
            let _ = std::fs::rename(path, path.with_extension("json.broken"));
            T::default()
        }),
        Err(_) => T::default(),
    }
}

/// Writes JSON atomically (temp file + rename) so a crash never leaves a half-written file.
pub fn save<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp: PathBuf = path.with_extension("json.tmp");
    let data = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
