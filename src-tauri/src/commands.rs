//! Tauri commands: thin wrappers over [`App`]. Dialogs run here, in the
//! backend, so every path QFO uses comes from the user's own choice; the
//! interface only ever sends track ids, volume ids and options.

use crate::app::App;
use crate::dto::*;
use qfo_core::audio::AUDIO_EXTENSIONS;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime, State};
use tauri_plugin_dialog::{DialogExt, FileDialogBuilder, FilePath};

type Shared<'a> = State<'a, Arc<App>>;

fn internal(e: impl std::fmt::Display) -> CmdError {
    CmdError::new(
        "QFO-E199",
        format!("internal error: {e}"),
        qfo_core::ErrorCode::E199.suggested_fix(),
    )
}

/// Runs blocking work (dialogs, scans, plans) off the main thread.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, CmdError> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(internal)
}

fn path_of(fp: FilePath) -> Option<PathBuf> {
    fp.into_path().ok()
}

/// A file dialog attached to the main window, starting in `start` if given.
fn dialog<R: Runtime>(
    app: &AppHandle<R>,
    title: &str,
    start: Option<PathBuf>,
) -> FileDialogBuilder<R> {
    let mut d = app.dialog().file().set_title(title);
    if let Some(w) = app.get_webview_window("main") {
        d = d.set_parent(&w);
    }
    if let Some(dir) = start {
        d = d.set_directory(dir);
    }
    d
}

// ---------------------------------------------------------------- queue

#[tauri::command]
pub fn queue_state(state: Shared<'_>) -> QueueState {
    state.queue_state()
}

#[tauri::command]
pub fn queue_rows(state: Shared<'_>, ids: Vec<u64>) -> Vec<Row> {
    state.rows(&ids)
}

#[tauri::command]
pub fn queue_move(state: Shared<'_>, ids: Vec<u64>, to: usize) -> QueueState {
    state.move_items(&ids, to)
}

#[tauri::command]
pub fn queue_remove(state: Shared<'_>, ids: Vec<u64>) -> QueueState {
    state.remove(&ids)
}

#[tauri::command]
pub fn queue_undo(state: Shared<'_>) -> QueueState {
    state.undo()
}

#[tauri::command]
pub fn queue_redo(state: Shared<'_>) -> QueueState {
    state.redo()
}

#[tauri::command]
pub fn queue_sort(state: Shared<'_>, key: SortKey, ignore_the: bool) -> QueueState {
    state.sort(key, ignore_the)
}

#[tauri::command]
pub fn queue_search(state: Shared<'_>, query: String) -> Vec<u64> {
    state.search(&query)
}

// --------------------------------------------- dialogs and user choices

/// "Add files": a multi-file dialog. `None` if the user cancelled.
#[tauri::command]
pub async fn add_files(
    app: AppHandle,
    state: Shared<'_>,
    volume_id: Option<String>,
) -> Result<Option<AddResult>, CmdError> {
    let start = volume_id.and_then(|id| state.volume_start_dir(&id));
    let d = dialog(&app, "Add music files", start).add_filter("Audio", AUDIO_EXTENSIONS);
    let picked: Vec<PathBuf> = blocking(move || d.blocking_pick_files())
        .await?
        .unwrap_or_default()
        .into_iter()
        .filter_map(path_of)
        .collect();
    if picked.is_empty() {
        return Ok(None);
    }
    let me = Arc::clone(&state);
    me.grant(&picked);
    blocking(move || me.add_paths(&picked)).await?.map(Some)
}

/// "Add folder" (or "Browse music" on a drive card).
#[tauri::command]
pub async fn add_folder(
    app: AppHandle,
    state: Shared<'_>,
    volume_id: Option<String>,
) -> Result<Option<AddResult>, CmdError> {
    let start = volume_id.and_then(|id| state.volume_start_dir(&id));
    let d = dialog(&app, "Add a music folder", start);
    let Some(dir) = blocking(move || d.blocking_pick_folder())
        .await?
        .and_then(path_of)
    else {
        return Ok(None);
    };
    let me = Arc::clone(&state);
    let picked = vec![dir];
    me.grant(&picked);
    blocking(move || me.add_paths(&picked)).await?.map(Some)
}

#[tauri::command]
pub async fn save_queue(app: AppHandle, state: Shared<'_>) -> Result<Option<QueueState>, CmdError> {
    let name = format!("{}.qfo.json", state.queue_state().name);
    let d = dialog(&app, "Save queue", None)
        .set_file_name(name)
        .add_filter("QFO queue", &["json"]);
    let Some(path) = blocking(move || d.blocking_save_file())
        .await?
        .and_then(path_of)
    else {
        return Ok(None);
    };
    let me = Arc::clone(&state);
    // A file that does not exist yet is granted as exactly itself.
    me.grant(std::slice::from_ref(&path));
    blocking(move || me.save_queue(&path)).await?.map(Some)
}

#[tauri::command]
pub async fn load_queue(app: AppHandle, state: Shared<'_>) -> Result<Option<QueueState>, CmdError> {
    let d = dialog(&app, "Open queue", None).add_filter("QFO queue", &["json"]);
    let Some(path) = blocking(move || d.blocking_pick_file())
        .await?
        .and_then(path_of)
    else {
        return Ok(None);
    };
    let me = Arc::clone(&state);
    me.grant(std::slice::from_ref(&path));
    blocking(move || me.load_queue(&path)).await?.map(Some)
}

/// Chooses the destination folder, starting on the given drive.
#[tauri::command]
pub async fn choose_destination(
    app: AppHandle,
    state: Shared<'_>,
    volume_id: Option<String>,
) -> Result<Option<DestinationDto>, CmdError> {
    let start = volume_id.and_then(|id| state.volume_start_dir(&id));
    let d = dialog(&app, "Choose where to send the music", start);
    let Some(dir) = blocking(move || d.blocking_pick_folder())
        .await?
        .and_then(path_of)
    else {
        return Ok(None);
    };
    state.grant(std::slice::from_ref(&dir));
    state.set_destination(&dir).map(Some)
}

#[tauri::command]
pub fn destination(state: Shared<'_>) -> Option<DestinationDto> {
    state.destination()
}

#[tauri::command]
pub fn list_volumes(state: Shared<'_>) -> Vec<VolumeDto> {
    state.volumes()
}

// ------------------------------------------------------------- transfer

#[tauri::command]
pub async fn plan_transfer(
    state: Shared<'_>,
    request: TransferRequest,
) -> Result<PlanSummary, CmdError> {
    let me = Arc::clone(&state);
    blocking(move || me.plan(&request)).await?
}

#[tauri::command]
pub async fn start_transfer(
    state: Shared<'_>,
    request: TransferRequest,
) -> Result<StartInfo, CmdError> {
    let me = Arc::clone(&state);
    blocking(move || me.start(request)).await?
}

#[tauri::command]
pub async fn retry_transfer(state: Shared<'_>) -> Result<StartInfo, CmdError> {
    let me = Arc::clone(&state);
    blocking(move || me.resume_after_stop()).await?
}

#[tauri::command]
pub fn pause_transfer(state: Shared<'_>) {
    state.pause();
}

#[tauri::command]
pub fn resume_transfer(state: Shared<'_>) {
    state.resume();
}

#[tauri::command]
pub fn cancel_transfer(state: Shared<'_>) {
    state.cancel();
}

#[tauri::command]
pub fn transfer_status(state: Shared<'_>) -> TransferStatus {
    state.status()
}

#[tauri::command]
pub async fn verify_transfer(state: Shared<'_>) -> Result<VerifyDto, CmdError> {
    let me = Arc::clone(&state);
    blocking(move || me.verify()).await?
}

// -------------------------------------------------------------- session

/// The last session's queue and destination, restored once at start-up.
#[tauri::command]
pub async fn restore_session(state: Shared<'_>) -> Result<Option<SessionDto>, CmdError> {
    let me = Arc::clone(&state);
    blocking(move || me.restore_session()).await
}

/// Resumes the restored session's unfinished transfer.
#[tauri::command]
pub async fn resume_session(state: Shared<'_>) -> Result<StartInfo, CmdError> {
    let me = Arc::clone(&state);
    blocking(move || me.resume_session()).await?
}

/// "Stop and close" in the close prompt: stops the transfer, keeps the
/// session and the journal, and quits.
#[tauri::command]
pub async fn stop_and_close(app: AppHandle, state: Shared<'_>) -> Result<(), CmdError> {
    let me = Arc::clone(&state);
    blocking(move || me.stop_for_exit(std::time::Duration::from_secs(15))).await?;
    app.exit(0);
    Ok(())
}
