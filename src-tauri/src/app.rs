//! The app's state and operations, without any Tauri types so it can be
//! tested directly. Everything here is a thin layer over `qfo-core` and
//! `qfo-devices`: it holds the queue, the user-granted paths, the volumes
//! and the destination, checks every path against the grants, and turns
//! core results into the data the interface shows.

use crate::activity;
use crate::dto::*;
use crate::grants::Grants;
use qfo_core::destfs::{DestFs, StdFs};
use qfo_core::events::{Event, EventSink};
use qfo_core::fsinfo::{FsKind, Places};
use qfo_core::journal::{EntryStatus, Journal};
use qfo_core::naming::{clean_line, fold_key, natural_cmp};
use qfo_core::phonepath::{has_phone_scheme, is_path_part, PhonePath, SCHEME};
use qfo_core::plan::{plan_from, recommended_method, Plan, PlanOptions};
use qfo_core::queue::{NewTrack, Queue, TrackId};
use qfo_core::scan::{scan, ScanOptions};
use qfo_core::sort::SortOptions;
use qfo_core::transfer::{TransferControl, TransferEngine, TransferOptions};
use qfo_core::verify::verify_destination;
use qfo_core::ErrorCode;
use qfo_devices::phone::fs::{scan_phone_with, MixedSource, PhoneFs};
use qfo_devices::phone::{PhoneBackend, PhoneInfo, PhoneState};
use qfo_devices::{volume_for, Volume, VolumeKind};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Sends a named event with a JSON payload to the interface.
pub type Emit = Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>;

/// A question QFO asks the user itself, in a dialog of the operating
/// system (never the interface's own), before it uses a phone: the
/// interface alone cannot give QFO access to a phone (R-M6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmation {
    pub title: String,
    pub message: String,
    /// The button that says yes ("Add", "Send here", "Replace").
    pub ok: String,
}

/// Shows a [`Confirmation`] and says whether the user agreed.
pub type Confirm = Arc<dyn Fn(&Confirmation) -> bool + Send + Sync>;

pub const EV_QUEUE: &str = "qfo://queue";
pub const EV_VOLUMES: &str = "qfo://volumes";
pub const EV_TRANSFER: &str = "qfo://transfer";
pub const EV_TRANSFER_END: &str = "qfo://transfer-end";
pub const EV_DROP: &str = "qfo://drop";
/// The user asked to close QFO while a transfer runs.
pub const EV_CLOSE_REQUESTED: &str = "qfo://close-requested";
/// The activity log changed.
pub const EV_LOG: &str = "qfo://log";
/// Adding from a phone: how many tracks were found so far.
pub const EV_PHONE_ADD: &str = "qfo://phone-add";

/// The most rows sent in one call.
pub const MAX_ROWS_PER_CALL: usize = 250_000;
/// The least time between two progress events sent to the interface.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// The session file in the app's data folder: the queue's name, the
/// destination and the last transfer's options. The queue itself is saved
/// beside it as a queue file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Session {
    version: u32,
    name: String,
    dest: Option<PathBuf>,
    request: Option<TransferRequest>,
}

const SESSION_FILE: &str = "session.json";
const SESSION_QUEUE: &str = "session-queue.qfo.json";
/// The largest session file QFO reads.
const MAX_SESSION_BYTES: u64 = 64 * 1024;
/// The most entries one phone browser level lists.
const MAX_PHONE_ENTRIES: usize = 20_000;
/// Phone browser tokens kept before old ones are forgotten.
const MAX_PHONE_TOKENS: usize = 200_000;

struct Inner {
    queue: Queue,
    name: String,
    grants: Grants,
    volumes: Vec<Volume>,
    /// The phones the phone backend sees (also those not usable now).
    phones: Vec<PhoneInfo>,
    /// Phone browser tokens (random, 128 bits): what the interface may
    /// refer to.
    phone_tokens: HashMap<String, PhonePath>,
    dest: Option<PathBuf>,
    last_request: Option<TransferRequest>,
    /// The tracks of the last transfer started (or refused by its check),
    /// in its order: what the file index of its error refers to.
    transfer_tracks: Vec<TrackId>,
}

/// The file in the app's data folder holding this installation's salt for
/// phone device keys.
const SALT_FILE: &str = "phone-key-salt";

/// This installation's random salt for phone device keys (S-L3), from
/// `dir`, made the first time. Phone keys then differ between computers,
/// so a key in a journal or session says nothing about the phone elsewhere.
pub fn install_salt(dir: &Path) -> [u8; 32] {
    let path = dir.join(SALT_FILE);
    if let Ok(b) = std::fs::read(&path) {
        if let Ok(salt) = <[u8; 32]>::try_from(b.as_slice()) {
            return salt;
        }
    }
    let mut salt = [0u8; 32];
    if getrandom::fill(&mut salt).is_err() {
        for (i, c) in salt.chunks_mut(16).enumerate() {
            let t = random_token();
            for (j, b) in c.iter_mut().enumerate() {
                *b = u8::from_str_radix(&t[j * 2..j * 2 + 2], 16).unwrap_or(i as u8);
            }
        }
    }
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(&path, salt);
    salt
}

/// 128 random bits from the operating system, in hex.
fn random_token() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        // No system randomness (never expected): keyed hashes, which the
        // standard library seeds from the system once per process.
        use std::hash::{BuildHasher, RandomState};
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let a = RandomState::new().hash_one(n).to_le_bytes();
        let c = RandomState::new().hash_one(n).to_le_bytes();
        b[..8].copy_from_slice(&a);
        b[8..].copy_from_slice(&c);
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The volume id of a phone.
fn phone_volume_id(key: &str) -> String {
    format!("phone:{key}")
}

impl Inner {
    /// The drives and the phones, as volumes. A phone's "mount" is the
    /// start of its phone paths, so `volume_for` finds it.
    fn vols(&self) -> Vec<Volume> {
        let mut v = self.volumes.clone();
        v.extend(self.phones.iter().map(|p| Volume {
            id: phone_volume_id(&p.key),
            name: p.name.clone(),
            mount: PathBuf::from(format!("{SCHEME}/{}", p.key)),
            fs: "MTP".into(),
            total_bytes: p.storages.iter().map(|s| s.total_bytes).sum(),
            free_bytes: p.storages.iter().map(|s| s.free_bytes).sum(),
            kind: VolumeKind::Phone,
        }));
        v
    }

    fn phone(&self, key: &str) -> Option<&PhoneInfo> {
        self.phones.iter().find(|p| p.key == key)
    }

    /// A token the interface can send back for `p`: 128 random bits, so
    /// a token cannot be guessed from another (R-M6).
    fn token(&mut self, p: PhonePath) -> String {
        if self.phone_tokens.len() >= MAX_PHONE_TOKENS {
            self.phone_tokens.clear();
        }
        let t = random_token();
        self.phone_tokens.insert(t.clone(), p);
        t
    }
}

/// Where restoring the last session is (finding C2-M1).
#[derive(Default)]
enum RestorePhase {
    /// No session is kept (no session folder).
    #[default]
    NotKept,
    /// A session may be waiting on disk; nothing has been restored yet.
    Pending,
    /// Being restored (a big queue takes a while).
    Running,
    /// Restored; the result waits for the interface to take it, once.
    Done(Option<SessionDto>),
}

/// Restoring the session comes before anything that changes the queue or
/// the destination: such a change waits for the restore and then applies
/// on top of it, so a click during start-up cannot make QFO drop the saved
/// queue, and the session on disk is never overwritten before it was read.
#[derive(Default)]
struct RestoreGate {
    phase: Mutex<RestorePhase>,
    changed: Condvar,
}

/// The app. Shared between commands and background threads.
pub struct App {
    inner: Mutex<Inner>,
    emit: Emit,
    journal_dir: PathBuf,
    /// Where the session is kept between runs (None: not kept).
    session_dir: Option<PathBuf>,
    engine: TransferEngine,
    busy: AtomicBool,
    /// The number of the last run started.
    runs: AtomicU64,
    /// Where the last run is, for an interface that reloads (C1-M3).
    snapshot: Mutex<Option<TransferSnapshot>>,
    /// A file dialog is open (or its choice is being added): another one
    /// is not opened on top (finding Q10).
    picking: Arc<AtomicBool>,
    control: Mutex<Option<Arc<TransferControl>>>,
    /// The network mounts to refuse (None: read this computer's each time).
    places: Option<Places>,
    /// Phones (None: phones are not used).
    phones: Option<Arc<dyn PhoneBackend>>,
    /// Set to stop the phone add in progress.
    phone_adding: Mutex<Option<Arc<AtomicBool>>>,
    /// Asks the user (a native dialog); by default nothing is agreed.
    confirm: Confirm,
    /// The user agreed, since the phone destination was last connected,
    /// to send to it. A phone destination restored from the last session,
    /// or one unplugged and plugged in again (perhaps another device
    /// claiming its name), is asked about again before a transfer (S-L3).
    phone_dest_confirmed: AtomicBool,
    /// The activity log (in memory only; scrubbed before it is shown).
    log: Arc<qfo_log::Log>,
    /// Restoring the last session (C2-M1).
    restore: RestoreGate,
    /// The plan the Transfer dialog last showed and the time its date
    /// preview was computed from (C1-L8).
    planned_at: Mutex<Option<(String, std::time::SystemTime)>>,
    /// Files the user skipped ("Skip this file") since the transfer was
    /// started from the Transfer dialog, for its summary (C2-L4).
    user_skipped: AtomicUsize,
}

/// Where a transfer reads from and writes to.
struct Io {
    src: MixedSource,
    dest: Box<dyn DestFs + Send + Sync>,
}

fn to_value<T: Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

/// The longest text shown in one cell of a row.
const ROW_TEXT_MAX: usize = 500;

/// Display text: one line, without bidirectional controls or zero-width
/// characters, which could make a tag or a name read differently from what
/// it is (`\u{202E}gnp.exe` showing as "exe.png", finding C1-L6).
fn shown(s: &str) -> String {
    clean_line(s, ROW_TEXT_MAX)
}

fn row(t: &qfo_core::queue::Track, volumes: &[Volume]) -> Row {
    let file = t.file_name();
    let tg = &t.tags;
    let vol = volume_for(&t.path, volumes);
    Row {
        id: t.id.0,
        title: shown(&tg.title.clone().unwrap_or_else(|| {
            Path::new(&file)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| file.clone())
        })),
        artist: shown(
            tg.artist
                .as_deref()
                .or(tg.album_artist.as_deref())
                .unwrap_or_default(),
        ),
        album: shown(tg.album.as_deref().unwrap_or_default()),
        disc: tg.disc,
        track: tg.track,
        duration_ms: tg.duration_ms,
        size: t.size,
        file: shown(&file),
        source: vol.map(|v| shown(&v.name)),
        source_kind: vol.map(|v| v.kind),
    }
}

/// The folder inside its volume, '/'-separated, for display.
fn destination_dto(dest: &Path, inner: &Inner) -> DestinationDto {
    if let Some(p) = PhonePath::parse(dest) {
        let phone = inner.phone(&p.device);
        let storage = phone
            .and_then(|ph| ph.storages.iter().find(|s| s.key == p.storage))
            .map(|s| s.description.clone());
        // One storage: its name adds nothing ("Internal storage").
        let several = phone.is_some_and(|ph| ph.storages.len() > 1);
        let mut parts: Vec<String> = Vec::new();
        if several {
            parts.extend(storage);
        }
        parts.extend(p.parts.iter().map(|x| clean_line(x, 255)));
        return DestinationDto {
            volume_id: Some(phone_volume_id(&p.device)),
            volume_name: phone
                .map(|ph| ph.name.clone())
                .unwrap_or_else(|| "Phone".into()),
            volume_kind: Some(VolumeKind::Phone),
            folder: parts.join("/"),
        };
    }
    let volumes = inner.vols();
    let vol = volume_for(dest, &volumes);
    // Compared without the `\\?\` a canonical Windows path carries.
    let plain = qfo_devices::comparable_path(dest);
    let rel = vol
        .and_then(|v| {
            plain
                .strip_prefix(qfo_devices::comparable_path(&v.mount))
                .ok()
        })
        .map(|r| {
            r.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        });
    match (vol, rel) {
        (Some(v), Some(rel)) => DestinationDto {
            volume_id: Some(v.id.clone()),
            volume_name: v.name.clone(),
            volume_kind: Some(v.kind),
            folder: rel,
        },
        // On no drive QFO lists (yet): still this computer, and the folder
        // is named (cycle 2 nit: the folder name was missing).
        _ => DestinationDto {
            volume_id: None,
            volume_name: "This computer".into(),
            volume_kind: None,
            folder: dest
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| dest.to_string_lossy().into_owned()),
        },
    }
}

impl App {
    pub fn new(journal_dir: PathBuf, emit: Emit) -> Self {
        App {
            inner: Mutex::new(Inner {
                queue: Queue::new(),
                name: "New queue".to_string(),
                grants: Grants::new(),
                volumes: Vec::new(),
                phones: Vec::new(),
                phone_tokens: HashMap::new(),
                dest: None,
                last_request: None,
                transfer_tracks: Vec::new(),
            }),
            emit,
            journal_dir,
            session_dir: None,
            engine: TransferEngine::new(),
            busy: AtomicBool::new(false),
            runs: AtomicU64::new(0),
            snapshot: Mutex::new(None),
            picking: Arc::default(),
            control: Mutex::new(None),
            places: None,
            phones: None,
            phone_adding: Mutex::new(None),
            confirm: Arc::new(|_| false),
            phone_dest_confirmed: AtomicBool::new(false),
            log: Arc::new(qfo_log::Log::new(qfo_log::ScrubContext::from_env())),
            restore: RestoreGate::default(),
            user_skipped: AtomicUsize::new(0),
            planned_at: Mutex::new(None),
        }
    }

    /// Writes to `log` instead of a log of its own.
    pub fn with_log(mut self, log: Arc<qfo_log::Log>) -> Self {
        self.log = log;
        self
    }

    /// The activity log.
    pub fn log(&self) -> &Arc<qfo_log::Log> {
        &self.log
    }

    /// Records an error the interface is about to show.
    pub fn note_error(&self, e: &CmdError) {
        self.log.record(activity::error_entry(e));
    }

    // ------------------------------------------------------- activity log

    /// The scrubbed log entries from `since` on.
    pub fn log_view(&self, since: u64, include_names: bool) -> qfo_log::LogView {
        self.log.view(since, include_names)
    }

    fn export_options(
        include_names: bool,
        severities: &[qfo_log::Severity],
    ) -> qfo_log::ExportOptions {
        let mut o = qfo_log::ExportOptions {
            include_names,
            severities: [false; 4],
        };
        for s in severities {
            o.severities[s.index()] = true;
        }
        o
    }

    /// Exactly the text Copy log will put on the clipboard.
    pub fn log_preview(
        &self,
        include_names: bool,
        severities: &[qfo_log::Severity],
    ) -> qfo_log::Preview {
        self.log
            .preview(Self::export_options(include_names, severities))
    }

    /// The text of preview `id`, for the clipboard: only if the preview
    /// was made with `include_names` (what the switch shows), once, and
    /// not within a second of the last copy (findings R6, P-L4).
    pub fn log_copy_text(&self, id: u64, include_names: bool) -> Result<String, CmdError> {
        use qfo_log::CopyRefused;
        self.log
            .preview_text(id, include_names)
            .map_err(|why| match why {
                CopyRefused::Stale => CmdError::new(
                    "QFO-E199",
                    "the log changed since the preview was shown, or it was already copied",
                    "Press Copy log again to see the new preview.",
                ),
                CopyRefused::NamesChanged => CmdError::new(
                    "QFO-E199",
                    "\"Include full file names\" changed since the preview was shown",
                    "Look at the new preview, then press Copy to clipboard again.",
                ),
                CopyRefused::TooSoon => CmdError::new(
                    "QFO-E199",
                    "the log was copied a moment ago",
                    "Wait a second, then press Copy to clipboard again.",
                ),
            })
    }

    /// Writes the scrubbed log to a file the user chose in a save dialog.
    pub fn log_save(
        &self,
        path: &Path,
        include_names: bool,
        severities: &[qfo_log::Severity],
    ) -> Result<SavedLog, CmdError> {
        let e = self
            .log
            .export(Self::export_options(include_names, severities));
        std::fs::write(path, e.text.as_bytes()).map_err(|err| {
            CmdError::new(
                "QFO-E107",
                qfo_core::Msg::new().t("cannot save the log: ").io(&err),
                "Choose another folder, one you can write to.",
            )
        })?;
        self.log.record(
            qfo_log::Entry::info()
                .t("Log saved to a file (")
                .n(e.lines)
                .t(" lines, scrubbed)"),
        );
        Ok(SavedLog {
            lines: e.lines,
            bytes: e.bytes,
        })
    }

    pub fn log_clear(&self) {
        self.log.clear();
    }

    pub fn log_set_debug(&self, on: bool) {
        self.log.set_debug(on);
        self.log.record(qfo_log::Entry::info().t(if on {
            "Debug logging on"
        } else {
            "Debug logging off"
        }));
    }

    /// Uses `confirm` to ask the user before a phone is used.
    pub fn with_confirm(mut self, confirm: Confirm) -> Self {
        self.confirm = confirm;
        self
    }

    fn ask(&self, title: &str, message: String, ok: &str) -> bool {
        (self.confirm)(&Confirmation {
            title: title.to_string(),
            message,
            ok: ok.to_string(),
        })
    }

    /// A phone folder or file as the user sees it: the phone's name, then
    /// the path inside it.
    fn phone_place(inner: &Inner, p: &PhonePath) -> String {
        let phone = inner
            .phone(&p.device)
            .map(|ph| ph.name.clone())
            .unwrap_or_else(|| "Phone".into());
        let several = inner
            .phone(&p.device)
            .is_some_and(|ph| ph.storages.len() > 1);
        let mut parts: Vec<String> = Vec::new();
        if several || p.parts.is_empty() {
            let storage = inner
                .phone(&p.device)
                .and_then(|ph| ph.storages.iter().find(|s| s.key == p.storage))
                .map(|s| s.description.clone())
                .unwrap_or_else(|| "Storage".into());
            parts.push(storage);
        }
        parts.extend(p.parts.iter().map(|x| clean_line(x, 80)));
        format!("{phone}: {}", parts.join("/"))
    }

    /// Uses `backend` for phones.
    pub fn with_phones(mut self, backend: Arc<dyn PhoneBackend>) -> Self {
        self.phones = Some(backend);
        self
    }

    /// Uses `places` instead of this computer's mounts (for tests).
    #[cfg(test)]
    pub fn with_places(mut self, places: Places) -> Self {
        self.places = Some(places);
        self
    }

    /// Claims the one file dialog QFO shows at a time. `None` while another
    /// dialog is open or its choice is still being added: the caller then
    /// does nothing (finding Q10). The claim ends when the guard drops.
    pub fn begin_dialog(&self) -> Option<DialogGuard> {
        self.picking
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| DialogGuard(Arc::clone(&self.picking)))
    }

    /// The network drives and shares QFO refuses (finding R5).
    fn places(&self) -> Places {
        self.places.clone().unwrap_or_else(Places::read)
    }

    /// Keeps the session (queue, destination, options) in `dir` between
    /// runs of the app.
    pub fn with_session_dir(mut self, dir: PathBuf) -> Self {
        self.session_dir = Some(dir);
        *self.restore_phase() = RestorePhase::Pending;
        self
    }

    fn restore_phase(&self) -> MutexGuard<'_, RestorePhase> {
        self.restore.phase.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Starts restoring the last session in the background, at start-up,
    /// before the interface can ask for anything (C2-M1).
    pub fn start_restore(self: &Arc<Self>) {
        let me = Arc::clone(self);
        std::thread::spawn(move || me.ensure_restored());
    }

    /// Restores the last session now if that has not happened yet, or
    /// waits for the restore in progress. Everything that changes the
    /// queue or the destination calls this first (C2-M1).
    fn ensure_restored(&self) {
        let mut phase = self.restore_phase();
        loop {
            match *phase {
                RestorePhase::Pending => break,
                RestorePhase::Running => {
                    phase = self
                        .restore
                        .changed
                        .wait(phase)
                        .unwrap_or_else(|p| p.into_inner());
                }
                RestorePhase::NotKept | RestorePhase::Done(_) => return,
            }
        }
        *phase = RestorePhase::Running;
        drop(phase);
        /// Ends the restore even if reading the session panics, so that
        /// nothing waits for it forever.
        struct Finish<'a>(&'a App, Option<SessionDto>);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                *self.0.restore_phase() = RestorePhase::Done(self.1.take());
                self.0.restore.changed.notify_all();
            }
        }
        let mut finish = Finish(self, None);
        finish.1 = self.restore_now();
    }

    /// The session has been read (or none is kept): saving it now cannot
    /// overwrite a saved session that was never restored.
    fn restore_finished(&self) -> bool {
        matches!(
            *self.restore_phase(),
            RestorePhase::NotKept | RestorePhase::Done(_)
        )
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while holding the lock must not stop the app for good.
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn state_of(inner: &Inner) -> QueueState {
        let tracks = inner.queue.tracks();
        QueueState {
            name: inner.name.clone(),
            order: tracks.iter().map(|t| t.id.0).collect(),
            can_undo: inner.queue.can_undo(),
            can_redo: inner.queue.can_redo(),
            total_bytes: tracks.iter().map(|t| t.size).sum(),
            total_ms: tracks.iter().filter_map(|t| t.tags.duration_ms).sum(),
        }
    }

    // ------------------------------------------------------------ queue

    pub fn queue_state(&self) -> QueueState {
        Self::state_of(&self.lock())
    }

    /// Display rows for these ids (unknown ids are left out).
    pub fn rows(&self, ids: &[u64]) -> Vec<Row> {
        let inner = self.lock();
        let vols = inner.vols();
        let wanted: HashSet<u64> = ids.iter().take(MAX_ROWS_PER_CALL).copied().collect();
        inner
            .queue
            .tracks()
            .iter()
            .filter(|t| wanted.contains(&t.id.0))
            .map(|t| row(t, &vols))
            .collect()
    }

    fn ids(ids: &[u64]) -> Vec<TrackId> {
        ids.iter().map(|&i| TrackId(i)).collect()
    }

    pub fn move_items(&self, ids: &[u64], to: usize) -> QueueState {
        self.ensure_restored();
        let mut inner = self.lock();
        inner.queue.move_items(&Self::ids(ids), to);
        Self::state_of(&inner)
    }

    pub fn remove(&self, ids: &[u64]) -> QueueState {
        self.ensure_restored();
        let mut inner = self.lock();
        inner.queue.remove(&Self::ids(ids));
        Self::state_of(&inner)
    }

    pub fn undo(&self) -> QueueState {
        self.ensure_restored();
        let mut inner = self.lock();
        inner.queue.undo();
        Self::state_of(&inner)
    }

    pub fn redo(&self) -> QueueState {
        self.ensure_restored();
        let mut inner = self.lock();
        inner.queue.redo();
        Self::state_of(&inner)
    }

    pub fn sort(&self, key: SortKey, ignore_the: bool) -> QueueState {
        self.ensure_restored();
        let mut inner = self.lock();
        inner.queue.sort(SortOptions {
            by: key.into(),
            ignore_the,
        });
        let state = Self::state_of(&inner);
        drop(inner);
        self.log
            .record(activity::sort_entry(key, ignore_the, state.order.len()));
        state
    }

    pub fn search(&self, query: &str) -> Vec<u64> {
        self.lock()
            .queue
            .search(query)
            .iter()
            .map(|i| i.0)
            .collect()
    }

    // ------------------------------------------------- user-chosen paths

    /// Records paths the user chose in a dialog or dropped on the window.
    pub fn grant(&self, paths: &[PathBuf]) {
        let mut inner = self.lock();
        for p in paths {
            inner.grants.grant(p);
        }
    }

    /// Adds files and folders to the end of the queue. Every path must have
    /// been granted (chosen by the user); otherwise nothing is added.
    pub fn add_paths(&self, paths: &[PathBuf]) -> Result<AddResult, CmdError> {
        self.ensure_restored();
        {
            let inner = self.lock();
            if paths.is_empty() || paths.iter().any(|p| !inner.grants.allows(p)) {
                return Err(CmdError::not_granted());
            }
        }
        // Nothing is read from another computer (finding R5).
        let places = self.places();
        for p in paths {
            places.check(p, "This file or folder")?;
        }
        // Scan without holding the lock: big folders take a while.
        let opts = ScanOptions {
            places: Some(places),
            ..ScanOptions::default()
        };
        let sink = activity::ScanLog {
            log: &self.log,
            issues: Default::default(),
        };
        let report = scan(paths, &opts, &sink);
        let mut inner = self.lock();
        let added = report.files.len();
        let skipped = report.issue_count();
        inner
            .queue
            .push(report.files.into_iter().map(NewTrack::from).collect());
        let state = Self::state_of(&inner);
        drop(inner);
        self.log
            .record(activity::added_entry(paths, added, skipped));
        Ok(AddResult {
            state,
            added,
            skipped,
            stopped: false,
        })
    }

    /// Grants and adds paths from a drag and drop onto the window, then
    /// tells the interface.
    pub fn add_dropped(&self, paths: &[PathBuf]) {
        self.ensure_restored();
        self.grant(paths);
        (self.emit)(EV_DROP, serde_json::json!({ "state": "busy" }));
        match self.add_paths(paths) {
            Ok(r) => {
                (self.emit)(EV_QUEUE, to_value(&r.state));
                (self.emit)(
                    EV_DROP,
                    serde_json::json!({ "state": "done", "added": r.added, "skipped": r.skipped }),
                );
                self.emit_volumes();
            }
            Err(e) => {
                self.note_error(&e);
                (self.emit)(EV_DROP, serde_json::json!({ "state": "error", "error": e }))
            }
        }
    }

    /// Saves the queue to a file the user chose in a save dialog.
    pub fn save_queue(&self, path: &Path) -> Result<QueueState, CmdError> {
        let mut inner = self.lock();
        if !inner.grants.allows(path) {
            return Err(CmdError::not_granted());
        }
        inner.queue.save(path).map_err(|e| {
            CmdError::new(
                "QFO-E199",
                qfo_core::Msg::new().t("cannot save the queue: ").io(&e),
                ErrorCode::E199.suggested_fix(),
            )
        })?;
        if let Some(stem) = path.file_stem() {
            inner.name = stem.to_string_lossy().into_owned();
        }
        Ok(Self::state_of(&inner))
    }

    /// Opens a queue file the user chose. Exactly the files it lists become
    /// granted (the user chose this list of files earlier).
    pub fn load_queue(&self, path: &Path) -> Result<QueueState, CmdError> {
        self.ensure_restored();
        if !self.lock().grants.allows(path) {
            return Err(CmdError::not_granted());
        }
        let q = Queue::load_in(path, &self.places())?;
        let mut inner = self.lock();
        inner.grants.clear_files();
        inner.grants.grant_file(path);
        for t in q.tracks() {
            inner.grants.grant_file(&t.path);
        }
        inner.queue = q;
        inner.name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Queue".to_string());
        let state = Self::state_of(&inner);
        drop(inner);
        self.emit_volumes();
        Ok(state)
    }

    // ------------------------------------------------------- session

    /// Saves the queue, the destination and the last options into the
    /// session folder, so closing QFO (or a crash during a transfer) does
    /// not lose them (finding Q4).
    pub fn save_session(&self) -> Result<(), CmdError> {
        let Some(dir) = &self.session_dir else {
            return Ok(());
        };
        if !self.restore_finished() {
            // The saved session was not read yet: keep it as it is (C2-M1).
            return Ok(());
        }
        let err = |e: std::io::Error| {
            CmdError::new(
                "QFO-E199",
                qfo_core::Msg::new().t("cannot save the session: ").io(&e),
                ErrorCode::E199.suggested_fix(),
            )
        };
        std::fs::create_dir_all(dir).map_err(err)?;
        let inner = self.lock();
        inner.queue.save(&dir.join(SESSION_QUEUE)).map_err(err)?;
        let session = Session {
            version: 1,
            name: inner.name.clone(),
            dest: inner.dest.clone(),
            request: inner.last_request,
        };
        drop(inner);
        let json = serde_json::to_vec(&session).map_err(|e| err(std::io::Error::other(e)))?;
        qfo_core::journal::write_atomic(&dir.join(SESSION_FILE), &json).map_err(err)
    }

    /// The restored last session, for the interface, once (waits while it
    /// is being restored): the queue, the destination, whether a transfer
    /// to it is unfinished. `None` if there is nothing (more) to show.
    pub fn restore_session(&self) -> Option<SessionDto> {
        self.ensure_restored();
        let mut session = match &mut *self.restore_phase() {
            RestorePhase::Done(result) => result.take()?,
            _ => return None,
        };
        // Shown as it is now: a change that waited for the restore is in
        // it, and the drives found since start-up name the destination.
        let inner = self.lock();
        session.state = Self::state_of(&inner);
        session.destination = inner.dest.as_ref().map(|d| destination_dto(d, &inner));
        Some(session)
    }

    /// Restores the last session into an empty app: the queue (its files
    /// become usable again: the user chose them before), the destination
    /// if it is still there, and whether a transfer to it is unfinished.
    /// `None` if there is nothing to restore.
    fn restore_now(&self) -> Option<SessionDto> {
        let dir = self.session_dir.as_ref()?;
        let bytes = std::fs::File::open(dir.join(SESSION_FILE))
            .ok()
            .and_then(|f| {
                use std::io::Read;
                let mut b = Vec::new();
                f.take(MAX_SESSION_BYTES + 1).read_to_end(&mut b).ok()?;
                Some(b)
            })?;
        if bytes.len() as u64 > MAX_SESSION_BYTES {
            return None;
        }
        let session: Session = serde_json::from_slice(&bytes).ok()?;
        if session.version != 1 {
            return None;
        }
        let queue = Queue::load(&dir.join(SESSION_QUEUE)).ok();
        let mut inner = self.lock();
        if !inner.queue.is_empty() || inner.dest.is_some() {
            return None;
        }
        if let Some(q) = queue {
            for t in q.tracks() {
                inner.grants.grant_file(&t.path);
            }
            inner.queue = q;
            inner.name = session.name.clone();
        }
        inner.last_request = session.request;
        let dest = session.dest.filter(|d| {
            if has_phone_scheme(d) {
                // Kept even while the phone is unplugged: it is checked
                // again when a transfer is planned.
                PhonePath::parse(d).is_some()
            } else {
                d.is_absolute() && !self.places().is_network(d) && d.is_dir()
            }
        });
        if let Some(d) = &dest {
            inner.grants.grant(d);
            inner.dest = Some(d.clone());
        }
        let state = Self::state_of(&inner);
        let destination = dest.as_ref().map(|d| destination_dto(d, &inner));
        drop(inner);
        let unfinished = dest
            .as_ref()
            .and_then(|d| {
                if has_phone_scheme(d) {
                    Some(d.clone())
                } else {
                    std::fs::canonicalize(d).ok()
                }
            })
            .and_then(|d| Journal::load_for(&self.journal_dir, &d).ok().flatten())
            .filter(|j| !j.completed && session.request.is_some())
            .map(|j| {
                let finished = || {
                    j.entries
                        .iter()
                        .filter(|e| matches!(e.status, EntryStatus::Done | EntryStatus::Skipped))
                };
                ResumeDto {
                    done: finished().count(),
                    total: j.entries.len(),
                    bytes: finished().map(|e| e.size).sum(),
                }
            });
        if state.order.is_empty() && destination.is_none() {
            return None;
        }
        self.emit_volumes();
        Some(SessionDto {
            state,
            destination,
            unfinished,
            request: session.request,
        })
    }

    /// Resumes the unfinished transfer of the restored session, with its
    /// options, but only if it still matches the queue and destination
    /// (otherwise starting would begin a new transfer).
    pub fn resume_session(self: &Arc<Self>) -> Result<StartInfo, CmdError> {
        let req = self.lock().last_request.ok_or_else(nothing_to_resume)?;
        self.start_checked(req, true)
    }

    // ------------------------------------------------------- volumes

    pub fn set_volumes(&self, volumes: Vec<Volume>) {
        let mut inner = self.lock();
        let changes = activity::volume_changes(&inner.volumes, &volumes);
        inner.volumes = volumes;
        drop(inner);
        for e in changes {
            self.log.record(e);
        }
        self.emit_volumes();
    }

    /// The phones the phone watcher sees now.
    pub fn set_phones(&self, phones: Vec<PhoneInfo>) {
        let mut inner = self.lock();
        if let Some(p) = inner.dest.as_deref().and_then(PhonePath::parse) {
            if !phones
                .iter()
                .any(|ph| ph.key == p.device && ph.state == PhoneState::Ready)
            {
                // Gone (or locked): agreed again once it is back.
                self.phone_dest_confirmed.store(false, Ordering::SeqCst);
            }
        }
        let changes = activity::phone_changes(&inner.phones, &phones);
        inner.phones = phones;
        drop(inner);
        for e in changes {
            self.log.record(e);
        }
        self.emit_volumes();
    }

    fn emit_volumes(&self) {
        (self.emit)(EV_VOLUMES, to_value(&self.volumes()));
    }

    /// The volumes (drives and phones) with their current role.
    pub fn volumes(&self) -> Vec<VolumeDto> {
        let inner = self.lock();
        let vols = inner.vols();
        let dest_id = inner
            .dest
            .as_ref()
            .and_then(|d| volume_for(d, &vols))
            .map(|v| v.id.clone());
        let mut sources: HashSet<&str> = HashSet::new();
        for t in inner.queue.tracks() {
            if let Some(v) = volume_for(&t.path, &vols) {
                sources.insert(v.id.as_str());
            }
        }
        vols.iter()
            .map(|v| {
                let problem = (v.kind == VolumeKind::Phone)
                    .then(|| {
                        let key = v.id.strip_prefix("phone:").unwrap_or_default();
                        inner.phone(key).map(|p| p.state)
                    })
                    .flatten()
                    .filter(|s| *s != PhoneState::Ready)
                    .map(|s| CmdError::new(s.code().unwrap_or("QFO-E199"), s.message(), s.fix()));
                VolumeDto {
                    id: v.id.clone(),
                    name: v.name.clone(),
                    kind: v.kind,
                    fs: v.fs.clone(),
                    total_bytes: v.total_bytes,
                    free_bytes: v.free_bytes,
                    role: if dest_id.as_deref() == Some(v.id.as_str()) {
                        Role::Destination
                    } else if sources.contains(v.id.as_str()) {
                        Role::Source
                    } else {
                        Role::Ready
                    },
                    problem,
                }
            })
            .collect()
    }

    /// Where a dialog should start for this volume (not a grant).
    pub fn volume_start_dir(&self, id: &str) -> Option<PathBuf> {
        let inner = self.lock();
        let v = inner.volumes.iter().find(|v| v.id == id)?;
        if v.id == "home" {
            // The user's Music folder (finding R4), if it is on this volume.
            if let Some(music) = qfo_devices::music_folder().filter(|m| m.starts_with(&v.mount)) {
                return Some(music);
            }
        }
        Some(v.mount.clone())
    }

    // ---------------------------------------------------- destination

    /// Sets the destination to a folder the user chose.
    pub fn set_destination(&self, dir: &Path) -> Result<DestinationDto, CmdError> {
        self.ensure_restored();
        if !self.lock().grants.allows(dir) {
            return Err(CmdError::not_granted());
        }
        if has_phone_scheme(dir) {
            let p = PhonePath::parse(dir).ok_or_else(CmdError::not_granted)?;
            let fs = self.phone_fs()?;
            if !p.parts.is_empty() {
                match fs.lookup(&p) {
                    Ok(o) if o.is_folder => {}
                    Ok(_) => return Err(CmdError::not_granted()),
                    Err(e) => return Err(phone_error(&e)),
                }
            }
            let mut inner = self.lock();
            inner.dest = Some(p.to_path());
            let d = destination_dto(&p.to_path(), &inner);
            drop(inner);
            self.log.record(
                qfo_log::Entry::info()
                    .t("Destination: ")
                    .folder_path(p.to_path()),
            );
            self.emit_volumes();
            return Ok(d);
        }
        // Checked before the folder is touched (finding R5).
        self.places().check(dir, "The destination")?;
        let mut inner = self.lock();
        if !inner.grants.allows(dir) || !dir.is_dir() {
            return Err(CmdError::not_granted());
        }
        inner.dest = Some(dir.to_path_buf());
        let d = destination_dto(dir, &inner);
        drop(inner);
        self.log
            .record(qfo_log::Entry::info().t("Destination: ").folder_path(dir));
        self.emit_volumes();
        Ok(d)
    }

    pub fn destination(&self) -> Option<DestinationDto> {
        let inner = self.lock();
        inner.dest.as_ref().map(|d| destination_dto(d, &inner))
    }

    // --------------------------------------------------- phone browser

    /// One level of QFO's phone browser: the phone's storages (`folder`
    /// `None`, or the only storage's top folder when there is one), or the
    /// folder a token names. Listing is not a grant: the user is browsing.
    pub fn phone_browse(
        &self,
        volume_id: &str,
        folder: Option<&str>,
    ) -> Result<PhoneFolderDto, CmdError> {
        let key = volume_id.strip_prefix("phone:").ok_or_else(no_phone)?;
        let (phone, at) = {
            let inner = self.lock();
            let phone = inner.phone(key).cloned().ok_or_else(no_phone)?;
            let at = match folder {
                Some(t) => {
                    let p = inner
                        .phone_tokens
                        .get(t)
                        .cloned()
                        .ok_or_else(CmdError::not_granted)?;
                    if p.device != phone.key {
                        return Err(CmdError::not_granted());
                    }
                    Some(p)
                }
                None => None,
            };
            (phone, at)
        };
        if phone.state != PhoneState::Ready {
            let s = phone.state;
            return Err(CmdError::new(
                s.code().unwrap_or("QFO-E199"),
                s.message(),
                s.fix(),
            ));
        }
        let at = match at {
            Some(p) => Some(p),
            None if phone.storages.len() == 1 => {
                PhonePath::storage_root(&phone.key, &phone.storages[0].key)
            }
            None => None,
        };
        let mut inner = self.lock();
        let mut crumbs = vec![CrumbDto {
            token: None,
            name: phone.name.clone(),
        }];
        let Some(at) = at else {
            // The list of storages.
            let entries = phone
                .storages
                .iter()
                .filter_map(|s| {
                    let root = PhonePath::storage_root(&phone.key, &s.key)?;
                    Some(PhoneEntryDto {
                        token: inner.token(root),
                        name: s.description.clone(),
                        folder: true,
                        size: 0,
                        audio: false,
                    })
                })
                .collect();
            return Ok(PhoneFolderDto {
                volume_id: volume_id.to_string(),
                phone_name: phone.name.clone(),
                folder: None,
                crumbs,
                entries,
                can_create: false,
                hidden: 0,
            });
        };
        drop(inner);
        let fs = self.phone_fs()?;
        let listing = fs.listing(&at).map_err(|e| phone_error(&e))?;
        let mut inner = self.lock();
        let mut up = at.clone();
        let mut chain = vec![at.clone()];
        while let Some(p) = up.parent() {
            chain.push(p.clone());
            up = p;
        }
        chain.reverse();
        let several = phone.storages.len() > 1;
        for (i, p) in chain.into_iter().enumerate() {
            let name = if i == 0 {
                if !several {
                    continue;
                }
                phone
                    .storages
                    .iter()
                    .find(|s| s.key == p.storage)
                    .map(|s| s.description.clone())
                    .unwrap_or_else(|| "Storage".into())
            } else {
                clean_line(p.name().unwrap_or_default(), 255)
            };
            let token = inner.token(p);
            crumbs.push(CrumbDto {
                token: Some(token),
                name,
            });
        }
        let listed = listing.len();
        let mut usable: Vec<_> = listing
            .into_iter()
            .filter(|o| is_path_part(&o.name) && !o.name.starts_with('.'))
            .collect();
        let total = usable.len();
        usable.sort_by(|a, b| {
            b.is_folder
                .cmp(&a.is_folder)
                .then_with(|| natural_cmp(&a.name, &b.name))
                .then_with(|| fold_key(&a.name).cmp(&fold_key(&b.name)))
        });
        usable.truncate(MAX_PHONE_ENTRIES);
        let hidden_before = listed - total;
        let entries = usable
            .into_iter()
            .filter_map(|o| {
                let p = at.join(&o.name)?;
                let audio = !o.is_folder && qfo_core::audio::has_audio_extension(&p.to_path());
                Some(PhoneEntryDto {
                    token: inner.token(p),
                    name: clean_line(&o.name, 255),
                    folder: o.is_folder,
                    // Unknown (4 GB or more without a real size): not shown.
                    size: if qfo_devices::phone::size_unknown(o.size) {
                        0
                    } else {
                        o.size
                    },
                    audio,
                })
            })
            .collect::<Vec<_>>();
        let hidden = hidden_before + total.saturating_sub(entries.len());
        let token = inner.token(at);
        Ok(PhoneFolderDto {
            volume_id: volume_id.to_string(),
            phone_name: phone.name,
            folder: Some(token),
            crumbs,
            entries,
            can_create: true,
            hidden,
        })
    }

    /// Makes a folder (named by the user) inside a phone browser folder and
    /// returns the new folder's level.
    pub fn phone_create_folder(
        &self,
        folder: &str,
        name: &str,
    ) -> Result<PhoneFolderDto, CmdError> {
        let name = name.trim();
        let bad = || {
            CmdError::new(
                "QFO-E114",
                "this folder name cannot be used",
                "Use a name without / \\ : * ? \" < > |, not just dots or spaces.",
            )
        };
        if !qfo_core::naming::is_safe_name(name) || !is_path_part(name) || name.len() > 255 {
            return Err(bad());
        }
        let at = self
            .lock()
            .phone_tokens
            .get(folder)
            .cloned()
            .ok_or_else(CmdError::not_granted)?;
        let fs = self.phone_fs()?;
        let made = match fs.create_dir(&at, name) {
            Ok(p) => p,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                at.join(name).ok_or_else(bad)?
            }
            Err(e) => return Err(phone_error(&e)),
        };
        let token = self.lock().token(made);
        self.phone_browse(&phone_volume_id(&at.device), Some(&token))
    }

    /// Adds what the user picked in the phone browser (folders and files)
    /// to the end of the queue, once the user has agreed in a dialog of
    /// the system that names the phone and what was picked; that grants
    /// them. Declined: nothing is added (`stopped`).
    pub fn phone_add(&self, items: &[String]) -> Result<AddResult, CmdError> {
        self.ensure_restored();
        let (picked, places) = {
            let inner = self.lock();
            let mut v = Vec::new();
            for t in items.iter().take(10_000) {
                let p = inner
                    .phone_tokens
                    .get(t)
                    .cloned()
                    .ok_or_else(CmdError::not_granted)?;
                v.push(p);
            }
            let places: Vec<String> = v.iter().map(|p| Self::phone_place(&inner, p)).collect();
            (v, places)
        };
        if picked.is_empty() {
            return Err(CmdError::not_granted());
        }
        let mut list: Vec<String> = places.iter().take(5).map(|p| format!("• {p}")).collect();
        if places.len() > 5 {
            list.push(format!("and {} more", places.len() - 5));
        }
        let agreed = self.ask(
            "Add music from the phone?",
            format!(
                "QFO will read the music in:\n\n{}\n\nand add it to the queue.",
                list.join("\n")
            ),
            "Add",
        );
        let paths: Vec<PathBuf> = picked.iter().map(PhonePath::to_path).collect();
        if !agreed {
            let inner = self.lock();
            return Ok(AddResult {
                state: Self::state_of(&inner),
                added: 0,
                skipped: 0,
                stopped: true,
            });
        }
        {
            let mut inner = self.lock();
            for p in &paths {
                inner.grants.grant_phone(p);
            }
        }
        let fs = self.phone_fs()?;
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut a) = self.phone_adding.lock() {
            *a = Some(Arc::clone(&cancel));
        }
        let last = Mutex::new(Instant::now());
        let progress = |found: usize| {
            if let Ok(mut t) = last.lock() {
                if t.elapsed() >= PROGRESS_EVERY {
                    *t = Instant::now();
                    (self.emit)(EV_PHONE_ADD, serde_json::json!({ "found": found }));
                }
            }
        };
        let report = scan_phone_with(
            &fs,
            &paths,
            &ScanOptions::default(),
            &qfo_core::events::NullSink,
            Arc::clone(&cancel),
            &progress,
        );
        if let Ok(mut a) = self.phone_adding.lock() {
            *a = None;
        }
        if cancel.load(Ordering::SeqCst) {
            // Stopped: nothing is added.
            let inner = self.lock();
            return Ok(AddResult {
                state: Self::state_of(&inner),
                added: 0,
                skipped: 0,
                stopped: true,
            });
        }
        let mut inner = self.lock();
        let added = report.files.len();
        let skipped = report.issue_count();
        inner
            .queue
            .push(report.files.into_iter().map(NewTrack::from).collect());
        let state = Self::state_of(&inner);
        drop(inner);
        let mut e = qfo_log::Entry::info()
            .t("Added ")
            .n(added)
            .t(" files from ");
        if let Some(first) = paths.first() {
            e = e.folder_path(first);
        }
        if paths.len() > 1 {
            e = e.t(" and ").n(paths.len() - 1).t(" more");
        }
        if skipped > 0 {
            e = e.t(" (").n(skipped).t(" skipped)");
        }
        self.log.record(e);
        self.emit_volumes();
        Ok(AddResult {
            state,
            added,
            skipped,
            stopped: false,
        })
    }

    /// Stops the phone add in progress (it adds nothing).
    pub fn phone_add_stop(&self) {
        if let Some(c) = self.phone_adding.lock().ok().and_then(|a| a.clone()) {
            c.store(true, Ordering::SeqCst);
        }
    }

    /// Sends the music to the phone browser folder the user picked, once
    /// the user has agreed in a dialog of the system that names the phone
    /// and the folder (that grants it). `None`: declined.
    pub fn phone_set_destination(&self, folder: &str) -> Result<Option<DestinationDto>, CmdError> {
        self.ensure_restored();
        let (p, place) = {
            let inner = self.lock();
            let p = inner
                .phone_tokens
                .get(folder)
                .cloned()
                .ok_or_else(CmdError::not_granted)?;
            let place = Self::phone_place(&inner, &p);
            (p, place)
        };
        let agreed = self.ask(
            "Send music to the phone?",
            format!("QFO will copy the queue into:\n\n{place}"),
            "Send here",
        );
        if !agreed {
            return Ok(None);
        }
        self.lock().grants.grant_phone(&p.to_path());
        let d = self.set_destination(&p.to_path())?;
        self.phone_dest_confirmed.store(true, Ordering::SeqCst);
        Ok(Some(d))
    }

    /// Before a transfer to a phone the user has not agreed to in this
    /// connection: asks, naming the phone and the folder.
    fn confirm_phone_destination(&self) -> Result<(), CmdError> {
        let place = {
            let inner = self.lock();
            let Some(p) = inner.dest.as_deref().and_then(PhonePath::parse) else {
                return Ok(());
            };
            if self.phone_dest_confirmed.load(Ordering::SeqCst) {
                return Ok(());
            }
            Self::phone_place(&inner, &p)
        };
        let agreed = self.ask(
            "Send music to the phone?",
            format!(
                "QFO will copy the queue into:\n\n{place}\n\nThis phone was connected again since it was chosen. Check that it is yours."
            ),
            "Send here",
        );
        if agreed {
            self.phone_dest_confirmed.store(true, Ordering::SeqCst);
            Ok(())
        } else {
            Err(CmdError::new(
                "QFO-E111",
                "sending to the phone was not confirmed",
                "Choose the phone folder again with Send here.",
            ))
        }
    }

    // ---------------------------------------------------------- plan

    /// Plans with the current queue and destination, after checking every
    /// path is one the user chose.
    fn make_plan(&self, req: &TransferRequest) -> Result<(Plan, DestinationDto, Io), CmdError> {
        let (tracks, dest, dest_dto) = {
            let mut inner = self.lock();
            let dest = inner.dest.clone().ok_or_else(CmdError::no_destination)?;
            if !inner.grants.allows(&dest) {
                return Err(CmdError::not_granted());
            }
            if inner.queue.is_empty() {
                return Err(CmdError::new(
                    "QFO-E115",
                    "the queue is empty",
                    "Add some music first.",
                ));
            }
            // A queued file that is no longer one the user chose (it was
            // replaced by a link to somewhere else): named, with its
            // position, so the interface can offer to remove it (C1-L5).
            let replaced = inner
                .queue
                .tracks()
                .iter()
                .position(|t| !inner.grants.allows(&t.path));
            if let Some(i) = replaced {
                let name = inner.queue.tracks()[i].file_name();
                // "Skip this file" names files by their place in the last
                // transfer: make that this queue, so the right one is
                // skipped even if the queue changed since (C2-L2).
                if !self.engine.is_running() {
                    inner.transfer_tracks = inner.queue.tracks().iter().map(|t| t.id).collect();
                }
                return Err(CmdError::new(
                    "QFO-E107",
                    qfo_core::Msg::new()
                        .t("'")
                        .file(name)
                        .t("' (track ")
                        .n(i + 1)
                        .t(") is no longer the file you added: it was moved, or replaced by a link to somewhere else"),
                    "Remove it from the queue, or add it again.",
                )
                .at(Some(i)));
            }
            let dto = destination_dto(&dest, &inner);
            (inner.queue.tracks().to_vec(), dest, dto)
        };
        let mut po = PlanOptions::new(req.method);
        po.journal_dir = Some(self.journal_dir.clone());
        if req.playlist {
            po.playlist = Some(playlist_name(&dest));
        }
        let io = self.io_for(&dest, &tracks)?;
        let p = plan_from(&tracks, &dest, &po, &io.src, &*io.dest)?;
        Ok((p, dest_dto, io))
    }

    /// Replacing files on a phone is agreed in a dialog of the system,
    /// never by the interface alone (R-M6).
    fn confirm_replacing(&self, req: &TransferRequest, p: &Plan, io: &Io) -> Result<(), CmdError> {
        let Some(dest) = PhonePath::parse(&p.dest_dir) else {
            return Ok(());
        };
        let replacing = if req.conflict == qfo_core::transfer::ConflictPolicy::Replace
            && io.dest.caps().rename
        {
            p.files
                .iter()
                .filter(|f| {
                    io.dest
                        .exists(&p.dest_dir.join(&f.dest_name))
                        .unwrap_or(false)
                })
                .count()
        } else {
            0
        };
        let earlier = if req.replace_earlier {
            p.earlier_files.len()
        } else {
            0
        };
        if replacing + earlier == 0 {
            return Ok(());
        }
        let place = Self::phone_place(&self.lock(), &dest);
        let mut what = Vec::new();
        if replacing > 0 {
            what.push(format!(
                "replace {replacing} file(s) that have the same names"
            ));
        }
        if earlier > 0 {
            what.push(format!(
                "replace {earlier} file(s) an earlier QFO transfer wrote"
            ));
        }
        let agreed = self.ask(
            "Replace files on the phone?",
            format!(
                "In {place}, QFO will {}.\n\nThe old files are deleted once the new ones are copied and checked.",
                what.join(" and ")
            ),
            "Replace",
        );
        if agreed {
            Ok(())
        } else {
            Err(CmdError::new(
                "QFO-E111",
                "replacing files on the phone was not confirmed",
                "Choose Keep both or Skip, or confirm the replacement.",
            ))
        }
    }

    /// A reader for phones (none if phones are not used).
    fn phone_fs(&self) -> Result<PhoneFs, CmdError> {
        self.phones
            .as_ref()
            .map(|b| PhoneFs::new(Arc::clone(b)))
            .ok_or_else(|| phone_error(&qfo_devices::phone::not_connected()))
    }

    /// Where a transfer to `dest` of `tracks` reads and writes.
    fn io_for(&self, dest: &Path, tracks: &[qfo_core::queue::Track]) -> Result<Io, CmdError> {
        let phone_src = tracks.iter().any(|t| has_phone_scheme(&t.path));
        let src = MixedSource {
            phone: if phone_src {
                let fs = self.phone_fs()?;
                // The phones read from stay open for the whole transfer.
                let devices: std::collections::BTreeSet<String> = tracks
                    .iter()
                    .filter_map(|t| PhonePath::parse(&t.path).map(|p| p.device))
                    .collect();
                for d in &devices {
                    fs.hold(d);
                }
                Some(fs)
            } else {
                None
            },
        };
        let dest: Box<dyn DestFs + Send + Sync> = match PhonePath::parse(dest) {
            Some(p) => {
                let backend = self
                    .phones
                    .as_ref()
                    .ok_or_else(|| phone_error(&qfo_devices::phone::not_connected()))?;
                Box::new(
                    PhoneFs::for_destination(Arc::clone(backend), &p.device)
                        .map_err(|e| phone_error(&e))?,
                )
            }
            None => Box::new(StdFs),
        };
        Ok(Io { src, dest })
    }

    pub fn plan(&self, req: &TransferRequest) -> Result<PlanSummary, CmdError> {
        self.ensure_restored();
        let (p, destination, _io) = self.make_plan(req)?;
        // The dates the dialog shows are the ones the transfer uses: it
        // starts from this same "now" if it starts this plan (C1-L8).
        let planned_now = std::time::SystemTime::now();
        *self.planned_at.lock().unwrap_or_else(|e| e.into_inner()) = Some((p.id(), planned_now));
        let fat32 = p.fs.kind == FsKind::Fat32;
        let limit = p.fs.kind.max_file_size();
        let too_large = limit
            .map(|l| p.files.iter().filter(|f| f.size > l).count())
            .unwrap_or(0);
        let fits = p.fits().unwrap_or(true);
        Ok(PlanSummary {
            tracks: p.files.len(),
            total_bytes: p.total_bytes,
            destination,
            fs_name: p.fs.name.clone(),
            fat32,
            free_bytes: p.fs.free_bytes,
            fits,
            too_large,
            earlier_files: p.earlier_files.len(),
            other_audio_files: p.other_audio_files,
            recommended: recommended_method(p.fs.kind),
            playlist_name: p.playlist_name.clone(),
            examples: p
                .files
                .iter()
                .take(2)
                .map(|f| f.dest_name.clone())
                .collect(),
            step_secs: p.time_step().as_secs(),
            first_date_secs: p.first_date_secs(planned_now),
            blocked: p.is_blocked(),
            resume: p.resume.map(resume_dto),
            issues: p
                .issues
                .iter()
                .map(|i| IssueDto {
                    severity: i.severity,
                    code: i.code.to_string(),
                    message: i.message.to_string(),
                    fix: i.fix().to_string(),
                })
                .collect(),
        })
    }

    // ------------------------------------------------------ transfer

    pub fn status(&self) -> TransferStatus {
        let control = self.control.lock().unwrap_or_else(|p| p.into_inner());
        let running = self.busy.load(Ordering::SeqCst) || self.engine.is_running();
        TransferStatus {
            running,
            // Only a running transfer is paused (C1-L7: not one cancelled
            // or ended while paused).
            paused: running && control.as_ref().is_some_and(|c| c.is_paused()),
        }
    }

    /// Starts (or resumes, if a journal matches) a transfer in a background
    /// thread. Progress goes out as [`EV_TRANSFER`] events and the end as
    /// one [`EV_TRANSFER_END`] event.
    pub fn start(self: &Arc<Self>, req: TransferRequest) -> Result<StartInfo, CmdError> {
        self.ensure_restored();
        // A new transfer: nothing skipped by the user yet.
        self.user_skipped.store(0, Ordering::SeqCst);
        self.start_checked(req, false)
    }

    /// [`App::start`]; with `only_resume`, only if the plan continues an
    /// unfinished transfer.
    fn start_checked(
        self: &Arc<Self>,
        req: TransferRequest,
        only_resume: bool,
    ) -> Result<StartInfo, CmdError> {
        // Two quick clicks must not start two runs (the engine would refuse
        // the second, but the interface would see it fail).
        if self
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(already_running());
        }
        let guard = Busy(&self.busy);
        self.confirm_phone_destination()?;
        let (p, destination, io) = self.make_plan(&req)?;
        self.lock().transfer_tracks = p.files.iter().map(|f| f.track_id).collect();
        if only_resume && p.resume.is_none() {
            return Err(CmdError::new(
                "QFO-E113",
                "the unfinished transfer no longer matches the queue or the destination",
                "Choose Transfer to start it again; files already copied are detected.",
            ));
        }
        if p.is_blocked() {
            let first = p.errors().next();
            return Err(CmdError::new(
                "QFO-E115",
                qfo_core::Msg::new()
                    .t("the destination check found problems: ")
                    .then(first.map(|i| i.message.clone()).unwrap_or_default()),
                ErrorCode::E115.suggested_fix(),
            )
            .at(first.and_then(|i| i.index)));
        }
        self.confirm_replacing(&req, &p, &io)?;
        // Another QFO (a second instance) sending to this folder: refused
        // here, before the start is reported, rather than only by the run
        // (finding C1-M1). The run takes the lock for itself.
        if matches!(
            qfo_core::journal::JournalLock::try_acquire(&self.journal_dir, &p.dest_dir),
            Ok(None)
        ) || matches!(io.dest.lock_folder(&p.dest_dir), Ok(None))
        {
            return Err(CmdError::new(
                "QFO-E110",
                "another transfer to this destination is already running (in another QFO window?)",
                ErrorCode::E110.suggested_fix(),
            ));
        }
        let run = self.runs.fetch_add(1, Ordering::SeqCst) + 1;
        let info = {
            let mut inner = self.lock();
            inner.last_request = Some(req);
            if let Some(dest) = &inner.dest {
                self.log
                    .record(activity::transfer_start_entry(p.files.len(), dest, &req));
            }
            let vols = inner.vols();
            StartInfo {
                run,
                files: p
                    .files
                    .iter()
                    .map(|f| PlannedRow {
                        name: f.dest_name.clone(),
                        size: f.size,
                        source: volume_for(&f.source, &vols).map(|v| v.name.clone()),
                    })
                    .collect(),
                total_bytes: p.total_bytes,
                destination,
                method: p.method,
                verify: req.verify,
                playlist_name: p.playlist_name.clone(),
                resume: p.resume.map(resume_dto),
            }
        };
        *self.snapshot.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(TransferSnapshot::new(info.clone(), req));
        // Kept now, so a crash or a forced close mid-transfer can resume.
        let _ = self.save_session();
        let control = TransferControl::new();
        *self.control.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&control));
        let me = Arc::clone(self);
        std::thread::Builder::new()
            .name("qfo-transfer".into())
            .spawn(move || {
                let busy = Busy(&me.busy);
                me.run(p, io, req, control, busy, run)
            })
            .map_err(|e| {
                CmdError::new(
                    "QFO-E199",
                    qfo_core::Msg::new().t("cannot start the transfer: ").sys(e),
                    ErrorCode::E199.suggested_fix(),
                )
            })?;
        // The thread owns the flag now.
        std::mem::forget(guard);
        Ok(info)
    }

    /// Takes the file at `index` of the last transfer out of the queue
    /// (undoable), so the transfer can go on without it ("Skip this file",
    /// finding C1-M2).
    pub fn skip_file(&self, index: usize) -> Result<QueueState, CmdError> {
        self.ensure_restored();
        if self.status().running {
            return Err(already_running());
        }
        let mut inner = self.lock();
        let id = inner.transfer_tracks.get(index).copied().ok_or_else(|| {
            CmdError::new(
                "QFO-E114",
                "that file is no longer in the transfer",
                "Start the transfer again from Arrange.",
            )
        })?;
        inner.queue.remove(&[id]);
        let state = Self::state_of(&inner);
        drop(inner);
        self.user_skipped.fetch_add(1, Ordering::SeqCst);
        self.log.record(
            qfo_log::Entry::info()
                .t("Skipped file ")
                .n(index + 1)
                .t(" of the transfer: taken out of the queue"),
        );
        Ok(state)
    }

    /// Takes every track whose file cannot be found or used (QFO-E101 in
    /// the destination check) out of the queue, in one undoable step
    /// ("Remove missing files from the queue", finding C1-M2).
    pub fn remove_unavailable(&self) -> Result<RemovedResult, CmdError> {
        self.ensure_restored();
        if self.status().running {
            return Err(already_running());
        }
        let req = self.lock().last_request.unwrap_or(TransferRequest {
            method: qfo_core::plan::OrderMethod::Both,
            playlist: false,
            verify: true,
            conflict: qfo_core::transfer::ConflictPolicy::KeepBoth,
            replace_earlier: false,
        });
        // Files that are no longer the ones the user added (replaced by a
        // link): the plan refuses to look at them (QFO-E107), so they are
        // taken out before it runs (C2-L2).
        let replaced: Vec<TrackId> = {
            let inner = self.lock();
            inner
                .queue
                .tracks()
                .iter()
                .filter(|t| !inner.grants.allows(&t.path))
                .map(|t| t.id)
                .collect()
        };
        if !replaced.is_empty() {
            self.lock().queue.remove(&replaced);
        }
        let missing: Vec<TrackId> = match self.make_plan(&req) {
            Ok((p, _, _)) => p
                .errors()
                .filter(|i| i.code == ErrorCode::E101)
                .filter_map(|i| i.index)
                .filter_map(|i| p.files.get(i).map(|f| f.track_id))
                .collect(),
            // Nothing left to check (the queue is empty now).
            Err(_) if !replaced.is_empty() => Vec::new(),
            Err(e) => return Err(e),
        };
        let mut inner = self.lock();
        if !missing.is_empty() {
            // One undoable step for all of them.
            if !replaced.is_empty() {
                inner.queue.undo();
            }
            let all: Vec<TrackId> = replaced.iter().chain(&missing).copied().collect();
            inner.queue.remove(&all);
        }
        let removed = replaced.len() + missing.len();
        let state = Self::state_of(&inner);
        drop(inner);
        if removed > 0 {
            self.log.record(
                qfo_log::Entry::info()
                    .t("Removed ")
                    .n(removed)
                    .t(" missing or unusable files from the queue"),
            );
        }
        Ok(RemovedResult { state, removed })
    }

    /// Starts again with the last request (after a disconnect, a full disk
    /// or a cancel). The journal makes it continue where it stopped.
    pub fn resume_after_stop(self: &Arc<Self>) -> Result<StartInfo, CmdError> {
        self.ensure_restored();
        let req = self.lock().last_request.ok_or_else(nothing_to_resume)?;
        // Goes on with the same transfer: what the user skipped still counts.
        self.start_checked(req, false)
    }

    /// Runs a transfer. `busy` is released before the end event goes out,
    /// so the interface can start again as soon as it hears of the end
    /// (finding R2: it got "already running" right after a transfer).
    fn run(
        &self,
        p: Plan,
        io: Io,
        req: TransferRequest,
        control: Arc<TransferControl>,
        busy: Busy<'_>,
        run: u64,
    ) {
        let mut o = TransferOptions::new(self.journal_dir.clone());
        // The dates follow the dialog's preview exactly (C1-L8): the same
        // "now" if this is the plan it showed, and not too long ago.
        o.now = self
            .planned_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .filter(|(id, at)| {
                *id == p.id()
                    && at
                        .elapsed()
                        .is_ok_and(|age| age < Duration::from_secs(24 * 60 * 60))
            })
            .map(|(_, at)| at);
        o.conflict = req.conflict;
        o.verify = req.verify;
        o.replace_earlier = req.replace_earlier && req.verify;
        let emit = Arc::clone(&self.emit);
        let log = Arc::clone(&self.log);
        let last = Mutex::new(None::<Instant>);
        let snapshot = &self.snapshot;
        let sink = move |e: Event| {
            if let Some(entry) = qfo_log::core_events::entry_for(&e) {
                log.record(entry);
            }
            if let Some(s) = snapshot.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
                s.follow(&e);
            }
            if let Event::Progress {
                file_bytes,
                file_size,
                ..
            } = &e
            {
                let mut l = last.lock().unwrap_or_else(|p| p.into_inner());
                let now = Instant::now();
                let due = l.is_none_or(|t| now.duration_since(t) >= PROGRESS_EVERY);
                if !due && file_bytes < file_size {
                    return;
                }
                *l = Some(now);
            }
            emit(EV_TRANSFER, to_value(&e));
        };
        let sink: &dyn EventSink = &sink;
        let result = self
            .engine
            .run_from(&p, &io.src, &*io.dest, &o, &control, sink);
        let end = match result {
            Ok(report) => {
                let verify = req.verify.then(|| {
                    if let Some(s) = self
                        .snapshot
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .as_mut()
                    {
                        s.read_back_started = true;
                    }
                    (self.emit)(
                        EV_TRANSFER,
                        serde_json::json!({ "event": "read_back_started" }),
                    );
                    let v = verify_destination(&report.journal, &*io.dest);
                    VerifyDto {
                        ok: v.ok(),
                        checked: v.checked,
                        hashes_matched: v.hashes_matched,
                        problems: v.problems.len(),
                        other_audio: v.other_audio,
                    }
                });
                TransferEnd {
                    run,
                    outcome: "finished",
                    error: None,
                    copied: report.counts.copied_now,
                    already_there: report.counts.already_there,
                    done_before: report.counts.done_before,
                    skipped: report.counts.skipped + self.user_skipped.swap(0, Ordering::SeqCst),
                    bytes: report.bytes_copied,
                    verify,
                }
            }
            Err(e) => TransferEnd {
                run,
                outcome: if e.code == ErrorCode::E111 {
                    "cancelled"
                } else {
                    "failed"
                },
                error: Some(e.into()),
                copied: 0,
                already_there: 0,
                done_before: 0,
                skipped: 0,
                bytes: 0,
                verify: None,
            },
        };
        if let Some(s) = self
            .snapshot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_mut()
            .filter(|s| s.info.run == run)
        {
            s.running = false;
            s.end = Some(end.clone());
        }
        drop(busy);
        if let Some(e) = activity::transfer_end_entry(&end) {
            self.log.record(e);
        }
        (self.emit)(EV_TRANSFER_END, to_value(&end));
        // Free space changed (after the end event: listing drives can be
        // slow, and must not hold up the interface).
        self.set_volumes(qfo_devices::list_volumes());
    }

    /// The last transfer, for an interface that was reloaded (its web
    /// process stopped, finding C1-M3): running, paused or ended, until the
    /// interface dismisses it.
    pub fn transfer_snapshot(&self) -> Option<TransferSnapshot> {
        let mut s = self
            .snapshot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()?;
        let status = self.status();
        s.running = s.end.is_none() && status.running;
        s.paused = s.running && status.paused;
        Some(s)
    }

    /// The interface closed the last transfer's result.
    pub fn dismiss_transfer(&self) {
        let mut s = self.snapshot.lock().unwrap_or_else(|p| p.into_inner());
        if s.as_ref().is_some_and(|s| s.end.is_some()) {
            *s = None;
        }
    }

    pub fn pause(&self) {
        if let Some(c) = self
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            c.pause();
        }
    }

    pub fn resume(&self) {
        if let Some(c) = self
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            c.resume();
        }
    }

    pub fn cancel(&self) {
        if let Some(c) = self
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            c.cancel();
        }
    }

    /// Stops a running transfer and waits (up to `limit`) until it has
    /// stopped and saved its journal, then saves the session: for closing
    /// the app mid-transfer (finding Q4). Returns whether it stopped.
    pub fn stop_for_exit(&self, limit: Duration) -> bool {
        self.cancel();
        let until = Instant::now() + limit;
        while self.status().running && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.save_session();
        !self.status().running
    }

    /// Reads the destination back and checks contents and order against
    /// the last transfer's journal.
    pub fn verify(&self) -> Result<VerifyDto, CmdError> {
        let dest = {
            let inner = self.lock();
            let d = inner.dest.clone().ok_or_else(CmdError::no_destination)?;
            if !inner.grants.allows(&d) {
                return Err(CmdError::not_granted());
            }
            d
        };
        let canonical = if has_phone_scheme(&dest) {
            dest.clone()
        } else {
            std::fs::canonicalize(&dest).map_err(|_| {
                CmdError::new(
                    "QFO-E116",
                    "the destination is not connected",
                    ErrorCode::E116.suggested_fix(),
                )
            })?
        };
        let journal = Journal::load_for(&self.journal_dir, &canonical)?.ok_or_else(|| {
            CmdError::new(
                "QFO-E113",
                "no transfer to this folder was found",
                "Transfer to this folder first.",
            )
        })?;
        let io = self.io_for(&dest, &[])?;
        let v = verify_destination(&journal, &*io.dest);
        Ok(VerifyDto {
            ok: v.ok(),
            checked: v.checked,
            hashes_matched: v.hashes_matched,
            problems: v.problems.len(),
            other_audio: v.other_audio,
        })
    }
}

fn resume_dto(r: qfo_core::plan::ResumeInfo) -> ResumeDto {
    ResumeDto {
        done: r.done,
        total: r.total,
        bytes: r.bytes,
    }
}

/// The playlist name: the destination folder's name.
fn playlist_name(dest: &Path) -> String {
    if let Some(p) = PhonePath::parse(dest) {
        return p
            .name()
            .map(str::to_string)
            .unwrap_or_else(|| "QFO playlist".to_string());
    }
    dest.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "QFO playlist".to_string())
}

/// A phone problem in plain words.
fn phone_error(e: &std::io::Error) -> CmdError {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::NotConnected | K::TimedOut => CmdError::new(
            "QFO-E116",
            "the phone is not connected",
            "Plug the phone in, unlock it and choose \"File transfer\" in its USB notification.",
        ),
        K::NotFound => CmdError::new(
            "QFO-E119",
            "this folder is no longer on the phone (or the phone is locked)",
            "Unlock the phone, then open the folder again.",
        ),
        K::PermissionDenied => CmdError::new(
            "QFO-E107",
            "the phone does not allow this here",
            "Choose another folder, such as Music.",
        ),
        K::ResourceBusy if e.to_string().contains("sending a file") => CmdError::new(
            "QFO-E120",
            "QFO is sending a file to the phone",
            "Wait for the file to finish, or pause the transfer, then try again.",
        ),
        K::ResourceBusy => CmdError::new(
            PhoneState::Busy.code().unwrap_or("QFO-E120"),
            PhoneState::Busy.message(),
            PhoneState::Busy.fix(),
        ),
        _ => CmdError::new(
            "QFO-E108",
            qfo_core::Msg::new()
                .t("the phone did not answer as expected (")
                .io(e)
                .t(")"),
            "Unplug the phone and plug it in again, then try again.",
        ),
    }
}

fn no_phone() -> CmdError {
    CmdError::new(
        "QFO-E116",
        "this phone is not connected, or cannot be used now",
        "Plug the phone in, unlock it and choose \"File transfer\" in its USB notification.",
    )
}

fn nothing_to_resume() -> CmdError {
    CmdError::new(
        "QFO-E111",
        "there is no transfer to resume",
        "Start a transfer first.",
    )
}

fn already_running() -> CmdError {
    CmdError::new(
        "QFO-E110",
        "a transfer is already running",
        ErrorCode::E110.suggested_fix(),
    )
}

/// Clears the busy flag when a start fails or a run ends.
/// Held while a file dialog is open; see [`App::begin_dialog`].
pub struct DialogGuard(Arc<AtomicBool>);

impl Drop for DialogGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

struct Busy<'a>(&'a AtomicBool);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}
