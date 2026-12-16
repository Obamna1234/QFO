//! The in-memory activity log: a ring buffer capped by entries and bytes.
//! Nothing here writes to disk or sends anything anywhere; the log is gone
//! when QFO closes, unless the user saves a scrubbed copy.

use crate::entry::{Entry, Severity};
use crate::scrub::{ScrubContext, ScrubState, Scrubbed, Scrubber};
use crate::time;
use serde::Serialize;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

/// The most entries kept.
pub const MAX_ENTRIES: usize = 5_000;
/// The most memory the entries may hold (bytes, roughly).
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
/// The largest text copied or saved (bytes). Older lines are left out.
pub const MAX_EXPORT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
struct Stored {
    seq: u64,
    time_ms: i64,
    entry: Arc<Entry>,
    weight: usize,
    /// The scrubber state (by its generation) that learnt the entry's
    /// names, if any.
    learnt: Option<u64>,
}

/// The entries. Held only briefly: never while scrubbing (finding P-L3),
/// so recording, and a crash entry from the panic hook, never wait for a
/// view or a copy.
#[derive(Debug, Default)]
struct Inner {
    entries: VecDeque<Stored>,
    bytes: usize,
    next_seq: u64,
    generation: u64,
    counts: [usize; 4],
    /// The last preview: what Copy puts on the clipboard.
    preview: Option<Shown>,
    previews: u64,
    /// When Copy last took a preview's text.
    last_copy: Option<Instant>,
}

/// A preview the user was shown: its id, whether it has full file names,
/// and its text.
#[derive(Debug)]
struct Shown {
    id: u64,
    include_names: bool,
    text: String,
}

/// The shortest time between two copies (finding P-L4: a compromised
/// webview could otherwise ask for previews and copy them in a loop,
/// writing the clipboard without a press).
pub const MIN_COPY_INTERVAL: Duration = Duration::from_secs(1);

/// Why Copy was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyRefused {
    /// Not the latest preview, or already copied once.
    Stale,
    /// The preview was made with "Include full file names" set the other
    /// way (finding R6).
    NamesChanged,
    /// Less than [`MIN_COPY_INTERVAL`] since the last copy.
    TooSoon,
}

/// What the scrubber has learnt, with a generation that changes when the
/// log is cleared.
#[derive(Debug, Default)]
struct Scrub {
    state: ScrubState,
    generation: u64,
}

/// What an entry shows when scrubbing it failed (a bug in the scrubber):
/// nothing of it.
const UNSCRUBBED: &str = "(this entry could not be shown: QFO hit an internal error)";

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

/// The entries' counters, read with the entries.
struct Snapshot {
    generation: u64,
    first_seq: u64,
    next_seq: u64,
    counts: [usize; 4],
    entries: usize,
    bytes: usize,
}

/// The activity log.
pub struct Log {
    inner: Mutex<Inner>,
    scrub: Mutex<Scrub>,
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
            inner: Mutex::new(Inner::default()),
            scrub: Mutex::new(Scrub {
                state: ScrubState::new(&ctx),
                generation: 0,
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

    fn lock_scrub(&self) -> MutexGuard<'_, Scrub> {
        self.scrub.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Learns an entry's names (so numbering follows the order of events,
    /// and names are hidden in every entry, earlier ones too). Never waits
    /// for a view or a copy: if one is scrubbing, the entry is learnt
    /// before the next one scrubs. Scrubber bugs are contained.
    fn learn(&self, scrub: &mut Scrub, e: &Entry) {
        let st = &mut scrub.state;
        let ctx = &self.ctx;
        let ok = catch_unwind(AssertUnwindSafe(|| {
            Scrubber {
                ctx,
                st,
                include_names: false,
            }
            .learn(e)
        }));
        if ok.is_err() {
            // The state may be half-updated: start afresh.
            *st = ScrubState::new(ctx);
        }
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
        let learnt = match self.scrub.try_lock() {
            Ok(mut s) => {
                self.learn(&mut s, &e);
                Some(s.generation)
            }
            Err(TryLockError::Poisoned(p)) => {
                let mut s = p.into_inner();
                self.learn(&mut s, &e);
                Some(s.generation)
            }
            Err(TryLockError::WouldBlock) => None,
        };
        let mut inner = self.lock();
        self.push(&mut inner, e, learnt);
    }

    /// Records from a panic hook: stores the entry as it is (it is
    /// scrubbed when shown, outside the hook), and gives up instead of
    /// waiting if the entries are held (perhaps by the panicking thread
    /// itself, which only holds them briefly).
    pub fn try_record(&self, e: Entry) -> bool {
        for _ in 0..50 {
            match self.inner.try_lock() {
                Ok(mut inner) => {
                    self.push(&mut inner, e, None);
                    return true;
                }
                Err(TryLockError::Poisoned(p)) => {
                    let mut inner = p.into_inner();
                    self.push(&mut inner, e, None);
                    return true;
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        false
    }

    fn push(&self, inner: &mut Inner, mut e: Entry, learnt: Option<u64>) {
        let time_ms = *e.time_ms.get_or_insert_with(time::now_ms);
        let weight = e.weight();
        if weight > self.max_bytes {
            return;
        }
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
            entry: Arc::new(e),
            weight,
            learnt,
        });
        self.changes.fetch_add(1, Ordering::SeqCst);
    }

    /// Empties the log and forgets every name it learnt.
    pub fn clear(&self) {
        let mut inner = self.lock();
        let generation = inner.generation + 1;
        let next_seq = inner.next_seq;
        let previews = inner.previews;
        let last_copy = inner.last_copy;
        *inner = Inner {
            generation,
            next_seq,
            previews,
            last_copy,
            ..Inner::default()
        };
        drop(inner);
        let mut scrub = self.lock_scrub();
        scrub.state = ScrubState::new(&self.ctx);
        scrub.generation += 1;
        drop(scrub);
        self.changes.fetch_add(1, Ordering::SeqCst);
    }

    /// The entries (from `since` on), copied out so they are scrubbed
    /// without holding them.
    fn snapshot(&self, since: u64) -> (Vec<Stored>, Snapshot) {
        let inner = self.lock();
        let entries = inner
            .entries
            .iter()
            .filter(|s| s.seq >= since)
            .cloned()
            .collect();
        let snap = Snapshot {
            generation: inner.generation,
            first_seq: inner.entries.front().map_or(inner.next_seq, |s| s.seq),
            next_seq: inner.next_seq,
            counts: inner.counts,
            entries: inner.entries.len(),
            bytes: inner.bytes,
        };
        (entries, snap)
    }

    /// Scrubs `entries` with names kept or not: first learns any entry
    /// not learnt yet (crash entries, entries recorded while another view
    /// was scrubbing, entries from before a clear). A scrubber bug hides
    /// the entry instead of crashing.
    fn scrub_all(&self, entries: &[Stored], include_names: bool) -> (Vec<Scrubbed>, bool) {
        let mut scrub = self.lock_scrub();
        let generation = scrub.generation;
        for s in entries {
            if s.learnt != Some(generation) {
                self.learn(&mut scrub, &s.entry);
            }
        }
        let mut sc = Scrubber {
            ctx: &self.ctx,
            st: &mut scrub.state,
            include_names,
        };
        let out = entries
            .iter()
            .map(|s| {
                catch_unwind(AssertUnwindSafe(|| sc.entry(&s.entry))).unwrap_or_else(|_| Scrubbed {
                    text: UNSCRUBBED.to_string(),
                    fix: None,
                    hidden: 0,
                })
            })
            .collect();
        (out, scrub.state.is_full())
    }

    /// Roughly how much memory the names the scrubber remembers take
    /// (capped at [`crate::scrub::MAX_LEARNT_BYTES`]).
    pub fn learnt_bytes(&self) -> usize {
        self.lock_scrub().state.bytes()
    }

    /// Scrubbed entries from `since` on.
    pub fn view(&self, since: u64, include_names: bool) -> LogView {
        let (entries, snap) = self.snapshot(since);
        let (scrubbed, _) = self.scrub_all(&entries, include_names);
        let lines = entries
            .iter()
            .zip(scrubbed)
            .map(|(s, r)| LogLine {
                seq: s.seq,
                time: time::clock(s.time_ms, self.offset),
                severity: s.entry.severity,
                code: s.entry.code,
                text: r.text,
                fix: r.fix,
            })
            .collect();
        let c = snap.counts;
        LogView {
            generation: snap.generation,
            first_seq: snap.first_seq,
            next_seq: snap.next_seq,
            lines,
            counts: Counts {
                debug: c[0],
                info: c[1],
                warning: c[2],
                error: c[3],
            },
            entries: snap.entries,
            bytes: snap.bytes,
            max_entries: self.max_entries,
            max_bytes: self.max_bytes,
            debug: self.debug(),
        }
    }

    /// The scrubbed text to copy or save.
    pub fn export(&self, opts: ExportOptions) -> Export {
        let (mut entries, _) = self.snapshot(0);
        entries.retain(|s| opts.severities[s.entry.severity.index()]);
        let (scrubbed, full) = self.scrub_all(&entries, opts.include_names);
        let indent = " ".repeat(15);
        let mut hidden = 0;
        let mut blocks: Vec<String> = Vec::new();
        for (s, r) in entries.iter().zip(scrubbed) {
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
            match (opts.include_names, full) {
                (true, false) => "Scrubbed: user names, home folders, tags, devices, serials hidden (file names included)",
                (true, true) => "Scrubbed: names, paths, tags, devices, serials hidden (file names too: too many names to keep track of; clear the log)",
                (false, _) => "Scrubbed: names, paths, tags, devices, serials hidden",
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
        inner.preview = Some(Shown {
            id,
            include_names: opts.include_names,
            text: export.text.clone(),
        });
        Preview {
            id,
            export,
            severities: Severity::ALL
                .into_iter()
                .filter(|s| opts.severities[s.index()])
                .collect(),
        }
    }

    /// Exactly the text of preview `id`, for Copy: only the latest
    /// preview, only once, only if it was made with `include_names` (what
    /// the switch shows now), and at most once per [`MIN_COPY_INTERVAL`].
    pub fn preview_text(&self, id: u64, include_names: bool) -> Result<String, CopyRefused> {
        let mut inner = self.lock();
        match &inner.preview {
            Some(p) if p.id == id => {
                if p.include_names != include_names {
                    inner.preview = None;
                    return Err(CopyRefused::NamesChanged);
                }
            }
            _ => return Err(CopyRefused::Stale),
        }
        if inner
            .last_copy
            .is_some_and(|t| t.elapsed() < MIN_COPY_INTERVAL)
        {
            return Err(CopyRefused::TooSoon);
        }
        inner.last_copy = Some(Instant::now());
        let shown = inner.preview.take().ok_or(CopyRefused::Stale)?;
        Ok(shown.text)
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
        let p2 = l.preview(ExportOptions::default());
        assert_eq!(l.preview_text(p.id, false), Err(CopyRefused::Stale));
        assert!(!p.export.text.contains("two"));
        assert!(p2.export.text.contains("two"));
        assert_eq!(l.preview_text(p2.id, false), Ok(p2.export.text));
    }

    #[test]
    fn a_preview_is_copied_once_as_shown_and_not_too_often() {
        let l = log();
        l.record(Entry::info().file("Secret.mp3"));
        // R6: a preview without names, while the switch now says "with".
        let p = l.preview(ExportOptions::default());
        assert_eq!(l.preview_text(p.id, true), Err(CopyRefused::NamesChanged));
        assert_eq!(l.preview_text(p.id, false), Err(CopyRefused::Stale));
        // P-L4: once per preview...
        let names = ExportOptions {
            include_names: true,
            ..ExportOptions::default()
        };
        let p = l.preview(names);
        assert!(l.preview_text(p.id, true).unwrap().contains("Secret.mp3"));
        assert_eq!(l.preview_text(p.id, true), Err(CopyRefused::Stale));
        // ...and not again within a second, even with a new preview.
        let p = l.preview(names);
        assert_eq!(l.preview_text(p.id, true), Err(CopyRefused::TooSoon));
        l.lock().last_copy = Instant::now().checked_sub(MIN_COPY_INTERVAL);
        assert!(l.preview_text(p.id, true).is_ok());
    }

    #[test]
    fn a_scrubber_bug_hides_the_entry_and_the_log_goes_on() {
        // R11: a panic while scrubbing is contained (the entry shows
        // nothing of itself), and the log is not left locked.
        let l = log();
        l.record(Entry::info().t("before ").file("a.mp3"));
        l.record(
            Entry::error()
                .t(crate::scrub::TEST_PANIC)
                .file("Secret.mp3"),
        );
        l.record(Entry::info().t("after"));
        // (The test harness's own panic hook prints "scrubber test panic".)
        let v = l.view(0, false);
        let e = l.export(ExportOptions::default());
        let texts: Vec<&str> = v.lines.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(texts, ["before <file-1>.mp3", UNSCRUBBED, "after"]);
        assert!(!e.text.contains("Secret"));
        l.record(Entry::info().t("still recording"));
        assert_eq!(l.len(), 4);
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
