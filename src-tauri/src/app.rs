//! The app's state and operations, without any Tauri types so it can be
//! tested directly. Everything here is a thin layer over `qfo-core` and
//! `qfo-devices`: it holds the queue, the user-granted paths, the volumes
//! and the destination, checks every path against the grants, and turns
//! core results into the data the interface shows.

use crate::dto::*;
use crate::grants::Grants;
use qfo_core::destfs::StdFs;
use qfo_core::events::{Event, EventSink};
use qfo_core::fsinfo::{FsKind, Places};
use qfo_core::journal::{EntryStatus, Journal};
use qfo_core::plan::{plan, recommended_method, Plan, PlanOptions};
use qfo_core::queue::{NewTrack, Queue, TrackId};
use qfo_core::scan::{scan, ScanOptions};
use qfo_core::sort::SortOptions;
use qfo_core::transfer::{TransferControl, TransferEngine, TransferOptions};
use qfo_core::verify::verify_destination;
use qfo_core::ErrorCode;
use qfo_devices::{volume_for, Volume};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Sends a named event with a JSON payload to the interface.
pub type Emit = Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>;

pub const EV_QUEUE: &str = "qfo://queue";
pub const EV_VOLUMES: &str = "qfo://volumes";
pub const EV_TRANSFER: &str = "qfo://transfer";
pub const EV_TRANSFER_END: &str = "qfo://transfer-end";
pub const EV_DROP: &str = "qfo://drop";
/// The user asked to close QFO while a transfer runs.
pub const EV_CLOSE_REQUESTED: &str = "qfo://close-requested";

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

struct Inner {
    queue: Queue,
    name: String,
    grants: Grants,
    volumes: Vec<Volume>,
    dest: Option<PathBuf>,
    last_request: Option<TransferRequest>,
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
    /// A file dialog is open (or its choice is being added): another one
    /// is not opened on top (finding Q10).
    picking: Arc<AtomicBool>,
    control: Mutex<Option<Arc<TransferControl>>>,
    /// The network mounts to refuse (None: read this computer's each time).
    places: Option<Places>,
}

fn to_value<T: Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
}

fn row(t: &qfo_core::queue::Track, volumes: &[Volume]) -> Row {
    let file = t.file_name();
    let tg = &t.tags;
    let vol = volume_for(&t.path, volumes);
    Row {
        id: t.id.0,
        title: tg.title.clone().unwrap_or_else(|| {
            Path::new(&file)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| file.clone())
        }),
        artist: tg
            .artist
            .clone()
            .or_else(|| tg.album_artist.clone())
            .unwrap_or_default(),
        album: tg.album.clone().unwrap_or_default(),
        disc: tg.disc,
        track: tg.track,
        duration_ms: tg.duration_ms,
        size: t.size,
        file,
        source: vol.map(|v| v.name.clone()),
        source_kind: vol.map(|v| v.kind),
    }
}

/// The folder inside its volume, '/'-separated, for display.
fn destination_dto(dest: &Path, volumes: &[Volume]) -> DestinationDto {
    let vol = volume_for(dest, volumes);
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
        _ => DestinationDto {
            volume_id: None,
            volume_name: dest
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| dest.to_string_lossy().into_owned()),
            volume_kind: None,
            folder: String::new(),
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
                dest: None,
                last_request: None,
            }),
            emit,
            journal_dir,
            session_dir: None,
            engine: TransferEngine::new(),
            busy: AtomicBool::new(false),
            picking: Arc::default(),
            control: Mutex::new(None),
            places: None,
        }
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
        self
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
        let wanted: HashSet<u64> = ids.iter().take(MAX_ROWS_PER_CALL).copied().collect();
        inner
            .queue
            .tracks()
            .iter()
            .filter(|t| wanted.contains(&t.id.0))
            .map(|t| row(t, &inner.volumes))
            .collect()
    }

    fn ids(ids: &[u64]) -> Vec<TrackId> {
        ids.iter().map(|&i| TrackId(i)).collect()
    }

    pub fn move_items(&self, ids: &[u64], to: usize) -> QueueState {
        let mut inner = self.lock();
        inner.queue.move_items(&Self::ids(ids), to);
        Self::state_of(&inner)
    }

    pub fn remove(&self, ids: &[u64]) -> QueueState {
        let mut inner = self.lock();
        inner.queue.remove(&Self::ids(ids));
        Self::state_of(&inner)
    }

    pub fn undo(&self) -> QueueState {
        let mut inner = self.lock();
        inner.queue.undo();
        Self::state_of(&inner)
    }

    pub fn redo(&self) -> QueueState {
        let mut inner = self.lock();
        inner.queue.redo();
        Self::state_of(&inner)
    }

    pub fn sort(&self, key: SortKey, ignore_the: bool) -> QueueState {
        let mut inner = self.lock();
        inner.queue.sort(SortOptions {
            by: key.into(),
            ignore_the,
        });
        Self::state_of(&inner)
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
        let report = scan(paths, &opts, &qfo_core::events::NullSink);
        let mut inner = self.lock();
        let added = report.files.len();
        inner
            .queue
            .push(report.files.into_iter().map(NewTrack::from).collect());
        let state = Self::state_of(&inner);
        Ok(AddResult {
            state,
            added,
            skipped: report.issues.len(),
        })
    }

    /// Grants and adds paths from a drag and drop onto the window, then
    /// tells the interface.
    pub fn add_dropped(&self, paths: &[PathBuf]) {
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
            Err(e) => (self.emit)(EV_DROP, serde_json::json!({ "state": "error", "error": e })),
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
                format!("cannot save the queue: {e}"),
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
        let err = |e: std::io::Error| {
            CmdError::new(
                "QFO-E199",
                format!("cannot save the session: {e}"),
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

    /// Restores the last session, once, into an empty app: the queue (its
    /// files become usable again: the user chose them before), the
    /// destination if it is still there, and whether a transfer to it is
    /// unfinished. `None` if there is nothing to restore.
    pub fn restore_session(&self) -> Option<SessionDto> {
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
        let dest = session
            .dest
            .filter(|d| d.is_absolute() && !self.places().is_network(d) && d.is_dir());
        if let Some(d) = &dest {
            inner.grants.grant(d);
            inner.dest = Some(d.clone());
        }
        let state = Self::state_of(&inner);
        let destination = dest.as_ref().map(|d| destination_dto(d, &inner.volumes));
        drop(inner);
        let unfinished = dest
            .as_ref()
            .and_then(|d| std::fs::canonicalize(d).ok())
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
        self.lock().volumes = volumes;
        self.emit_volumes();
    }

    fn emit_volumes(&self) {
        (self.emit)(EV_VOLUMES, to_value(&self.volumes()));
    }

    /// The volumes with their current role.
    pub fn volumes(&self) -> Vec<VolumeDto> {
        let inner = self.lock();
        let dest_id = inner
            .dest
            .as_ref()
            .and_then(|d| volume_for(d, &inner.volumes))
            .map(|v| v.id.clone());
        let mut sources: HashSet<&str> = HashSet::new();
        for t in inner.queue.tracks() {
            if let Some(v) = volume_for(&t.path, &inner.volumes) {
                sources.insert(v.id.as_str());
            }
        }
        inner
            .volumes
            .iter()
            .map(|v| VolumeDto {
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
        if !self.lock().grants.allows(dir) {
            return Err(CmdError::not_granted());
        }
        // Checked before the folder is touched (finding R5).
        self.places().check(dir, "The destination")?;
        let mut inner = self.lock();
        if !inner.grants.allows(dir) || !dir.is_dir() {
            return Err(CmdError::not_granted());
        }
        inner.dest = Some(dir.to_path_buf());
        let d = destination_dto(dir, &inner.volumes);
        drop(inner);
        self.emit_volumes();
        Ok(d)
    }

    pub fn destination(&self) -> Option<DestinationDto> {
        let inner = self.lock();
        inner
            .dest
            .as_ref()
            .map(|d| destination_dto(d, &inner.volumes))
    }

    // ---------------------------------------------------------- plan

    /// Plans with the current queue and destination, after checking every
    /// path is one the user chose.
    fn make_plan(&self, req: &TransferRequest) -> Result<(Plan, DestinationDto), CmdError> {
        let (tracks, dest, dest_dto) = {
            let inner = self.lock();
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
            if inner
                .queue
                .tracks()
                .iter()
                .any(|t| !inner.grants.allows(&t.path))
            {
                return Err(CmdError::not_granted());
            }
            let dto = destination_dto(&dest, &inner.volumes);
            (inner.queue.tracks().to_vec(), dest, dto)
        };
        let mut po = PlanOptions::new(req.method);
        po.journal_dir = Some(self.journal_dir.clone());
        if req.playlist {
            po.playlist = Some(playlist_name(&dest));
        }
        Ok((plan(&tracks, &dest, &po, &StdFs)?, dest_dto))
    }

    pub fn plan(&self, req: &TransferRequest) -> Result<PlanSummary, CmdError> {
        let (p, destination) = self.make_plan(req)?;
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
            recommended: recommended_method(p.fs.kind),
            playlist_name: p.playlist_name.clone(),
            examples: p
                .files
                .iter()
                .take(2)
                .map(|f| f.dest_name.clone())
                .collect(),
            step_secs: p.time_step().as_secs(),
            blocked: p.is_blocked(),
            resume: p.resume.map(resume_dto),
            issues: p
                .issues
                .iter()
                .map(|i| IssueDto {
                    severity: i.severity,
                    code: i.code.to_string(),
                    message: i.message.clone(),
                    fix: i.fix().to_string(),
                })
                .collect(),
        })
    }

    // ------------------------------------------------------ transfer

    pub fn status(&self) -> TransferStatus {
        let control = self.control.lock().unwrap_or_else(|p| p.into_inner());
        TransferStatus {
            running: self.busy.load(Ordering::SeqCst) || self.engine.is_running(),
            paused: control.as_ref().is_some_and(|c| c.is_paused()),
        }
    }

    /// Starts (or resumes, if a journal matches) a transfer in a background
    /// thread. Progress goes out as [`EV_TRANSFER`] events and the end as
    /// one [`EV_TRANSFER_END`] event.
    pub fn start(self: &Arc<Self>, req: TransferRequest) -> Result<StartInfo, CmdError> {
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
        let (p, destination) = self.make_plan(&req)?;
        if only_resume && p.resume.is_none() {
            return Err(CmdError::new(
                "QFO-E113",
                "the unfinished transfer no longer matches the queue or the destination",
                "Choose Transfer to start it again; files already copied are detected.",
            ));
        }
        if p.is_blocked() {
            let first = p
                .errors()
                .next()
                .map(|i| i.message.clone())
                .unwrap_or_default();
            return Err(CmdError::new(
                "QFO-E115",
                format!("the destination check found problems: {first}"),
                ErrorCode::E115.suggested_fix(),
            ));
        }
        let info = {
            let mut inner = self.lock();
            inner.last_request = Some(req);
            StartInfo {
                files: p
                    .files
                    .iter()
                    .map(|f| PlannedRow {
                        name: f.dest_name.clone(),
                        size: f.size,
                        source: volume_for(&f.source, &inner.volumes).map(|v| v.name.clone()),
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
        // Kept now, so a crash or a forced close mid-transfer can resume.
        let _ = self.save_session();
        let control = TransferControl::new();
        *self.control.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&control));
        let me = Arc::clone(self);
        std::thread::Builder::new()
            .name("qfo-transfer".into())
            .spawn(move || {
                let busy = Busy(&me.busy);
                me.run(p, req, control, busy)
            })
            .map_err(|e| {
                CmdError::new(
                    "QFO-E199",
                    format!("cannot start the transfer: {e}"),
                    ErrorCode::E199.suggested_fix(),
                )
            })?;
        // The thread owns the flag now.
        std::mem::forget(guard);
        Ok(info)
    }

    /// Starts again with the last request (after a disconnect, a full disk
    /// or a cancel). The journal makes it continue where it stopped.
    pub fn resume_after_stop(self: &Arc<Self>) -> Result<StartInfo, CmdError> {
        let req = self.lock().last_request.ok_or_else(nothing_to_resume)?;
        self.start(req)
    }

    /// Runs a transfer. `busy` is released before the end event goes out,
    /// so the interface can start again as soon as it hears of the end
    /// (finding R2: it got "already running" right after a transfer).
    fn run(&self, p: Plan, req: TransferRequest, control: Arc<TransferControl>, busy: Busy<'_>) {
        let mut o = TransferOptions::new(self.journal_dir.clone());
        o.conflict = req.conflict;
        o.verify = req.verify;
        o.replace_earlier = req.replace_earlier && req.verify;
        let emit = Arc::clone(&self.emit);
        let last = Mutex::new(None::<Instant>);
        let sink = move |e: Event| {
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
        let result = self.engine.run(&p, &StdFs, &o, &control, sink);
        let end = match result {
            Ok(report) => {
                let verify = req.verify.then(|| {
                    (self.emit)(
                        EV_TRANSFER,
                        serde_json::json!({ "event": "read_back_started" }),
                    );
                    let v = verify_destination(&report.journal, &StdFs);
                    VerifyDto {
                        ok: v.ok(),
                        checked: v.checked,
                        hashes_matched: v.hashes_matched,
                        problems: v.problems.len(),
                    }
                });
                TransferEnd {
                    outcome: "finished",
                    error: None,
                    copied: report.copied,
                    skipped: report.skipped,
                    bytes: report.bytes_copied,
                    verify,
                }
            }
            Err(e) => TransferEnd {
                outcome: if e.code == ErrorCode::E111 {
                    "cancelled"
                } else {
                    "failed"
                },
                error: Some(e.into()),
                copied: 0,
                skipped: 0,
                bytes: 0,
                verify: None,
            },
        };
        drop(busy);
        (self.emit)(EV_TRANSFER_END, to_value(&end));
        // Free space changed (after the end event: listing drives can be
        // slow, and must not hold up the interface).
        self.set_volumes(qfo_devices::list_volumes());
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
        let canonical = std::fs::canonicalize(&dest).map_err(|_| {
            CmdError::new(
                "QFO-E116",
                "the destination is not connected",
                ErrorCode::E116.suggested_fix(),
            )
        })?;
        let journal = Journal::load_for(&self.journal_dir, &canonical)?.ok_or_else(|| {
            CmdError::new(
                "QFO-E113",
                "no transfer to this folder was found",
                "Transfer to this folder first.",
            )
        })?;
        let v = verify_destination(&journal, &StdFs);
        Ok(VerifyDto {
            ok: v.ok(),
            checked: v.checked,
            hashes_matched: v.hashes_matched,
            problems: v.problems.len(),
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
    dest.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "QFO playlist".to_string())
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
