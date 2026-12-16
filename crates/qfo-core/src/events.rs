//! Structured events. The core never logs text itself: it emits [`Event`]s to
//! an [`EventSink`], so the activity log (and its privacy scrubber) can
//! subscribe later and decide what to show.

use crate::destfs::ReadBack;
use crate::error::{ErrorCode, Msg};
use serde::Serialize;
use std::sync::Mutex;

/// Why a scanned path was not added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanIssueKind {
    /// A link that points outside the chosen folders.
    LinkOutsideRoots,
    /// A link that leads back into a folder already being scanned.
    LinkLoop,
    /// A link whose target does not exist.
    BrokenLink,
    /// The file or folder could not be read.
    Unreadable,
    /// The file has an audio extension but its contents are not audio.
    NotAudio,
    /// The same file was added twice (possibly through a link).
    Duplicate,
    /// The folder is nested deeper than the limit.
    TooDeep,
    /// The scan stopped at the maximum number of files.
    TooManyFiles,
    /// A chosen path does not exist.
    Missing,
    /// A chosen path is a network or device path (Windows), never opened.
    NotLocal,
    /// Tags could not be read; the file name was used instead.
    TagsUnreadable,
}

/// Something that happened in the core.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    ScanStarted {
        roots: usize,
    },
    ScanIssue {
        kind: ScanIssueKind,
        path: String,
    },
    ScanFinished {
        files: usize,
        issues: usize,
    },
    TransferStarted {
        files: usize,
        total_bytes: u64,
        resume_from: usize,
        /// Bytes already in place: of the files before `resume_from`, and
        /// of later ones finished earlier. Progress counts on from here.
        bytes_done: u64,
    },
    PartCleanedUp {
        name: String,
    },
    /// The resume journal could not be used; it was set aside as `backup`
    /// (a file name in the journal folder) and the transfer starts afresh.
    JournalDamaged {
        message: Msg,
        backup: Option<String>,
    },
    FileStarted {
        index: usize,
        name: String,
        size: u64,
    },
    Progress {
        index: usize,
        file_bytes: u64,
        file_size: u64,
        /// Of the whole plan, counting files already in place before this
        /// run (see `TransferStarted::bytes_done`).
        bytes_done: u64,
        bytes_total: u64,
        bytes_per_sec: u64,
    },
    FileDone {
        index: usize,
        name: String,
        verified: bool,
        /// Where the verifying read-back came from.
        read_back: Option<ReadBack>,
    },
    FileSkipped {
        index: usize,
        name: String,
        reason: Msg,
        /// The same file (copied by an earlier transfer, unchanged) is
        /// already there: nothing was written and nothing is missing.
        /// Otherwise a different file has the name and was left alone.
        identical: bool,
    },
    Paused,
    Resumed,
    PlaylistWritten {
        name: String,
    },
    /// A file from an earlier QFO transfer was removed (replace option).
    EarlierFileRemoved {
        name: String,
    },
    TransferFailed {
        code: ErrorCode,
        message: Msg,
    },
    /// Something the user should know that does not stop the transfer
    /// (for example: the phone did not keep a file date).
    Notice {
        code: ErrorCode,
        message: Msg,
    },
    /// The end of a run, with what happened to the plan's files (C2-L4):
    /// each is counted once.
    TransferFinished {
        /// Copied (and verified) by this run.
        copied: usize,
        /// Already there, identical, from an earlier transfer.
        already_there: usize,
        /// Finished by the run that was stopped before this one resumed it.
        done_before: usize,
        /// Left alone: a different file has its name.
        skipped: usize,
        bytes: u64,
    },
}

/// Receives events. Implemented for closures, so `&|e| println!("{e:?}")` works.
pub trait EventSink: Send + Sync {
    fn emit(&self, event: Event);
}

impl<F: Fn(Event) + Send + Sync> EventSink for F {
    fn emit(&self, event: Event) {
        self(event)
    }
}

/// Discards every event.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullSink;

impl EventSink for NullSink {
    fn emit(&self, _event: Event) {}
}

/// Keeps every event in memory (for tests and the command line).
#[derive(Debug, Default)]
pub struct VecSink(Mutex<Vec<Event>>);

impl VecSink {
    pub fn new() -> Self {
        Self::default()
    }

    /// A copy of the events so far.
    pub fn events(&self) -> Vec<Event> {
        self.0.lock().map(|v| v.clone()).unwrap_or_default()
    }
}

impl EventSink for VecSink {
    fn emit(&self, event: Event) {
        if let Ok(mut v) = self.0.lock() {
            v.push(event);
        }
    }
}
