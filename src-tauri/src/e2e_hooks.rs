//! Test hooks for the end-to-end UI tests (`e2e/`), compiled only with the
//! `e2e-hooks` feature, and never into a release build (see the
//! `compile_error!` below and `release_builds_have_no_test_hooks`).
//!
//! A WebDriver can click QFO's buttons but cannot drive the operating
//! system's file dialogs, and Xvfb has no window manager to close a window
//! the way a user does. With `QFO_E2E_DIR` set to a folder the test owns:
//!
//! - `pick.txt`: the answer to the next file dialog, one path per line
//!   (several lines for "Add files"). It is used once, then renamed. No
//!   file means the user cancelled the dialog.
//! - `confirm.txt`: `ok` answers QFO's yes-or-no questions with OK;
//!   anything else, or no file, with Cancel.
//! - `close.request`: when it appears, the main window is asked to close,
//!   exactly as if the user clicked its close button (Tauri sends the same
//!   close request event first).
//! - `data/`: used instead of the app's data folder, so a test run never
//!   touches a real user's session or journals.
//! - `dialogs.log`: every dialog the hooks answered, for the test report,
//!   and what the interface got when it asked for the last transfer.
//!
//! Without `QFO_E2E_DIR` the hooks do nothing and the real dialogs open.

#[cfg(not(debug_assertions))]
compile_error!("the e2e-hooks feature is for test builds only: never build a release with it");

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The environment variable that turns the hooks on.
pub const ENV: &str = "QFO_E2E_DIR";

fn dir() -> Option<PathBuf> {
    std::env::var_os(ENV)
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
}

fn note(dir: &Path, line: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("dialogs.log"))
    {
        let _ = writeln!(f, "{line}");
    }
}

/// The app data folder to use instead of the real one, if the hooks are on.
pub fn data_dir() -> Option<PathBuf> {
    let d = dir()?.join("data");
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}

/// The test's answer to a file dialog: `None` if the hooks are off (the
/// real dialog opens), `Some(paths)` otherwise (empty: cancelled).
pub fn pick(title: &str) -> Option<Vec<PathBuf>> {
    let dir = dir()?;
    let file = dir.join("pick.txt");
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    if !text.is_empty() {
        // Used once: the next dialog needs a new answer.
        let used = (0..)
            .map(|n| dir.join(format!("pick.used-{n}.txt")))
            .find(|p| !p.exists())
            .unwrap_or_else(|| dir.join("pick.used.txt"));
        let _ = std::fs::rename(&file, used);
    }
    let paths: Vec<PathBuf> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect();
    note(&dir, &format!("dialog {title:?}: {} path(s)", paths.len()));
    Some(paths)
}

/// The test's answer to a yes-or-no question, if the hooks are on.
pub fn confirm(title: &str) -> Option<bool> {
    let dir = dir()?;
    let ok = std::fs::read_to_string(dir.join("confirm.txt"))
        .map(|t| t.trim() == "ok")
        .unwrap_or(false);
    note(
        &dir,
        &format!("question {title:?}: {}", if ok { "OK" } else { "Cancel" }),
    );
    Some(ok)
}

/// Notes what the interface got when it asked for the last transfer (it
/// does on every load): after its web process is stopped, the test sees
/// that the reloaded interface found the transfer (finding C1-M3).
pub fn note_snapshot(state: &str) {
    if let Some(dir) = dir() {
        note(&dir, &format!("transfer snapshot: {state}"));
    }
}

/// Closes the main window, as its close button does, whenever the test
/// asks for it.
pub fn watch_close_requests<R: tauri::Runtime>(app: tauri::AppHandle<R>) {
    use tauri::Manager;
    let Some(dir) = dir() else {
        return;
    };
    eprintln!("QFO: end-to-end test hooks are on ({ENV})");
    let _ = std::thread::Builder::new()
        .name("qfo-e2e-close".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(200));
            let request = dir.join("close.request");
            if request.exists() && std::fs::remove_file(&request).is_ok() {
                note(&dir, "close requested");
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.close();
                }
            }
        });
}
