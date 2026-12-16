//! Crashes: a panic hook that records a crash entry in the log. It replaces
//! Rust's default hook, which prints the panic message (which may hold a
//! path or a file name) to the terminal; QFO's hook prints only a fixed
//! line and keeps the message in the log, where it is scrubbed before it
//! can be copied.

use crate::entry::Entry;
use crate::log::Log;
use std::panic::PanicHookInfo;
use std::sync::{Arc, OnceLock};

/// The code of a crash entry.
pub const CRASH_CODE: &str = "QFO-E900";
const CRASH_FIX: &str =
    "QFO hit an internal error. Copy the log and report it; restart QFO if it stops responding.";

static LOG: OnceLock<Arc<Log>> = OnceLock::new();

/// The crash entry for a panic.
pub fn crash_entry(info: &PanicHookInfo<'_>) -> Entry {
    let payload = info.payload();
    let msg = payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".to_string());
    let thread = std::thread::current();
    let mut e = Entry::error()
        .code(CRASH_CODE)
        .t("Crash (internal error): ")
        .text(msg);
    if let Some(loc) = info.location() {
        // The file is a path on the computer QFO was built on: only its
        // name is kept.
        e = e.t(" at ").source(loc.file(), loc.line());
    }
    if let Some(name) = thread.name() {
        e = e.t(" in thread ").text(name.to_string());
    }
    e.fix(CRASH_FIX)
}

/// Records every panic in `log` from now on. Only the first call counts.
pub fn install_panic_hook(log: Arc<Log>) {
    if LOG.set(log).is_err() {
        return;
    }
    std::panic::set_hook(Box::new(|info| {
        let recorded = LOG
            .get()
            .map(|l| l.try_record(crash_entry(info)))
            .unwrap_or(false);
        // Never the message itself: it may hold personal data.
        let line = if recorded {
            "QFO: internal error (QFO-E900). Details are in Settings > Troubleshooting.\n"
        } else {
            "QFO: internal error (QFO-E900).\n"
        };
        let _ = std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes());
    }));
}
