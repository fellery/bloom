//! Picking the release to update to from GitHub's list of releases.
//!
//! Tags are the version with a leading v. A tag that is not semver is skipped
//! rather than trusted, and so is a draft. A prerelease such as 1.1.0-rc.1 is
//! offered only to a copy that is itself a prerelease: someone testing a
//! release candidate wants the next one, someone on 1.0.0 does not. Of what
//! is left, the highest version above the running one wins, whatever order
//! GitHub lists them in.
//!
//! The setup asset is optional. A release published before the installer
//! existed has none, and bloom.exe then points at the release page instead
//! of updating in place. GitHub reports each asset's SHA-256 as its digest,
//! and the download is checked against it when it is there.

use semver::Version;
use serde::Deserialize;

use super::SETUP_ASSET;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub page: String,
    pub setup_url: Option<String>,
    pub sha256: Option<String>,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    html_url: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

pub fn tag_version(tag: &str) -> Option<Version> {
    Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
}

pub fn newest(json: &str, current: &Version) -> Result<Option<Release>, String> {
    let releases: Vec<GhRelease> =
        serde_json::from_str(json).map_err(|e| format!("unexpected reply from GitHub: {e}"))?;
    Ok(releases
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| Some((tag_version(&r.tag_name)?, r)))
        .filter(|(v, _)| v > current)
        .filter(|(v, _)| v.pre.is_empty() || !current.pre.is_empty())
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(version, r)| {
            let asset = r.assets.into_iter().find(|a| a.name == SETUP_ASSET);
            Release {
                version,
                page: r.html_url,
                sha256: asset.as_ref().and_then(|a| {
                    a.digest
                        .as_deref()
                        .and_then(|d| d.strip_prefix("sha256:"))
                        .map(str::to_ascii_lowercase)
                }),
                setup_url: asset.map(|a| a.browser_download_url),
            }
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    const LIST: &str = r#"[
        {"tag_name": "v0.4.7-pre-alpha", "draft": false, "html_url": "https://x/0.4.7",
         "assets": [{"name": "bloom-windows-x86_64.zip", "browser_download_url": "https://x/z", "digest": null}]},
        {"tag_name": "v0.6.0", "draft": true, "html_url": "https://x/0.6.0", "assets": []},
        {"tag_name": "nightly", "draft": false, "html_url": "https://x/n", "assets": []},
        {"tag_name": "v0.5.0", "draft": false, "html_url": "https://x/0.5.0",
         "assets": [{"name": "bloom-windows-x86_64-setup.exe", "browser_download_url": "https://x/setup",
                     "digest": "sha256:ABCDEF"}]},
        {"tag_name": "v0.4.8", "draft": false, "html_url": "https://x/0.4.8", "assets": []}
    ]"#;

    #[test]
    fn the_highest_published_version_wins_regardless_of_order() {
        let r = newest(LIST, &v("0.4.7-pre-alpha")).unwrap().unwrap();
        assert_eq!(r.version, v("0.5.0"));
        assert_eq!(r.page, "https://x/0.5.0");
        assert_eq!(r.setup_url.as_deref(), Some("https://x/setup"));
        assert_eq!(r.sha256.as_deref(), Some("abcdef"));
    }

    #[test]
    fn nothing_is_offered_when_the_running_version_is_newest() {
        assert_eq!(newest(LIST, &v("0.5.0")).unwrap(), None);
        assert_eq!(newest(LIST, &v("0.5.1")).unwrap(), None);
    }

    #[test]
    fn a_release_without_the_setup_asset_still_has_its_page() {
        let r = newest(
            r#"[{"tag_name": "v0.4.8", "html_url": "https://x/0.4.8"}]"#,
            &v("0.4.7"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(r.setup_url, None);
        assert_eq!(r.sha256, None);
        assert_eq!(r.page, "https://x/0.4.8");
    }

    const CANDIDATES: &str = r#"[
        {"tag_name": "v1.0.0", "html_url": "https://x/1.0.0"},
        {"tag_name": "v1.1.0-rc.1", "html_url": "https://x/1.1.0-rc.1"},
        {"tag_name": "v1.0.0-rc.2", "html_url": "https://x/1.0.0-rc.2"}
    ]"#;

    #[test]
    fn a_stable_copy_is_never_offered_a_release_candidate() {
        assert_eq!(newest(CANDIDATES, &v("1.0.0")).unwrap(), None);
        let r = newest(CANDIDATES, &v("0.9.0")).unwrap().unwrap();
        assert_eq!(r.version, v("1.0.0"));
    }

    #[test]
    fn a_release_candidate_is_offered_the_next_candidate_or_the_release() {
        let r = newest(CANDIDATES, &v("1.0.0-rc.1")).unwrap().unwrap();
        assert_eq!(r.version, v("1.1.0-rc.1"));
        let only_final = r#"[{"tag_name": "v1.0.0", "html_url": "https://x/1.0.0"}]"#;
        let r = newest(only_final, &v("1.0.0-rc.2")).unwrap().unwrap();
        assert_eq!(r.version, v("1.0.0"));
    }

    #[test]
    fn a_prerelease_is_newer_than_the_release_before_and_older_than_its_own() {
        assert!(tag_version("v0.5.0-pre-alpha").unwrap() > v("0.4.7"));
        assert!(tag_version("v0.5.0-pre-alpha").unwrap() < v("0.5.0"));
        assert_eq!(tag_version("nightly"), None);
    }

    #[test]
    fn a_reply_that_is_not_a_release_list_is_an_error() {
        assert!(newest(r#"{"message": "API rate limit exceeded"}"#, &v("0.1.0")).is_err());
    }
}
