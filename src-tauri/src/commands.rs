//! Tauri commands: thin wrappers over [`App`]. Dialogs run here, in the
//! backend, so every path QFO uses comes from the user's own choice; the
//! interface only ever sends track ids, volume ids and options.

use crate::app::{App, Confirmation};
use crate::dto::*;
use crate::file_dialog::Dialog;
use qfo_core::audio::AUDIO_EXTENSIONS;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime, State};
use tauri_plugin_dialog::{DialogExt, FilePath};

type Shared<'a> = State<'a, Arc<App>>;

fn internal(e: impl std::fmt::Display) -> CmdError {
    CmdError::new(
        "QFO-E199",
        qfo_core::Msg::new().t("internal error: ").sys(e),
        qfo_core::ErrorCode::E199.suggested_fix(),
    )
}

/// Records an error in the activity log on its way to the interface.
fn noted<T>(state: &App, r: Result<T, CmdError>) -> Result<T, CmdError> {
    if let Err(e) = &r {
        state.note_error(e);
    }
    r
}

/// Runs blocking work (dialogs, scans, plans) off the main thread.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, CmdError> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(internal)
}

/// Frees file dialogs that have closed.
///
/// On Linux, rfd (which tauri-plugin-dialog uses) never releases the GTK
/// file chooser it creates, so every closed dialog lived on as a hidden
/// window, still watching the last folder it showed. When that folder was
/// the destination, every copied file made GTK re-sort the hidden list on
/// the main thread, and the window froze for up to a minute during a
/// transfer (finding Q3). After each dialog, file-chooser windows that are
/// no longer shown are destroyed, on the main thread.
fn release_dialogs<R: Runtime>(app: &AppHandle<R>) {
    #[cfg(target_os = "linux")]
    {
        let _ = app.run_on_main_thread(|| {
            use gtk::prelude::*;
            for w in gtk::Window::list_toplevels() {
                if w.is::<gtk::FileChooserDialog>() && !w.is_visible() {
                    // SAFETY: on the GTK main thread; the dialog is closed
                    // and nothing uses it again (rfd never reuses it).
                    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                    unsafe { w.destroy() };
                }
            }
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = app;
}

/// Asks the user a yes-or-no question in a dialog of the operating
/// system, attached to the main window (never the interface's own: the
/// interface cannot answer it). Must not run on the main thread.
/// Text for a native dialog: without bidi controls or invisible format
/// characters, so a file name in it cannot reverse the question (C2-L3).
pub fn dialog_text(s: &str) -> String {
    s.chars()
        .filter(|&c| !qfo_core::naming::is_deceptive_char(c))
        .collect()
}

pub fn confirm_natively<R: Runtime>(app: &AppHandle<R>, c: &Confirmation) -> bool {
    use tauri_plugin_dialog::{MessageDialogButtons, MessageDialogKind};
    let mut d = app
        .dialog()
        .message(dialog_text(&c.message))
        .title(dialog_text(&c.title))
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            c.ok.clone(),
            "Cancel".to_string(),
        ));
    if let Some(w) = app.get_webview_window("main") {
        d = d.parent(&w);
    }
    #[cfg(feature = "e2e-hooks")]
    if let Some(answer) = crate::e2e_hooks::confirm(&c.title) {
        return answer;
    }
    d.blocking_show()
}

fn path_of(fp: FilePath) -> Option<PathBuf> {
    fp.into_path().ok()
}

/// A file dialog attached to the main window, starting in `start` if given.
fn dialog<R: Runtime>(app: &AppHandle<R>, title: &str, start: Option<PathBuf>) -> Dialog<R> {
    let mut d = app.dialog().file().set_title(title);
    if let Some(w) = app.get_webview_window("main") {
        d = d.set_parent(&w);
    }
    if let Some(dir) = start {
        d = d.set_directory(dir);
    }
    Dialog::new(d, title)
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
    // One dialog at a time: repeated clicks do nothing (Q10).
    let Some(_dialog) = state.begin_dialog() else {
        return Ok(None);
    };
    let start = volume_id.and_then(|id| state.volume_start_dir(&id));
    let d = dialog(&app, "Add music files", start).add_filter("Audio", AUDIO_EXTENSIONS);
    let picked = blocking(move || d.blocking_pick_files()).await?;
    release_dialogs(&app);
    let picked: Vec<PathBuf> = picked
        .unwrap_or_default()
        .into_iter()
        .filter_map(path_of)
        .collect();
    if picked.is_empty() {
        return Ok(None);
    }
    let me = Arc::clone(&state);
    me.grant(&picked);
    noted(&state, blocking(move || me.add_paths(&picked)).await?).map(Some)
}

/// "Add folder" (or "Browse music" on a drive card).
#[tauri::command]
pub async fn add_folder(
    app: AppHandle,
    state: Shared<'_>,
    volume_id: Option<String>,
) -> Result<Option<AddResult>, CmdError> {
    // One dialog at a time: repeated clicks do nothing (Q10).
    let Some(_dialog) = state.begin_dialog() else {
        return Ok(None);
    };
    let start = volume_id.and_then(|id| state.volume_start_dir(&id));
    let d = dialog(&app, "Add a music folder", start);
    let picked = blocking(move || d.blocking_pick_folder()).await?;
    release_dialogs(&app);
    let Some(dir) = picked.and_then(path_of) else {
        return Ok(None);
    };
    let me = Arc::clone(&state);
    let picked = vec![dir];
    me.grant(&picked);
    noted(&state, blocking(move || me.add_paths(&picked)).await?).map(Some)
}

#[tauri::command]
pub async fn save_queue(app: AppHandle, state: Shared<'_>) -> Result<Option<QueueState>, CmdError> {
    // One dialog at a time: repeated clicks do nothing (Q10).
    let Some(_dialog) = state.begin_dialog() else {
        return Ok(None);
    };
    let name = format!("{}.qfo.json", state.queue_state().name);
    let d = dialog(&app, "Save queue", None)
        .set_file_name(name)
        .add_filter("QFO queue", &["json"]);
    let picked = blocking(move || d.blocking_save_file()).await?;
    release_dialogs(&app);
    let Some(path) = picked.and_then(path_of) else {
        return Ok(None);
    };
    let me = Arc::clone(&state);
    // A file that does not exist yet is granted as exactly itself.
    me.grant(std::slice::from_ref(&path));
    noted(&state, blocking(move || me.save_queue(&path)).await?).map(Some)
}

#[tauri::command]
pub async fn load_queue(app: AppHandle, state: Shared<'_>) -> Result<Option<QueueState>, CmdError> {
    // One dialog at a time: repeated clicks do nothing (Q10).
    let Some(_dialog) = state.begin_dialog() else {
        return Ok(None);
    };
    let d = dialog(&app, "Open queue", None).add_filter("QFO queue", &["json"]);
    let picked = blocking(move || d.blocking_pick_file()).await?;
    release_dialogs(&app);
    let Some(path) = picked.and_then(path_of) else {
        return Ok(None);
    };
    let me = Arc::clone(&state);
    me.grant(std::slice::from_ref(&path));
    noted(&state, blocking(move || me.load_queue(&path)).await?).map(Some)
}

/// Chooses the destination folder, starting on the given drive.
#[tauri::command]
pub async fn choose_destination(
    app: AppHandle,
    state: Shared<'_>,
    volume_id: Option<String>,
) -> Result<Option<DestinationDto>, CmdError> {
    // One dialog at a time: repeated clicks do nothing (Q10).
    let Some(_dialog) = state.begin_dialog() else {
        return Ok(None);
    };
    let start = volume_id.and_then(|id| state.volume_start_dir(&id));
    let d = dialog(&app, "Choose where to send the music", start);
    let picked = blocking(move || d.blocking_pick_folder()).await?;
    release_dialogs(&app);
    let Some(dir) = picked.and_then(path_of) else {
        return Ok(None);
    };
    state.grant(std::slice::from_ref(&dir));
    noted(&state, state.set_destination(&dir)).map(Some)
}

#[tauri::command]
pub fn destination(state: Shared<'_>) -> Option<DestinationDto> {
    state.destination()
}

#[tauri::command]
pub fn list_volumes(state: Shared<'_>) -> Vec<VolumeDto> {
    state.volumes()
}

// ---------------------------------------------------------------- phones
//
// QFO's own phone browser: the interface gets opaque tokens for the
// folders and files the backend listed, and sends only those back.

#[tauri::command]
pub async fn phone_browse(
    state: Shared<'_>,
    volume_id: String,
    folder: Option<String>,
) -> Result<PhoneFolderDto, CmdError> {
    let me = Arc::clone(&state);
    noted(
        &state,
        blocking(move || me.phone_browse(&volume_id, folder.as_deref())).await?,
    )
}

#[tauri::command]
pub async fn phone_create_folder(
    state: Shared<'_>,
    folder: String,
    name: String,
) -> Result<PhoneFolderDto, CmdError> {
    let me = Arc::clone(&state);
    noted(
        &state,
        blocking(move || me.phone_create_folder(&folder, &name)).await?,
    )
}

#[tauri::command]
pub async fn phone_add(state: Shared<'_>, items: Vec<String>) -> Result<AddResult, CmdError> {
    let me = Arc::clone(&state);
    noted(&state, blocking(move || me.phone_add(&items)).await?)
}

/// Stops adding from a phone.
#[tauri::command]
pub fn phone_add_stop(state: Shared<'_>) {
    state.phone_add_stop();
}

#[tauri::command]
pub async fn phone_set_destination(
    state: Shared<'_>,
    folder: String,
) -> Result<Option<DestinationDto>, CmdError> {
    let me = Arc::clone(&state);
    noted(
        &state,
        blocking(move || me.phone_set_destination(&folder)).await?,
    )
}

// ------------------------------------------------------------- transfer

#[tauri::command]
pub async fn plan_transfer(
    state: Shared<'_>,
    request: TransferRequest,
) -> Result<PlanSummary, CmdError> {
    let me = Arc::clone(&state);
    noted(&state, blocking(move || me.plan(&request)).await?)
}

#[tauri::command]
pub async fn start_transfer(
    state: Shared<'_>,
    request: TransferRequest,
) -> Result<StartInfo, CmdError> {
    let me = Arc::clone(&state);
    noted(&state, blocking(move || me.start(request)).await?)
}

#[tauri::command]
pub async fn retry_transfer(state: Shared<'_>) -> Result<StartInfo, CmdError> {
    let me = Arc::clone(&state);
    noted(&state, blocking(move || me.resume_after_stop()).await?)
}

/// "Skip this file": takes the file at `index` of the stopped transfer out
/// of the queue.
#[tauri::command]
pub fn skip_transfer_file(state: Shared<'_>, index: usize) -> Result<QueueState, CmdError> {
    noted(&state, state.skip_file(index))
}

/// "Remove missing files from the queue".
#[tauri::command]
pub async fn remove_unavailable(state: Shared<'_>) -> Result<RemovedResult, CmdError> {
    let me = Arc::clone(&state);
    noted(&state, blocking(move || me.remove_unavailable()).await?)
}

/// The last transfer, for an interface that was reloaded.
#[tauri::command]
pub fn transfer_snapshot(state: Shared<'_>) -> Option<TransferSnapshot> {
    let s = state.transfer_snapshot();
    #[cfg(feature = "e2e-hooks")]
    crate::e2e_hooks::note_snapshot(match &s {
        None => "none",
        Some(s) if s.end.is_some() => "ended",
        Some(s) if s.paused => "paused",
        Some(_) => "running",
    });
    s
}

#[tauri::command]
pub fn dismiss_transfer(state: Shared<'_>) {
    state.dismiss_transfer();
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
    noted(&state, blocking(move || me.verify()).await?)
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
    noted(&state, blocking(move || me.resume_session()).await?)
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

// ---------------------------------------------------------- activity log

/// The scrubbed log entries from `since` on, for the Troubleshooting panel.
#[tauri::command]
pub fn log_view(state: Shared<'_>, since: u64, include_names: bool) -> qfo_log::LogView {
    state.log_view(since, include_names)
}

/// Exactly the text Copy log would put on the clipboard.
#[tauri::command]
pub fn log_preview(
    state: Shared<'_>,
    include_names: bool,
    severities: Vec<qfo_log::Severity>,
) -> qfo_log::Preview {
    state.log_preview(include_names, &severities)
}

/// "Copy to clipboard" in the preview: puts exactly the previewed text on
/// the clipboard. The only place QFO writes to the clipboard; nothing in
/// QFO reads it, and the webview is granted no clipboard permission.
/// Each preview is copied at most once, only as it was shown (with or
/// without file names, as the switch says), and at most once a second.
#[tauri::command]
pub fn copy_log(
    app: AppHandle,
    state: Shared<'_>,
    preview_id: u64,
    include_names: bool,
) -> Result<SavedLog, CmdError> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    let text = noted(&state, state.log_copy_text(preview_id, include_names))?;
    let done = SavedLog {
        lines: text.lines().count(),
        bytes: text.len(),
    };
    let written = app.clipboard().write_text(text).map_err(|e| {
        CmdError::new(
            "QFO-E199",
            qfo_core::Msg::new()
                .t("cannot copy to the clipboard: ")
                .sys(e),
            "Try again, or use Save log to file instead.",
        )
    });
    noted(&state, written)?;
    state.log().record(
        qfo_log::Entry::info()
            .t("Log copied to the clipboard (")
            .n(done.lines)
            .t(" lines, scrubbed)"),
    );
    Ok(done)
}

/// "Save log to file": the scrubbed log, to a file chosen in a save dialog.
#[tauri::command]
pub async fn save_log(
    app: AppHandle,
    state: Shared<'_>,
    include_names: bool,
    severities: Vec<qfo_log::Severity>,
) -> Result<Option<SavedLog>, CmdError> {
    // One dialog at a time: repeated clicks do nothing (Q10).
    let Some(_dialog) = state.begin_dialog() else {
        return Ok(None);
    };
    let name = format!(
        "qfo-log-{}.txt",
        qfo_log::time::date(
            qfo_log::time::now_ms(),
            qfo_devices::phone::local_offset_secs
        )
    );
    let d = dialog(&app, "Save log", None)
        .set_file_name(name)
        .add_filter("Text", &["txt"]);
    let picked = blocking(move || d.blocking_save_file()).await?;
    release_dialogs(&app);
    let Some(path) = picked.and_then(path_of) else {
        return Ok(None);
    };
    let me = Arc::clone(&state);
    noted(
        &state,
        blocking(move || me.log_save(&path, include_names, &severities)).await?,
    )
    .map(Some)
}

#[tauri::command]
pub fn log_clear(state: Shared<'_>) {
    state.log_clear();
}

#[tauri::command]
pub fn log_set_debug(state: Shared<'_>, on: bool) {
    state.log_set_debug(on);
}

#[cfg(test)]
mod dialog_text_tests {
    /// C2-L3: a right-to-left override in a name cannot reverse a native question.
    #[test]
    fn native_dialog_text_has_no_bidi_controls() {
        let q = "Replace '\u{202e}gnp.exe' and \u{2066}x\u{2069}?\nOK";
        assert_eq!(super::dialog_text(q), "Replace 'gnp.exe' and x?\nOK");
    }
}
