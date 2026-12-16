//! The queue: the ordered list of tracks the user wants to transfer.
//!
//! Every track has a stable [`TrackId`] that survives moves, sorting, undo and
//! saving. Changes are recorded as small reversible steps (not snapshots), so
//! undo works on very large queues; history is bounded by
//! [`HISTORY_STEPS`] steps and [`HISTORY_WEIGHT`] stored items.

use crate::error::{ErrorCode, QfoError};
use crate::scan::ScannedFile;
use crate::sort::{sort_tracks, SortOptions};
use crate::srcfile::SourceId;
use crate::tags::{clean_tags, TrackTags};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The most undo steps kept.
pub const HISTORY_STEPS: usize = 200;
/// The most tracks/ids kept across all undo steps (bounds memory).
pub const HISTORY_WEIGHT: usize = 4_000_000;
/// The current queue file format version.
pub const QUEUE_FILE_VERSION: u32 = 1;
/// The largest track id: 2^53 - 1, so ids survive JavaScript numbers in
/// the interface. Queue files with larger ids are refused (finding L3).
pub const MAX_TRACK_ID: u64 = (1 << 53) - 1;
/// The largest queue file QFO will load. Queue files are compact JSON
/// without empty fields: a typical track takes 300-500 bytes, so this holds
/// the scan limit of 200,000 tracks with paths and tags of about 650 bytes
/// on average (finding L4: a 100,000-file scan wrote a 55 MB pretty file
/// that the old 50 MiB limit refused).
pub const MAX_QUEUE_FILE_BYTES: u64 = 128 * 1024 * 1024;

/// A track's stable identity within a queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TrackId(pub u64);

/// One entry in the queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Track {
    pub id: TrackId,
    /// Absolute path of the source file.
    pub path: PathBuf,
    /// Size in bytes when it was added.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub tags: TrackTags,
    /// Which file the path pointed to when it was scanned. Copying refuses
    /// a different file at the same path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
}

impl Track {
    /// The file name, for display and naming.
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// A track to add (it gets its id from the queue).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTrack {
    pub path: PathBuf,
    pub size: u64,
    pub tags: TrackTags,
    pub source_id: Option<SourceId>,
}

impl From<ScannedFile> for NewTrack {
    fn from(f: ScannedFile) -> Self {
        NewTrack {
            path: f.path,
            size: f.size,
            tags: f.tags,
            source_id: f.source_id,
        }
    }
}

#[derive(Debug, Clone)]
enum Change {
    /// `tracks` were inserted at `index`.
    Insert { index: usize, tracks: Vec<Track> },
    /// Tracks were removed from these (ascending, original) positions.
    Remove { removed: Vec<(usize, Track)> },
    /// The tracks at ascending positions `from` were moved, as one block, to `to`.
    Move { from: Vec<usize>, to: usize },
    /// The whole order changed (sorting).
    Reorder {
        before: Vec<TrackId>,
        after: Vec<TrackId>,
    },
}

impl Change {
    fn weight(&self) -> usize {
        match self {
            Change::Insert { tracks, .. } => tracks.len(),
            Change::Remove { removed } => removed.len(),
            Change::Move { from, .. } => from.len(),
            Change::Reorder { before, after } => before.len() + after.len(),
        }
        .max(1)
    }
}

/// The ordered list of tracks with undo and redo.
#[derive(Debug, Clone, Default)]
pub struct Queue {
    tracks: Vec<Track>,
    next_id: u64,
    undo: VecDeque<Change>,
    redo: Vec<Change>,
    weight: usize,
}

/// The saved form of a queue.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueFileV1 {
    version: u32,
    next_id: u64,
    tracks: Vec<Track>,
}

#[derive(Deserialize)]
struct VersionOnly {
    version: u32,
}

fn queue_error(msg: impl Into<crate::error::Msg>) -> QfoError {
    QfoError::new(ErrorCode::E114, msg)
}

impl Queue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn ids(&self) -> Vec<TrackId> {
        self.tracks.iter().map(|t| t.id).collect()
    }

    pub fn position(&self, id: TrackId) -> Option<usize> {
        self.tracks.iter().position(|t| t.id == id)
    }

    pub fn get(&self, id: TrackId) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }

    /// The ids of tracks whose title, artist, album artist, album or file
    /// name contains every word of `query` (case-insensitive), in queue
    /// order. An empty query matches every track.
    pub fn search(&self, query: &str) -> Vec<TrackId> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        if words.is_empty() {
            return self.ids();
        }
        self.tracks
            .iter()
            .filter(|t| {
                let tg = &t.tags;
                let hay = [
                    tg.title.as_deref(),
                    tg.artist.as_deref(),
                    tg.album_artist.as_deref(),
                    tg.album.as_deref(),
                ]
                .into_iter()
                .flatten()
                .chain(std::iter::once(t.file_name().as_str()))
                .collect::<Vec<_>>()
                .join("\u{1f}")
                .to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .map(|t| t.id)
            .collect()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn record(&mut self, change: Change) {
        self.redo.clear();
        self.weight += change.weight();
        self.undo.push_back(change);
        while self.undo.len() > HISTORY_STEPS
            || (self.weight > HISTORY_WEIGHT && self.undo.len() > 1)
        {
            if let Some(old) = self.undo.pop_front() {
                self.weight -= old.weight();
            }
        }
        if self.weight > HISTORY_WEIGHT {
            // A single change larger than the whole budget is not kept.
            self.undo.clear();
            self.weight = 0;
        }
    }

    /// Inserts tracks at `index` (clamped to the end). Returns their new ids.
    /// Ids are never reused; if the id space ([`MAX_TRACK_ID`]) would run
    /// out, nothing is inserted and no ids are returned.
    pub fn insert(&mut self, index: usize, new: Vec<NewTrack>) -> Vec<TrackId> {
        let fits = u64::try_from(new.len())
            .ok()
            .and_then(|n| self.next_id.checked_add(n))
            .is_some_and(|last| last <= MAX_TRACK_ID);
        if new.is_empty() || !fits {
            return Vec::new();
        }
        let index = index.min(self.tracks.len());
        let tracks: Vec<Track> = new
            .into_iter()
            .map(|n| {
                self.next_id += 1;
                Track {
                    id: TrackId(self.next_id),
                    path: n.path,
                    size: n.size,
                    tags: n.tags,
                    source_id: n.source_id,
                }
            })
            .collect();
        let ids = tracks.iter().map(|t| t.id).collect();
        self.tracks.splice(index..index, tracks.iter().cloned());
        self.record(Change::Insert { index, tracks });
        ids
    }

    /// Adds tracks at the end.
    pub fn push(&mut self, new: Vec<NewTrack>) -> Vec<TrackId> {
        self.insert(self.tracks.len(), new)
    }

    fn positions_of(&self, ids: &[TrackId]) -> Vec<usize> {
        let wanted: HashSet<TrackId> = ids.iter().copied().collect();
        self.tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| wanted.contains(&t.id))
            .map(|(i, _)| i)
            .collect()
    }

    /// Removes the given tracks. Returns how many were removed.
    pub fn remove(&mut self, ids: &[TrackId]) -> usize {
        let positions = self.positions_of(ids);
        if positions.is_empty() {
            return 0;
        }
        let removed = remove_positions(&mut self.tracks, &positions);
        let n = removed.len();
        self.record(Change::Remove { removed });
        n
    }

    /// Removes every track.
    pub fn clear(&mut self) {
        let ids = self.ids();
        self.remove(&ids);
    }

    /// Moves the given tracks (in their current relative order) as one block so
    /// the block starts at `to` in the resulting list (clamped).
    /// Returns false when nothing changed.
    pub fn move_items(&mut self, ids: &[TrackId], to: usize) -> bool {
        let from = self.positions_of(ids);
        if from.is_empty() {
            return false;
        }
        let to = to.min(self.tracks.len() - from.len());
        let contiguous = from.windows(2).all(|w| w[1] == w[0] + 1);
        if contiguous && from[0] == to {
            return false;
        }
        apply_move(&mut self.tracks, &from, to);
        self.record(Change::Move { from, to });
        true
    }

    /// Sorts the queue (one undo step).
    pub fn sort(&mut self, opts: SortOptions) -> bool {
        let before = self.ids();
        sort_tracks(&mut self.tracks, opts);
        let after = self.ids();
        if before == after {
            return false;
        }
        self.record(Change::Reorder { before, after });
        true
    }

    /// Replaces the order with `order` (every current id exactly once).
    pub fn reorder(&mut self, order: &[TrackId]) -> bool {
        let before = self.ids();
        if order.len() != before.len() {
            return false;
        }
        let mut seen = HashSet::with_capacity(order.len());
        let known: HashSet<TrackId> = before.iter().copied().collect();
        if !order
            .iter()
            .all(|id| known.contains(id) && seen.insert(*id))
        {
            return false;
        }
        if order == before.as_slice() {
            return false;
        }
        apply_order(&mut self.tracks, order);
        self.record(Change::Reorder {
            before,
            after: order.to_vec(),
        });
        true
    }

    /// Undoes the last change. Returns false when there is nothing to undo.
    pub fn undo(&mut self) -> bool {
        let Some(change) = self.undo.pop_back() else {
            return false;
        };
        self.weight -= change.weight();
        let change = match change {
            Change::Insert { index, tracks } => {
                self.tracks.drain(index..index + tracks.len());
                Change::Insert { index, tracks }
            }
            Change::Remove { removed } => {
                insert_at_positions(&mut self.tracks, removed.to_vec());
                Change::Remove { removed }
            }
            Change::Move { from, to } => {
                undo_move(&mut self.tracks, &from, to);
                Change::Move { from, to }
            }
            Change::Reorder { before, after } => {
                apply_order(&mut self.tracks, &before);
                Change::Reorder { before, after }
            }
        };
        self.redo.push(change);
        true
    }

    /// Redoes the last undone change. Returns false when there is nothing to redo.
    pub fn redo(&mut self) -> bool {
        let Some(change) = self.redo.pop() else {
            return false;
        };
        match &change {
            Change::Insert { index, tracks } => {
                self.tracks.splice(*index..*index, tracks.iter().cloned());
            }
            Change::Remove { removed } => {
                let positions: Vec<usize> = removed.iter().map(|(p, _)| *p).collect();
                remove_positions(&mut self.tracks, &positions);
            }
            Change::Move { from, to } => apply_move(&mut self.tracks, from, *to),
            Change::Reorder { after, .. } => apply_order(&mut self.tracks, after),
        }
        self.weight += change.weight();
        self.undo.push_back(change);
        true
    }

    // ------------------------------------------------------------ saving

    /// The queue as a versioned JSON document.
    pub fn to_json(&self) -> String {
        let file = QueueFileV1 {
            version: QUEUE_FILE_VERSION,
            next_id: self.next_id,
            tracks: self.tracks.clone(),
        };
        serde_json::to_string(&file).unwrap_or_default()
    }

    /// Loads a queue from JSON, checking its version, size and contents.
    /// The loaded queue has no undo history.
    pub fn from_json(bytes: &[u8]) -> Result<Queue, QfoError> {
        if bytes.len() as u64 > MAX_QUEUE_FILE_BYTES {
            return Err(queue_error("the queue file is too large"));
        }
        let v: VersionOnly = serde_json::from_slice(bytes).map_err(|e| {
            queue_error(
                crate::error::Msg::new()
                    .t("the queue file is not valid: ")
                    .sys(e),
            )
        })?;
        let file = match v.version {
            1 => serde_json::from_slice::<QueueFileV1>(bytes).map_err(|e| {
                queue_error(
                    crate::error::Msg::new()
                        .t("the queue file is not valid: ")
                        .sys(e),
                )
            })?,
            n if n > QUEUE_FILE_VERSION => {
                return Err(queue_error(
                    crate::error::Msg::new()
                        .t("the queue file is from a newer version of QFO (format ")
                        .n(n)
                        .t(")"),
                ))
            }
            n => {
                return Err(queue_error(
                    crate::error::Msg::new()
                        .t("unknown queue file format ")
                        .n(n),
                ))
            }
        };
        let mut ids = HashSet::with_capacity(file.tracks.len());
        if file.next_id > MAX_TRACK_ID {
            return Err(queue_error("the queue file has an invalid next id"));
        }
        let mut max_id = 0;
        let mut tracks = file.tracks;
        for t in &mut tracks {
            validate_path(&t.path)?;
            if !ids.insert(t.id) {
                return Err(queue_error("the queue file lists the same track twice"));
            }
            if t.id.0 == 0 || t.id.0 > MAX_TRACK_ID {
                return Err(queue_error("the queue file has an invalid track id"));
            }
            max_id = max_id.max(t.id.0);
            clean_tags(&mut t.tags);
        }
        Ok(Queue {
            tracks,
            next_id: file.next_id.max(max_id),
            ..Queue::default()
        })
    }

    /// Saves to `path` (written to a temporary file, then renamed). A queue
    /// whose file would be larger than [`Queue::load`] accepts
    /// ([`MAX_QUEUE_FILE_BYTES`]) is not written: QFO never writes a file it
    /// would refuse to read back (finding N2).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let json = self.to_json();
        check_saveable(json.len())?;
        crate::journal::write_atomic(path, json.as_bytes())
    }

    /// Loads from `path`, refusing files over [`MAX_QUEUE_FILE_BYTES`].
    ///
    /// A queue file names files QFO will read and copy, so a tampered one
    /// could make QFO copy any readable file (finding M3). Besides the
    /// checks of [`Queue::from_json`] (absolute path with an audio
    /// extension), every listed file that exists must be a regular file
    /// (not a link, FIFO or device) whose contents look like audio.
    /// Missing files are kept: their drive may just be disconnected, and the
    /// plan reports them. Use [`Queue::outside_roots`] to warn about files
    /// outside the folders the user chose.
    pub fn load(path: &Path) -> Result<Queue, QfoError> {
        Self::load_in(path, &crate::fsinfo::Places::read())
    }

    /// [`Queue::load`], refusing the queue file and listed files on the
    /// network mounts in `places`. Checked before touching anything: QFO
    /// reads nothing from another computer (finding R5).
    pub fn load_in(path: &Path, places: &crate::fsinfo::Places) -> Result<Queue, QfoError> {
        places.check(path, "The queue file")?;
        let f = std::fs::File::open(path).map_err(|e| {
            queue_error(
                crate::error::Msg::new()
                    .t("cannot open the queue file: ")
                    .io(&e),
            )
        })?;
        let mut bytes = Vec::new();
        f.take(MAX_QUEUE_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| {
                queue_error(
                    crate::error::Msg::new()
                        .t("cannot read the queue file: ")
                        .io(&e),
                )
            })?;
        let q = Self::from_json(&bytes)?;
        for t in &q.tracks {
            if crate::phonepath::is_phone_path(&t.path) {
                // Checked when it is planned, if the phone is connected.
                continue;
            }
            places.check(&t.path, "The queue file lists a file that")?;
            check_source_file(&t.path)?;
        }
        Ok(q)
    }

    /// The tracks whose files are not inside any of `roots` (the files and
    /// folders the user chose), for the interface to warn about, for example
    /// after loading a queue file from elsewhere. Paths are compared after
    /// resolving links where they exist.
    pub fn outside_roots(&self, roots: &[PathBuf]) -> Vec<TrackId> {
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let roots: Vec<PathBuf> = roots.iter().map(|r| canon(r)).collect();
        self.tracks
            .iter()
            .filter(|t| {
                let p = canon(&t.path);
                !roots.iter().any(|r| p.starts_with(r))
            })
            .map(|t| t.id)
            .collect()
    }
}

/// A listed source that exists must be a regular audio file.
fn check_source_file(path: &Path) -> Result<(), QfoError> {
    let lists = || {
        crate::error::Msg::new()
            .t("the queue file lists '")
            .file_path(path)
    };
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        _ => {}
    }
    let (mut f, _) = crate::srcfile::open_source(path, None)
        .map_err(|e| queue_error(lists().t("': ").then(e.message())))?;
    match crate::audio::sniff_reader(&mut f) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(queue_error(lists().t("', which is not an audio file"))),
        Err(e) => Err(queue_error(lists().t("', which cannot be read: ").io(&e))),
    }
}

fn validate_path(p: &Path) -> Result<(), QfoError> {
    if crate::phonepath::has_phone_scheme(p) {
        // A file on a phone: a well-formed phone path to an audio file.
        if !crate::phonepath::is_phone_path(p) || !crate::audio::has_audio_extension(p) {
            return Err(queue_error("the queue file contains an invalid phone path"));
        }
        return Ok(());
    }
    if !p.is_absolute() {
        return Err(queue_error(
            "the queue file contains a path that is not absolute",
        ));
    }
    let s = p.as_os_str().to_string_lossy();
    if s.contains('\0') {
        return Err(queue_error("the queue file contains an invalid path"));
    }
    if !crate::fsinfo::is_local_path(p) {
        return Err(queue_error(
            "the queue file lists a network or device path; QFO only reads files on this computer",
        ));
    }
    if p.components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(queue_error("the queue file contains a path with '..'"));
    }
    if !crate::audio::has_audio_extension(p) {
        return Err(queue_error(
            "the queue file lists a file that is not an audio file",
        ));
    }
    Ok(())
}

/// Refuses to save a queue file of `len` bytes that [`Queue::load`] would
/// refuse.
fn check_saveable(len: usize) -> std::io::Result<()> {
    if len as u64 > MAX_QUEUE_FILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "the queue is too large to save ({len} bytes; the most QFO can load is \
                 {MAX_QUEUE_FILE_BYTES} bytes). Remove some tracks and save again."
            ),
        ));
    }
    Ok(())
}

/// Removes tracks at ascending `positions`; returns them with their positions.
fn remove_positions(tracks: &mut Vec<Track>, positions: &[usize]) -> Vec<(usize, Track)> {
    let mut removed = Vec::with_capacity(positions.len());
    let mut kept = Vec::with_capacity(tracks.len().saturating_sub(positions.len()));
    let mut next = positions.iter().peekable();
    for (i, t) in std::mem::take(tracks).into_iter().enumerate() {
        while next.peek().is_some_and(|&&p| p < i) {
            next.next();
        }
        if next.peek() == Some(&&i) {
            next.next();
            removed.push((i, t));
        } else {
            kept.push(t);
        }
    }
    *tracks = kept;
    removed
}

fn apply_move(tracks: &mut Vec<Track>, from: &[usize], to: usize) {
    let block: Vec<Track> = remove_positions(tracks, from)
        .into_iter()
        .map(|(_, t)| t)
        .collect();
    let to = to.min(tracks.len());
    tracks.splice(to..to, block);
}

fn undo_move(tracks: &mut Vec<Track>, from: &[usize], to: usize) {
    let block: Vec<Track> = tracks.drain(to..to + from.len()).collect();
    insert_at_positions(tracks, from.iter().copied().zip(block).collect());
}

/// Puts `items` back at their (ascending) final positions in one O(n) pass.
fn insert_at_positions(tracks: &mut Vec<Track>, items: Vec<(usize, Track)>) {
    let total = tracks.len() + items.len();
    let mut out = Vec::with_capacity(total);
    let mut rest = std::mem::take(tracks).into_iter();
    let mut items = items.into_iter().peekable();
    for i in 0..total {
        if items.peek().map(|(p, _)| *p == i).unwrap_or(false) {
            if let Some((_, t)) = items.next() {
                out.push(t);
            }
        } else if let Some(t) = rest.next() {
            out.push(t);
        }
    }
    // Defensive: nothing may ever be lost.
    out.extend(rest);
    out.extend(items.map(|(_, t)| t));
    *tracks = out;
}

fn apply_order(tracks: &mut Vec<Track>, order: &[TrackId]) {
    let mut by_id: HashMap<TrackId, Track> = std::mem::take(tracks)
        .into_iter()
        .map(|t| (t.id, t))
        .collect();
    *tracks = order.iter().filter_map(|id| by_id.remove(id)).collect();
    // Anything not named keeps its place at the end (never lost).
    let mut leftover: Vec<Track> = by_id.into_values().collect();
    leftover.sort_by_key(|t| t.id);
    tracks.extend(leftover);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nt(name: &str) -> NewTrack {
        NewTrack {
            path: PathBuf::from(if cfg!(windows) {
                format!("C:\\m\\{name}.mp3")
            } else {
                format!("/m/{name}.mp3")
            }),
            size: 1,
            tags: TrackTags::default(),
            source_id: None,
        }
    }

    fn names(q: &Queue) -> String {
        q.tracks()
            .iter()
            .map(|t| t.file_name().trim_end_matches(".mp3").to_string())
            .collect::<Vec<_>>()
            .join("")
    }

    fn abc(n: usize) -> Queue {
        let mut q = Queue::new();
        q.push(
            (0..n)
                .map(|i| nt(&((b'a' + i as u8) as char).to_string()))
                .collect(),
        );
        q
    }

    #[test]
    fn search_matches_every_word_in_tags_and_names() {
        let mut q = abc(3);
        let ids = q.ids();
        let mut t = nt("Other");
        t.tags.title = Some("Neon Harbour".into());
        t.tags.artist = Some("The Paper Lanterns".into());
        let id = q.push(vec![t])[0];
        assert_eq!(q.search(""), q.ids());
        assert_eq!(q.search("  "), q.ids());
        assert_eq!(q.search("neon"), vec![id]);
        assert_eq!(q.search("PAPER harbour"), vec![id]);
        assert_eq!(q.search("paper zebra"), Vec::<TrackId>::new());
        assert_eq!(q.search("b.mp3"), vec![ids[1]]);
        assert_eq!(q.search("other"), vec![id], "file names count");
    }

    #[test]
    fn insert_remove_undo_redo() {
        let mut q = abc(3);
        assert_eq!(names(&q), "abc");
        let ids = q.insert(1, vec![nt("x"), nt("y")]);
        assert_eq!(names(&q), "axybc");
        assert_eq!(q.remove(&[ids[0], q.ids()[4]]), 2);
        assert_eq!(names(&q), "ayb");
        assert!(q.undo());
        assert_eq!(names(&q), "axybc");
        assert!(q.undo());
        assert_eq!(names(&q), "abc");
        assert!(q.undo());
        assert_eq!(names(&q), "");
        assert!(!q.undo());
        assert!(q.redo() && q.redo() && q.redo());
        assert_eq!(names(&q), "ayb");
        assert!(!q.redo());
    }

    #[test]
    fn ids_are_stable_and_unique() {
        let mut q = abc(3);
        let before = q.ids();
        q.move_items(&[before[0]], 2);
        assert_eq!(q.ids(), vec![before[1], before[2], before[0]]);
        q.remove(&[before[1]]);
        let new = q.push(vec![nt("d")]);
        assert!(!before.contains(&new[0]));
    }

    #[test]
    fn multi_select_moves() {
        let mut q = abc(6); // abcdef
        let ids = q.ids();
        // Move b, d, f to the front.
        assert!(q.move_items(&[ids[5], ids[1], ids[3]], 0));
        assert_eq!(names(&q), "bdface");
        q.undo();
        assert_eq!(names(&q), "abcdef");
        q.redo();
        assert_eq!(names(&q), "bdface");
        q.undo();
        // Move a, c to the end (clamped).
        assert!(q.move_items(&[ids[0], ids[2]], 999));
        assert_eq!(names(&q), "bdefac");
        q.undo();
        // Move e to position 1.
        assert!(q.move_items(&[ids[4]], 1));
        assert_eq!(names(&q), "aebcdf");
        q.undo();
        assert_eq!(names(&q), "abcdef");
        // No-op move is not recorded.
        assert!(!q.move_items(&[ids[1], ids[2]], 1));
        assert!(!q.move_items(&[], 1));
        assert!(!q.move_items(&[TrackId(999)], 1));
    }

    #[test]
    fn new_change_clears_redo() {
        let mut q = abc(3);
        let ids = q.ids();
        q.move_items(&[ids[0]], 2);
        q.undo();
        assert!(q.can_redo());
        q.remove(&[ids[1]]);
        assert!(!q.can_redo());
    }

    #[test]
    fn history_is_bounded() {
        let mut q = abc(2);
        let ids = q.ids();
        for _ in 0..(HISTORY_STEPS + 50) {
            q.move_items(&[ids[0]], 1);
            q.move_items(&[ids[0]], 0);
        }
        let mut n = 0;
        while q.undo() {
            n += 1;
        }
        assert_eq!(n, HISTORY_STEPS);
    }

    #[test]
    fn reorder_validates() {
        let mut q = abc(3);
        let ids = q.ids();
        assert!(!q.reorder(&[ids[0], ids[0], ids[1]]));
        assert!(!q.reorder(&[ids[0]]));
        assert!(q.reorder(&[ids[2], ids[1], ids[0]]));
        assert_eq!(names(&q), "cba");
        q.undo();
        assert_eq!(names(&q), "abc");
    }

    #[test]
    fn json_round_trip() {
        let mut q = abc(3);
        q.remove(&[q.ids()[1]]);
        let json = q.to_json();
        let back = Queue::from_json(json.as_bytes()).unwrap();
        assert_eq!(back.tracks(), q.tracks());
        assert!(!back.can_undo());
        // New ids never collide with loaded ones.
        let mut back = back;
        let new = back.push(vec![nt("z")]);
        assert!(!q.ids().contains(&new[0]));
    }

    #[test]
    fn json_is_checked() {
        let bad = [
            &br#"{"version":2,"next_id":0,"tracks":[]}"#[..],
            br#"{"version":0,"next_id":0,"tracks":[]}"#,
            br#"{"version":1,"next_id":0,"tracks":[],"extra":1}"#,
            br#"{"version":1,"next_id":0,"tracks":[{"id":1,"path":"relative/x.mp3"}]}"#,
            br#"{"version":1,"next_id":0,"tracks":[{"id":1,"path":"/a/../x.mp3"}]}"#,
            br#"{"version":1,"next_id":0,"tracks":[{"id":1,"path":"/a.mp3"},{"id":1,"path":"/b.mp3"}]}"#,
            br#"{"version":1,"next_id":0,"tracks":[{"id":1,"path":"/a.mp3","evil":true}]}"#,
            br#"{"version":1,"next_id":0,"tracks":[{"id":1,"path":"/etc/passwd"}]}"#,
            br#"{"version":1,"next_id":0,"tracks":[{"id":1,"path":"/home/u/.ssh/id_rsa"}]}"#,
            b"",
            b"null",
            b"[]",
            b"{}",
        ];
        for b in bad {
            let e = Queue::from_json(b).expect_err(std::str::from_utf8(b).unwrap());
            assert_eq!(e.code, ErrorCode::E114);
        }
        // L3: ids that would overflow (or lose precision in JavaScript).
        for json in [
            format!(r#"{{"version":1,"next_id":{},"tracks":[]}}"#, u64::MAX),
            format!(
                r#"{{"version":1,"next_id":{},"tracks":[]}}"#,
                MAX_TRACK_ID + 1
            ),
            format!(
                r#"{{"version":1,"next_id":0,"tracks":[{{"id":{},"path":"/a.mp3"}}]}}"#,
                u64::MAX
            ),
        ] {
            assert!(Queue::from_json(json.as_bytes()).is_err(), "{json}");
        }
        let path = if cfg!(windows) {
            r"C:\\a.mp3"
        } else {
            "/a.mp3"
        };
        let at_limit = format!(
            r#"{{"version":1,"next_id":{MAX_TRACK_ID},"tracks":[{{"id":{MAX_TRACK_ID},"path":"{path}"}}]}}"#
        );
        let mut q = Queue::from_json(at_limit.as_bytes()).unwrap();
        // The id space is used up: nothing is added, nothing wraps around.
        assert!(q.push(vec![nt("z")]).is_empty());
        assert_eq!(q.len(), 1);
        let big = vec![b' '; MAX_QUEUE_FILE_BYTES as usize + 1];
        assert!(Queue::from_json(&big).is_err());
    }

    /// N2: a queue file larger than `load` accepts is never written.
    #[test]
    fn queues_too_large_to_load_are_not_saved() {
        assert!(check_saveable(MAX_QUEUE_FILE_BYTES as usize).is_ok());
        let e = check_saveable(MAX_QUEUE_FILE_BYTES as usize + 1).unwrap_err();
        assert!(e.to_string().contains("too large to save"), "{e}");
    }
}
