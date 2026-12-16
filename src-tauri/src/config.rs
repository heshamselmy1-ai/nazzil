//! Values you may want to change before publishing.

/// GitHub repository ("owner/name") that hosts Nazzil's releases.
/// Used to tell users when a new version of the app is available.
pub const GITHUB_REPO: &str = "heshamselmy1-ai/nazzil";

/// Donation page shown in Settings. Leave empty to hide the button.
pub const DONATE_URL: &str = "";

pub const USER_AGENT: &str = concat!("Nazzil/", env!("CARGO_PKG_VERSION"));

pub fn repo_configured() -> bool {
    !GITHUB_REPO.starts_with("OWNER/")
}
