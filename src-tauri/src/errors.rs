//! Turns yt-dlp's English error output into stable codes the interface can translate.

use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AppError {
    /// Stable machine-readable code, translated by the interface.
    pub code: String,
    /// Raw technical detail, shown under "details".
    pub detail: String,
}

impl AppError {
    pub fn new(code: &str, detail: impl Into<String>) -> Self {
        Self { code: code.to_string(), detail: detail.into() }
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.detail)
    }
}

pub type AppResult<T> = Result<T, AppError>;

/// Picks the most relevant line of yt-dlp's stderr and classifies it.
/// Pauses before trying again when a site turns a request away. TikTok in particular refuses
/// about one request in eight at random, and the next one usually goes through.
pub const RETRY_DELAYS: [std::time::Duration; 2] =
    [std::time::Duration::from_secs(3), std::time::Duration::from_secs(8)];

pub fn is_temporary(e: &AppError) -> bool {
    e.code == "blocked"
}

pub fn from_ytdlp(stderr: &str) -> AppError {
    let error_line = stderr
        .lines()
        .rev()
        .find(|l| l.starts_with("ERROR:"))
        .or_else(|| stderr.lines().rev().find(|l| !l.trim().is_empty()))
        .unwrap_or("")
        .trim()
        .to_string();
    let code = classify(&error_line.to_lowercase());
    AppError::new(code, error_line)
}

fn classify(l: &str) -> &'static str {
    let has = |s: &str| l.contains(s);
    if has("no space left") || has("disk full") || has("errno 28") {
        "disk_full"
    } else if has("permission denied") || has("errno 13") || has("access is denied") {
        "write_denied"
    } else if has("unsupported url") {
        "unsupported_url"
    } else if has("not a bot") || has("confirm you’re not") || has("confirm you're not") {
        "bot_check"
    } else if has("private video") || has("video is private") || has("this account is private") {
        "private"
    } else if has("confirm your age") || has("age-restricted") || has("age restricted") || has("inappropriate for some users") {
        "age_restricted"
    } else if has("not available in your country")
        || has("geo restriction")
        || has("geo-restricted")
        || has("not made this video available in your")
    {
        "geo_blocked"
    } else if has("members-only") || has("join this channel") || has("requires payment") || has("premium") {
        "paid"
    } else if has("drm") {
        "drm"
    } else if has("--cookies")
        || has("login required")
        || has("log in")
        || has("sign in")
        || has("empty media response")
        || has("rate-limit reached")
        || has("requested content is not available")
    {
        "login_required"
    } else if has("video unavailable")
        || has("has been removed")
        || has("no longer available")
        || has("does not exist")
        || has("http error 404")
        || has("no video found")
        || has("post isn't available")
    {
        "unavailable"
    } else if has("live event") || has("is live") || has("premieres in") {
        "live"
    } else if has("requested format is not available") || has("no video formats") || has("no formats") {
        "no_formats"
    } else if has("http error 403") || has("http error 429") || has("too many requests") {
        "blocked"
    } else if has("timed out")
        || has("timeout")
        || has("unable to download webpage")
        || has("failed to resolve")
        || has("nodename nor servname")
        || has("getaddrinfo failed")
        || has("connection")
        || has("network is unreachable")
        || has("ssl")
    {
        "network"
    } else if has("ffmpeg") || has("postprocessing") {
        "processing"
    } else {
        "unknown"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_errors() {
        let c = |s: &str| from_ytdlp(s).code;
        assert_eq!(c("WARNING: x\nERROR: [youtube] abc: Private video. Sign in if you've been granted access"), "private");
        assert_eq!(c("ERROR: Unsupported URL: https://x"), "unsupported_url");
        assert_eq!(c("ERROR: [youtube] abc: Sign in to confirm you’re not a bot."), "bot_check");
        assert_eq!(c("ERROR: [youtube] abc: Video unavailable"), "unavailable");
        assert_eq!(c("ERROR: [Instagram] x: Instagram sent an empty media response. Check if this post is accessible in your browser without being logged-in. If it is not, then use --cookies-from-browser"), "login_required");
        assert_eq!(c("ERROR: [youtube] x: Sign in to confirm your age."), "age_restricted");
        assert_eq!(c("ERROR: unable to download video data: HTTP Error 403: Forbidden"), "blocked");
        assert_eq!(c("ERROR: [Errno 28] No space left on device"), "disk_full");
        assert_eq!(c("ERROR: Unable to download webpage: <urlopen error [Errno 8] nodename nor servname provided>"), "network");
        assert_eq!(c("something odd"), "unknown");
        assert_eq!(c(""), "unknown");
    }
}
