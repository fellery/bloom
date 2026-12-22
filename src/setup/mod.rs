//! Installing, updating and removing Bloom on Windows.
//!
//! Two programs share this module. bloom-setup.exe carries the files to
//! install and does the work; bloom.exe only asks GitHub whether a newer
//! release exists, downloads its setup program and hands over to it.
//!
//! Everything is per user, under HKEY_CURRENT_USER and the user's own folders,
//! so neither installing nor updating ever asks for administrator rights.
//! payload and release are plain data handling and build everywhere, so their
//! tests run on every platform; the rest touches Windows itself.

pub mod payload;
pub mod release;

#[cfg(windows)]
pub mod http;
#[cfg(windows)]
pub mod install;
#[cfg(windows)]
pub mod msi;
#[cfg(windows)]
pub mod reg;

pub const APP_NAME: &str = "Bloom";
pub const PUBLISHER: &str = "Marco Todorov";
pub const REPO: &str = "fellery/bloom";
pub const SETUP_ASSET: &str = "bloom-windows-x86_64-setup.exe";
pub const EXE: &str = "bloom.exe";
pub const UNINSTALLER: &str = "uninstall.exe";

pub fn current_version() -> semver::Version {
    semver::Version::parse(env!("CARGO_PKG_VERSION")).expect("the package version is semver")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_release_workflow_publishes_the_setup_asset_the_updater_looks_for() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/release.yml");
        let workflow = std::fs::read_to_string(path).unwrap();
        let platform = super::SETUP_ASSET
            .strip_prefix("bloom-")
            .and_then(|s| s.strip_suffix("-setup.exe"))
            .unwrap();
        assert!(workflow.contains("SETUP: bloom-${{ matrix.platform }}-setup.exe"));
        assert!(workflow.contains(&format!("platform: {platform}")));
        assert!(workflow.contains("--bin bloom-setup -- --pack"));
        assert!(workflow.contains("bloom-*-setup.exe"));
    }
}
