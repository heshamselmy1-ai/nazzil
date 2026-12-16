//! Link validation: Nazzil only accepts links from the supported platforms.

use url::Url;

const PLATFORMS: &[(&str, &[&str])] = &[
    ("youtube", &["youtube.com", "youtu.be", "youtube-nocookie.com"]),
    ("tiktok", &["tiktok.com"]),
    ("instagram", &["instagram.com", "instagr.am"]),
    ("facebook", &["facebook.com", "fb.watch", "fb.com"]),
];

/// Returns `(normalized_url, platform)` or `None` when the link is not from a supported platform.
pub fn classify(input: &str) -> Option<(String, &'static str)> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.contains("://") {
        return None;
    } else {
        format!("https://{trimmed}")
    };
    let url = Url::parse(&with_scheme).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    for (name, domains) in PLATFORMS {
        for d in *domains {
            if host == *d || host.ends_with(&format!(".{d}")) {
                return Some((url.to_string(), name));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::classify;

    #[test]
    fn accepts_supported() {
        assert_eq!(classify("https://www.youtube.com/watch?v=abc").unwrap().1, "youtube");
        assert_eq!(classify("youtu.be/abc").unwrap().1, "youtube");
        assert_eq!(classify("  https://m.youtube.com/shorts/x  ").unwrap().1, "youtube");
        assert_eq!(classify("https://vm.tiktok.com/ZM123/").unwrap().1, "tiktok");
        assert_eq!(classify("https://www.instagram.com/reel/abc/").unwrap().1, "instagram");
        assert_eq!(classify("https://fb.watch/abc/").unwrap().1, "facebook");
        assert_eq!(classify("https://web.facebook.com/watch/?v=1").unwrap().1, "facebook");
    }

    #[test]
    fn rejects_others() {
        assert!(classify("").is_none());
        assert!(classify("hello world").is_none());
        assert!(classify("https://vimeo.com/1").is_none());
        assert!(classify("https://notyoutube.com/watch").is_none());
        assert!(classify("https://youtube.com.evil.example/watch").is_none());
        assert!(classify("ftp://youtube.com/x").is_none());
        assert!(classify("file:///etc/passwd").is_none());
    }
}
