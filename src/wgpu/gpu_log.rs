//! Where GPU errors go when no caller can handle them: gpu.log, beside
//! crash.log in the local data dir, and a notice the app shows as a toast.
//!
//! The renderer runs inside iced's draw, which cannot send the app a message,
//! so notices wait here until the app's subscription collects them. A release
//! build has no console, so printing alone would leave nothing behind.

use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::Notify;

/// A broken device can fail on every frame, so a run stops logging here.
const MAX_ENTRIES: usize = 50;

static ENTRIES: AtomicUsize = AtomicUsize::new(0);
static NOTICE: Mutex<Option<&'static str>> = Mutex::new(None);
static WAKE: Notify = Notify::const_new();

pub fn report(detail: &str, notice: &'static str) {
    eprintln!("{detail}");
    if let Some(dir) = dirs::data_local_dir() {
        let entry = ENTRIES.fetch_add(1, Ordering::Relaxed);
        let _ = write_entry(&dir.join("bloom"), entry, detail);
    }
    notify(notice);
}

fn notify(notice: &'static str) {
    *NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = Some(notice);
    WAKE.notify_one();
}

/// The first entry of a run replaces the previous run's log.
fn write_entry(dir: &Path, entry: usize, detail: &str) -> std::io::Result<()> {
    if entry >= MAX_ENTRIES {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(entry == 0)
        .append(entry > 0)
        .open(dir.join("gpu.log"))?;
    writeln!(file, "{detail}\n")
}

/// Every notice from now on, for the app's subscription.
pub fn notices() -> impl futures::Stream<Item = &'static str> {
    futures::stream::unfold((), |()| async {
        loop {
            WAKE.notified().await;
            let notice = NOTICE.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(notice) = notice {
                return Some((notice, ()));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[test]
    fn a_run_replaces_the_old_log_and_stops_at_the_limit() {
        let dir = std::env::temp_dir().join(format!("bloom-gpu-log-{}", std::process::id()));
        write_entry(&dir, 0, "old run").unwrap();
        for i in 0..MAX_ENTRIES + 5 {
            write_entry(&dir, i, &format!("error {i}")).unwrap();
        }
        let log = std::fs::read_to_string(dir.join("gpu.log")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let lines: Vec<&str> = log.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines.len(), MAX_ENTRIES);
        assert_eq!(lines[0], "error 0");
    }

    #[test]
    fn a_notice_raised_before_anyone_listens_still_arrives() {
        notify("the GPU failed");
        let got = futures::executor::block_on(Box::pin(notices()).next());
        assert_eq!(got, Some("the GPU failed"));
    }
}
