// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod activity;
mod app;
mod commands;
mod dto;
#[cfg(feature = "e2e-hooks")]
mod e2e_hooks;
mod file_dialog;
mod grants;
mod webcrash;

#[cfg(test)]
mod app_tests;

use app::{App, Emit, EV_CLOSE_REQUESTED, EV_DROP};
use std::sync::Arc;
use std::time::Duration;
use tauri::{DragDropEvent, Emitter, Manager, RunEvent, WindowEvent};

/// How often the drive list is refreshed.
const VOLUME_POLL: Duration = Duration::from_secs(2);

/// Keeps the drive and phone watchers alive for the app's lifetime.
struct Watcher(#[allow(dead_code)] Vec<qfo_devices::VolumeWatch>);

/// How phones are reached on this system: Windows Portable Devices on
/// Windows, QFO's own MTP client over USB on macOS and Linux.
fn phone_backend() -> Option<Arc<dyn qfo_devices::phone::PhoneBackend>> {
    #[cfg(windows)]
    {
        Some(Arc::new(qfo_devices::phone::wpd::WpdBackend::new()))
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        Some(Arc::new(qfo_devices::phone::usb::UsbBackend::default()))
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// The app's own data folder (resume journals, the session, the phone key
/// salt). End-to-end test builds may use a test folder instead.
fn data_dir<R: tauri::Runtime>(app: &tauri::App<R>) -> tauri::Result<std::path::PathBuf> {
    #[cfg(feature = "e2e-hooks")]
    if let Some(d) = e2e_hooks::data_dir() {
        return Ok(d);
    }
    app.path().app_data_dir()
}

/// How often the Troubleshooting panel hears that the log changed.
const LOG_PUMP: Duration = Duration::from_millis(250);

/// Tells the interface, at most four times a second, that the log changed
/// (the panel then asks for the new entries).
fn spawn_log_pump(log: Arc<qfo_log::Log>, emit: Emit) {
    let _ = std::thread::Builder::new()
        .name("qfo-log-pump".into())
        .spawn(move || {
            let mut seen = u64::MAX;
            loop {
                std::thread::sleep(LOG_PUMP);
                let now = log.changes();
                if now != seen {
                    seen = now;
                    emit(app::EV_LOG, serde_json::json!({ "changes": now }));
                }
            }
        });
}

fn main() {
    // The activity log, first of all: in memory only, scrubbed before it
    // is shown, copied or saved. Crashes are recorded in it from here on,
    // so not even a panic while Tauri starts prints its message (which
    // may hold a path) to the terminal (finding R11).
    let log = Arc::new(
        qfo_log::Log::new(qfo_log::ScrubContext::from_env())
            .with_local_offset(qfo_devices::phone::local_offset_secs),
    );
    qfo_log::install_panic_hook(Arc::clone(&log));
    #[allow(unused_mut)]
    let mut context = tauri::generate_context!();
    #[cfg(all(feature = "e2e-hooks", windows))]
    e2e_hooks::pass_webdriver_args(context.config_mut());
    let builder = tauri::Builder::default();
    // macOS: WKWebView's content process stopped (finding C1-M3; Linux and
    // Windows are watched in `setup`, see webcrash.rs).
    #[cfg(target_os = "macos")]
    let builder = {
        let log = Arc::clone(&log);
        let reloads = std::sync::Mutex::new(webcrash::Reloads::default());
        builder.on_web_content_process_terminate(move |webview| {
            if webcrash::on_stopped(&log, &reloads, webcrash::Stopped::Other) {
                let _ = webview.reload();
            }
        })
    };
    builder
        .plugin(tauri_plugin_dialog::init())
        // Used only from the Copy log command; the webview has no
        // clipboard permission (see capabilities/default.json).
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(move |app| {
            let handle = app.handle().clone();
            // The resume journals live in the app's own data folder.
            let data = data_dir(app)?;
            let journal_dir = data.join("journals");
            std::fs::create_dir_all(&journal_dir)?;
            let emit: Emit = Arc::new(move |name, payload| {
                let _ = handle.emit(name, payload);
            });
            let session_dir = data.join("session");
            // Phone keys are salted per installation (before any phone is
            // seen).
            qfo_core::phonepath::set_install_salt(app::install_salt(&data));
            let asker = app.handle().clone();
            log.record(qfo_log::Entry::info().t("QFO started. Debug logging off"));
            log.record(qfo_log::Entry::info().t("Watching for devices"));
            spawn_log_pump(Arc::clone(&log), Arc::clone(&emit));
            let mut state = App::new(journal_dir, Arc::clone(&emit))
                .with_log(Arc::clone(&log))
                .with_session_dir(session_dir)
                .with_confirm(Arc::new(move |c| commands::confirm_natively(&asker, c)));
            let phones = phone_backend();
            if let Some(b) = &phones {
                state = state.with_phones(Arc::clone(b));
            }
            let state = Arc::new(state);
            let watched = Arc::clone(&state);
            let mut watches = vec![qfo_devices::watch_volumes(VOLUME_POLL, move |v| {
                watched.set_volumes(v)
            })];
            if let Some(b) = phones {
                let watched = Arc::clone(&state);
                watches.push(qfo_devices::watch_phones(VOLUME_POLL, b, move |p| {
                    watched.set_phones(p)
                }));
            }
            // The last session is read now, before the interface can ask
            // for anything; changes to the queue wait for it (C2-M1).
            state.start_restore();
            app.manage(state);
            app.manage(Watcher(watches));
            if let Some(w) = app.get_webview_window("main") {
                webcrash::watch(&w, Arc::clone(&log));
            }
            #[cfg(feature = "e2e-hooks")]
            e2e_hooks::watch_close_requests(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing while a transfer runs asks first (finding Q4); the
            // session is kept either way.
            if let WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<Arc<App>>();
                if state.status().running {
                    api.prevent_close();
                    let _ = window.emit(EV_CLOSE_REQUESTED, ());
                } else {
                    let _ = state.save_session();
                }
                return;
            }
            // Files and folders dropped onto the window: the paths come
            // from the operating system, so they are what the user chose.
            let WindowEvent::DragDrop(drag) = event else {
                return;
            };
            match drag {
                DragDropEvent::Enter { .. } => {
                    let _ = window.emit(EV_DROP, serde_json::json!({ "state": "enter" }));
                }
                DragDropEvent::Leave => {
                    let _ = window.emit(EV_DROP, serde_json::json!({ "state": "leave" }));
                }
                DragDropEvent::Drop { paths, .. } => {
                    let state = Arc::clone(&*window.state::<Arc<App>>());
                    let paths = paths.clone();
                    // Scanning big folders takes a while: not on the UI thread.
                    std::thread::spawn(move || state.add_dropped(&paths));
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::queue_state,
            commands::queue_rows,
            commands::queue_move,
            commands::queue_remove,
            commands::queue_undo,
            commands::queue_redo,
            commands::queue_sort,
            commands::queue_search,
            commands::add_files,
            commands::add_folder,
            commands::save_queue,
            commands::load_queue,
            commands::choose_destination,
            commands::destination,
            commands::list_volumes,
            commands::phone_browse,
            commands::phone_create_folder,
            commands::phone_add,
            commands::phone_add_stop,
            commands::phone_set_destination,
            commands::plan_transfer,
            commands::start_transfer,
            commands::retry_transfer,
            commands::skip_transfer_file,
            commands::transfer_snapshot,
            commands::dismiss_transfer,
            commands::remove_unavailable,
            commands::pause_transfer,
            commands::resume_transfer,
            commands::cancel_transfer,
            commands::transfer_status,
            commands::verify_transfer,
            commands::restore_session,
            commands::resume_session,
            commands::stop_and_close,
            commands::log_view,
            commands::log_preview,
            commands::copy_log,
            commands::save_log,
            commands::log_clear,
            commands::log_set_debug,
        ])
        .build(context)
        .expect("error while building QFO")
        .run(|handle, event| {
            // Quitting from the menu or the dock (Cmd+Q) does not close the
            // window first: ask here too while a transfer runs.
            if let RunEvent::ExitRequested { api, code, .. } = event {
                let state = handle.state::<Arc<App>>();
                if code.is_none() && state.status().running {
                    api.prevent_exit();
                    let _ = handle.emit(EV_CLOSE_REQUESTED, ());
                } else {
                    let _ = state.save_session();
                }
            }
        });
}

#[cfg(test)]
mod tests {
    /// Q3: every native dialog is released once it closes (a leaked GTK
    /// file chooser froze the window during transfers).
    #[test]
    fn every_dialog_is_released() {
        let src = include_str!("commands.rs");
        let dialogs =
            src.matches(".blocking_pick_").count() + src.matches(".blocking_save_").count();
        let released = src.matches("release_dialogs(&app);").count();
        assert!(dialogs >= 5);
        assert_eq!(dialogs, released);
        // Q10: and every command that opens one claims the single dialog
        // slot first, so repeated clicks never queue up more dialogs.
        for f in src.split("#[tauri::command]").skip(1) {
            if f.contains(".blocking_pick_") || f.contains(".blocking_save_") {
                let claim = f.find("state.begin_dialog()").unwrap_or(usize::MAX);
                let open = f.find(".blocking_").unwrap();
                assert!(claim < open, "{}", &f[..f.find('{').unwrap_or(0)]);
            }
        }
    }

    /// Q13: the app and the command-line tool build different binaries,
    /// so neither overwrites the other in target/.
    #[test]
    fn the_app_binary_is_not_the_cli_binary() {
        let app = include_str!("../Cargo.toml");
        // A Windows checkout may turn line endings into CRLF.
        let cli = include_str!("../../crates/qfo-cli/Cargo.toml").replace("\r\n", "\n");
        assert!(app.contains("name = \"qfo-app\""));
        assert!(!app.contains("[[bin]]"));
        assert!(cli.contains("[[bin]]\nname = \"qfo\"\n"));
        assert!(include_str!("../tauri.conf.json").contains("\"productName\": \"QFO\""));
    }

    /// The end-to-end test hooks answer file dialogs from a file: they
    /// must never be part of a release. The feature is off by default,
    /// refuses to compile without debug assertions, and no workflow that
    /// builds a release or an installer turns it on.
    #[test]
    fn release_builds_have_no_test_hooks() {
        let manifest = include_str!("../Cargo.toml").replace("\r\n", "\n");
        let features = manifest
            .split("[features]")
            .nth(1)
            .expect("[features] section")
            .split("\n[")
            .next()
            .unwrap();
        assert!(features.contains("e2e-hooks = []"), "{features}");
        let default = features
            .lines()
            .find(|l| l.trim_start().starts_with("default"))
            .unwrap_or("default = []");
        assert!(!default.contains("e2e"), "{default}");
        let hooks = include_str!("e2e_hooks.rs").replace("\r\n", "\n");
        assert!(hooks.contains("#[cfg(not(debug_assertions))]\ncompile_error!"));
        let main = include_str!("main.rs").replace("\r\n", "\n");
        assert!(main.contains("#[cfg(feature = \"e2e-hooks\")]\nmod e2e_hooks;"));
        // Release builds: never.
        for f in [
            include_str!("../../.github/workflows/release.yml"),
            include_str!("../../.github/workflows/test-build.yml"),
            include_str!("../../.github/scripts/build-release.sh"),
        ] {
            assert!(
                !f.contains("e2e-hooks"),
                "a release build turns the test hooks on"
            );
        }
        // Other workflows only with a debug build.
        for f in [
            include_str!("../../.github/workflows/simulate.yml"),
            include_str!("../../.github/workflows/e2e.yml"),
        ] {
            for line in f.lines().filter(|l| l.contains("--features e2e-hooks")) {
                assert!(
                    line.contains("--debug"),
                    "test hooks outside a debug build: {line}"
                );
            }
        }
    }

    /// P-M2 (and P-M1): the release pipeline's own guards stay in place.
    #[test]
    fn release_pipeline_guards_stay() {
        let release = include_str!("../../.github/workflows/release.yml").replace("\r\n", "\n");
        let gate = &release[..release.find("\n  build:").expect("build job")];
        assert!(
            gate.contains("contents/.github/workflows/release.yml?ref=main"),
            "the gate compares release.yml with main's"
        );
        // P-L1: the latest push-to-main run of CI and e2e must be green.
        assert!(gate.contains("&event=push&branch=main&per_page=1"));
        assert!(gate.contains("\"completed success\""));
        assert!(
            !gate.contains("status=success"),
            "any green run is not enough"
        );
        let sign = &release[release.find("\n  sign:").expect("sign job")..];
        assert!(sign.contains("environment: release"));
        // P-L2: the tag still names the commit that was checked and built.
        let create = &sign[sign.find("Create the draft release").expect("create step")..];
        let check = create.find("\"$obj\" != \"$GATE_SHA\"").expect("tag check");
        assert!(check < create.find("gh release create").expect("create"));
        let docs = include_str!("../../docs/RELEASING.md");
        for must in [
            "Required reviewers",
            "New tag ruleset",
            "Restrict creations",
        ] {
            assert!(docs.contains(must), "RELEASING.md lost {must:?}");
        }
        let e2e = include_str!("../../.github/workflows/e2e.yml");
        assert!(
            e2e.contains("QFO_E2E_STRICT: \"1\""),
            "e2e runs strict in CI"
        );
        // P-L8: no install scripts from npm packages run in CI or in the release build.
        for (name, wf) in [
            ("release.yml", release.as_str()),
            ("ci.yml", include_str!("../../.github/workflows/ci.yml")),
            ("e2e.yml", include_str!("../../.github/workflows/e2e.yml")),
            (
                "simulate.yml",
                include_str!("../../.github/workflows/simulate.yml"),
            ),
            (
                "health.yml",
                include_str!("../../.github/workflows/health.yml"),
            ),
            (
                "test-build.yml",
                include_str!("../../.github/workflows/test-build.yml"),
            ),
        ] {
            for line in wf.lines().filter(|l| l.contains("npm ci")) {
                assert!(line.contains("--ignore-scripts"), "{name}: {line}");
            }
        }
        // P-L7: only the file name pattern is expanded; the bsdtar archive caveat is documented.
        let build = include_str!("../../.github/scripts/build-release.sh");
        assert!(build.contains("for f in \"$1\"/$2; do"));
        assert!(!build.contains("for f in $1;"));
        assert!(
            docs.contains("bsdtar"),
            "RELEASING.md explains the macOS archive"
        );
        // P-L6: the downloaded msedgedriver runs only if Microsoft signed it.
        let tools = include_str!("../../.github/scripts/install-e2e-tools.sh");
        let signed = tools
            .find("Get-AuthenticodeSignature")
            .expect("signature check");
        assert!(tools.contains("\"Valid|CN=Microsoft Corporation,\"*)"));
        assert!(
            signed
                < tools
                    .find("msedgedriver.exe\" --version")
                    .expect("first run")
        );
    }

    #[test]
    fn config_uses_the_qfo_identifier() {
        let conf = include_str!("../tauri.conf.json");
        assert!(conf.contains("\"identifier\": \"io.github.obamna1234.qfo\""));
    }
}
