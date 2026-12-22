//! Finding and removing Bloom's old MSI install.
//!
//! Releases before bloom-setup shipped a per-machine MSI. Every one of them
//! carried the same UpgradeCode, so Windows Installer can list them by it.
//! Leaving one behind would mean two Bloom entries in Apps, two in "Open with"
//! and a stale bloom.exe on the system PATH. Removing it needs administrator
//! rights because it was installed for all users; msiexec asks for them
//! itself, so the setup program never runs elevated.

use std::process::Command;

use windows_sys::Win32::System::ApplicationInstallationAndServicing::MsiEnumRelatedProductsW;

use super::reg::wide;

const UPGRADE_CODE: &str = "{E1373C7B-6230-408E-B325-066F02C6D249}";

pub fn installed_product() -> Option<String> {
    let mut buf = [0u16; 39];
    let err =
        unsafe { MsiEnumRelatedProductsW(wide(UPGRADE_CODE).as_ptr(), 0, 0, buf.as_mut_ptr()) };
    (err == 0).then(|| {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    })
}

pub fn uninstall(product: &str) -> Result<(), String> {
    let status = Command::new("msiexec")
        .args(["/x", product, "/passive", "/norestart"])
        .status()
        .map_err(|e| format!("could not start msiexec: {e}"))?;
    match status.code() {
        Some(0 | 1605 | 1641 | 3010) => Ok(()),
        Some(1602) => Err("Removing the old Bloom was cancelled.".into()),
        Some(code) => Err(format!(
            "Removing the old Bloom failed (msiexec exit code {code}). \
             Remove it from Settings > Apps, then run setup again."
        )),
        None => Err("msiexec stopped unexpectedly".into()),
    }
}
