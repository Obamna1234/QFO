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
/// (`clipboard-manager:allow-write-text` is planned for milestone 5.)
const ALLOWED_PERMISSIONS: &[&str] = &["core:default", "dialog:allow-open"];

/// Plugins that may be configured in `tauri.conf.json` (`plugins` section).
const ALLOWED_CONF_PLUGINS: &[&str] = &["dialog"];

/// `tauri-plugin-*` crates allowed anywhere in `Cargo.lock`.
/// `tauri-plugin-fs` is a dependency of `tauri-plugin-dialog`; it grants
/// nothing unless an `fs:` permission is added, which the allow-list forbids.
const ALLOWED_PLUGIN_CRATES: &[&str] = &["tauri-plugin-dialog", "tauri-plugin-fs"];

/// `@tauri-apps/plugin-*` npm packages allowed in `package.json`.
const ALLOWED_PLUGIN_PACKAGES: &[&str] = &["@tauri-apps/plugin-dialog"];

/// Networking crates that must never be part of the desktop app.
const BANNED_CRATES: &[&str] = &[
    "reqwest",
    "hyper",
    "ureq",
    "curl",
    "isahc",
    "surf",
    "attohttpc",
    "tokio-tungstenite",
    "tungstenite",
    "native-tls",
    "rustls",
];

/// Dependency edges that are skipped when looking for banned crates, because
/// the dependency only exists on mobile targets (Android/iOS), which QFO does
/// not build. `Cargo.lock` records every target, so these show up there.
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
        if BANNED_CRATES.contains(&pkg.as_str()) {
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
