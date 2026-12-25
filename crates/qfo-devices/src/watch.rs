//! Watching for drives being plugged in or removed.
//!
//! A background thread lists the volumes every couple of seconds and calls
//! back when the set of volumes changes (a drive appears, disappears or is
//! renamed), or when a drive's free space moved by more than 1% of its size
//! since the last call (finding R10: the shown free space went stale), not
//! for every small change.

use crate::volumes::{list_volumes, Volume};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// What identifies "the same set of volumes".
fn signature(v: &[Volume]) -> Vec<(String, String, String)> {
    let mut s: Vec<_> = v
        .iter()
        .map(|v| (v.id.clone(), v.name.clone(), v.fs.clone()))
        .collect();
    s.sort();
    s
}

/// Whether `now` differs enough from `last` (what was last reported) to be
/// reported: another set of volumes, or free space moved by more than 1% of
/// a drive's size.
pub fn worth_reporting(last: &[Volume], now: &[Volume]) -> bool {
    if signature(last) != signature(now) {
        return true;
    }
    now.iter().any(|v| {
        last.iter().find(|l| l.id == v.id).is_some_and(|l| {
            let moved = l.free_bytes.abs_diff(v.free_bytes);
            moved > 0 && moved.saturating_mul(100) > v.total_bytes.max(l.total_bytes)
        })
    })
}

/// A running watcher; stops (and joins its thread) when dropped.
pub struct VolumeWatch {
    stop: Arc<(AtomicBool, Mutex<()>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl VolumeWatch {
    /// Stops the watcher and waits for its thread.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let (flag, lock, cv) = &*self.stop;
        flag.store(true, Ordering::SeqCst);
        let _g = lock.lock();
        cv.notify_all();
        drop(_g);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for VolumeWatch {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Watches the real volumes every `interval`. `on_change` is called once at
/// the start and then whenever [`worth_reporting`] says so.
pub fn watch_volumes(
    interval: Duration,
    on_change: impl FnMut(Vec<Volume>) + Send + 'static,
) -> VolumeWatch {
    watch_with(interval, list_volumes, on_change)
}

/// [`watch_volumes`] with any lister (tests use a fake one).
pub fn watch_with(
    interval: Duration,
    lister: impl Fn() -> Vec<Volume> + Send + 'static,
    mut on_change: impl FnMut(Vec<Volume>) + Send + 'static,
) -> VolumeWatch {
    let stop = Arc::new((AtomicBool::new(false), Mutex::new(()), Condvar::new()));
    let s = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("qfo-volume-watch".into())
        .spawn(move || {
            let mut last: Option<Vec<Volume>> = None;
            let (flag, lock, cv) = &*s;
            while !flag.load(Ordering::SeqCst) {
                let now = lister();
                if last.as_ref().is_none_or(|l| worth_reporting(l, &now)) {
                    last = Some(now.clone());
                    on_change(now);
                }
                let Ok(g) = lock.lock() else { break };
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                let _ = cv.wait_timeout(g, interval);
            }
        })
        .ok();
    VolumeWatch { stop, thread }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volumes::VolumeKind;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    fn vol(id: &str, free: u64) -> Volume {
        Volume {
            id: id.into(),
            name: id.into(),
            mount: PathBuf::from(format!("/media/{id}")),
            fs: "exfat".into(),
            total_bytes: 1000,
            free_bytes: free,
            kind: VolumeKind::Removable,
        }
    }

    #[test]
    fn reports_only_when_the_set_changes() {
        let tick = Arc::new(AtomicUsize::new(0));
        let t = Arc::clone(&tick);
        // Ticks 0-2: one drive (free space changing a little); 3+: a
        // second drive.
        let lister = move || {
            let n = t.fetch_add(1, Ordering::SeqCst);
            if n < 3 {
                vec![vol("a", 500 - n as u64)]
            } else {
                vec![vol("a", 499), vol("b", 10)]
            }
        };
        let (tx, rx) = mpsc::channel();
        let w = watch_with(Duration::from_millis(5), lister, move |v| {
            let _ = tx.send(v.len());
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
        while tick.load(Ordering::SeqCst) < 8 {
            std::thread::sleep(Duration::from_millis(2));
        }
        w.stop();
        // Small free-space changes and repeated identical lists sent
        // nothing more.
        assert!(rx.try_recv().is_err());
    }

    /// R10: free space shown for a drive follows real changes (a transfer
    /// filling it), without a call for every few bytes.
    #[test]
    fn reports_free_space_that_moved_by_more_than_one_percent() {
        let a = |free| vec![vol("a", free)];
        assert!(!worth_reporting(&a(500), &a(500)));
        assert!(!worth_reporting(&a(500), &a(490))); // exactly 1%
        assert!(worth_reporting(&a(500), &a(489)));
        assert!(worth_reporting(&a(500), &a(511)));
        // Drift adds up against what was last reported.
        let tick = Arc::new(AtomicUsize::new(0));
        let t = Arc::clone(&tick);
        let lister = move || a(500 - 4 * t.fetch_add(1, Ordering::SeqCst).min(6) as u64);
        let (tx, rx) = mpsc::channel();
        let w = watch_with(Duration::from_millis(5), lister, move |v| {
            let _ = tx.send(v[0].free_bytes);
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 500);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 488);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 476);
        while tick.load(Ordering::SeqCst) < 12 {
            std::thread::sleep(Duration::from_millis(2));
        }
        w.stop();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn stops_promptly_even_with_a_long_interval() {
        let w = watch_with(Duration::from_secs(3600), Vec::new, |_| {});
        let start = std::time::Instant::now();
        drop(w);
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
