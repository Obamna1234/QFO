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

fn workflow(name: &str) -> String {
    fs::read_to_string(repo_root().join(".github/workflows").join(name))
        .unwrap_or_else(|e| panic!("cannot read workflow {name}: {e}"))
}

/// Lines that are YAML, not comments.
fn yaml_code_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
}

#[test]
fn release_workflow_builds_only_the_pushed_tag_without_caches() {
    let release = workflow("release.yml");
    let code: Vec<&str> = yaml_code_lines(&release).collect();
    // Only a pushed tag starts it: no hand-started run for an arbitrary ref,
    // and never a pull request trigger.
    for banned in [
        "workflow_dispatch",
        "workflow_run:",
        "pull_request",
        "schedule:",
    ] {
        assert!(
            !code.iter().any(|line| line.contains(banned)),
            "release.yml must not trigger on {banned}"
        );
    }
    // Every checkout is the run's own commit: no `ref:` from inputs or job outputs.
    assert!(
        !code
            .iter()
            .any(|line| line.trim_start().starts_with("ref:")),
        "release.yml checks out only github.sha (no `ref:`)"
    );
    // No cache is read or written.
    for line in &code {
        let lower = line.to_ascii_lowercase();
        assert!(
            !(lower.contains("cache") && !lower.contains("cache-poisoning")),
            "release.yml must use no cache: {line}"
        );
    }
}

#[test]
fn no_workflow_runs_pull_request_code_with_secrets() {
    let dir = repo_root().join(".github/workflows");
    let mut count = 0;
    for entry in fs::read_dir(&dir).expect("workflows folder").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.ends_with(".yml") || name.ends_with(".yaml")) {
            continue;
        }
        count += 1;
        let text = workflow(&name);
        assert!(
            !yaml_code_lines(&text).any(|line| line.contains("pull_request_target")),
            "{name} triggers on pull_request_target"
        );
        assert!(
            !yaml_code_lines(&text).any(|line| line.contains("secrets: inherit")),
            "{name} passes secrets: inherit"
        );
    }
    assert!(count > 3, "found only {count} workflows");
}

/// CodeQL leaves out only the e2e/ test harness (CI-3); anything more needs
/// the owner's approval, and this test makes such a change visible.
#[test]
fn codeql_ignores_only_the_e2e_harness() {
    let config = fs::read_to_string(repo_root().join(".github/codeql/codeql-config.yml"))
        .expect("CodeQL config");
    let code: Vec<&str> = yaml_code_lines(&config)
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(
        code,
        ["name: QFO CodeQL config", "paths-ignore:", "- e2e"],
        "CodeQL config changed: only e2e/ may be left out"
    );
    assert!(workflow("codeql.yml").contains("config-file: ./.github/codeql/codeql-config.yml"));
}

/// The Linux packages install one udev rule, and it stays narrow: whole USB
/// devices with an MTP or PTP interface, access for the signed-in user only
/// (`uaccess`). No mode, group, owner or program can sneak in.
#[test]
fn the_linux_udev_rule_stays_narrow() {
    let rule = fs::read_to_string(repo_root().join("src-tauri/linux/69-qfo-mtp.rules"))
        .expect("udev rule");
    let code: Vec<&str> = rule
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    assert!(!code.is_empty());
    for line in &code {
        for banned in [
            "MODE",
            "GROUP",
            "OWNER",
            "RUN",
            "PROGRAM",
            "IMPORT",
            "SYMLINK",
            "NAME",
            "OPTIONS",
            "ATTR{authorized",
            "ENV{ID_MTP",
            "0666",
            "plugdev",
        ] {
            assert!(!line.contains(banned), "udev rule uses {banned}: {line}");
        }
        assert!(
            line.starts_with("LABEL=\"qfo_mtp_end\"")
                || line.contains("GOTO=\"qfo_mtp_end\"")
                || line.contains("TAG+=\"uaccess\""),
            "every rule either skips to the end or adds uaccess: {line}"
        );
    }
    assert!(code.contains(&"SUBSYSTEM!=\"usb\", GOTO=\"qfo_mtp_end\""));
    assert!(code.contains(&"ENV{DEVTYPE}!=\"usb_device\", GOTO=\"qfo_mtp_end\""));
    // The .deb and the .rpm install it, and nothing else.
    let conf: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(repo_root().join("src-tauri/tauri.conf.json"))
            .expect("tauri.conf.json"),
    )
    .expect("json");
    for kind in ["deb", "rpm"] {
        let files = &conf["bundle"]["linux"][kind]["files"];
        assert_eq!(
            files,
            &serde_json::json!({"/usr/lib/udev/rules.d/69-qfo-mtp.rules": "linux/69-qfo-mtp.rules"}),
            "{kind} files"
        );
        for script in [
            "preInstallScript",
            "postInstallScript",
            "preRemoveScript",
            "postRemoveScript",
        ] {
            assert!(
                conf["bundle"]["linux"][kind].get(script).is_none(),
                "{kind} {script}"
            );
        }
    }
}
