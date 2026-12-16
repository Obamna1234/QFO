//! Guard (finding S0): no user data reaches the activity log as free text.
//!
//! QFO's messages are typed (`qfo_core::Msg`, `qfo_log::Entry`): its own
//! words are `&'static str`, and names, paths, tags and devices are fields
//! of their kind. Free text, which the scrubber can only treat
//! conservatively, is kept for what QFO does not control: an error message
//! from the system or a device, a panic message. This test lists every
//! place in QFO's own code that makes free text, so a new one cannot slip
//! in unnoticed: add it to `ALLOWED` only if it can never hold a name QFO
//! knows as a typed value.

use std::fs;
use std::path::{Path, PathBuf};

/// What makes free text for the log.
const PATTERNS: &[&str] = &[
    ".sys(",
    "Msg::system(",
    "Detail::System(",
    ".text(",
    ".fix_text(",
    "Box::leak(",
];

/// `(file, text on the line or the two before it, why it is free text)`.
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "crates/qfo-core/src/error.rs",
        "Msg::new().sys(s)",
        "Msg::system itself",
    ),
    (
        "crates/qfo-core/src/error.rs",
        "self.push(Detail::System(s.to_string()))",
        "Msg::sys itself",
    ),
    (
        "crates/qfo-core/src/error.rs",
        "None => self.sys(e),",
        "Msg::io: an I/O error QFO did not make (the system's text)",
    ),
    (
        "crates/qfo-core/src/error.rs",
        "| Detail::System(s) => f.write_str(s)?,",
        "shown in the interface, not logged",
    ),
    (
        "crates/qfo-core/src/journal.rs",
        "the resume journal is damaged: ",
        "a JSON parse error",
    ),
    (
        "crates/qfo-core/src/queue.rs",
        "the queue file is not valid: ",
        "a JSON parse error (twice)",
    ),
    (
        "crates/qfo-log/src/entry.rs",
        "D::System(s) => self.text(s.clone()),",
        "Entry::msg: system text stays free text",
    ),
    (
        "crates/qfo-log/src/panic.rs",
        ".text(msg)",
        "a panic message",
    ),
    (
        "crates/qfo-log/src/panic.rs",
        ".text(name.to_string())",
        "a thread name (QFO's own, or a library's)",
    ),
    (
        "src-tauri/src/activity.rs",
        ".text(v.fs.clone())",
        "a file system's type from the system (\"exfat\")",
    ),
    (
        "src-tauri/src/commands.rs",
        "internal error: ",
        "an internal error (a failed background task)",
    ),
    (
        "src-tauri/src/commands.rs",
        "cannot copy to the clipboard: ",
        "the clipboard's error",
    ),
    (
        "src-tauri/src/app.rs",
        "cannot start the transfer: ",
        "the system's error when a thread cannot start",
    ),
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("list dir") {
        let p = entry.expect("entry").path();
        if p.is_dir() {
            collect(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(p);
        }
    }
}

/// QFO's own non-test sources, without the scrubber (which works on free
/// text by design).
fn sources() -> Vec<(String, String)> {
    let root = repo_root();
    let mut files = Vec::new();
    for c in ["qfo-core", "qfo-devices", "qfo-log", "qfo-cli"] {
        collect(&root.join("crates").join(c).join("src"), &mut files);
    }
    collect(&root.join("src-tauri/src"), &mut files);
    let skip = [
        "crates/qfo-log/src/scrub.rs",
        "crates/qfo-log/src/find.rs",
        "crates/qfo-log/src/vocab.rs",
        "crates/qfo-log/src/redact.rs",
    ];
    let mut out = Vec::new();
    for f in files {
        let rel = f
            .strip_prefix(&root)
            .expect("inside the repo")
            .to_string_lossy()
            .replace('\\', "/");
        if skip.contains(&rel.as_str()) || rel.ends_with("_tests.rs") || rel.contains("/tests/") {
            continue;
        }
        // Windows checkouts may use CRLF line endings.
        let text = fs::read_to_string(&f)
            .expect("read source")
            .replace("\r\n", "\n");
        // Unit tests at the end of a file are not shipped.
        let shipped = match text.find("#[cfg(test)]\nmod tests") {
            Some(i) => text[..i].to_string(),
            None => text,
        };
        out.push((rel, shipped));
    }
    out.sort();
    out
}

#[test]
fn free_text_reaches_the_log_only_where_listed() {
    let mut used = vec![false; ALLOWED.len()];
    let mut bad = Vec::new();
    for (rel, text) in sources() {
        let lines: Vec<&str> = text.lines().collect();
        for (n, line) in lines.iter().enumerate() {
            if !PATTERNS.iter().any(|p| line.contains(p)) {
                continue;
            }
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            let context = lines[n.saturating_sub(2)..=n].join(" ");
            match ALLOWED
                .iter()
                .position(|(f, needle, _)| *f == rel && context.contains(needle))
            {
                Some(i) => used[i] = true,
                None => bad.push(format!("{rel}:{}: {}", n + 1, line.trim())),
            }
        }
    }
    assert!(
        bad.is_empty(),
        "free text for the log outside the allow-list (pass names, paths, tags and \
         devices as typed fields instead):\n{}",
        bad.join("\n")
    );
    let stale: Vec<_> = ALLOWED
        .iter()
        .zip(&used)
        .filter(|(_, u)| !**u)
        .map(|((f, n, _), _)| format!("{f}: {n}"))
        .collect();
    assert!(
        stale.is_empty(),
        "allow-list entries no longer used: {stale:?}"
    );
}

#[test]
fn the_guard_sees_free_text() {
    let line = "    Entry::error().text(format!(\"cannot open {name}\"))";
    assert!(PATTERNS.iter().any(|p| line.contains(p)));
}
