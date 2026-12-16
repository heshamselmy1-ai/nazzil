import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { open as openDialog, ask } from "@tauri-apps/plugin-dialog";
import { readText } from "@tauri-apps/plugin-clipboard-manager";
import {
  api,
  toAppError,
  type AppError,
  type Bootstrap,
  type EngineStatus,
  type HistoryEntry,
  type Job,
  type JobRequest,
  type Mode,
  type SetupProgress,
  type Settings,
  type VideoInfo,
} from "./api";
import { hasKey, resolveLang, setLang, t, type Key } from "./i18n";
import { PLATFORM_LABEL, formatBytes, formatDate, formatTime, h, icon, languageName, parseTime } from "./util";

// ---------------- state ----------------

type Tab = "download" | "history" | "settings";

const S = {
  boot: null as Bootstrap | null,
  settings: null as Settings | null,
  engine: null as EngineStatus | null,
  jobs: new Map<number, Job>(),
  tab: "download" as Tab,
  // download form
  url: "",
  info: null as VideoInfo | null,
  fetching: false,
  fetchToken: 0,
  fetchError: null as AppError | null,
  suggestion: null as string | null,
  dismissed: new Set<string>(),
  // setup
  setupRunning: false,
  setupError: null as AppError | null,
  setupProgress: {} as Record<string, SetupProgress>,
  // misc
  appUpdate: null as string | null,
  engineBusy: false,
  historySearch: "",
};

const root = document.getElementById("app")!;
const jobEls = new Map<number, HTMLElement>();

function errText(e: AppError | null | undefined): string {
  if (!e) return "";
  const key = `err.${e.code}`;
  return hasKey(key) ? t(key) : t("err.unknown");
}

function toast(message: string, kind: "ok" | "error" = "ok") {
  const host = document.getElementById("toasts");
  if (!host) return;
  const el = h("div", { class: `toast toast-${kind}`, role: "status" }, icon(kind === "ok" ? "check" : "alert", 16), h("span", { text: message }));
  host.append(el);
  setTimeout(() => el.classList.add("hide"), 3200);
  setTimeout(() => el.remove(), 3600);
}

function applyTheme() {
  document.documentElement.dataset.theme = S.settings?.theme ?? "system";
}

async function saveSettings(patch: Partial<Settings>) {
  if (!S.settings) return;
  try {
    S.settings = await api.saveSettings({ ...S.settings, ...patch });
  } catch (e) {
    toast(errText(toAppError(e)), "error");
  }
}

// ---------------- shell ----------------

const TABS: { tab: Tab; icon: string; label: Key; sub: Key; tone: string }[] = [
  { tab: "download", icon: "download", label: "tab.download", sub: "page.download.sub", tone: "tone-green" },
  { tab: "history", icon: "history", label: "tab.history", sub: "page.history.sub", tone: "tone-amber" },
  { tab: "settings", icon: "settings", label: "tab.settings", sub: "page.settings.sub", tone: "tone-sky" },
];

function renderShell() {
  root.replaceChildren();
  const nav = h("nav", { class: "nav", "aria-label": "main" });
  for (const item of TABS) {
    const b = h(
      "button",
      { class: `nav-item ${S.tab === item.tab ? "active" : ""}`, "aria-current": S.tab === item.tab ? "page" : null, onclick: () => switchTab(item.tab) },
      h("span", { class: `nav-icon ${item.tone}` }, icon(item.icon, 16)),
      h("span", { class: "nav-label", text: t(item.label) }),
      h("span", { class: "nav-badge", hidden: true }),
    );
    b.dataset.tab = item.tab;
    nav.append(b);
  }

  const sidebar = h(
    "aside",
    { class: "sidebar" },
    h("div", { class: "sidebar-drag", "data-tauri-drag-region": true }),
    h(
      "div",
      { class: "brand" },
      h("img", { src: "/logo.svg", alt: "", class: "brand-logo" }),
      h("div", { class: "brand-text" }, h("span", { class: "brand-name", text: t("app.name") }), h("span", { class: "brand-tag", text: t("app.tagline") })),
    ),
    nav,
    h("div", { class: "sidebar-spacer" }),
    h("div", { class: "stats", id: "stats" }),
  );

  const content = h(
    "section",
    { class: "content" },
    h("div", { class: "content-drag", "data-tauri-drag-region": true }),
    h("header", { class: "page-head", id: "page-head", "data-tauri-drag-region": true }),
    h("div", { id: "banner" }),
    h("main", { id: "view", class: "view" }),
  );

  root.append(h("div", { class: "shell" }, sidebar, content), h("div", { id: "overlay" }), h("div", { id: "toasts", class: "toasts", "aria-live": "polite" }));
  renderBanner();
  renderPageHead();
  renderStats();
  renderView();
  renderOverlay();
}

function switchTab(tab: Tab) {
  S.tab = tab;
  document.querySelectorAll<HTMLButtonElement>(".nav-item").forEach((b) => {
    const active = b.dataset.tab === tab;
    b.classList.toggle("active", active);
    if (active) b.setAttribute("aria-current", "page");
    else b.removeAttribute("aria-current");
  });
  renderPageHead();
  renderView();
}

let historyCount: number | null = null;

function renderPageHead() {
  const el = document.getElementById("page-head");
  if (!el) return;
  const item = TABS.find((x) => x.tab === S.tab)!;
  let metric = "";
  if (S.tab === "download") {
    const speed = [...S.jobs.values()].filter((j) => j.status === "running").reduce((a, j) => a + (j.speed ?? 0), 0);
    metric = speed > 0 ? `${formatBytes(speed)}/s` : "";
  } else if (S.tab === "history" && historyCount) {
    metric = t("h.count", { n: historyCount });
  } else if (S.tab === "settings" && S.boot) {
    metric = `v${S.boot.version}`;
  }
  el.replaceChildren(
    h("div", { class: "page-title-wrap", "data-tauri-drag-region": true }, h("h1", { class: "page-title", text: t(item.label), "data-tauri-drag-region": true }), h("p", { class: "page-sub", text: t(item.sub), "data-tauri-drag-region": true })),
    ...(metric ? [h("bdi", { class: "page-metric", dir: "ltr", text: metric })] : []),
  );
}

function renderStats() {
  const el = document.getElementById("stats");
  if (!el) return;
  const jobs = [...S.jobs.values()];
  const running = jobs.filter((j) => j.status === "running");
  const waiting = jobs.filter((j) => j.status === "queued").length;
  const limit = S.settings?.concurrency ?? 2;
  const speed = running.reduce((a, j) => a + (j.speed ?? 0), 0);
  // Log scale so both slow and fast connections show a meaningful bar (1 MB/s ≈ 60%).
  const speedFrac = speed > 0 ? Math.min(1, Math.log10(1 + speed / 1024) / Math.log10(1 + 25 * 1024)) : 0;
  const ready = !!S.engine?.ready;
  const row = (dot: string, label: string, value: string, frac: number, tone: string) =>
    h(
      "div",
      { class: "stat" },
      h("div", { class: "stat-line" }, h("span", { class: `stat-dot ${dot}` }), h("span", { class: "stat-label", text: label }), h("bdi", { class: "stat-value", dir: "ltr", text: value })),
      h("div", { class: "stat-bar" }, h("div", { class: `stat-fill ${tone}`, style: `width:${Math.round(frac * 100)}%` })),
    );
  el.replaceChildren(
    row("dot-green", t("stats.active"), waiting ? `${running.length} (+${waiting})` : String(running.length), Math.min(1, running.length / limit), "tone-green"),
    row("dot-sky", t("stats.speed"), speed > 0 ? `${formatBytes(speed)}/s` : "—", speedFrac, "tone-sky"),
    row("dot-amber", t("stats.engine"), ready ? t("stats.ready") : t("stats.notReady"), ready ? 1 : 0.3, "tone-amber"),
  );
  // Badge on the Download nav item with the number of active downloads.
  const badge = document.querySelector<HTMLElement>('.nav-item[data-tab="download"] .nav-badge');
  if (badge) {
    const n = running.length + waiting;
    badge.hidden = n === 0;
    badge.textContent = String(n);
  }
}

function renderBanner() {
  const el = document.getElementById("banner");
  if (!el) return;
  el.replaceChildren();
  if (S.appUpdate) {
    el.append(
      h(
        "div",
        { class: "banner" },
        h("span", { text: t("upd.available", { v: S.appUpdate }) }),
        h("button", { class: "btn btn-small", text: t("upd.get"), onclick: () => api.openLink("release").catch(() => {}) }),
      ),
    );
  }
}

function renderView() {
  renderStats();
  const view = document.getElementById("view");
  if (!view) return;
  jobEls.clear();
  view.replaceChildren();
  if (S.tab === "download") view.append(renderDownloadTab());
  else if (S.tab === "history") view.append(renderHistoryTab());
  else view.append(renderSettingsTab());
}

// ---------------- download tab ----------------

function renderDownloadTab(): HTMLElement {
  const wrap = h("div", { class: "stack" });
  wrap.append(h("section", { class: "card", id: "form-card" }, ...renderForm()));
  wrap.append(renderQueue());
  return wrap;
}

function rerenderForm() {
  const card = document.getElementById("form-card");
  if (card) card.replaceChildren(...renderForm());
}

function renderForm(): Node[] {
  const ready = !!S.engine?.ready;
  const input = h("input", {
    class: "url-input",
    type: "url",
    dir: "ltr",
    placeholder: t("dl.placeholder"),
    value: S.url,
    spellcheck: "false",
    autocomplete: "off",
    "aria-label": t("dl.placeholder"),
  }) as HTMLInputElement;
  input.addEventListener("input", () => {
    S.url = input.value;
  });
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") void fetchInfo();
  });
  input.addEventListener("paste", () => {
    setTimeout(async () => {
      S.url = input.value;
      if (await api.classifyUrl(S.url).catch(() => null)) void fetchInfo();
    }, 0);
  });

  const pasteBtn = h("button", { class: "btn btn-ghost", title: t("dl.paste"), onclick: () => pasteFromClipboard() }, icon("paste"), h("span", { text: t("dl.paste") }));
  const fetchBtn = h(
    "button",
    { class: "btn btn-primary", disabled: !ready || S.fetching, onclick: () => fetchInfo() },
    S.fetching ? h("span", { class: "spinner" }) : icon("download"),
    h("span", { text: S.fetching ? t("dl.fetching") : t("dl.fetch") }),
  );

  const nodes: Node[] = [h("div", { class: "url-row" }, input, pasteBtn, fetchBtn)];

  if (S.suggestion && !S.info && !S.fetching) {
    const sug = S.suggestion;
    nodes.push(
      h(
        "div",
        { class: "suggestion" },
        h("span", { class: "muted", text: t("dl.clipFound") }),
        h("bdi", { class: "sug-url", dir: "ltr", text: sug }),
        h("button", {
          class: "btn btn-small btn-primary",
          text: t("dl.clipUse"),
          onclick: () => {
            S.url = sug;
            S.suggestion = null;
            S.dismissed.add(sug);
            void fetchInfo();
          },
        }),
        h("button", {
          class: "btn btn-small btn-ghost",
          text: t("dl.clipDismiss"),
          onclick: () => {
            S.dismissed.add(sug);
            S.suggestion = null;
            rerenderForm();
          },
        }),
      ),
    );
  }

  if (S.fetchError) {
    nodes.push(errorBox(S.fetchError));
  } else if (!S.info) {
    nodes.push(h("p", { class: "hint", text: t("dl.supported") }));
  }

  if (S.info) nodes.push(renderInfo(S.info));
  if (!S.info && !S.fetching) setTimeout(() => input.focus(), 0);
  return nodes;
}

function errorBox(err: AppError): HTMLElement {
  return h(
    "div",
    { class: "error-box", role: "alert" },
    icon("alert", 18),
    h(
      "div",
      { class: "error-body" },
      h("div", { text: errText(err) }),
      err.detail ? h("details", {}, h("summary", { text: t("act.details") }), h("code", { dir: "ltr", text: err.detail })) : null,
    ),
  );
}

async function pasteFromClipboard() {
  try {
    const text = (await readText())?.trim() ?? "";
    if (!text) return;
    S.url = text;
    S.suggestion = null;
    S.dismissed.add(text);
    await fetchInfo();
  } catch {
    /* empty clipboard */
  }
}

async function fetchInfo() {
  const url = S.url.trim();
  if (!url || !S.engine?.ready) return;
  const token = ++S.fetchToken;
  S.fetching = true;
  S.fetchError = null;
  S.info = null;
  rerenderForm();
  try {
    const info = await api.fetchInfo(url);
    if (token !== S.fetchToken) return;
    S.info = info;
  } catch (e) {
    if (token !== S.fetchToken) return;
    S.fetchError = toAppError(e);
  } finally {
    if (token === S.fetchToken) {
      S.fetching = false;
      rerenderForm();
    }
  }
}

function renderInfo(info: VideoInfo): HTMLElement {
  let mode: Mode = info.hasVideo ? "video" : "audio";
  let quality: number | null = null;
  let clipOn = false;
  const subs = new Set<string>();

  const thumb = info.thumbnail
    ? h("img", { class: "thumb-lg", src: info.thumbnail, alt: "", referrerpolicy: "no-referrer", onerror: (e: Event) => ((e.target as HTMLElement).style.visibility = "hidden") })
    : h("div", { class: "thumb-lg thumb-empty" }, icon("film", 32));

  const meta = [PLATFORM_LABEL[info.platform] ?? info.platform, info.uploader, info.duration ? formatTime(info.duration) : null].filter(Boolean).join(" · ");

  // With "compatible format" on, offer only the sizes that play everywhere (H.264).
  const compatible = S.settings?.compatibleFormats ?? true;
  const qualities = compatible ? info.compatibleQualities : info.qualities;

  // --- mode
  const modeBtns = h("div", { class: "segmented", role: "radiogroup" });
  const setMode = (m: Mode) => {
    mode = m;
    modeBtns.querySelectorAll("button").forEach((b) => b.classList.toggle("on", b.dataset.mode === m));
    qualityField.hidden = m !== "video" || qualities.length === 0;
  };
  for (const [m, label, ic] of [
    ["video", "dl.video", "film"],
    ["audio", "dl.audio", "music"],
  ] as const) {
    const b = h("button", { role: "radio", disabled: m === "video" && !info.hasVideo, onclick: () => setMode(m) }, icon(ic, 16), h("span", { text: t(label) }));
    b.dataset.mode = m;
    modeBtns.append(b);
  }

  // --- quality
  const qualitySelect = h("select", { class: "select", onchange: (e: Event) => (quality = Number((e.target as HTMLSelectElement).value) || null) });
  qualitySelect.append(h("option", { value: "", text: t("dl.best") }));
  for (const q of qualities) qualitySelect.append(h("option", { value: String(q), text: q >= 2160 ? `${q}p (4K)` : `${q}p` }));
  const qualityField = h("label", { class: "field" }, h("span", { class: "label", text: t("dl.quality") }), qualitySelect);

  // --- clip
  const fromInput = h("input", { class: "time-input", dir: "ltr", value: "0:00", inputmode: "numeric", "aria-label": t("dl.from") }) as HTMLInputElement;
  const toInput = h("input", { class: "time-input", dir: "ltr", value: info.duration ? formatTime(info.duration) : "", inputmode: "numeric", "aria-label": t("dl.to") }) as HTMLInputElement;
  const clipError = h("div", { class: "field-error", hidden: true, text: t("dl.clipInvalid") });
  const clipFields = h(
    "div",
    { class: "clip-fields", hidden: true },
    h("label", { class: "field-inline" }, h("span", { text: t("dl.from") }), fromInput),
    h("label", { class: "field-inline" }, h("span", { text: t("dl.to") }), toInput),
    h("span", { class: "hint", text: t("dl.timeHint") }),
  );
  const clipToggle = h("input", {
    type: "checkbox",
    onchange: (e: Event) => {
      clipOn = (e.target as HTMLInputElement).checked;
      clipFields.hidden = !clipOn;
      clipError.hidden = true;
    },
  });
  const readClip = (): { start: number; end: number } | null | "invalid" => {
    if (!clipOn) return null;
    const start = parseTime(fromInput.value) ?? 0;
    const end = parseTime(toInput.value) ?? info.duration ?? NaN;
    const max = info.duration ?? Infinity;
    if (!Number.isFinite(start) || !Number.isFinite(end) || start < 0 || end <= start || end - start < 0.5 || start >= max) return "invalid";
    return { start, end: Math.min(end, max) };
  };

  // --- subtitles
  const subsBox = h("div", { class: "chips" });
  if (info.subtitles.length === 0) {
    subsBox.append(h("span", { class: "muted", text: t("dl.subsNone") }));
  } else {
    for (const s of info.subtitles) {
      const id = `sub-${s.code}`;
      const cb = h("input", {
        type: "checkbox",
        id,
        onchange: (e: Event) => ((e.target as HTMLInputElement).checked ? subs.add(s.code) : subs.delete(s.code)),
      });
      subsBox.append(h("label", { class: "chip", for: id }, cb, h("span", { text: languageName(s.code) }), s.auto ? h("small", { text: t("dl.auto") }) : null));
    }
  }

  const addBtn = h(
    "button",
    {
      class: "btn btn-primary btn-large",
      onclick: async () => {
        const clip = readClip();
        if (clip === "invalid") {
          clipError.hidden = false;
          return;
        }
        clipError.hidden = true;
        const request: JobRequest = {
          url: info.url,
          platform: info.platform,
          title: info.title,
          thumbnail: info.thumbnail,
          duration: info.duration,
          mode,
          quality: mode === "video" ? quality : null,
          clip,
          subtitles: info.subtitles.filter((s) => subs.has(s.code)).map((s) => ({ code: s.code, auto: s.auto })),
          compatible,
        };
        try {
          addBtn.setAttribute("disabled", "");
          const job = await api.addDownload(request);
          upsertJob(job);
          toast(t("dl.added"));
          S.info = null;
          S.url = "";
          S.fetchError = null;
          rerenderForm();
        } catch (e) {
          addBtn.removeAttribute("disabled");
          toast(errText(toAppError(e)), "error");
        }
      },
    },
    icon("download"),
    h("span", { text: t("dl.add") }),
  );

  const card = h(
    "div",
    { class: "info" },
    h("div", { class: "info-head" }, thumb, h("div", { class: "info-text" }, h("h2", { class: "info-title", text: info.title }), h("div", { class: "muted", text: meta }))),
    !info.hasVideo ? h("p", { class: "hint", text: t("dl.audioOnlySource") }) : null,
    h(
      "div",
      { class: "options" },
      h("div", { class: "field" }, h("span", { class: "label", text: t("dl.mode") }), modeBtns),
      qualityField,
      h(
        "div",
        { class: "field field-wide" },
        h("label", { class: "check" }, clipToggle, h("span", { text: t("dl.clip") })),
        clipFields,
        clipError,
      ),
      h("div", { class: "field field-wide" }, h("span", { class: "label", text: t("dl.subtitles") }), subsBox),
    ),
    h(
      "div",
      { class: "info-foot" },
      h("button", {
        class: "btn btn-ghost",
        text: t("dl.newLink"),
        onclick: () => {
          S.fetchToken++;
          S.info = null;
          S.url = "";
          S.fetchError = null;
          rerenderForm();
        },
      }),
      addBtn,
    ),
  );
  setMode(mode);
  return card;
}

// ---------------- queue ----------------

function renderQueue(): HTMLElement {
  const list = h("div", { class: "job-list", id: "job-list" });
  const jobs = [...S.jobs.values()].sort((a, b) => b.id - a.id);
  for (const j of jobs) {
    const el = renderJob(j);
    jobEls.set(j.id, el);
    list.append(el);
  }
  const hasFinished = jobs.some((j) => ["done", "failed", "canceled"].includes(j.status));
  return h(
    "section",
    { class: "queue" },
    h(
      "div",
      { class: "section-head" },
      h("h3", { text: t("q.title") }),
      hasFinished
        ? h("button", {
            class: "btn btn-small btn-ghost",
            text: t("q.clearFinished"),
            onclick: async () => {
              await api.clearFinished();
              for (const j of [...S.jobs.values()]) if (["done", "failed", "canceled"].includes(j.status)) S.jobs.delete(j.id);
              renderView();
            },
          })
        : null,
    ),
    jobs.length === 0 ? h("p", { class: "empty", text: t("q.empty") }) : list,
  );
}

function statusText(j: Job): string {
  switch (j.status) {
    case "queued":
      return t("st.queued");
    case "paused":
      return j.progress != null ? `${t("st.paused")} · ${Math.round(j.progress * 100)}%` : t("st.paused");
    case "done":
      return t("st.done");
    case "canceled":
      return t("st.canceled");
    case "failed":
      return errText(j.error);
    case "running": {
      const stageKey = `st.${j.stage || "starting"}`;
      const parts: string[] = [hasKey(stageKey) ? t(stageKey) : t("st.media")];
      if (j.progress != null && j.stage !== "processing") parts.push(`${Math.round(j.progress * 100)}%`);
      if (j.total && j.downloaded != null) parts.push(`${formatBytes(j.downloaded)} / ${formatBytes(j.total)}`);
      else if (j.downloaded) parts.push(formatBytes(j.downloaded));
      if (j.speed) parts.push(`${formatBytes(j.speed)}/s`);
      if (j.eta != null && j.eta > 0) parts.push(`${formatTime(j.eta)} ${t("st.left")}`);
      return parts.join(" · ");
    }
  }
}

function jobSubtitle(j: Job): string {
  const r = j.request;
  const bits = [PLATFORM_LABEL[r.platform] ?? r.platform, r.mode === "audio" ? "MP3" : r.quality ? `${r.quality}p` : t("dl.best")];
  if (r.clip) bits.push(`${formatTime(r.clip.start)}–${formatTime(r.clip.end)}`);
  if (r.subtitles.length) bits.push(r.subtitles.map((s) => languageName(s.code)).join("، "));
  return bits.join(" · ");
}

function actionBtn(ic: string, label: Key, fn: () => Promise<unknown> | void, cls = "") {
  return h(
    "button",
    {
      class: `icon-btn ${cls}`,
      title: t(label),
      "aria-label": t(label),
      onclick: async () => {
        try {
          await fn();
        } catch (e) {
          toast(errText(toAppError(e)), "error");
        }
      },
    },
    icon(ic, 17),
  );
}

function renderJob(j: Job): HTMLElement {
  const r = j.request;
  const thumb = r.thumbnail
    ? h("img", { class: "thumb", src: r.thumbnail, alt: "", referrerpolicy: "no-referrer", loading: "lazy", onerror: (e: Event) => ((e.target as HTMLElement).style.visibility = "hidden") })
    : h("div", { class: "thumb thumb-empty" }, icon(r.mode === "audio" ? "music" : "film", 22));

  const actions = h("div", { class: "job-actions" });
  switch (j.status) {
    case "running":
    case "queued":
      actions.append(actionBtn("pause", "act.pause", () => api.pause(j.id)), actionBtn("x", "act.cancel", () => api.cancel(j.id), "danger"));
      break;
    case "paused":
      actions.append(actionBtn("play", "act.resume", () => api.resume(j.id)), actionBtn("x", "act.cancel", () => api.cancel(j.id), "danger"));
      break;
    case "done":
      if (j.filepath) {
        const p = j.filepath;
        actions.append(actionBtn("open", "act.open", () => api.openFile(p)), actionBtn("folder", "act.show", () => api.revealFile(p)));
      }
      actions.append(actionBtn("trash", "act.remove", () => removeJob(j.id)));
      break;
    case "failed":
    case "canceled":
      actions.append(actionBtn("retry", "act.retry", () => api.resume(j.id)), actionBtn("trash", "act.remove", () => removeJob(j.id)));
      break;
  }

  const indeterminate = j.status === "running" && (j.progress == null || j.stage === "processing");
  const bar = h("div", { class: `bar ${indeterminate ? "indeterminate" : ""} bar-${j.status}` }, h("div", { class: "bar-fill" }));
  (bar.firstChild as HTMLElement).style.width = `${Math.round((j.status === "done" ? 1 : j.progress ?? 0) * 100)}%`;
  const showBar = j.status === "running" || j.status === "paused";

  return h(
    "article",
    { class: `job job-${j.status}` },
    thumb,
    h(
      "div",
      { class: "job-main" },
      h("div", { class: "job-title", title: r.title, text: r.title }),
      h("div", { class: "job-sub muted", text: jobSubtitle(j) }),
      showBar ? bar : null,
      h("div", { class: `job-status ${j.status === "failed" ? "is-error" : ""}`, text: statusText(j) }),
      j.status === "failed" && j.error?.detail ? h("details", { class: "job-details" }, h("summary", { text: t("act.details") }), h("code", { dir: "ltr", text: j.error.detail })) : null,
    ),
    actions,
  );
}

async function removeJob(id: number) {
  await api.remove(id);
  S.jobs.delete(id);
  if (S.tab === "download") renderView();
}

function upsertJob(job: Job) {
  const isNew = !S.jobs.has(job.id);
  const prev = S.jobs.get(job.id);
  S.jobs.set(job.id, job);
  renderStats();
  if (S.tab === "download") renderPageHead();
  if (S.tab !== "download") return;
  const el = jobEls.get(job.id);
  if (isNew || !el) {
    // Re-render the whole queue section (keeps the form intact).
    const queue = document.querySelector(".queue");
    if (queue) {
      jobEls.clear();
      queue.replaceWith(renderQueue());
    }
    return;
  }
  const fresh = renderJob(job);
  // Keep an open "details" element open across updates.
  if (prev?.status === job.status && el.querySelector("details")?.hasAttribute("open")) fresh.querySelector("details")?.setAttribute("open", "");
  el.replaceWith(fresh);
  jobEls.set(job.id, fresh);
  if (prev && prev.status !== job.status && ["done", "failed", "canceled"].includes(job.status)) {
    const queue = document.querySelector(".queue");
    if (queue) {
      jobEls.clear();
      queue.replaceWith(renderQueue());
    }
  }
}

// ---------------- history tab ----------------

function renderHistoryTab(): HTMLElement {
  const wrap = h("section", { class: "card" });
  const search = h("input", {
    class: "search",
    type: "search",
    placeholder: t("h.search"),
    value: S.historySearch,
    "aria-label": t("h.search"),
  }) as HTMLInputElement;
  const list = h("div", { class: "history-list" });
  let items: HistoryEntry[] = [];
  let exists: boolean[] = [];

  const draw = () => {
    list.replaceChildren();
    const q = S.historySearch.trim().toLowerCase();
    const shown = items.map((e, i) => ({ e, ok: exists[i] ?? true })).filter(({ e }) => !q || e.title.toLowerCase().includes(q) || e.url.toLowerCase().includes(q));
    if (items.length === 0) {
      list.append(h("p", { class: "empty", text: t("h.empty") }));
      return;
    }
    if (shown.length === 0) {
      list.append(h("p", { class: "empty", text: t("h.noMatch") }));
      return;
    }
    for (const { e, ok } of shown) {
      const thumb = e.thumbnail
        ? h("img", { class: "thumb", src: e.thumbnail, alt: "", referrerpolicy: "no-referrer", loading: "lazy", onerror: (ev: Event) => ((ev.target as HTMLElement).style.visibility = "hidden") })
        : h("div", { class: "thumb thumb-empty" }, icon(e.mode === "audio" ? "music" : "film", 22));
      const actions = h("div", { class: "job-actions" });
      if (ok) actions.append(actionBtn("open", "act.open", () => api.openFile(e.filepath)), actionBtn("folder", "act.show", () => api.revealFile(e.filepath)));
      actions.append(
        actionBtn("trash", "act.remove", async () => {
          await api.removeHistory(e.id, e.filepath);
          await load();
        }),
      );
      list.append(
        h(
          "article",
          { class: `job ${ok ? "" : "missing"}` },
          thumb,
          h(
            "div",
            { class: "job-main" },
            h("div", { class: "job-title", title: e.title, text: e.title }),
            h("div", { class: "job-sub muted", text: [PLATFORM_LABEL[e.platform] ?? e.platform, e.mode === "audio" ? "MP3" : t("dl.video"), formatDate(e.finishedAt)].join(" · ") }),
            ok ? h("div", { class: "job-path muted", dir: "ltr", title: e.filepath, text: e.filepath }) : h("div", { class: "job-status is-error", text: t("h.missing") }),
          ),
          actions,
        ),
      );
    }
  };

  const load = async () => {
    items = await api.history().catch(() => []);
    exists = items.length ? await api.filesExist(items.map((e) => e.filepath)).catch(() => []) : [];
    clearBtn.hidden = items.length === 0;
    historyCount = items.length;
    renderPageHead();
    draw();
  };

  search.addEventListener("input", () => {
    S.historySearch = search.value;
    draw();
  });
  const clearBtn = h("button", {
    class: "btn btn-small btn-ghost danger",
    text: t("h.clear"),
    hidden: true,
    onclick: async () => {
      const yes = await ask(t("h.clearConfirm"), { title: t("h.clear"), kind: "warning" }).catch(() => false);
      if (!yes) return;
      await api.clearHistory();
      await load();
    },
  });
  wrap.append(h("div", { class: "section-head" }, search, clearBtn), list);
  historyReload = load;
  void load();
  return wrap;
}

let historyReload: (() => Promise<void>) | null = null;

// ---------------- settings tab ----------------

function renderSettingsTab(): HTMLElement {
  const s = S.settings!;
  const boot = S.boot!;
  const wrap = h("div", { class: "stack" });

  // folder
  const folderPath = s.downloadDir || boot.defaultDownloadDir;
  wrap.append(
    h(
      "section",
      { class: "card" },
      h("h3", { text: t("s.folder") }),
      h("div", { class: "folder-path", dir: "ltr", title: folderPath, text: folderPath }),
      h(
        "div",
        { class: "row" },
        h("button", {
          class: "btn",
          text: t("s.change"),
          onclick: async () => {
            const picked = await openDialog({ directory: true, multiple: false, defaultPath: folderPath }).catch(() => null);
            if (typeof picked === "string" && picked) {
              await saveSettings({ downloadDir: picked });
              renderView();
            }
          },
        }),
        s.downloadDir
          ? h("button", {
              class: "btn btn-ghost",
              text: t("s.reset"),
              onclick: async () => {
                await saveSettings({ downloadDir: "" });
                renderView();
              },
            })
          : null,
        h("button", { class: "btn btn-ghost", onclick: () => api.openDownloadFolder().catch((e) => toast(errText(toAppError(e)), "error")) }, icon("folder", 16), h("span", { text: t("s.openFolder") })),
      ),
    ),
  );

  // preferences
  const select = (value: string, options: [string, string][], onChange: (v: string) => void) => {
    const el = h("select", { class: "select", onchange: (e: Event) => onChange((e.target as HTMLSelectElement).value) });
    for (const [v, label] of options) el.append(h("option", { value: v, text: label, selected: v === value }));
    return el;
  };
  const autoPaste = h("input", {
    type: "checkbox",
    checked: s.autoPaste,
    onchange: (e: Event) => saveSettings({ autoPaste: (e.target as HTMLInputElement).checked }),
  });
  wrap.append(
    h(
      "section",
      { class: "card settings-grid" },
      h("label", { class: "label", text: t("s.language") }),
      select(
        s.language,
        [
          ["auto", t("s.lang.auto")],
          ["ar", "العربية"],
          ["en", "English"],
        ],
        async (v) => {
          await saveSettings({ language: v as Settings["language"] });
          setLang(resolveLang(S.settings!.language));
          renderShell();
        },
      ),
      h("label", { class: "label", text: t("s.theme") }),
      select(
        s.theme,
        [
          ["system", t("s.theme.system")],
          ["light", t("s.theme.light")],
          ["dark", t("s.theme.dark")],
        ],
        async (v) => {
          await saveSettings({ theme: v as Settings["theme"] });
          applyTheme();
        },
      ),
      h("label", { class: "label", text: t("s.concurrency") }),
      select(
        String(s.concurrency),
        ["1", "2", "3", "4"].map((n) => [n, n]),
        (v) => saveSettings({ concurrency: Number(v) }),
      ),
      h("span", {}),
      h("label", { class: "check" }, autoPaste, h("span", { text: t("s.autoPaste") })),
      h("span", {}),
      h(
        "div",
        { class: "field" },
        h(
          "label",
          { class: "check" },
          h("input", { type: "checkbox", checked: s.compatibleFormats, onchange: (e: Event) => saveSettings({ compatibleFormats: (e.target as HTMLInputElement).checked }) }),
          h("span", { text: t("s.compatible") }),
        ),
        h("span", { class: "hint", text: t("s.compatibleDesc") }),
      ),
    ),
  );

  // engine
  const eng = S.engine;
  const engineBtn = h(
    "button",
    {
      class: "btn",
      disabled: S.engineBusy || !eng?.ready,
      onclick: async () => {
        S.engineBusy = true;
        renderView();
        try {
          S.engine = await api.updateEngine();
          toast(t("s.engineUpdated"));
        } catch (e) {
          toast(errText(toAppError(e)), "error");
        } finally {
          S.engineBusy = false;
          if (S.tab === "settings") renderView();
        }
      },
    },
    S.engineBusy ? h("span", { class: "spinner" }) : icon("retry", 16),
    h("span", { text: S.engineBusy ? t("s.updatingEngine") : t("s.updateEngine") }),
  );
  wrap.append(
    h(
      "section",
      { class: "card" },
      h("h3", { text: t("s.engine") }),
      h("p", { class: "muted", text: t("s.engineDesc") }),
      h(
        "dl",
        { class: "kv", dir: "ltr" },
        h("dt", { text: "yt-dlp" }),
        h("dd", { text: eng?.ytdlp ?? "—" }),
        h("dt", { text: "FFmpeg" }),
        h("dd", { text: eng?.ffmpeg ?? "—" }),
        h("dt", { text: "Deno" }),
        h("dd", { text: eng?.deno ?? "—" }),
      ),
      h("p", { class: "muted small", text: `${t("s.lastCheck")}: ${eng?.lastCheck ? formatDate(eng.lastCheck * 1000) : t("s.never")}` }),
      h("div", { class: "row" }, engineBtn),
    ),
  );

  // app
  const updateBtn = h("button", {
    class: "btn",
    text: t("s.checkUpdate"),
    onclick: async () => {
      try {
        const u = await api.checkAppUpdate();
        if (!u) toast(t("s.updateUnavailable"));
        else if (u.newer) {
          S.appUpdate = u.latest;
          renderBanner();
        } else toast(t("s.upToDate"));
      } catch (e) {
        toast(errText(toAppError(e)), "error");
      }
    },
  });
  wrap.append(
    h(
      "section",
      { class: "card" },
      h("h3", { text: t("s.app") }),
      h("p", {}, `${t("s.version")}: `, h("bdi", { text: boot.version })),
      h("div", { class: "row" }, updateBtn, h("button", { class: "btn btn-ghost", text: t("s.notice"), onclick: () => showNotice(false) })),
      boot.donateAvailable
        ? h(
            "div",
            { class: "donate" },
            h("p", { class: "muted", text: t("s.donateDesc") }),
            h("button", { class: "btn btn-donate", onclick: () => api.openLink("donate").catch(() => {}) }, icon("heart", 16), h("span", { text: t("s.donate") })),
          )
        : null,
      h("p", { class: "muted small", text: t("s.license") }),
    ),
  );
  return wrap;
}

// ---------------- overlays ----------------

function renderOverlay() {
  const host = document.getElementById("overlay");
  if (!host) return;
  host.replaceChildren();
  if (S.engine && !S.engine.ready) host.append(renderSetup());
  else if (S.settings && !S.settings.acceptedNotice) host.append(noticeModal(true));
}

function renderSetup(): HTMLElement {
  const row = (tool: "ytdlp" | "ffmpeg" | "deno", label: Key) => {
    const p = S.setupProgress[tool];
    const frac = p && p.total ? Math.min(1, p.downloaded / p.total) : null;
    const bar = h("div", { class: `bar ${p && frac == null ? "indeterminate" : ""}` }, h("div", { class: "bar-fill" }));
    (bar.firstChild as HTMLElement).style.width = `${Math.round((frac ?? 0) * 100)}%`;
    return h(
      "div",
      { class: "setup-row" },
      h("div", { class: "setup-label" }, h("span", { text: t(label) }), h("span", { class: "muted", dir: "ltr", text: p ? `${formatBytes(p.downloaded)}${p.total ? " / " + formatBytes(p.total) : ""}` : "" })),
      bar,
    );
  };
  return h(
    "div",
    { class: "modal-backdrop" },
    h(
      "div",
      { class: "modal", role: "dialog", "aria-modal": "true" },
      h("img", { src: "/logo.svg", alt: "", class: "modal-logo" }),
      h("h2", { text: t("setup.title") }),
      h("p", { class: "muted", text: t("setup.desc", { mb: 150 }) }),
      row("ytdlp", "setup.ytdlp"),
      row("ffmpeg", "setup.ffmpeg"),
      row("deno", "setup.deno"),
      S.setupError
        ? h(
            "div",
            {},
            h("p", { class: "field-error", text: t("setup.failed") }),
            errorBox(S.setupError),
            h("button", { class: "btn btn-primary", text: t("setup.retry"), onclick: () => runSetup() }),
          )
        : null,
    ),
  );
}

function noticeModal(firstRun: boolean): HTMLElement {
  const close = async () => {
    if (firstRun) await saveSettings({ acceptedNotice: true });
    renderOverlay();
  };
  return h(
    "div",
    { class: "modal-backdrop" },
    h(
      "div",
      { class: "modal", role: "dialog", "aria-modal": "true" },
      h("h2", { text: t("notice.title") }),
      ...t("notice.body")
        .split("\n\n")
        .map((p) => h("p", { text: p })),
      h("button", { class: "btn btn-primary btn-large", text: t("notice.accept"), onclick: close }),
    ),
  );
}

function showNotice(firstRun: boolean) {
  const host = document.getElementById("overlay");
  host?.replaceChildren(noticeModal(firstRun));
}

let setupRefresh = 0;
async function runSetup() {
  if (S.setupRunning) return;
  S.setupRunning = true;
  S.setupError = null;
  renderOverlay();
  try {
    S.engine = await api.setupEngine();
  } catch (e) {
    S.setupError = toAppError(e);
  } finally {
    S.setupRunning = false;
    renderOverlay();
    renderStats();
    if (S.tab === "download") rerenderForm();
    void checkClipboard();
  }
}

// ---------------- clipboard ----------------

async function checkClipboard() {
  if (!S.settings?.autoPaste || !S.engine?.ready || S.info || S.fetching) return;
  try {
    const text = (await readText())?.trim();
    if (!text || text.length > 2048) return;
    const url = await api.classifyUrl(text);
    if (!url || S.dismissed.has(url) || S.dismissed.has(text) || url === S.url.trim()) return;
    if ([...S.jobs.values()].some((j) => j.request.url === url)) return;
    if (S.suggestion === url) return;
    S.suggestion = url;
    if (S.tab === "download") rerenderForm();
  } catch {
    /* clipboard empty or not text */
  }
}

// ---------------- boot ----------------

async function main() {
  const boot = await api.bootstrap();
  S.boot = boot;
  S.settings = boot.settings;
  S.engine = boot.engine;
  for (const j of boot.jobs) S.jobs.set(j.id, j);
  setLang(resolveLang(boot.settings.language));
  applyTheme();
  document.documentElement.dataset.os = boot.os;
  renderShell();

  await listen<Job>("job-update", (e) => upsertJob(e.payload));
  await listen<SetupProgress>("engine-progress", (e) => {
    S.setupProgress[e.payload.tool] = e.payload;
    if (S.engine && !S.engine.ready) {
      // Throttle redraws of the setup screen.
      const now = Date.now();
      if (now - setupRefresh > 120) {
        setupRefresh = now;
        renderOverlay();
      }
    }
  });
  await listen<EngineStatus>("engine-status", (e) => {
    S.engine = e.payload;
    renderStats();
    if (S.tab === "settings" && !S.engineBusy) renderView();
  });
  await listen("history-changed", () => {
    if (S.tab === "history" && historyReload) void historyReload();
  });
  await getCurrentWindow().onFocusChanged(({ payload: focused }) => {
    if (focused) void checkClipboard();
  });

  void runSetup();
  api
    .checkAppUpdate()
    .then((u) => {
      if (u?.newer) {
        S.appUpdate = u.latest;
        renderBanner();
      }
    })
    .catch(() => {});
}

main().catch((e) => {
  root.textContent = `Nazzil failed to start: ${String(e)}`;
});
