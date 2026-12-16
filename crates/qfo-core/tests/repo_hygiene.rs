//! Repository-wide hygiene checks that are not about privacy.
//!
//! No source file may contain a literal Unicode bidirectional control
//! character ("Trojan Source", CVE-2021-42574): code that needs one builds it
//! from its code point (`\u{202e}`, `String.fromCodePoint(0x202e)`).

use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Folders that hold build output, dependencies or VCS data, not our sources.
const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "dist-mock",
    "gen",
    "corpus",
    "artifacts",
];

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            let name = entry.file_name();
            if !SKIP_DIRS.iter().any(|skip| name == *skip) {
                walk(&path, out);
            }
        } else if kind.is_file() {
            out.push(path);
        }
    }
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}'
    )
}

fn bidi_hits(label: &str, text: &str) -> Vec<String> {
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| {
            line.chars()
                .find(|&c| is_bidi_control(c))
                .map(|c| format!("{label}:{}: U+{:04X}", i + 1, u32::from(c)))
        })
        .collect()
}

#[test]
fn the_detector_finds_every_bidi_control() {
    for c in [
        '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}', '\u{200e}', '\u{200f}', '\u{061c}',
    ] {
        assert_eq!(
            bidi_hits("x", &format!("ok\nabc{c}def")),
            [format!("x:2: U+{:04X}", u32::from(c))]
        );
    }
    assert!(bidi_hits("x", "plain \u{65e5}\u{672c} text \u{1f600}").is_empty());
}

#[test]
fn no_literal_bidi_control_characters_in_the_repository() {
    let root = repo_root();
    let mut files = Vec::new();
    walk(&root, &mut files);
    assert!(
        files.len() > 50,
        "found only {} files under {}",
        files.len(),
        root.display()
    );
    let mut hits = Vec::new();
    for file in files {
        // Binary files (images, fixtures) are not text and cannot hide code.
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        let label = file
            .strip_prefix(&root)
            .unwrap_or(&file)
            .display()
            .to_string();
        hits.extend(bidi_hits(&label, &text));
    }
    assert!(
        hits.is_empty(),
        "literal bidi control characters (write them as escapes):\n{}",
        hits.join("\n")
    );
}
