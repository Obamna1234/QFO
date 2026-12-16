//! Watching for drives being plugged in or removed.
//!
//! A background thread lists the volumes every couple of seconds and calls
//! back when the set of volumes changes (a drive appears, disappears or is
//! renamed), or when a drive's free space moved by more than 1% of its size
//! since the last call (finding R10: the shown free space went stale), not
//! for every small change.

use crate::phone::{PhoneBackend, PhoneInfo};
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

/// Whether a new phone list is worth reporting: phones came or went,
/// changed state or storages, or free space moved by more than 1%.
pub fn phones_worth_reporting(last: &[PhoneInfo], now: &[PhoneInfo]) -> bool {
    let shape = |l: &[PhoneInfo]| {
        let mut v: Vec<_> = l
            .iter()
            .map(|p| {
                let st: Vec<_> = p
                    .storages
                    .iter()
                    .map(|s| (s.key.clone(), s.description.clone(), s.total_bytes))
                    .collect();
                (p.key.clone(), p.name.clone(), p.state, st)
            })
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    };
    if shape(last) != shape(now) {
        return true;
    }
    now.iter()
        .flat_map(|p| p.storages.iter().map(move |s| (p, s)))
        .any(|(p, s)| {
            last.iter()
                .find(|l| l.key == p.key)
                .and_then(|l| l.storages.iter().find(|o| o.key == s.key))
                .is_some_and(|o| {
                    let moved = o.free_bytes.abs_diff(s.free_bytes);
                    moved > 0 && moved.saturating_mul(100) > s.total_bytes.max(1)
                })
        })
}

/// Watches the phones a backend sees, every `interval` (polling the
/// device list: no hot-plug socket). `on_change` is called once at the
/// start and then whenever [`phones_worth_reporting`] says so.
pub fn watch_phones(
    interval: Duration,
    backend: Arc<dyn PhoneBackend>,
    mut on_change: impl FnMut(Vec<PhoneInfo>) + Send + 'static,
) -> VolumeWatch {
    let stop = Arc::new((AtomicBool::new(false), Mutex::new(()), Condvar::new()));
    let s = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("qfo-phone-watch".into())
        .spawn(move || {
            let mut last: Option<Vec<PhoneInfo>> = None;
            let (flag, lock, cv) = &*s;
            while !flag.load(Ordering::SeqCst) {
                let now = backend.devices();
                if last
                    .as_ref()
                    .is_none_or(|l| phones_worth_reporting(l, &now))
                {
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

    #[test]
    fn phones_plugged_in_locked_and_unplugged_are_reported() {
        use crate::phone::mock::MockPhone;
        use crate::phone::PhoneState;
        let phone = MockPhone::new();
        let backend: Arc<dyn PhoneBackend> = Arc::new(phone.clone());
        let (tx, rx) = mpsc::channel();
        let w = watch_phones(Duration::from_millis(5), backend, move |v| {
            let _ = tx.send(v);
        });
        let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(next().is_empty());
        let key = phone.add_galaxy();
        let v = next();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].state, PhoneState::Ready);
        phone.set_state(&key, PhoneState::Locked);
        assert_eq!(next()[0].state, PhoneState::Locked);
        phone.unplug(&key);
        assert!(next().is_empty());
        w.stop();
    }
}
