import { invoke } from "@tauri-apps/api/core";

export interface Settings {
  downloadDir: string;
  concurrency: number;
  language: "auto" | "ar" | "en";
  theme: "system" | "light" | "dark";
  autoPaste: boolean;
  acceptedNotice: boolean;
  compatibleFormats: boolean;
}

export interface EngineStatus {
  ready: boolean;
  ytdlp: string | null;
  ffmpeg: string | null;
  deno: string | null;
  lastCheck: number;
}

export interface SetupProgress {
  tool: "ytdlp" | "ffmpeg" | "deno";
  downloaded: number;
  total: number | null;
}

export interface AppError {
  code: string;
  detail: string;
}

export interface SubtitleTrack {
  code: string;
  name: string | null;
  auto: boolean;
}

export interface VideoInfo {
  url: string;
  platform: string;
  id: string;
  title: string;
  uploader: string | null;
  thumbnail: string | null;
  duration: number | null;
  qualities: number[];
  compatibleQualities: number[];
  hasVideo: boolean;
  subtitles: SubtitleTrack[];
}

export type Mode = "video" | "audio";

export interface JobRequest {
  url: string;
  platform: string;
  title: string;
  thumbnail: string | null;
  duration: number | null;
  mode: Mode;
  quality: number | null;
  clip: { start: number; end: number } | null;
  subtitles: { code: string; auto: boolean }[];
  compatible: boolean;
}

export type Status = "queued" | "running" | "paused" | "done" | "failed" | "canceled";

export interface Job {
  id: number;
  request: JobRequest;
  status: Status;
  stage: string;
  progress: number | null;
  downloaded: number | null;
  total: number | null;
  speed: number | null;
  eta: number | null;
  filepath: string | null;
  error: AppError | null;
  createdAt: number;
}

export interface HistoryEntry {
  id: number;
  title: string;
  url: string;
  platform: string;
  filepath: string;
  mode: Mode;
  thumbnail: string | null;
  finishedAt: number;
}

export interface Bootstrap {
  settings: Settings;
  engine: EngineStatus;
  version: string;
  os: string;
  defaultDownloadDir: string;
  donateAvailable: boolean;
  jobs: Job[];
}

export function toAppError(e: unknown): AppError {
  if (e && typeof e === "object" && "code" in e) return e as AppError;
  return { code: "unknown", detail: String(e) };
}

export const api = {
  bootstrap: () => invoke<Bootstrap>("bootstrap"),
  setupEngine: () => invoke<EngineStatus>("setup_engine"),
  updateEngine: () => invoke<EngineStatus>("update_engine"),
  fetchInfo: (url: string) => invoke<VideoInfo>("fetch_info", { url }),
  classifyUrl: (text: string) => invoke<string | null>("classify_url", { text }),
  addDownload: (request: JobRequest) => invoke<Job>("add_download", { request }),
  listJobs: () => invoke<Job[]>("list_jobs"),
  pause: (id: number) => invoke<void>("pause_download", { id }),
  resume: (id: number) => invoke<void>("resume_download", { id }),
  cancel: (id: number) => invoke<void>("cancel_download", { id }),
  remove: (id: number) => invoke<void>("remove_download", { id }),
  clearFinished: () => invoke<void>("clear_finished"),
  history: () => invoke<HistoryEntry[]>("get_history"),
  removeHistory: (id: number, filepath: string) => invoke<void>("remove_history", { id, filepath }),
  clearHistory: () => invoke<void>("clear_history"),
  filesExist: (paths: string[]) => invoke<boolean[]>("files_exist", { paths }),
  openFile: (path: string) => invoke<void>("open_file", { path }),
  revealFile: (path: string) => invoke<void>("reveal_file", { path }),
  openDownloadFolder: () => invoke<void>("open_download_folder"),
  saveSettings: (settings: Settings) => invoke<Settings>("save_settings", { settings }),
  checkAppUpdate: () => invoke<{ latest: string; newer: boolean } | null>("check_app_update"),
  openLink: (kind: "donate" | "release" | "repo") => invoke<void>("open_link", { kind }),
};
