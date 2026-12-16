//! The in-memory activity log: a ring buffer capped by entries and bytes.
//! Nothing here writes to disk or sends anything anywhere; the log is gone
//! when QFO closes, unless the user saves a scrubbed copy.

use crate::entry::{Entry, Severity};
use crate::scrub::{ScrubContext, ScrubState, Scrubber};
use crate::time;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::Duration;

/// The most entries kept.
pub const MAX_ENTRIES: usize = 5_000;
/// The most memory the entries may hold (bytes, roughly).
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
/// The largest text copied or saved (bytes). Older lines are left out.
pub const MAX_EXPORT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug)]
struct Stored {
    seq: u64,
    time_ms: i64,
    entry: Entry,
    weight: usize,
}

#[derive(Debug, Default)]
struct Inner {
    entries: VecDeque<Stored>,
    bytes: usize,
    next_seq: u64,
    generation: u64,
    counts: [usize; 4],
    state: ScrubState,
    /// The last preview: what Copy puts on the clipboard.
    preview: Option<(u64, String)>,
    previews: u64,
}

/// Entries per severity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub debug: usize,
    pub info: usize,
    pub warning: usize,
    pub error: usize,
}

/// One scrubbed entry for the log view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogLine {
    pub seq: u64,
    /// Local clock time, "14:02:11".
    pub time: String,
    pub severity: Severity,
    pub code: Option<&'static str>,
    pub text: String,
    pub fix: Option<String>,
}

/// The entries from a sequence number on, scrubbed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogView {
    /// Changes when the log is cleared.
    pub generation: u64,
    /// The oldest entry still kept (older ones were dropped).
    pub first_seq: u64,
    /// The sequence number the next entry will get.
    pub next_seq: u64,
    pub lines: Vec<LogLine>,
    pub counts: Counts,
    pub entries: usize,
    pub bytes: usize,
    pub max_entries: usize,
    pub max_bytes: usize,
    pub debug: bool,
}

/// What to copy or save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportOptions {
    /// Keep file and folder names ("Include full file names").
    pub include_names: bool,
    /// Which severities to include (`[debug, info, warning, error]`).
    pub severities: [bool; 4],
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions {
            include_names: false,
            severities: [true; 4],
        }
    }
}

/// Scrubbed log text, ready to copy or save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Export {
    pub text: String,
    pub lines: usize,
    pub bytes: usize,
    /// How many names, paths and other details were hidden.
    pub hidden: usize,
}

/// A preview of what Copy will put on the clipboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Preview {
    /// Pass this to [`Log::preview_text`] to get exactly this text.
    pub id: u64,
    #[serde(flatten)]
    pub export: Export,
    pub severities: Vec<Severity>,
}

fn utc(_: i64) -> i64 {
    0
}

/// The activity log.
pub struct Log {
    inner: Mutex<Inner>,
    ctx: ScrubContext,
    debug: AtomicBool,
    max_entries: usize,
    max_bytes: usize,
    offset: fn(i64) -> i64,
    changes: AtomicU64,
}

impl std::fmt::Debug for Log {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Log").field("len", &self.len()).finish()
    }
}

impl Log {
    /// A log with the standard limits, times in UTC.
    pub fn new(ctx: ScrubContext) -> Self {
        Self::with_limits(ctx, MAX_ENTRIES, MAX_BYTES)
    }

    pub fn with_limits(ctx: ScrubContext, max_entries: usize, max_bytes: usize) -> Self {
        Log {
            inner: Mutex::new(Inner {
                state: ScrubState::new(&ctx),
                ..Inner::default()
            }),
            ctx,
            debug: AtomicBool::new(false),
            max_entries: max_entries.max(1),
            max_bytes,
            offset: utc,
            changes: AtomicU64::new(0),
        }
    }

    /// Shows times with this offset from UTC (seconds, for a UTC time in
    /// seconds).
    pub fn with_local_offset(mut self, offset: fn(i64) -> i64) -> Self {
        self.offset = offset;
        self
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Debug logging: when off (the default), `Debug` entries are dropped.
    pub fn set_debug(&self, on: bool) {
        self.debug.store(on, Ordering::SeqCst);
    }

    pub fn debug(&self) -> bool {
        self.debug.load(Ordering::SeqCst)
    }

    /// Bumped by every change: a cheap way to see whether to refresh.
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::SeqCst)
    }

    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Roughly how much memory the entries hold.
    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }

    /// Records an entry (dropped if it is a `Debug` entry and debug
    /// logging is off).
    pub fn record(&self, e: Entry) {
        if e.severity == Severity::Debug && !self.debug() {
            return;
        }
        let mut inner = self.lock();
        self.push(&mut inner, e);
    }

    /// Records from a panic hook: gives up instead of waiting if the log
    /// is held (perhaps by the panicking thread itself).
    pub fn try_record(&self, e: Entry) -> bool {
        for _ in 0..50 {
            match self.inner.try_lock() {
                Ok(mut inner) => {
                    self.push(&mut inner, e);
                    return true;
                }
                Err(TryLockError::Poisoned(p)) => {
                    let mut inner = p.into_inner();
                    self.push(&mut inner, e);
                    return true;
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        false
    }

    fn push(&self, inner: &mut Inner, mut e: Entry) {
        let time_ms = *e.time_ms.get_or_insert_with(time::now_ms);
        let weight = e.weight();
        if weight > self.max_bytes {
            return;
        }
        Scrubber {
            ctx: &self.ctx,
            st: &mut inner.state,
            include_names: false,
        }
        .learn(&e);
        while inner.entries.len() >= self.max_entries || inner.bytes + weight > self.max_bytes {
            match inner.entries.pop_front() {
                Some(old) => {
                    inner.bytes -= old.weight;
                    inner.counts[old.entry.severity.index()] -= 1;
                }
                None => break,
            }
        }
        let seq = inner.next_seq;
        inner.next_seq += 1;
        inner.bytes += weight;
        inner.counts[e.severity.index()] += 1;
        inner.entries.push_back(Stored {
            seq,
            time_ms,
            entry: e,
            weight,
        });
        self.changes.fetch_add(1, Ordering::SeqCst);
    }

    /// Empties the log and forgets every name it learnt.
    pub fn clear(&self) {
        let mut inner = self.lock();
        let generation = inner.generation + 1;
        let next_seq = inner.next_seq;
        let previews = inner.previews;
        *inner = Inner {
            generation,
            next_seq,
            previews,
            state: ScrubState::new(&self.ctx),
            ..Inner::default()
        };
        drop(inner);
        self.changes.fetch_add(1, Ordering::SeqCst);
    }

    /// Scrubbed entries from `since` on.
    pub fn view(&self, since: u64, include_names: bool) -> LogView {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let mut sc = Scrubber {
            ctx: &self.ctx,
            st: &mut inner.state,
            include_names,
        };
        let lines = inner
            .entries
            .iter()
            .filter(|s| s.seq >= since)
            .map(|s| {
                let r = sc.entry(&s.entry);
                LogLine {
                    seq: s.seq,
                    time: time::clock(s.time_ms, self.offset),
                    severity: s.entry.severity,
                    code: s.entry.code,
                    text: r.text,
                    fix: r.fix,
                }
            })
            .collect();
        let c = inner.counts;
        LogView {
            generation: inner.generation,
            first_seq: inner.entries.front().map_or(inner.next_seq, |s| s.seq),
            next_seq: inner.next_seq,
            lines,
            counts: Counts {
                debug: c[0],
                info: c[1],
                warning: c[2],
                error: c[3],
            },
            entries: inner.entries.len(),
            bytes: inner.bytes,
            max_entries: self.max_entries,
            max_bytes: self.max_bytes,
            debug: self.debug(),
        }
    }

    /// The scrubbed text to copy or save.
    pub fn export(&self, opts: ExportOptions) -> Export {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let mut sc = Scrubber {
            ctx: &self.ctx,
            st: &mut inner.state,
            include_names: opts.include_names,
        };
        let indent = " ".repeat(15);
        let mut hidden = 0;
        let mut blocks: Vec<String> = Vec::new();
        for s in &inner.entries {
            if !opts.severities[s.entry.severity.index()] {
                continue;
            }
            let r = sc.entry(&s.entry);
            hidden += r.hidden;
            let mut b = format!(
                "{} {:<5} {}{}",
                time::clock(s.time_ms, self.offset),
                s.entry.severity.as_str(),
                s.entry.code.map(|c| format!("{c} ")).unwrap_or_default(),
                r.text
            );
            if let Some(fix) = r.fix {
                b.push('\n');
                b.push_str(&indent);
                b.push_str("Fix: ");
                b.push_str(&fix);
            }
            blocks.push(b);
        }
        let now = time::now_ms();
        let mut text = format!(
            "QFO log · v{} · {} {} · {}\n{}\n{}\n",
            env!("CARGO_PKG_VERSION"),
            os_name(),
            std::env::consts::ARCH,
            time::date(now, self.offset),
            if opts.include_names {
                "Scrubbed: user names, home folders, tags, devices, serials hidden (file names included)"
            } else {
                "Scrubbed: names, paths, tags, devices, serials hidden"
            },
            if self.debug() {
                "Debug logging on"
            } else {
                "Debug logging off"
            },
        );
        // Newest lines first until the limit, then back in order.
        let budget = MAX_EXPORT_BYTES.saturating_sub(text.len() + 200);
        let mut used = 0;
        let mut keep = 0;
        for b in blocks.iter().rev() {
            if used + b.len() + 1 > budget {
                break;
            }
            used += b.len() + 1;
            keep += 1;
        }
        let dropped = blocks.len() - keep;
        if dropped > 0 {
            text.push_str(&format!(
                "({dropped} older entries left out: a copy holds at most 4 MB)\n"
            ));
        }
        text.push('\n');
        for b in &blocks[dropped..] {
            text.push_str(b);
            text.push('\n');
        }
        Export {
            lines: text.lines().count(),
            bytes: text.len(),
            text,
            hidden,
        }
    }

    /// Makes the text Copy will put on the clipboard, and keeps it.
    pub fn preview(&self, opts: ExportOptions) -> Preview {
        let export = self.export(opts);
        let mut inner = self.lock();
        inner.previews += 1;
        let id = inner.previews;
        inner.preview = Some((id, export.text.clone()));
        Preview {
            id,
            export,
            severities: Severity::ALL
                .into_iter()
                .filter(|s| opts.severities[s.index()])
                .collect(),
        }
    }

    /// Exactly the text of preview `id`, if it is the latest preview.
    pub fn preview_text(&self, id: u64) -> Option<String> {
        match &self.lock().preview {
            Some((p, text)) if *p == id => Some(text.clone()),
            _ => None,
        }
    }
}

fn os_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log() -> Log {
        Log::new(ScrubContext::new(&["/home/bob"], &["bob"]))
    }

    #[test]
    fn debug_entries_need_debug_logging() {
        let l = log();
        l.record(Entry::debug().t("detail"));
        assert!(l.is_empty());
        l.set_debug(true);
        l.record(Entry::debug().t("detail"));
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn caps_hold() {
        let l = Log::with_limits(ScrubContext::default(), 10, 100_000);
        for i in 0..100u64 {
            l.record(Entry::info().t("n ").n(i));
        }
        let v = l.view(0, false);
        assert_eq!(v.entries, 10);
        assert_eq!(v.first_seq, 90);
        assert_eq!(v.lines[0].text, "n 90");
        assert_eq!(v.counts.info, 10);
        let l = Log::with_limits(ScrubContext::default(), 1000, 2000);
        for _ in 0..100 {
            l.record(Entry::info().text("x".repeat(300)));
        }
        assert!(l.bytes() <= 2000);
        assert!(l.len() < 10);
    }

    #[test]
    fn clear_forgets_names_and_starts_numbering_again() {
        let l = log();
        l.record(Entry::info().file("a.mp3"));
        l.record(Entry::info().file("b.mp3"));
        assert_eq!(l.view(0, false).lines[1].text, "<file-2>.mp3");
        l.clear();
        assert!(l.is_empty());
        l.record(Entry::info().file("b.mp3"));
        let v = l.view(0, false);
        assert_eq!(v.lines[0].text, "<file-1>.mp3");
        assert_eq!(v.generation, 1);
        assert_eq!(v.first_seq, 2);
    }

    #[test]
    fn preview_text_is_exactly_what_was_shown() {
        let l = log();
        l.record(Entry::info().t("one"));
        let p = l.preview(ExportOptions::default());
        l.record(Entry::info().t("two"));
        assert_eq!(
            l.preview_text(p.id).as_deref(),
            Some(p.export.text.as_str())
        );
        assert!(!p.export.text.contains("two"));
        let p2 = l.preview(ExportOptions::default());
        assert!(l.preview_text(p.id).is_none());
        assert!(p2.export.text.contains("two"));
    }

    #[test]
    fn export_filters_severities_and_indents_fixes() {
        let l = log();
        l.record(Entry::info().t("fine").at(0));
        l.record(
            Entry::error()
                .code("QFO-E104")
                .t("Destination full")
                .fix("Free up space.")
                .at(1000),
        );
        let e = l.export(ExportOptions {
            include_names: false,
            severities: [false, false, false, true],
        });
        assert!(!e.text.contains("fine"));
        assert!(e.text.contains(
            "00:00:01 ERROR QFO-E104 Destination full\n               Fix: Free up space.\n"
        ));
        assert!(e.text.starts_with("QFO log · v"));
    }
}
