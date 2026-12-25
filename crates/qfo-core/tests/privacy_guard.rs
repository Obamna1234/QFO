//! Privacy guard tests (UniFetcher `PrivacyGuardTest` pattern).
//!
//! These read the repository's own files and fail the build if a privacy or
//! security rule is broken: an unexpected Tauri permission or plugin, a
//! networking crate in the desktop dependency graph, an analytics/telemetry/HTTP
//! npm package, a loosened CSP, or any clipboard *read* permission.
//!
//! Changing an allow-list here is a security decision: it needs the owner's
//! approval and a note in the pull request explaining why.

use serde_json::Value;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- allow-lists

/// The only permissions any capability file may grant.
/// No clipboard permission at all: the owner approved
/// `clipboard-manager:allow-write-text` for milestone 5, but the Copy log
/// command writes the clipboard from Rust, so the webview needs none
/// (see `capabilities_grant_no_clipboard_permission`).
/// `dialog:allow-open` was removed with the owner's approval (December
/// 2026): file dialogs are opened from Rust, never by the webview.
const ALLOWED_PERMISSIONS: &[&str] = &["core:default"];

/// Plugins that may be configured in `tauri.conf.json` (`plugins` section).
const ALLOWED_CONF_PLUGINS: &[&str] = &["dialog"];

/// `tauri-plugin-*` crates allowed anywhere in `Cargo.lock`.
/// `tauri-plugin-fs` is a dependency of `tauri-plugin-dialog`; it grants
/// nothing unless an `fs:` permission is added, which the allow-list forbids.
/// `tauri-plugin-clipboard-manager` (approved for milestone 5: "Clipboard:
/// Tauri clipboard plugin, write-text permission only") is used from Rust
/// only, in the Copy log command; its commands are not granted to the
/// webview.
const ALLOWED_PLUGIN_CRATES: &[&str] = &[
    "tauri-plugin-dialog",
    "tauri-plugin-fs",
    "tauri-plugin-clipboard-manager",
];

/// Clipboard *read* APIs (Rust, the plugin's JavaScript API, the browser's)
/// that must never appear in QFO's own code, and other ways to reach the
/// clipboard that QFO does not use.
const CLIPBOARD_READ_APIS: &[&str] = &[
    "read_text",
    "read_image",
    "readText",
    "readImage",
    "get_text",
    "get_image",
    "navigator.clipboard",
    "clipboardData",
    "execCommand",
    "plugin-clipboard",
    "plugin:clipboard",
    "arboard",
    "ClipboardEvent",
    "onpaste",
    "\"paste\"",
];

/// The one function allowed to write the clipboard.
const CLIPBOARD_WRITER: (&str, &str) = ("src-tauri/src/commands.rs", "copy_log");

/// `@tauri-apps/plugin-*` npm packages allowed in `package.json`.
/// None: the interface opens no dialog itself (`@tauri-apps/plugin-dialog`
/// was removed with `dialog:allow-open`).
const ALLOWED_PLUGIN_PACKAGES: &[&str] = &[];

/// Networking crates that must never be part of the desktop app, matched by
/// exact name, prefix, suffix or substring (see `is_banned_crate`). Mirrored as
/// explicit names in `deny.toml` `[bans]`.
const BANNED_CRATES_EXACT: &[&str] = &[
    "native-tls",
    "h2",
    "h3",
    "ws",
    "ureq",
    "isahc",
    "surf",
    "attohttpc",
];
const BANNED_CRATE_PREFIXES: &[&str] = &[
    "hyper",
    "rustls",
    "openssl",
    "websocket",
    "quinn",
    "reqwest",
    "curl",
    "h3-",
    "ureq-",
    "isahc-",
    "surf-",
];
const BANNED_CRATE_SUFFIXES: &[&str] = &["-tls"];
const BANNED_CRATE_SUBSTRINGS: &[&str] = &["tungstenite"];

/// Crates that may only appear as *transitive* dependencies (e.g. `socket2`
/// under tokio), never as a direct dependency of a workspace crate.
const BANNED_DIRECT_CRATES: &[&str] = &["socket2"];

/// Networking APIs that must not appear in QFO's own Rust source.
const BANNED_SOURCE_PATTERNS: &[&str] = &[
    "std::net",
    "core::net",
    "tokio::net",
    "async_std::net",
    "TcpStream",
    "TcpListener",
    "UdpSocket",
    "UnixStream",
    "UnixListener",
    "UnixDatagram",
    // Raw sockets of any kind, e.g. netlink (device hot-plug events).
    "libc::socket",
    "AF_NETLINK",
    // nusb's hot-plug watcher opens a netlink socket on Linux; phones are
    // found by polling the USB device list instead.
    "watch_devices",
    "nusb::hotplug",
    // Sockets through other crates, and their constants (finding SL4).
    "NETLINK",
    "SOCK_RAW",
    "SOCK_STREAM",
    "SOCK_DGRAM",
    "SOCK_SEQPACKET",
    "rustix::net",
    "nix::sys::socket",
    "socketpair",
];

/// Identifier prefixes that must not appear in QFO's own Rust source:
/// address and protocol families of every kind (`AF_INET`, `PF_NETLINK`,
/// `PF_PACKET`...), whichever crate they come from.
const BANNED_IDENT_PREFIXES: &[&str] = &["AF_", "PF_"];

/// tokio features that pull in networking.
const BANNED_TOKIO_FEATURES: &[&str] = &["net", "full"];

/// Dependency edges that are skipped when looking for banned crates, because
/// the dependency only exists on mobile targets (Android/iOS), which QFO does
/// not build. `Cargo.lock` records every target, so these show up there.
/// The skip is by name only; `tauri_features_enable_no_tls` makes sure QFO does
/// not switch on tauri's TLS features, and `cargo deny check bans` (which
/// resolves the graph for the desktop targets in `deny.toml`) is the
/// target-aware backstop that would catch reqwest on a desktop target.
/// Each entry was checked by hand against the parent crate's `Cargo.toml`:
/// - tauri 2.x: `reqwest` is under
///   `[target.'cfg(any(target_os = "android", all(target_vendor = "apple", not(target_os = "macos"))))']`.
const MOBILE_ONLY_EDGES: &[(&str, &str)] = &[("tauri", "reqwest")];

/// Analytics, telemetry and HTTP-client npm packages that must never be used.
const BANNED_NPM: &[&str] = &[
    "axios",
    "node-fetch",
    "posthog",
    "sentry",
    "mixpanel",
    "segment",
    "amplitude",
    "google-analytics",
    "ga",
    "plausible",
];

/// The only sources the webview may connect to (Tauri IPC).
const ALLOWED_CONNECT_SRC: &[&str] = &["ipc:", "http://ipc.localhost"];

// ------------------------------------------------------------------- helpers

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    let path = repo_root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

fn read_json(rel: &str) -> Value {
    serde_json::from_str(&read(rel)).unwrap_or_else(|e| panic!("{rel} is not valid JSON: {e}"))
}

/// Every permission identifier in a capability document (strings or
/// `{ "identifier": ... }` objects).
fn capability_permissions(cap: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(perms) = cap.get("permissions").and_then(Value::as_array) {
        for p in perms {
            match p {
                Value::String(s) => out.push(s.clone()),
                Value::Object(o) => out.push(
                    o.get("identifier")
                        .and_then(Value::as_str)
                        .unwrap_or("<permission object without identifier>")
                        .to_string(),
                ),
                other => out.push(format!("<unexpected permission entry {other}>")),
            }
        }
    }
    out
}

fn is_clipboard_permission(permission: &str) -> bool {
    permission.to_ascii_lowercase().starts_with("clipboard")
}

fn is_clipboard_read(permission: &str) -> bool {
    let p = permission.to_ascii_lowercase();
    p.starts_with("clipboard-manager:allow-read") || p.starts_with("clipboard-manager:read")
}

/// The tokens of one CSP directive, or `None` if the directive is missing.
fn csp_directive(csp: &str, name: &str) -> Option<Vec<String>> {
    csp.split(';').find_map(|d| {
        let mut parts = d.split_whitespace();
        (parts.next()? == name).then(|| parts.map(str::to_string).collect())
    })
}

fn connect_src_problems(csp: &str) -> Vec<String> {
    match csp_directive(csp, "connect-src") {
        None => vec!["CSP has no connect-src directive".into()],
        Some(tokens) => tokens
            .into_iter()
            .filter(|t| !ALLOWED_CONNECT_SRC.contains(&t.as_str()))
            .map(|t| format!("connect-src allows {t}"))
            .collect(),
    }
}

fn is_banned_npm(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    BANNED_NPM.iter().any(|b| {
        n == *b
            || n.starts_with(&format!("@{b}/"))
            || n.starts_with(&format!("{b}-"))
            || (b.len() >= 6 && n.contains(b))
    })
}

/// Package name -> dependency names, from a `Cargo.lock`.
fn lock_graph(lock: &str) -> (HashMap<String, BTreeSet<String>>, Vec<String>) {
    let mut graph: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut roots = Vec::new();
    for block in lock.split("[[package]]").skip(1) {
        let mut name = None;
        let mut has_source = false;
        let mut deps = BTreeSet::new();
        let mut in_deps = false;
        for line in block.lines().map(str::trim) {
            if let Some(v) = line.strip_prefix("name = ") {
                name = Some(v.trim_matches('"').to_string());
            } else if line.starts_with("source = ") {
                has_source = true;
            } else if line.starts_with("dependencies = [") {
                in_deps = true;
            } else if in_deps && line.starts_with(']') {
                in_deps = false;
            } else if in_deps {
                let dep = line.trim_matches(|c| c == '"' || c == ',');
                if let Some(n) = dep.split_whitespace().next() {
                    deps.insert(n.to_string());
                }
            }
        }
        let name = name.expect("Cargo.lock package without a name");
        if !has_source {
            roots.push(name.clone()); // workspace member
        }
        graph.entry(name).or_default().extend(deps);
    }
    (graph, roots)
}

/// Banned crates reachable from the workspace, with the path that reaches them.
fn banned_crates_reachable(lock: &str) -> Vec<String> {
    let (graph, roots) = lock_graph(lock);
    let mut parent: HashMap<String, String> = HashMap::new();
    let mut queue: VecDeque<String> = roots.iter().cloned().collect();
    let mut seen: BTreeSet<String> = roots.into_iter().collect();
    let mut found = Vec::new();
    while let Some(pkg) = queue.pop_front() {
        if is_banned_crate(&pkg) {
            let mut path = vec![pkg.clone()];
            let mut cur = &pkg;
            while let Some(p) = parent.get(cur) {
                path.push(p.clone());
                cur = p;
            }
            path.reverse();
            found.push(path.join(" -> "));
        }
        for dep in graph.get(&pkg).into_iter().flatten() {
            if MOBILE_ONLY_EDGES.contains(&(pkg.as_str(), dep.as_str())) {
                continue;
            }
            if seen.insert(dep.clone()) {
                parent.insert(dep.clone(), pkg.clone());
                queue.push_back(dep.clone());
            }
        }
    }
    found
}

fn is_banned_crate(name: &str) -> bool {
    BANNED_CRATES_EXACT.contains(&name)
        || BANNED_CRATE_PREFIXES.iter().any(|p| name.starts_with(p))
        || BANNED_CRATE_SUFFIXES.iter().any(|s| name.ends_with(s))
        || BANNED_CRATE_SUBSTRINGS.iter().any(|s| name.contains(s))
}

/// Direct dependencies of workspace crates that may only be transitive.
fn banned_direct_deps(lock: &str) -> Vec<String> {
    let (graph, roots) = lock_graph(lock);
    let mut found = Vec::new();
    for root in &roots {
        for dep in graph.get(root).into_iter().flatten() {
            if BANNED_DIRECT_CRATES.contains(&dep.as_str()) || is_banned_crate(dep) {
                found.push(format!("{root} -> {dep}"));
            }
        }
    }
    found
}

/// The identifiers in `line`, with the text before and after each.
fn idents(line: &str) -> Vec<(&str, &str, &str)> {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in line
        .char_indices()
        .chain(std::iter::once((line.len(), ' ')))
    {
        match (start, is_ident(c)) {
            (None, true) => start = Some(i),
            (Some(s), false) => {
                out.push((&line[..s], &line[s..i], &line[i..]));
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// Whether the identifier `socket` here is the socket function being
/// called, imported or renamed (not the word in a comment).
fn is_socket_use(before: &str, after: &str) -> bool {
    let before = before.trim_end();
    let after = after.trim_start();
    before.ends_with("::")
        || before.ends_with('{')
        || after.starts_with(['(', ',', '}', ';'])
        || after.starts_with("as ")
}

/// `file:line: pattern` for every banned networking API in `text`.
fn network_api_hits(label: &str, text: &str) -> Vec<String> {
    let mut hits = Vec::new();
    for (i, line) in text.lines().enumerate() {
        for pat in BANNED_SOURCE_PATTERNS {
            if line.contains(pat) {
                hits.push(format!("{label}:{}: {pat}", i + 1));
            }
        }
        for (before, id, after) in idents(line) {
            if let Some(p) = BANNED_IDENT_PREFIXES.iter().find(|p| id.starts_with(*p)) {
                hits.push(format!("{label}:{}: {p}*", i + 1));
            }
            if id == "socket" && is_socket_use(before, after) {
                hits.push(format!("{label}:{}: socket", i + 1));
            }
        }
    }
    // A path split over lines (`nusb::` then `watch_devices` on the next).
    let squashed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    for pat in BANNED_SOURCE_PATTERNS.iter().chain(&["socket("]) {
        if squashed.contains(pat) && !text.lines().any(|l| l.contains(pat)) {
            hits.push(format!("{label}: {pat} (split over lines)"));
        }
    }
    hits
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name != "target" && name != "node_modules" {
                collect_rs_files(&path, out);
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// QFO's own Rust source: `crates/**/*.rs` and `src-tauri/src/**/*.rs`,
/// without this guard file (which names the banned APIs on purpose).
fn own_rust_sources() -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect_rs_files(&repo_root().join("crates"), &mut files);
    collect_rs_files(&repo_root().join("src-tauri/src"), &mut files);
    let me = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/privacy_guard.rs")
        .canonicalize()
        .expect("guard file path");
    files.retain(|f| f.canonicalize().map(|c| c != me).unwrap_or(true));
    files.sort();
    files
}

/// The root `Cargo.toml` and every workspace member's `Cargo.toml`.
fn workspace_manifests() -> Vec<(String, String)> {
    let root = read("Cargo.toml");
    let mut out = Vec::new();
    let mut in_members = false;
    for line in root.lines().map(str::trim) {
        if line.starts_with("members") {
            in_members = true;
        }
        if in_members {
            for m in quoted_strings(line) {
                let rel = format!("{m}/Cargo.toml");
                out.push((rel.clone(), read(&rel)));
            }
            if line.contains(']') {
                in_members = false;
            }
        }
    }
    assert!(!out.is_empty(), "no workspace members found in Cargo.toml");
    out.insert(0, ("Cargo.toml".to_string(), root));
    out
}

/// Every "..." or '...' string on a TOML line.
fn quoted_strings(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<(char, String)> = None;
    for c in text.chars() {
        match &mut cur {
            Some((q, buf)) if c == *q => {
                out.push(std::mem::take(buf));
                cur = None;
            }
            Some((_, buf)) => buf.push(c),
            None if c == '"' || c == '\'' => cur = Some((c, String::new())),
            None => {}
        }
    }
    out
}

/// TOML split into logical statements (multi-line arrays and inline tables
/// joined), with `#` comments removed.
fn toml_statements(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if depth == 0 && line.starts_with('[') {
            out.push(line.to_string());
            continue;
        }
        depth += line.matches(['[', '{']).count() as i32;
        depth -= line.matches([']', '}']).count() as i32;
        cur.push_str(line);
        cur.push(' ');
        if depth <= 0 {
            out.push(std::mem::take(&mut cur));
            depth = 0;
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Places where a manifest turns on a networking tokio feature.
fn tokio_feature_problems(label: &str, manifest: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut section = String::new();
    for stmt in toml_statements(manifest) {
        if stmt.starts_with('[') {
            section = stmt
                .trim_matches(|c| c == '[' || c == ']')
                .replace(['"', '\''], "");
            continue;
        }
        let key = stmt
            .split('=')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches('"');
        let strings = quoted_strings(&stmt);
        let is_tokio = section.ends_with("dependencies.tokio")
            || (section.ends_with("dependencies")
                && (key == "tokio"
                    || key.starts_with("tokio.")
                    || stmt.replace(' ', "").contains("package=\"tokio\"")));
        for s in &strings {
            let bad_feature = is_tokio && BANNED_TOKIO_FEATURES.contains(&s.as_str());
            let bad_ref = BANNED_TOKIO_FEATURES
                .iter()
                .any(|f| *s == format!("tokio/{f}") || *s == format!("tokio?/{f}"));
            if bad_feature || bad_ref {
                problems.push(format!("{label} [{section}] enables tokio feature {s:?}"));
            }
        }
    }
    problems
}

/// tauri's TLS features (`native-tls*`, `rustls-tls*`) switched on in a manifest.
fn tls_feature_problems(label: &str, manifest: &str) -> Vec<String> {
    toml_statements(manifest)
        .iter()
        .flat_map(|stmt| quoted_strings(stmt))
        .filter(|s| {
            let f = s.rsplit('/').next().unwrap_or(s);
            f.starts_with("native-tls") || f.starts_with("rustls-tls")
        })
        .map(|s| format!("{label} enables TLS feature {s:?}"))
        .collect()
}

/// Paths of every `remote` key in a JSON document.
fn remote_keys(v: &Value, path: &str, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            for (k, child) in o {
                let p = format!("{path}/{k}");
                if k == "remote" {
                    out.push(p.clone());
                }
                remote_keys(child, &p, out);
            }
        }
        Value::Array(a) => {
            for (i, child) in a.iter().enumerate() {
                remote_keys(child, &format!("{path}/{i}"), out);
            }
        }
        _ => {}
    }
}

fn csp_unsafe_problems(csp: &str) -> Vec<String> {
    csp.split_whitespace()
        .filter(|t| t.to_ascii_lowercase().contains("unsafe"))
        .map(|t| format!("CSP allows {t}"))
        .collect()
}

fn capability_files() -> Vec<PathBuf> {
    let dir = repo_root().join("src-tauri/capabilities");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()))
        .map(|e| e.expect("dir entry").path())
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no capability files found");
    files
}

fn all_capability_permissions() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for f in capability_files() {
        let text = fs::read_to_string(&f).expect("read capability");
        let cap: Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{} is not valid JSON: {e}", f.display()));
        for p in capability_permissions(&cap) {
            out.push((f.display().to_string(), p));
        }
    }
    out
}

// --------------------------------------------------------------------- rules

#[test]
fn capabilities_are_json_only() {
    // Tauri also reads .toml capability files; keep everything in JSON so the
    // allow-list below sees every permission.
    for f in capability_files() {
        assert_eq!(
            f.extension().and_then(|e| e.to_str()),
            Some("json"),
            "unexpected file in src-tauri/capabilities: {}",
            f.display()
        );
    }
}

#[test]
fn capabilities_only_grant_allow_listed_permissions() {
    let bad: Vec<_> = all_capability_permissions()
        .into_iter()
        .filter(|(_, p)| !ALLOWED_PERMISSIONS.contains(&p.as_str()))
        .collect();
    assert!(
        bad.is_empty(),
        "permissions outside the allow-list: {bad:?}"
    );
}

#[test]
fn capabilities_never_read_the_clipboard() {
    let bad: Vec<_> = all_capability_permissions()
        .into_iter()
        .filter(|(_, p)| is_clipboard_read(p))
        .collect();
    assert!(bad.is_empty(), "clipboard read permissions: {bad:?}");
}

#[test]
fn capabilities_grant_no_clipboard_permission() {
    // The clipboard is written from Rust (the Copy log command), so the
    // webview gets no clipboard permission, not even write-text.
    let bad: Vec<_> = all_capability_permissions()
        .into_iter()
        .filter(|(_, p)| is_clipboard_permission(p))
        .collect();
    assert!(bad.is_empty(), "clipboard permissions: {bad:?}");
}

/// QFO's own interface code: `ui/src/**/*.{ts,svelte,js}`, without tests.
fn own_ui_sources() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in
            fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()))
        {
            let path = entry.expect("dir entry").path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path.is_dir() {
                if name != "node_modules" && name != "__tests__" {
                    walk(&path, out);
                }
            } else if [".ts", ".svelte", ".js"].iter().any(|e| name.ends_with(e)) {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(&repo_root().join("ui/src"), &mut files);
    files.sort();
    files
}

/// `file:line: api` for every clipboard read API in `text`.
fn clipboard_read_hits(label: &str, text: &str) -> Vec<String> {
    let mut hits = Vec::new();
    for (i, line) in text.lines().enumerate() {
        for api in CLIPBOARD_READ_APIS {
            if line.contains(api) {
                hits.push(format!("{label}:{}: {api}", i + 1));
            }
        }
    }
    hits
}

#[test]
fn nothing_reads_the_clipboard() {
    let mut files = own_rust_sources();
    files.extend(own_ui_sources());
    assert!(files.len() > 20, "too few sources found: {}", files.len());
    let mut hits = Vec::new();
    for f in &files {
        let text = fs::read_to_string(f).expect("read source");
        hits.extend(clipboard_read_hits(&f.display().to_string(), &text));
    }
    assert!(hits.is_empty(), "clipboard read APIs in source: {hits:#?}");
}

/// The body of `fn name` in `text` (up to the next top-level item).
fn function_body<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let start = text.find(&format!("fn {name}("))?;
    let rest = &text[start..];
    let end = rest[1..]
        .find("\n#[")
        .or_else(|| rest[1..].find("\npub fn "))
        .or_else(|| rest[1..].find("\nfn "))
        .map(|i| i + 1)
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

#[test]
fn the_clipboard_is_written_only_by_the_copy_log_command() {
    let (writer_file, writer_fn) = CLIPBOARD_WRITER;
    let mut uses = Vec::new();
    let mut files = own_rust_sources();
    files.extend(own_ui_sources());
    for f in &files {
        let text = fs::read_to_string(f).expect("read source");
        for (i, line) in text.lines().enumerate() {
            if line.contains("clipboard()")
                || line.contains("ClipboardExt")
                || line.contains("write_text")
                || line.contains("writeText")
            {
                uses.push(format!("{}:{}", f.display(), i + 1));
            }
        }
    }
    let commands = read(writer_file);
    let body = function_body(&commands, writer_fn).expect("copy_log command");
    // One import and one write, both inside copy_log, which is a command.
    assert_eq!(uses.len(), 2, "clipboard uses: {uses:#?}");
    assert!(uses.iter().all(|u| u.contains("commands.rs")), "{uses:#?}");
    assert_eq!(body.matches("clipboard().write_text(").count(), 1, "{body}");
    assert!(body.contains("use tauri_plugin_clipboard_manager::ClipboardExt;"));
    let before = &commands[..commands.find(&format!("fn {writer_fn}(")).unwrap()];
    assert!(
        before
            .trim_end()
            .lines()
            .rev()
            .take(4)
            .any(|l| l.trim() == "#[tauri::command]"),
        "copy_log must be a command the Copy button invokes"
    );
    // And it writes only the text of a preview the user was shown, made
    // with the names switch as it is now.
    assert!(
        body.contains("log_copy_text(preview_id, include_names)"),
        "{body}"
    );
}

#[test]
fn the_log_never_writes_files_itself() {
    // The activity log lives in memory; only "Save log to file" (in the
    // app, after a save dialog) writes it, scrubbed.
    let mut files = Vec::new();
    collect_rs_files(&repo_root().join("crates/qfo-log/src"), &mut files);
    assert!(!files.is_empty());
    for f in files {
        let text = fs::read_to_string(&f).expect("read source");
        for pat in [
            "std::fs",
            "File::",
            "OpenOptions",
            "create_dir",
            "fs::write",
        ] {
            assert!(!text.contains(pat), "{} uses {pat}", f.display());
        }
        // `fs::` on its own (not `destfs::`).
        for line in text.lines() {
            for (before, id, after) in idents(line) {
                let bare = !before.ends_with("::");
                assert!(
                    !(id == "fs" && after.starts_with("::") && bare),
                    "{} uses fs:: in {line:?}",
                    f.display()
                );
            }
        }
    }
}

#[test]
fn tauri_conf_has_no_inline_capabilities() {
    let conf = read_json("src-tauri/tauri.conf.json");
    let inline = conf
        .pointer("/app/security/capabilities")
        .and_then(Value::as_array)
        .map(|caps| caps.iter().any(|c| !c.is_string()))
        .unwrap_or(false);
    assert!(
        !inline,
        "capabilities must live in src-tauri/capabilities/*.json"
    );
}

#[test]
fn csp_only_connects_to_ipc() {
    let conf = read_json("src-tauri/tauri.conf.json");
    let security = conf.pointer("/app/security").expect("app.security missing");
    let csp = security
        .get("csp")
        .and_then(Value::as_str)
        .expect("app.security.csp must be a string");
    let problems = connect_src_problems(csp);
    assert!(problems.is_empty(), "{problems:?}");
    if let Some(dev) = security.get("devCsp").and_then(Value::as_str) {
        let problems = connect_src_problems(dev);
        assert!(problems.is_empty(), "devCsp: {problems:?}");
    }
    assert_eq!(
        security.get("freezePrototype"),
        Some(&Value::Bool(true)),
        "freezePrototype must stay on"
    );
    assert!(
        security
            .get("dangerousDisableAssetCspModification")
            .is_none(),
        "CSP modification must not be disabled"
    );
}

#[test]
fn tauri_conf_only_configures_allow_listed_plugins() {
    let conf = read_json("src-tauri/tauri.conf.json");
    if let Some(plugins) = conf.get("plugins").and_then(Value::as_object) {
        let bad: Vec<_> = plugins
            .keys()
            .filter(|k| !ALLOWED_CONF_PLUGINS.contains(&k.as_str()))
            .collect();
        assert!(bad.is_empty(), "plugins outside the allow-list: {bad:?}");
    }
}

#[test]
fn only_allow_listed_plugin_crates_are_used() {
    let (graph, _) = lock_graph(&read("Cargo.lock"));
    let bad: Vec<_> = graph
        .keys()
        .filter(|n| n.starts_with("tauri-plugin-") && !ALLOWED_PLUGIN_CRATES.contains(&n.as_str()))
        .collect();
    assert!(
        bad.is_empty(),
        "plugin crates outside the allow-list: {bad:?}"
    );
}

#[test]
fn no_networking_crates_in_the_desktop_app() {
    let found = banned_crates_reachable(&read("Cargo.lock"));
    assert!(found.is_empty(), "networking crates reachable: {found:#?}");
}

#[test]
fn package_json_has_no_tracking_or_http_libraries() {
    let pkg = read_json("package.json");
    let mut bad = Vec::new();
    for section in [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ] {
        for name in pkg
            .get(section)
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|o| o.keys())
        {
            if is_banned_npm(name) {
                bad.push(format!("{section}: {name}"));
            }
            if name.starts_with("@tauri-apps/plugin-")
                && !ALLOWED_PLUGIN_PACKAGES.contains(&name.as_str())
            {
                bad.push(format!("{section}: {name} (Tauri plugin not allow-listed)"));
            }
        }
    }
    assert!(bad.is_empty(), "forbidden npm packages: {bad:?}");
}

#[test]
fn package_lock_has_no_tracking_or_http_libraries() {
    // Also catches the banned packages as transitive dependencies.
    let lock = read_json("package-lock.json");
    let bad: Vec<_> = lock
        .get("packages")
        .and_then(Value::as_object)
        .expect("package-lock.json has no packages map")
        .keys()
        .filter_map(|k| k.rsplit("node_modules/").next())
        .filter(|n| !n.is_empty() && is_banned_npm(n))
        .collect();
    assert!(
        bad.is_empty(),
        "forbidden npm packages in lockfile: {bad:?}"
    );
}

/// The end-to-end UI tests (`e2e/`) are test tools, not app code, so the
/// source scans above leave them out. They drive the app through
/// tauri-driver with Node's built-in `fetch`, which needs no npm package;
/// this keeps them to that: every URL in them is on this computer
/// (127.0.0.1), and the app's own interface never imports them.
#[test]
fn e2e_tests_only_talk_to_this_computer() {
    let dir = repo_root().join("e2e");
    let mut files = Vec::new();
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).unwrap_or_else(|e| panic!("cannot list {}: {e}", d.display()))
        {
            let p = entry.expect("dir entry").path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|e| e.to_str()) == Some("mjs") {
                files.push(p);
            }
        }
    }
    assert!(files.len() >= 3, "e2e test files not found: {files:?}");
    let mut bad = Vec::new();
    for f in &files {
        let text = fs::read_to_string(f).expect("read e2e file");
        for (i, line) in text.lines().enumerate() {
            for scheme in ["http://", "https://", "ws://", "wss://"] {
                for (at, _) in line.match_indices(scheme) {
                    if !line[at..].starts_with("http://127.0.0.1") {
                        bad.push(format!("{}:{}", f.display(), i + 1));
                    }
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "e2e tests reach beyond this computer: {bad:?}"
    );
    for f in own_ui_sources() {
        let text = fs::read_to_string(&f).expect("read ui source");
        assert!(
            !text.contains("e2e/"),
            "{} imports the e2e tests",
            f.display()
        );
    }
}

#[test]
fn no_banned_direct_dependencies() {
    let found = banned_direct_deps(&read("Cargo.lock"));
    assert!(found.is_empty(), "banned direct dependencies: {found:?}");
}

#[test]
fn no_networking_apis_in_own_source() {
    let files = own_rust_sources();
    assert!(!files.is_empty(), "no Rust sources found");
    let root = repo_root().canonicalize().expect("repo root");
    let mut hits = Vec::new();
    for f in files {
        let text = fs::read_to_string(&f).expect("read source");
        let label = f
            .canonicalize()
            .ok()
            .and_then(|c| c.strip_prefix(&root).ok().map(|p| p.display().to_string()))
            .unwrap_or_else(|| f.display().to_string());
        hits.extend(network_api_hits(&label, &text));
    }
    assert!(hits.is_empty(), "networking APIs in source: {hits:#?}");
}

#[test]
fn workspace_never_enables_tokio_networking() {
    let problems: Vec<_> = workspace_manifests()
        .iter()
        .flat_map(|(label, text)| tokio_feature_problems(label, text))
        .collect();
    assert!(problems.is_empty(), "{problems:#?}");
}

#[test]
fn tauri_features_enable_no_tls() {
    // Keeps the name-only tauri -> reqwest exemption honest: QFO must not turn
    // on tauri's TLS (and so HTTP client) features. cargo-deny, run against the
    // desktop targets in deny.toml, is the target-aware backstop.
    let problems: Vec<_> = workspace_manifests()
        .iter()
        .flat_map(|(label, text)| tls_feature_problems(label, text))
        .collect();
    assert!(problems.is_empty(), "{problems:#?}");
}

#[test]
fn capabilities_are_never_remote() {
    let mut found = Vec::new();
    for f in capability_files() {
        let text = fs::read_to_string(&f).expect("read capability");
        let cap: Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{} is not valid JSON: {e}", f.display()));
        let mut keys = Vec::new();
        remote_keys(&cap, "", &mut keys);
        found.extend(keys.into_iter().map(|k| format!("{}: {k}", f.display())));
    }
    assert!(
        found.is_empty(),
        "capabilities must not grant remote URLs: {found:?}"
    );
}

#[test]
fn build_script_uses_default_capabilities() {
    // A custom tauri_build::try_build(Attributes...) could load capabilities
    // from somewhere this guard does not look.
    let code: String = read("src-tauri/build.rs")
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<String>()
        .split_whitespace()
        .collect();
    assert_eq!(
        code, "fnmain(){tauri_build::build()}",
        "src-tauri/build.rs must only call tauri_build::build()"
    );
}

#[test]
fn csp_has_no_unsafe_sources() {
    // 'unsafe-inline' / 'unsafe-eval' need the owner's approval.
    let conf = read_json("src-tauri/tauri.conf.json");
    let security = conf.pointer("/app/security").expect("app.security missing");
    for key in ["csp", "devCsp"] {
        if let Some(csp) = security.get(key).and_then(Value::as_str) {
            let problems = csp_unsafe_problems(csp);
            assert!(problems.is_empty(), "{key}: {problems:?}");
        }
    }
}

// ------------------------------------- self-tests: the guards catch violations

#[test]
fn guard_detects_bad_permissions() {
    let cap: Value = serde_json::json!({
        "permissions": ["core:default", {"identifier": "shell:allow-execute"}, "clipboard-manager:allow-read-text"]
    });
    let perms = capability_permissions(&cap);
    assert_eq!(perms.len(), 3);
    assert!(!ALLOWED_PERMISSIONS.contains(&perms[1].as_str()));
    assert!(is_clipboard_read(&perms[2]));
    assert!(is_clipboard_read("clipboard-manager:allow-read-image"));
    assert!(!is_clipboard_read("clipboard-manager:allow-write-text"));
    assert!(is_clipboard_permission(
        "clipboard-manager:allow-write-text"
    ));
    assert!(is_clipboard_permission("clipboard-manager:default"));
    assert!(!is_clipboard_permission("dialog:allow-open"));
}

#[test]
fn guard_detects_clipboard_reads() {
    for bad in [
        "let t = app.clipboard().read_text()?;",
        "await readText();",
        "import { readText } from \"@tauri-apps/plugin-clipboard-manager\";",
        "navigator.clipboard.readText()",
        "el.addEventListener(\"paste\", (e) => e.clipboardData)",
        "document.execCommand('paste')",
        "invoke(\"plugin:clipboard-manager|read_text\")",
    ] {
        assert!(!clipboard_read_hits("x", bad).is_empty(), "{bad}");
    }
    assert!(clipboard_read_hits("x", "Copy to clipboard").is_empty());
    let src = "#[tauri::command]\npub fn copy_log() {\n    a();\n}\n\n#[tauri::command]\npub fn other() {}\n";
    assert_eq!(
        function_body(src, "copy_log"),
        Some("fn copy_log() {\n    a();\n}\n")
    );
}

#[test]
fn guard_detects_loose_connect_src() {
    assert!(
        connect_src_problems("default-src 'self'; connect-src ipc: http://ipc.localhost")
            .is_empty()
    );
    assert_eq!(
        connect_src_problems("connect-src ipc: http://ipc.localhost https://example.com").len(),
        1
    );
    assert_eq!(connect_src_problems("connect-src *").len(), 1);
    assert_eq!(connect_src_problems("default-src 'self'").len(), 1);
}

#[test]
fn guard_detects_banned_npm_packages() {
    for n in [
        "axios",
        "node-fetch",
        "@sentry/browser",
        "posthog-js",
        "mixpanel-browser",
        "@segment/analytics-next",
        "amplitude-js",
        "@amplitude/analytics-browser",
        "ga",
        "plausible-tracker",
        "vue-google-analytics",
    ] {
        assert!(is_banned_npm(n), "{n} should be banned");
    }
    for n in ["svelte", "vite", "@tauri-apps/api", "gauge", "typescript"] {
        assert!(!is_banned_npm(n), "{n} should be allowed");
    }
}

#[test]
fn guard_detects_networking_crates() {
    let lock = r#"
[[package]]
name = "qfo"
version = "0.1.0"
dependencies = [
 "tauri",
 "foo 1.0.0",
]

[[package]]
name = "tauri"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = [
 "reqwest",
]

[[package]]
name = "foo"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = [
 "ureq",
]

[[package]]
name = "reqwest"
version = "0.12.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "ureq"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
    // tauri -> reqwest is a known mobile-only edge; foo -> ureq is not.
    assert_eq!(banned_crates_reachable(lock), vec!["qfo -> foo -> ureq"]);
}

#[test]
fn guard_detects_banned_crate_patterns() {
    for n in [
        "reqwest",
        "reqwest-middleware",
        "hyper",
        "hyper-util",
        "hyper-rustls",
        "rustls",
        "rustls-webpki",
        "native-tls",
        "tokio-native-tls",
        "async-tls",
        "openssl",
        "openssl-sys",
        "h2",
        "h3",
        "h3-quinn",
        "quinn",
        "ws",
        "websocket",
        "tungstenite",
        "tokio-tungstenite",
        "async-tungstenite",
        "ureq",
        "curl",
        "curl-sys",
        "isahc",
        "surf",
        "attohttpc",
    ] {
        assert!(is_banned_crate(n), "{n} should be banned");
    }
    for n in ["tauri", "tokio", "serde", "socket2", "wry", "http", "url"] {
        assert!(!is_banned_crate(n), "{n} should be allowed transitively");
    }
    let lock = r#"
[[package]]
name = "qfo"
version = "0.1.0"
dependencies = [
 "socket2",
 "tokio",
]

[[package]]
name = "tokio"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = [
 "socket2",
]

[[package]]
name = "socket2"
version = "0.6.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
    assert_eq!(banned_direct_deps(lock), vec!["qfo -> socket2"]);
}

#[test]
fn guard_detects_networking_apis_in_source() {
    // Built at runtime so this file holds no literal banned API path.
    let planted = format!("fn main() {{}}\nuse std::{}::{};\n", "net", "TcpStream");
    let hits = network_api_hits("planted.rs", &planted);
    assert_eq!(
        hits,
        vec!["planted.rs:2: std::net", "planted.rs:2: TcpStream"]
    );
    assert!(network_api_hits("ok.rs", "use std::fs;\n").is_empty());
}

/// SL4: sockets opened through libc, rustix or nix, any address family,
/// and paths split over lines are caught too; the word in a comment is
/// not.
#[test]
fn guard_detects_raw_sockets_and_split_paths() {
    // Built at runtime so this file holds no literal banned API.
    let pf = format!("{}_{}", "PF", "NETLINK");
    let planted = [
        format!("use libc::{{{}, {pf}, SOCK_{}}};", "socket", "RAW"),
        format!("let fd = unsafe {{ {}({pf}, 3, 15) }};", "socket"),
        format!("let a = libc::{}_{};", "AF", "INET6"),
        format!("let b = {}_{};", "PF", "PACKET"),
        format!("use rustix::{}::bind;", "net"),
        format!("use nix::sys::{}::connect;", "socket"),
        format!("use libc::{{{} as open_it}};", "socket"),
        format!("let _ = nusb::\n    {}_{}();", "watch", "devices"),
        format!("let _ = std::\n{}::Ipv4Addr::LOCALHOST;", "net"),
    ];
    for p in &planted {
        assert!(
            !network_api_hits("planted.rs", p).is_empty(),
            "not caught: {p}"
        );
    }
    let std_split = network_api_hits("planted.rs", &planted[8]);
    assert!(
        std_split.iter().any(|h| h.contains("split over lines")),
        "{std_split:?}"
    );
    // Prose about sockets, and identifiers that merely contain AF_ or
    // PF_, are fine.
    for ok in [
        "// device lists come from polling: no netlink socket.",
        "/// a folder, FIFO, device or socket).",
        "let LEAF_COUNT = 3; let MY_PF_X = 1;",
        "fn sockets_are_closed() {}",
    ] {
        assert!(network_api_hits("ok.rs", ok).is_empty(), "{ok}");
    }
}

#[test]
fn guard_detects_tokio_networking_features() {
    let ok = r#"
[dependencies]
tokio = { version = "1", features = ["rt", "fs"] }
"#;
    assert!(tokio_feature_problems("ok", ok).is_empty());
    for bad in [
        "[dependencies]\ntokio = { version = \"1\", features = [\"rt\", \"net\"] }\n",
        "[dev-dependencies]\ntokio = { version = \"1\", features = [\n  \"full\",\n] }\n",
        "[dependencies.tokio]\nversion = \"1\"\nfeatures = [\"net\"]\n",
        "[workspace.dependencies]\ntokio = { version = \"1\", features = [\"full\"] }\n",
        "[dependencies]\nrt = { package = \"tokio\", version = \"1\", features = [\"net\"] }\n",
        "[features]\nnetwork = [\"tokio/net\"]\n",
    ] {
        assert_eq!(tokio_feature_problems("bad", bad).len(), 1, "{bad}");
    }
}

#[test]
fn guard_detects_tls_features_and_remote_capabilities() {
    assert!(tls_feature_problems(
        "ok",
        "[dependencies]\ntauri = { version = \"2\", features = [] }\n"
    )
    .is_empty());
    assert_eq!(
        tls_feature_problems(
            "bad",
            "[dependencies]\ntauri = { version = \"2\", features = [\"native-tls-vendored\"] }\n"
        )
        .len(),
        1
    );
    assert_eq!(
        tls_feature_problems("bad", "[features]\nx = [\"tauri/rustls-tls\"]\n").len(),
        1
    );
    let cap = serde_json::json!({"identifier": "x", "remote": {"urls": ["https://example.com"]}});
    let mut keys = Vec::new();
    remote_keys(&cap, "", &mut keys);
    assert_eq!(keys, vec!["/remote"]);
    assert_eq!(
        csp_unsafe_problems("style-src 'self' 'unsafe-inline'").len(),
        1
    );
    assert!(csp_unsafe_problems("style-src 'self'").is_empty());
}
