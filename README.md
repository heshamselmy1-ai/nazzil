<div dir="rtl">

# نزّل · Nazzil

تطبيق مجاني لماك وويندوز لتنزيل الفيديوهات والصوت من **يوتيوب وتيك توك وإنستغرام وفيسبوك**.

- اختيار الجودة (لين 4K إذا كانت متاحة)
- صوت فقط بصيغة MP3
- تنزيل جزء معيّن من الفيديو (من وقت إلى وقت، دقيق للثانية)
- تنزيل الترجمات (SRT)
- طابور تنزيلات مع إيقاف واستئناف وإلغاء
- سجل للتنزيلات
- اقتراح الروابط المنسوخة تلقائياً
- عربي وإنجليزي، ووضع فاتح وداكن
- محرك التنزيل يحدّث نفسه تلقائياً

## التثبيت

نزّل الملف المناسب لجهازك من صفحة [Releases](../../releases/latest):

| الجهاز | الملف |
|---|---|
| ماك بمعالج Apple (M1 / M2 / M3 / M4) | `Nazzil_…_aarch64.dmg` |
| ماك بمعالج Intel | `Nazzil_…_x64.dmg` |
| ويندوز 10 / 11 | `Nazzil_…_x64-setup.exe` |

### ماك: أول مرة تفتح التطبيق

التطبيق غير موقّع من Apple، فالماك بيمنعه أول مرة:

1. افتح ملف ‎`.dmg`‎ واسحب **Nazzil** إلى مجلد **Applications**.
2. افتح التطبيق. بتطلع رسالة إنه ما يمكن فتحه، اضغط **Done**.
3. روح إلى **System Settings ← Privacy & Security**، وانزل لتحت.
4. اضغط **Open Anyway** بجانب رسالة Nazzil، وأكّد بكلمة سر الجهاز.

هذا يصير مرة وحدة بس.

### ويندوز: أول مرة تشغّل المثبّت

ممكن تطلع شاشة زرقاء من **Windows SmartScreen**:

1. اضغط **More info** (معلومات إضافية).
2. اضغط **Run anyway** (تشغيل على أي حال).

التثبيت ما يحتاج صلاحيات مدير.

### أول تشغيل

أول مرة يفتح فيها التطبيق ينزّل محرك التنزيل (حوالي 150 ميجا) من مصادره الرسمية، ويتحقق من كل ملف قبل استخدامه.

## تنبيه المسؤولية

نزّل يحمّل الفيديوهات المتاحة للعامة فقط. كثير من المنصات تمنع التنزيل في شروط استخدامها، وأغلب الفيديوهات محمية بحقوق النشر. نزّل فقط المحتوى اللي تملكه، أو اللي عندك إذن بتنزيله، أو اللي رخصته تسمح بذلك.

</div>

---

# Nazzil (English)

A free Mac and Windows app to download video and audio from **YouTube, TikTok, Instagram and Facebook**: quality choice (up to 4K), MP3 audio, cutting an exact part of a video, subtitles (SRT), a download queue with pause/resume, history, clipboard link suggestions, Arabic and English, light and dark themes, and a self-updating download engine.

## Install

Download the file for your computer from [Releases](../../releases/latest) (see the table above).

- **Mac, first launch:** the app isn't signed by Apple. Open it once, press *Done*, then go to **System Settings → Privacy & Security** and click **Open Anyway**.
- **Windows, first launch:** if SmartScreen appears, click **More info → Run anyway**. No admin rights needed.

On first launch Nazzil downloads its engine (~150 MB): [yt-dlp](https://github.com/yt-dlp/yt-dlp), FFmpeg ([macOS builds](https://ffmpeg.martin-riedl.de), [Windows builds](https://github.com/yt-dlp/FFmpeg-Builds)) and [Deno](https://deno.com), each verified against its published SHA-256 checksum. yt-dlp and Deno update themselves daily.

## Development

Requirements: [Rust](https://rustup.rs), [Node.js](https://nodejs.org) LTS, and on macOS the Xcode Command Line Tools.

```bash
npm install
npm run tauri dev        # run the app
cd src-tauri && cargo test   # unit tests
```

Real download tests (needs the engine the app installed):

```bash
cd src-tauri
NAZZIL_BIN="$HOME/Library/Application Support/app.nazzil.desktop/bin" cargo test live_ -- --ignored --test-threads=1
```

### Before publishing

Edit `src-tauri/src/config.rs`:

- `GITHUB_REPO`: your `owner/repo`, so the app can tell users about new versions.
- `DONATE_URL`: your donation page (leave empty to hide the button).

### Releasing a new version

1. Update the version in `package.json`, `src-tauri/Cargo.toml` and `src-tauri/tauri.conf.json`.
2. Commit, then tag and push: `git tag v1.0.1 && git push origin v1.0.1`.
3. GitHub Actions builds the Mac (Apple Silicon + Intel) and Windows installers and attaches them to a **draft** release. Review it and click **Publish**.

### Code signing (optional, later)

Without signing, users see the warnings described above. To remove them you need an Apple Developer account (99 USD/year) and a Windows code-signing certificate; see the [Tauri signing guide](https://v2.tauri.app/distribute/sign/macos/). The project needs no code changes for this, only secrets in the release workflow.

## Project layout

```
src/                 interface (TypeScript, no framework)
src-tauri/src/
  engine.rs          downloads, verifies and updates yt-dlp / FFmpeg / Deno
  info.rs            reads a video's qualities and subtitles
  downloads.rs       download queue, yt-dlp arguments, progress parsing
  errors.rs          turns engine errors into clear messages
  urls.rs            accepts only the supported platforms
  store.rs           settings and history (JSON in the app data folder)
  config.rs          repository and donation link
```

## License

GPL-3.0-or-later. Nazzil uses yt-dlp (Unlicense), FFmpeg (GPL builds) and Deno (MIT).
