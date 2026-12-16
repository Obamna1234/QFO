// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod commands;
mod dto;
mod grants;

#[cfg(test)]
mod app_tests;

use app::{App, Emit, EV_DROP};
use std::sync::Arc;
use std::time::Duration;
use tauri::{DragDropEvent, Emitter, Manager, WindowEvent};

/// How often the drive list is refreshed.
const VOLUME_POLL: Duration = Duration::from_secs(2);

/// Keeps the drive watcher alive for the app's lifetime.
struct Watcher(#[allow(dead_code)] qfo_devices::VolumeWatch);

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let handle = app.handle().clone();
            // The resume journals live in the app's own data folder.
            let journal_dir = app.path().app_data_dir()?.join("journals");
            std::fs::create_dir_all(&journal_dir)?;
            let emit: Emit = Arc::new(move |name, payload| {
                let _ = handle.emit(name, payload);
            });
            let state = Arc::new(App::new(journal_dir, emit));
            let watched = Arc::clone(&state);
            let watch = qfo_devices::watch_volumes(VOLUME_POLL, move |v| watched.set_volumes(v));
            app.manage(state);
            app.manage(Watcher(watch));
            Ok(())
        })
        .on_window_event(|window, event| {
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
            commands::plan_transfer,
            commands::start_transfer,
            commands::retry_transfer,
            commands::pause_transfer,
            commands::resume_transfer,
            commands::cancel_transfer,
            commands::transfer_status,
            commands::verify_transfer,
        ])
        .run(tauri::generate_context!())
        .expect("error while running QFO");
}

#[cfg(test)]
mod tests {
    #[test]
    fn config_uses_the_qfo_identifier() {
        let conf = include_str!("../tauri.conf.json");
        assert!(conf.contains("\"identifier\": \"io.github.obamna1234.qfo\""));
    }
}
