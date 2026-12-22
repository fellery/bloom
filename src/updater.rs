//! Finding a newer Bloom and handing over to its setup program.
//!
//! An installed Bloom asks GitHub at most once a day, from a release build,
//! when the setting is on. A portable or self-built copy never checks by
//! itself, since its version may not match any release; Check now on the
//! About page works for every copy. Nothing is downloaded until the user
//! picks Update.
//!
//! Updating in place is only offered to an installed Bloom: one started from
//! the folder bloom-setup registered. A portable copy, or a release with no
//! setup program, gets the release page instead. The setup program is saved
//! to the temp folder, checked against the SHA-256 GitHub publishes for it and
//! for the payload trailer, then started with this process's id. It waits for
//! Bloom to exit, installs over it and starts the new version on the same
//! file. `cleanup` removes the download, and whatever files the update had to
//! set aside, the next time Bloom starts.

use std::path::{Path, PathBuf};

use crate::setup::release::Release;

const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A clock set back past the last check counts as due, or the check would
/// stay off until the clock caught up again.
pub fn due(last: u64, now: u64) -> bool {
    now < last || now - last >= CHECK_INTERVAL_SECS
}

pub fn supported() -> bool {
    cfg!(windows)
}

fn download_dir() -> PathBuf {
    std::env::temp_dir().join("bloom-update")
}

#[cfg_attr(not(windows), allow(dead_code))]
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks a finished download: the published SHA-256 when there is one, and
/// in every case that the file is a setup program carrying a payload.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn verify(bytes: &[u8], sha256: Option<&str>) -> Result<(), String> {
    use sha2::Digest;
    if let Some(expected) = sha256
        && hex(&sha2::Sha256::digest(bytes)) != expected
    {
        return Err("the download was damaged (its checksum does not match)".into());
    }
    if crate::setup::payload::split(bytes).1.is_none() {
        return Err("the download is not a Bloom setup program".into());
    }
    Ok(())
}

#[cfg(windows)]
pub fn check() -> Result<Option<Release>, String> {
    use crate::setup::{REPO, current_version, http, release};
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=20");
    let json = http::get_text(&url, "application/vnd.github+json")?;
    release::newest(&json, &current_version())
}

#[cfg(not(windows))]
pub fn check() -> Result<Option<Release>, String> {
    Err("update checks are only available on Windows".into())
}

#[cfg(windows)]
pub fn installed_here() -> bool {
    use crate::setup::install;
    install::Places::user()
        .ok()
        .and_then(|p| install::running_install(&p))
        .is_some()
}

#[cfg(not(windows))]
pub fn installed_here() -> bool {
    false
}

#[cfg(windows)]
pub fn download(release: &Release) -> Result<PathBuf, String> {
    use crate::setup::http;
    let url = release
        .setup_url
        .as_deref()
        .ok_or("this release has no setup program")?;
    let mut bytes = Vec::new();
    http::get(url, "application/octet-stream", &mut |chunk, _| {
        bytes.extend_from_slice(chunk);
        Ok(())
    })?;
    verify(&bytes, release.sha256.as_deref())?;
    let dir = download_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("bloom-setup-{}.exe", release.version));
    std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(not(windows))]
pub fn download(_release: &Release) -> Result<PathBuf, String> {
    Err("updating in place is only available on Windows".into())
}

pub fn start(setup: &Path, open: Option<&Path>) -> Result<(), String> {
    let mut cmd = std::process::Command::new(setup);
    cmd.arg("--update")
        .arg("--wait")
        .arg(std::process::id().to_string());
    if let Some(file) = open {
        cmd.arg("--open").arg(file);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start the setup program: {e}"))
}

pub fn cleanup() {
    let _ = std::fs::remove_dir_all(download_dir());
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
        && installed_here()
    {
        crate::setup::payload::sweep_old(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::payload;

    #[test]
    fn a_check_is_due_once_a_day_and_after_the_clock_goes_back() {
        assert!(due(0, 1_000_000));
        assert!(!due(1_000_000, 1_000_000 + CHECK_INTERVAL_SECS - 1));
        assert!(due(1_000_000, 1_000_000 + CHECK_INTERVAL_SECS));
        assert!(due(1_000_000, 999_999));
    }

    #[test]
    fn a_download_must_match_its_checksum_and_carry_a_payload() {
        use sha2::Digest;
        let setup = payload::join(b"MZ program", b"PK archive");
        let sum = hex(&sha2::Sha256::digest(&setup));
        assert_eq!(verify(&setup, Some(&sum)), Ok(()));
        assert_eq!(verify(&setup, None), Ok(()));

        let mut damaged = setup.clone();
        damaged[3] ^= 1;
        assert!(
            verify(&damaged, Some(&sum))
                .unwrap_err()
                .contains("checksum")
        );

        let bare = b"MZ a program with no payload at all".to_vec();
        let bare_sum = hex(&sha2::Sha256::digest(&bare));
        assert!(
            verify(&bare, Some(&bare_sum))
                .unwrap_err()
                .contains("not a Bloom setup")
        );
    }
}

#[cfg(all(test, windows))]
mod live {
    /// Asks GitHub for real. Ignored by default: it needs the network and
    /// counts against the hourly API limit. Run with --ignored.
    #[test]
    #[ignore]
    fn the_release_list_can_be_fetched_and_read() {
        let found = super::check().expect("GitHub answered with a readable release list");
        eprintln!("newest release above this build: {found:?}");
    }

    /// A release asset URL redirects to GitHub's storage host; WinHTTP must
    /// follow it. Reads the first 512 KiB of a real asset and stops.
    #[test]
    #[ignore]
    fn a_release_asset_download_follows_the_redirect() {
        use crate::setup::{REPO, http};
        let json = http::get_text(
            &format!("https://api.github.com/repos/{REPO}/releases?per_page=1"),
            "application/vnd.github+json",
        )
        .unwrap();
        let list: serde_json::Value = serde_json::from_str(&json).unwrap();
        let url = list[0]["assets"][0]["browser_download_url"]
            .as_str()
            .expect("the newest release has an asset");
        let mut got = 0usize;
        let result = http::get(url, "application/octet-stream", &mut |chunk, total| {
            got += chunk.len();
            assert!(total.is_some_and(|t| t > 0));
            if got >= 512 << 10 {
                Err("enough".into())
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("enough".to_string()), "{url}");
    }
}
