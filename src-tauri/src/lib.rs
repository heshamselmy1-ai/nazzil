mod config;
mod downloads;
mod engine;
mod errors;
mod info;
mod proc;
mod store;
mod urls;

use downloads::{Job, JobRequest, Queue};
use engine::{Engine, EngineStatus, SetupProgress};
use errors::{AppError, AppResult};
use info::VideoInfo;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use store::{HistoryEntry, Settings, HISTORY_LIMIT};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

pub struct AppState {
    pub data_dir: PathBuf,
    pub settings: Mutex<Settings>,
    pub history: Mutex<Vec<HistoryEntry>>,
    pub queue: Mutex<Queue>,
    pub engine: Engine,
    info_running: AtomicUsize,
    default_download_dir: PathBuf,
}

impl AppState {
    fn settings_path(&self) -> PathBuf {
        self.data_dir.join("settings.json")
    }
    fn history_path(&self) -> PathBuf {
        self.data_dir.join("history.json")
    }
    pub fn cache_dir(&self) -> PathBuf {
        self.data_dir.join("cache")
    }
    pub fn info_requests(&self) -> usize {
        self.info_running.load(Ordering::SeqCst)
    }
    pub fn download_dir(&self) -> AppResult<PathBuf> {
        let custom = self.settings.lock().unwrap().download_dir.clone();
        let dir = if custom.is_empty() { self.default_download_dir.clone() } else { PathBuf::from(custom) };
        std::fs::create_dir_all(&dir).map_err(|e| AppError::new("write_denied", format!("{}: {e}", dir.display())))?;
        Ok(dir)
    }
    pub fn add_history(&self, entry: HistoryEntry) {
        let mut h = self.history.lock().unwrap();
        h.retain(|e| e.filepath != entry.filepath);
        h.insert(0, entry);
        h.truncate(HISTORY_LIMIT);
        if let Err(e) = store::save(&self.history_path(), &*h) {
            eprintln!("could not save history: {e}");
        }
    }
    /// Only files Nazzil itself downloaded may be opened from the interface.
    fn is_known_file(&self, path: &str) -> bool {
        self.history.lock().unwrap().iter().any(|e| e.filepath == path)
            || self.queue.lock().unwrap().jobs.iter().any(|j| j.filepath.as_deref() == Some(path))
    }
}

struct InfoGuard<'a>(&'a AtomicUsize);
impl Drop for InfoGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

// ---------- commands ----------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Bootstrap {
    settings: Settings,
    engine: EngineStatus,
    version: String,
    os: &'static str,
    default_download_dir: String,
    donate_available: bool,
    jobs: Vec<Job>,
}

#[tauri::command]
fn bootstrap(app: AppHandle, state: State<AppState>) -> Bootstrap {
    Bootstrap {
        settings: state.settings.lock().unwrap().clone(),
        engine: state.engine.status(),
        version: app.package_info().version.to_string(),
        os: std::env::consts::OS,
        default_download_dir: state.default_download_dir.display().to_string(),
        donate_available: !config::DONATE_URL.is_empty(),
        jobs: state.queue.lock().unwrap().jobs.clone(),
    }
}

#[tauri::command]
async fn setup_engine(app: AppHandle, state: State<'_, AppState>) -> AppResult<EngineStatus> {
    let emitter = app.clone();
    let progress = move |p: SetupProgress| {
        let _ = emitter.emit("engine-progress", p);
    };
    let status = state.engine.ensure(&progress).await?;
    downloads::pump(&app);
    if state.engine.update_due() {
        let app2 = app.clone();
        tauri::async_runtime::spawn(async move {
            let st = app2.state::<AppState>();
            if let Err(e) = st.engine.check_updates(&|_| {}).await {
                eprintln!("engine update check failed: {e}");
            }
            let idle = st.queue.lock().unwrap().running() == 0 && st.info_requests() == 0;
            if idle {
                st.engine.apply_staged();
            }
            let _ = app2.emit("engine-status", st.engine.status());
        });
    }
    Ok(status)
}

#[tauri::command]
async fn update_engine(app: AppHandle, state: State<'_, AppState>) -> AppResult<EngineStatus> {
    if state.queue.lock().unwrap().running() > 0 {
        return Err(AppError::new("busy", "downloads are running"));
    }
    let emitter = app.clone();
    let progress = move |p: SetupProgress| {
        let _ = emitter.emit("engine-progress", p);
    };
    state.engine.check_updates(&progress).await?;
    if state.queue.lock().unwrap().running() == 0 && state.info_requests() == 0 {
        state.engine.apply_staged();
    }
    let status = state.engine.status();
    let _ = app.emit("engine-status", &status);
    Ok(status)
}

#[tauri::command]
async fn fetch_info(state: State<'_, AppState>, url: String) -> AppResult<VideoInfo> {
    let (url, platform) = urls::classify(&url).ok_or_else(|| AppError::new("unsupported_url", url.clone()))?;
    if !state.engine.is_ready() {
        return Err(AppError::new("engine_missing", "engine not installed"));
    }
    state.info_running.fetch_add(1, Ordering::SeqCst);
    let _guard = InfoGuard(&state.info_running);
    info::fetch(&state.engine, &state.cache_dir(), &url, platform).await
}

#[tauri::command]
fn classify_url(text: String) -> Option<String> {
    urls::classify(&text).map(|(u, _)| u)
}

#[tauri::command]
fn add_download(app: AppHandle, request: JobRequest) -> AppResult<Job> {
    downloads::add(&app, request)
}

#[tauri::command]
fn list_jobs(state: State<AppState>) -> Vec<Job> {
    state.queue.lock().unwrap().jobs.clone()
}

#[tauri::command]
fn pause_download(app: AppHandle, id: u64) -> AppResult<()> {
    downloads::pause(&app, id)
}

#[tauri::command]
fn resume_download(app: AppHandle, id: u64) -> AppResult<()> {
    downloads::resume(&app, id)
}

#[tauri::command]
fn cancel_download(app: AppHandle, id: u64) -> AppResult<()> {
    downloads::cancel(&app, id)
}

#[tauri::command]
fn remove_download(app: AppHandle, id: u64) -> AppResult<()> {
    downloads::remove(&app, id)
}

#[tauri::command]
fn clear_finished(app: AppHandle) {
    downloads::clear_finished(&app)
}

#[tauri::command]
fn get_history(state: State<AppState>) -> Vec<HistoryEntry> {
    state.history.lock().unwrap().clone()
}

#[tauri::command]
fn remove_history(state: State<AppState>, id: u64, filepath: String) -> AppResult<()> {
    let mut h = state.history.lock().unwrap();
    h.retain(|e| !(e.id == id && e.filepath == filepath));
    store::save(&state.history_path(), &*h).map_err(|e| AppError::new("io", e.to_string()))
}

#[tauri::command]
fn clear_history(state: State<AppState>) -> AppResult<()> {
    let mut h = state.history.lock().unwrap();
    h.clear();
    store::save(&state.history_path(), &*h).map_err(|e| AppError::new("io", e.to_string()))
}

#[tauri::command]
fn files_exist(paths: Vec<String>) -> Vec<bool> {
    paths.iter().map(|p| Path::new(p).is_file()).collect()
}

#[tauri::command]
fn open_file(app: AppHandle, state: State<AppState>, path: String) -> AppResult<()> {
    if !state.is_known_file(&path) || !Path::new(&path).is_file() {
        return Err(AppError::new("file_missing", path));
    }
    app.opener().open_path(&path, None::<&str>).map_err(|e| AppError::new("io", e.to_string()))
}

#[tauri::command]
fn reveal_file(app: AppHandle, state: State<AppState>, path: String) -> AppResult<()> {
    if !state.is_known_file(&path) || !Path::new(&path).is_file() {
        return Err(AppError::new("file_missing", path));
    }
    app.opener().reveal_item_in_dir(&path).map_err(|e| AppError::new("io", e.to_string()))
}

#[tauri::command]
fn open_download_folder(app: AppHandle, state: State<AppState>) -> AppResult<()> {
    let dir = state.download_dir()?;
    app.opener()
        .open_path(dir.display().to_string(), None::<&str>)
        .map_err(|e| AppError::new("io", e.to_string()))
}

#[tauri::command]
fn save_settings(app: AppHandle, state: State<AppState>, settings: Settings) -> AppResult<Settings> {
    let new = settings.sanitized();
    if !new.download_dir.is_empty() {
        let p = Path::new(&new.download_dir);
        if !p.is_absolute() || !p.is_dir() {
            return Err(AppError::new("bad_folder", new.download_dir.clone()));
        }
    }
    {
        let mut s = state.settings.lock().unwrap();
        *s = new.clone();
        store::save(&state.settings_path(), &*s).map_err(|e| AppError::new("io", e.to_string()))?;
    }
    downloads::pump(&app); // concurrency may have increased
    Ok(new)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppUpdate {
    latest: String,
    newer: bool,
}

fn parse_version(v: &str) -> Vec<u64> {
    v.trim().trim_start_matches(['v', 'V']).split(['.', '-']).take(3).map(|p| p.parse().unwrap_or(0)).collect()
}

#[tauri::command]
async fn check_app_update(app: AppHandle, state: State<'_, AppState>) -> AppResult<Option<AppUpdate>> {
    if !config::repo_configured() {
        return Ok(None);
    }
    let latest = state.engine.latest_tag(config::GITHUB_REPO).await?;
    let current = app.package_info().version.to_string();
    Ok(Some(AppUpdate { newer: parse_version(&latest) > parse_version(&current), latest }))
}

#[tauri::command]
fn open_link(app: AppHandle, kind: String) -> AppResult<()> {
    let url = match kind.as_str() {
        "donate" if !config::DONATE_URL.is_empty() => config::DONATE_URL.to_string(),
        "release" if config::repo_configured() => format!("https://github.com/{}/releases/latest", config::GITHUB_REPO),
        "repo" if config::repo_configured() => format!("https://github.com/{}", config::GITHUB_REPO),
        _ => return Err(AppError::new("not_found", kind)),
    };
    app.opener().open_url(url, None::<&str>).map_err(|e| AppError::new("io", e.to_string()))
}

// ---------- startup ----------

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            // Leftovers of downloads that were running when the app last closed.
            let _ = std::fs::remove_dir_all(data_dir.join("tmp"));
            let default_download_dir = app
                .path()
                .download_dir()
                .or_else(|_| app.path().home_dir().map(|h| h.join("Downloads")))?;
            let settings: Settings = store::load::<Settings>(&data_dir.join("settings.json")).sanitized();
            let history: Vec<HistoryEntry> = store::load(&data_dir.join("history.json"));
            let engine = Engine::new(data_dir.join("bin"));
            engine.apply_staged();
            app.manage(AppState {
                data_dir,
                settings: Mutex::new(settings),
                history: Mutex::new(history),
                queue: Mutex::new(Queue::default()),
                engine,
                info_running: AtomicUsize::new(0),
                default_download_dir,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            bootstrap,
            setup_engine,
            update_engine,
            fetch_info,
            classify_url,
            add_download,
            list_jobs,
            pause_download,
            resume_download,
            cancel_download,
            remove_download,
            clear_finished,
            get_history,
            remove_history,
            clear_history,
            files_exist,
            open_file,
            reveal_file,
            open_download_folder,
            save_settings,
            check_app_update,
            open_link,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Nazzil");

    app.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            if let Some(state) = handle.try_state::<AppState>() {
                downloads::shutdown(&state);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::parse_version;

    #[test]
    fn versions() {
        assert!(parse_version("v1.2.0") > parse_version("1.1.9"));
        assert!(parse_version("1.10.0") > parse_version("1.9.0"));
        assert!(parse_version("v1.0.0") == parse_version("1.0.0"));
    }
}
