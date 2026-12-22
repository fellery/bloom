//! bloom-setup.exe: installs, updates and uninstalls Bloom on Windows.
//!
//! One program plays every part, picked by its arguments:
//! - no arguments: the install window, or with --quiet a silent install;
//! - --update: what bloom.exe runs after downloading a new release. It waits
//!   for that Bloom to exit, installs over it and starts the new one;
//! - --uninstall: run from Apps & features as uninstall.exe;
//! - --pack DIR OUT: the release build's packaging step, which appends DIR
//!   as the payload to a copy of this program.
//!
//! On anything but Windows it only prints that it has nothing to do, so the
//! bin target still builds everywhere `cargo build` runs.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[allow(dead_code)]
mod formats;
#[allow(dead_code)]
mod setup;
#[cfg(windows)]
mod setup_app;
#[allow(dead_code)]
mod styles;

#[cfg(windows)]
fn main() {
    setup_app::main();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("bloom-setup installs Bloom on Windows; there is nothing to do here.");
    std::process::exit(1);
}
