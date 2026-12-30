//! Opt-in release update checker backed by GitHub Releases.
//! Never runs silently unless the user explicitly clicks Check or enables it.

use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use serde::Deserialize;

const RELEASES_LATEST_URL: &str = "https://api.github.com/repos/jonbrown66/timf/releases/latest";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub html_url: String,
    pub notes_summary: String,
    pub published_at: String,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// Check GitHub Releases for a version newer than the running binary.
/// Returns `Ok(None)` when already up to date (or latest release is draft/prerelease).
#[allow(dead_code)]
pub fn check_latest() -> Result<Option<UpdateInfo>> {
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(8))
        .user_agent(concat!("timf/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("创建更新检查客户端失败")?;

    let response = client
        .get(RELEASES_LATEST_URL)
        .header("Accept", "application/vnd.github+json")
        .send()
        .map_err(reqwest::Error::without_url)
        .context("检查更新失败，请检查网络连接")?;

    ensure!(
        response.status().is_success(),
        "更新检查返回 HTTP {}",
        response.status().as_u16()
    );

    let release: GithubRelease = response.json().context("更新响应格式无效")?;
    if release.draft || release.prerelease {
        return Ok(None);
    }

    let latest = release.tag_name.trim().trim_start_matches('v');
    let current = env!("CARGO_PKG_VERSION");
    if !is_newer(current, latest) {
        return Ok(None);
    }

    let notes_summary = release
        .body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(5)
        .collect::<Vec<_>>()
        .join("\n");

    Ok(Some(UpdateInfo {
        version: latest.to_owned(),
        html_url: release.html_url,
        notes_summary,
        published_at: release.published_at,
    }))
}

/// Parse core numeric semver (`MAJOR.MINOR.PATCH`) ignoring leading `v` and suffixes.
pub fn parse_semver(version: &str) -> Option<(u64, u64, u64)> {
    let core = version
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_newer(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions() {
        assert!(is_newer("0.1.0", "0.1.1"));
        assert!(is_newer("0.1.0", "v0.2.0"));
        assert!(is_newer("0.9.9", "1.0.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.2.0", "v0.1.9"));
        assert!(!is_newer("0.1.0", "invalid"));
    }

    #[test]
    fn parses_core_semver_ignoring_prerelease_and_build() {
        assert_eq!(parse_semver("v1.2.3-beta.1+build.9"), Some((1, 2, 3)));
        assert_eq!(parse_semver("2.0"), Some((2, 0, 0)));
        assert_eq!(parse_semver("1.2.3.4"), None);
    }
}
