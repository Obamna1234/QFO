//! Finding audio files in the files and folders the user chose.
//!
//! Safety rules:
//! - links (symlinks, Windows junctions) are followed only when their target is
//!   inside one of the chosen roots; anything else is refused and reported;
//! - each folder is visited once, so link loops end;
//! - depth and file count are capped;
//! - unreadable entries are skipped with a reported issue, never fatal;
//! - a file reached twice (through a link or overlapping roots) is added once.
//!
//! Shortcut files (`.lnk`, `.url`, macOS aliases) are not audio, so they are
//! ignored, never resolved.

use crate::audio::{has_audio_extension, sniff_reader};
use crate::events::{Event, EventSink, ScanIssueKind};
use crate::naming::{fold_key, natural_key};
use crate::srcfile::{open_source, SourceError, SourceId};
use crate::tags::{read_tags_from_file, TrackTags};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Limits for a scan.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Deepest folder level below a root that is entered.
    pub max_depth: usize,
    /// Most audio files collected.
    pub max_files: usize,
    /// Most directory entries looked at in total.
    pub max_entries: usize,
    /// Whether to read tags (off for quick listings).
    pub read_tags: bool,
    /// The network mounts to stay out of (None: this computer's, read when
    /// the scan starts).
    pub places: Option<crate::fsinfo::Places>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            max_depth: 64,
            max_files: 200_000,
            max_entries: 2_000_000,
            read_tags: true,
            places: None,
        }
    }
}

/// An audio file found by a scan.
#[derive(Debug, Clone, Serialize)]
pub struct ScannedFile {
    /// The file's canonical (absolute, link-free) path.
    pub path: PathBuf,
    pub size: u64,
    pub tags: TrackTags,
    /// Which file this was (checked again before it is copied).
    pub source_id: Option<SourceId>,
}

/// Something the scan skipped or noticed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScanIssue {
    pub kind: ScanIssueKind,
    pub path: PathBuf,
    pub detail: Option<String>,
}

/// The result of a scan.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ScanReport {
    pub files: Vec<ScannedFile>,
    /// The first [`MAX_SCAN_ISSUES`] issues.
    pub issues: Vec<ScanIssue>,
    /// Issues past the first [`MAX_SCAN_ISSUES`]: counted, not kept.
    pub more_issues: usize,
    /// File names (case-insensitively) shared by more than one file. They are
    /// all kept; the destination plan gives them distinct names.
    pub same_names: Vec<String>,
}

/// The most issues a scan keeps; past them it only counts (finding SS2:
/// a folder of a million unusable files used to keep a million issues).
pub const MAX_SCAN_ISSUES: usize = 1_000;

impl ScanReport {
    /// Keeps `issue` if fewer than [`MAX_SCAN_ISSUES`] are kept, else
    /// counts it. Returns whether it was kept.
    pub fn add_issue(&mut self, issue: ScanIssue) -> bool {
        if self.issues.len() < MAX_SCAN_ISSUES {
            self.issues.push(issue);
            true
        } else {
            self.more_issues += 1;
            false
        }
    }

    /// How many issues the scan had, kept or not.
    pub fn issue_count(&self) -> usize {
        self.issues.len() + self.more_issues
    }
}

struct Walker<'a> {
    opts: &'a ScanOptions,
    sink: &'a dyn EventSink,
    roots: Vec<PathBuf>,
    places: crate::fsinfo::Places,
    visited_dirs: HashSet<PathBuf>,
    seen_files: HashSet<PathBuf>,
    entries: usize,
    stopped: bool,
    report: ScanReport,
}

impl Walker<'_> {
    fn issue(&mut self, kind: ScanIssueKind, path: &Path, detail: Option<String>) {
        self.sink.emit(Event::ScanIssue {
            kind,
            path: path.to_string_lossy().into_owned(),
        });
        self.report.add_issue(ScanIssue {
            kind,
            path: path.to_path_buf(),
            detail,
        });
    }

    fn within_roots(&self, canonical: &Path) -> bool {
        self.roots.iter().any(|r| canonical.starts_with(r))
    }

    fn add_file(&mut self, shown: &Path, canonical: PathBuf) {
        if !has_audio_extension(shown) {
            return;
        }
        if self.report.files.len() >= self.opts.max_files {
            if !self.stopped {
                self.stopped = true;
                self.issue(ScanIssueKind::TooManyFiles, shown, None);
            }
            return;
        }
        if !self.seen_files.insert(canonical.clone()) {
            self.issue(ScanIssueKind::Duplicate, shown, None);
            return;
        }
        // One handle for everything: opened without following links or
        // blocking on FIFOs, and checked to be a regular file (finding M2).
        let (mut file, id) = match open_source(&canonical, None) {
            Ok(x) => x,
            Err(SourceError::Link) => {
                self.issue(ScanIssueKind::LinkOutsideRoots, shown, None);
                return;
            }
            Err(e) => {
                self.issue(ScanIssueKind::Unreadable, shown, Some(e.to_string()));
                return;
            }
        };
        let size = match file.metadata() {
            Ok(m) => m.len(),
            Err(e) => {
                self.issue(ScanIssueKind::Unreadable, shown, Some(e.to_string()));
                return;
            }
        };
        match sniff_reader(&mut file) {
            Ok(Some(_)) => {}
            Ok(None) => {
                self.issue(ScanIssueKind::NotAudio, shown, None);
                return;
            }
            Err(e) => {
                self.issue(ScanIssueKind::Unreadable, shown, Some(e.to_string()));
                return;
            }
        }
        let tags = if self.opts.read_tags {
            let name = canonical
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (tags, problem) = read_tags_from_file(file, &name);
            if let Some(p) = problem {
                self.issue(ScanIssueKind::TagsUnreadable, shown, Some(p));
            }
            tags
        } else {
            let name = canonical
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            crate::tags::tags_from_file_name(&name)
        };
        self.report.files.push(ScannedFile {
            path: canonical,
            size,
            tags,
            source_id: Some(id),
        });
    }

    /// Handles one path found in a folder (or given as a root).
    fn visit(
        &mut self,
        path: &Path,
        parent_canonical: Option<&Path>,
        depth: usize,
        stack: &mut Vec<(PathBuf, usize)>,
    ) {
        // A network share mounted inside a chosen folder is never entered
        // (finding R5). Checked before the path is touched.
        if self.places.is_network(path) {
            self.issue(
                ScanIssueKind::NotLocal,
                path,
                Some("network drives and shares are not supported".into()),
            );
            return;
        }
        let lmeta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) => {
                self.issue(ScanIssueKind::Unreadable, path, Some(e.to_string()));
                return;
            }
        };
        let is_link = lmeta.file_type().is_symlink();
        if is_link && link_leaves_computer(path) {
            self.issue(
                ScanIssueKind::NotLocal,
                path,
                Some("the link leads to a network or device path".into()),
            );
            return;
        }
        let canonical = match (is_link, parent_canonical, path.file_name()) {
            (false, Some(parent), Some(name)) => parent.join(name),
            _ => match fs::canonicalize(path) {
                Ok(c) => c,
                Err(e) => {
                    let kind = if is_link {
                        ScanIssueKind::BrokenLink
                    } else {
                        ScanIssueKind::Unreadable
                    };
                    self.issue(kind, path, Some(e.to_string()));
                    return;
                }
            },
        };
        if !self.within_roots(&canonical) {
            self.issue(ScanIssueKind::LinkOutsideRoots, path, None);
            return;
        }
        if is_link && self.places.is_network(&canonical) {
            self.issue(
                ScanIssueKind::NotLocal,
                path,
                Some("the link leads to a network drive or share".into()),
            );
            return;
        }
        let meta = if is_link {
            match fs::metadata(&canonical) {
                Ok(m) => m,
                Err(e) => {
                    self.issue(ScanIssueKind::BrokenLink, path, Some(e.to_string()));
                    return;
                }
            }
        } else {
            lmeta
        };
        if meta.is_dir() {
            if self.visited_dirs.contains(&canonical) {
                if is_link {
                    self.issue(ScanIssueKind::LinkLoop, path, None);
                }
                return;
            }
            if depth > self.opts.max_depth {
                self.issue(ScanIssueKind::TooDeep, path, None);
                return;
            }
            self.visited_dirs.insert(canonical.clone());
            stack.push((canonical, depth));
        } else if meta.is_file() {
            self.add_file(path, canonical);
        }
    }

    fn walk_dir(&mut self, dir: &Path, depth: usize, stack: &mut Vec<(PathBuf, usize)>) {
        let rd = match fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) => {
                self.issue(ScanIssueKind::Unreadable, dir, Some(e.to_string()));
                return;
            }
        };
        let mut names = Vec::new();
        for entry in rd {
            self.entries += 1;
            if self.entries > self.opts.max_entries {
                if !self.stopped {
                    self.stopped = true;
                    self.issue(ScanIssueKind::TooManyFiles, dir, None);
                }
                return;
            }
            match entry {
                Ok(e) => names.push(e.file_name()),
                Err(e) => self.issue(ScanIssueKind::Unreadable, dir, Some(e.to_string())),
            }
        }
        names.sort_by_cached_key(|n| natural_key(&n.to_string_lossy()));
        let mut subdirs = Vec::new();
        for name in names {
            if self.stopped {
                return;
            }
            let p = dir.join(&name);
            self.visit(&p, Some(dir), depth + 1, &mut subdirs);
        }
        // Depth-first, in name order: push in reverse so the first pops first.
        subdirs.reverse();
        stack.extend(subdirs);
    }
}

/// Collects the audio files in `roots` (files or folders), in a stable order:
/// roots in the order given, then folder contents in natural name order, files
/// of a folder before its subfolders.
pub fn scan(roots: &[PathBuf], opts: &ScanOptions, sink: &dyn EventSink) -> ScanReport {
    sink.emit(Event::ScanStarted { roots: roots.len() });
    let mut w = Walker {
        opts,
        sink,
        roots: Vec::new(),
        places: opts
            .places
            .clone()
            .unwrap_or_else(crate::fsinfo::Places::read),
        visited_dirs: HashSet::new(),
        seen_files: HashSet::new(),
        entries: 0,
        stopped: false,
        report: ScanReport::default(),
    };
    let mut canon_roots = Vec::new();
    for r in roots {
        // Checked before touching the path: a network path would connect
        // to another computer.
        if w.places.is_network(r) {
            w.issue(
                ScanIssueKind::NotLocal,
                r,
                Some("network and device paths are not supported".into()),
            );
            continue;
        }
        match fs::canonicalize(r) {
            Ok(c) => canon_roots.push((r.clone(), c)),
            Err(e) => w.issue(ScanIssueKind::Missing, r, Some(e.to_string())),
        }
    }
    w.roots = canon_roots.iter().map(|(_, c)| c.clone()).collect();
    for (_, root) in &canon_roots {
        if w.stopped {
            break;
        }
        let mut stack = Vec::new();
        w.visit(root, None, 0, &mut stack);
        while let Some((dir, depth)) = stack.pop() {
            if w.stopped {
                break;
            }
            w.walk_dir(&dir, depth, &mut stack);
        }
    }
    let mut counts: HashMap<String, (usize, String)> = HashMap::new();
    for f in &w.report.files {
        if let Some(n) = f.path.file_name() {
            let shown = n.to_string_lossy().into_owned();
            counts.entry(fold_key(&shown)).or_insert((0, shown)).0 += 1;
        }
    }
    let mut same: Vec<String> = counts
        .into_values()
        .filter(|(c, _)| *c > 1)
        .map(|(_, n)| n)
        .collect();
    same.sort();
    w.report.same_names = same;
    sink.emit(Event::ScanFinished {
        files: w.report.files.len(),
        issues: w.report.issues.len(),
    });
    w.report
}
/// Whether the link at `path`, or a link it leads to, points to a network
/// or device path (see [`crate::fsinfo::is_local_path`]). Checked before
/// the link is followed, so a planted link never connects to another
/// computer.
fn link_leaves_computer(path: &Path) -> bool {
    let mut cur = path.to_path_buf();
    for _ in 0..40 {
        match fs::read_link(&cur) {
            Ok(target) => {
                if !crate::fsinfo::is_local_path(&target) {
                    return true;
                }
                cur = match cur.parent() {
                    Some(parent) if !target.is_absolute() => parent.join(target),
                    _ => target,
                };
            }
            Err(_) => return false,
        }
    }
    false
}
