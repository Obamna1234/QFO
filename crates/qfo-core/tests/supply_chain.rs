//! Guards for the rules "nothing QFO handles is ever run" and "what CI
//! downloads is checked before it runs" (owner's security rules, January
//! 2027). They read the repository's own files, like `privacy_guard.rs`.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"))
}

fn files_in(rel: &str, ext: &str, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}")) {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        if p.is_dir() {
            files_in(&format!("{rel}/{name}"), ext, out);
        } else if p.extension().is_some_and(|x| x == ext) {
            out.push(p);
        }
    }
}

/// Ways to start a program, open a file with the system, or load code.
const LAUNCHERS: &[&str] = &[
    "std::process::Command",
    "process::{",
    "Command::new",
    "CommandExt",
    "open::that",
    "opener::",
    "ShellExecute",
    "CreateProcess",
    "WinExec",
    "posix_spawn",
    "libc::exec",
    "libc::system",
    "libc::dlopen",
    "libloading",
    "LoadLibrary",
    "NSWorkspace",
    "xdg-open",
    "tauri_plugin_shell",
    "tauri_plugin_opener",
    "tauri_plugin_updater",
];

fn launcher_hits(label: &str, text: &str) -> Vec<String> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim_start().starts_with("//"))
        .flat_map(|(i, l)| {
            LAUNCHERS
                .iter()
                .filter(move |w| l.contains(**w))
                .map(move |w| (i, *w))
        })
        .map(|(i, w)| format!("{label}:{}: {w}", i + 1))
        .collect()
}

#[test]
fn qfo_never_starts_programs_or_opens_files_with_the_system() {
    assert_eq!(
        launcher_hits("x", "// Command::new\nlet c = Command::new(p);"),
        ["x:2: Command::new"]
    );
    let mut files = Vec::new();
    for dir in [
        "crates/qfo-core/src",
        "crates/qfo-devices/src",
        "crates/qfo-log/src",
        "crates/qfo-cli/src",
        "src-tauri/src",
    ] {
        files_in(dir, "rs", &mut files);
    }
    assert!(files.len() > 30, "only {} sources", files.len());
    let hits: Vec<String> = files
        .iter()
        .flat_map(|f| launcher_hits(&f.display().to_string(), &fs::read_to_string(f).unwrap()))
        .collect();
    assert!(hits.is_empty(), "{hits:#?}");
}

/// No archive, process-launching or self-update crate is a direct
/// dependency: QFO unpacks nothing and installs nothing.
#[test]
fn no_archive_or_updater_dependencies() {
    for manifest in [
        "Cargo.toml",
        "crates/qfo-core/Cargo.toml",
        "crates/qfo-devices/Cargo.toml",
        "crates/qfo-log/Cargo.toml",
        "crates/qfo-cli/Cargo.toml",
        "src-tauri/Cargo.toml",
    ] {
        for line in read(manifest).lines() {
            let name = line
                .split(['=', '.'])
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches('"');
            for banned in [
                "zip",
                "tar",
                "unrar",
                "sevenz-rust",
                "compress-tools",
                "self_update",
                "self-replace",
                "open",
                "opener",
                "libloading",
                "tauri-plugin-shell",
                "tauri-plugin-opener",
                "tauri-plugin-updater",
            ] {
                assert_ne!(name, banned, "{manifest}: {line}");
            }
        }
    }
}

/// Byte offset of `needle` in `text`.
fn at(text: &str, needle: &str) -> usize {
    text.find(needle)
        .unwrap_or_else(|| panic!("missing: {needle}"))
}

#[test]
fn the_edge_driver_is_checked_before_it_is_unpacked_and_run() {
    let s = read(".github/scripts/install-e2e-tools.sh");
    let expected = at(&s, "winget-sha256.sh\" \"$dir/edgedriver.yaml\" \"$url\"");
    let download = at(&s, "-o \"$dir/edgedriver.zip\" \"$url\"");
    let compare = at(&s, "if [ \"$actual\" != \"$expected\" ]; then");
    let unpack = at(&s, "Expand-Archive -LiteralPath");
    let signature = at(&s, "$(QFO_EXE=\"$exe\" powershell");
    let first_run = at(&s, "\"$dir/msedgedriver.exe\" --version");
    assert!(expected < download && download < compare && compare < unpack);
    assert!(unpack < signature && signature < first_run);
}

#[test]
fn minisign_is_pinned_and_checked_before_it_is_unpacked() {
    let s = read(".github/scripts/install-minisign.sh");
    let pin = s
        .lines()
        .find_map(|l| l.strip_prefix("SHA256="))
        .expect("pinned SHA-256");
    assert!(pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(at(&s, "sha256sum -c --quiet -") < at(&s, "tar -xzf"));
    let wf = read(".github/workflows/release-signing-test.yml");
    assert!(wf.contains("bash .github/scripts/install-minisign.sh"));
}

/// Scripts download over HTTPS only, and with a size cap.
#[test]
fn ci_script_downloads_are_https_and_capped() {
    let mut files = Vec::new();
    files_in(".github/scripts", "sh", &mut files);
    let mut downloads = 0;
    for f in files {
        for line in fs::read_to_string(&f).unwrap().lines() {
            let l = line.trim_start();
            if l.starts_with('#') || !(l.contains("curl ") || l.contains("wget ")) {
                continue;
            }
            downloads += 1;
            for want in [
                "--proto '=https'",
                "--proto-redir '=https'",
                "--max-filesize",
            ] {
                assert!(l.contains(want), "{}: no {want}: {l}", f.display());
            }
        }
    }
    assert_eq!(downloads, 3, "a new download needs a checksum: see above");
}

/// Dependabot waits before proposing a new release, for every ecosystem.
#[test]
fn dependabot_keeps_its_cooldowns() {
    let text = read(".github/dependabot.yml");
    let entries: Vec<&str> = text.split("- package-ecosystem:").skip(1).collect();
    assert!(entries.len() >= 3, "{} ecosystems", entries.len());
    for e in entries {
        let days: u32 = at_days(e);
        assert!(days >= 7, "cooldown shorter than 7 days:{e}");
    }
}

fn at_days(entry: &str) -> u32 {
    entry
        .split("default-days:")
        .nth(1)
        .and_then(|r| r.trim_start().split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no cooldown:{entry}"))
}

/// The manifest reader takes only the hash right after the exact URL.
#[cfg(target_os = "linux")]
#[test]
fn the_published_hash_is_read_strictly() {
    let t = tempfile::tempdir().unwrap();
    let file = t.path().join("m.yaml");
    let url = "https://msedgedriver.microsoft.com/1.2.3.4/edgedriver_win64.zip";
    let (a, b) = ("A".repeat(64), "B".repeat(64));
    let hash_of = |text: &str| {
        fs::write(&file, text).unwrap();
        let out = std::process::Command::new("bash")
            .arg(root().join(".github/scripts/winget-sha256.sh"))
            .arg(&file)
            .arg(url)
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8(out.stdout).unwrap().trim().to_string())
    };
    let entry = |u: &str, h: &str| {
        format!("- Architecture: x64\n  InstallerUrl: {u}\n  InstallerSha256: {h}\n")
    };
    let other = entry(
        "https://msedgedriver.microsoft.com/1.2.3.4/edgedriver_win32.zip",
        &a,
    );
    let good = format!("{other}{}", entry(url, &b));
    assert_eq!(hash_of(&good), Some("b".repeat(64)));
    assert_eq!(hash_of(&good.replace('\n', "\r\n")), Some("b".repeat(64)));
    for bad in [
        String::new(),
        other.clone(),
        entry(url, "BBBB"),
        entry(url, &"Z".repeat(64)),
        entry(&format!("{url}.evil"), &b),
        format!("{}{}", entry(url, &a), entry(url, &b)),
        format!("  InstallerUrl: {url}\n{other}"),
    ] {
        assert_eq!(hash_of(&bad), None, "{bad}");
    }
}
