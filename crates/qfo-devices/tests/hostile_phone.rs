//! A hostile phone: listings and file contents chosen by an attacker
//! (huge files, endless trees, folders that contain themselves, a million
//! entries), against QFO's real phone scan. Each test bounds the work and
//! memory such a phone can make QFO spend.

use qfo_core::events::{NullSink, ScanIssueKind};
use qfo_core::phonepath::PhonePath;
use qfo_core::scan::{ScanOptions, MAX_SCAN_ISSUES};
use qfo_devices::phone::fs::{
    scan_phone, scan_phone_with, PhoneFs, LISTING_CACHE_BYTES, PHONE_MAX_ENTRIES, PHONE_SCAN_BYTES,
    TAG_READ_BUDGET,
};
use qfo_devices::phone::{
    ObjectInfo, PhoneBackend, PhoneCaps, PhoneInfo, PhoneState, StorageInfo, Upload,
};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

const MP3: &[u8] = include_bytes!("../../qfo-core/tests/fixtures/tiny.mp3");
const ST: &str = "00010001";

fn key() -> String {
    qfo_core::phonepath::device_key("evil", "evil", "SERIAL")
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// One file of this size: a valid MP3 start, then zeros forever.
    Huge(u64),
    /// Every folder holds two folders with long names (new ids each time)
    /// and one MP3: a tree without end.
    Tree,
    /// A folder that lists itself, and one MP3.
    SelfLoop,
    /// This many entries QFO cannot use (names with a separator).
    BadNames(usize),
    /// Files with audio names and sizes that do not start like audio.
    NotAudio,
}

struct Evil {
    mode: Mode,
    reads: AtomicU64,
    read_bytes: AtomicU64,
    lists: AtomicU64,
    /// Set on the first read (to test stopping).
    cancel_on_read: Option<Arc<AtomicBool>>,
}

impl Evil {
    fn new(mode: Mode) -> Evil {
        Evil {
            mode,
            reads: AtomicU64::new(0),
            read_bytes: AtomicU64::new(0),
            lists: AtomicU64::new(0),
            cancel_on_read: None,
        }
    }
}

fn obj(id: &str, name: impl Into<String>, folder: bool, size: u64) -> ObjectInfo {
    ObjectInfo {
        id: id.into(),
        name: name.into(),
        is_folder: folder,
        size,
        modified: Some(SystemTime::UNIX_EPOCH),
    }
}

impl PhoneBackend for Evil {
    fn devices(&self) -> Vec<PhoneInfo> {
        vec![PhoneInfo {
            key: key(),
            name: "Evil".into(),
            manufacturer: "evil".into(),
            model: "evil".into(),
            state: PhoneState::Ready,
            storages: vec![self.storage(&key(), ST).unwrap()],
        }]
    }
    fn caps(&self, _: &str) -> io::Result<PhoneCaps> {
        Ok(PhoneCaps {
            mtime_on_create: true,
            can_set_mtime: true,
            arrival_order: true,
            max_file_size: Some(u64::from(u32::MAX) - 1),
            can_rename: false,
        })
    }
    fn storage(&self, _: &str, _: &str) -> io::Result<StorageInfo> {
        Ok(StorageInfo {
            key: ST.into(),
            description: "x".into(),
            free_bytes: u64::MAX,
            total_bytes: u64::MAX,
            read_only: false,
            removable: false,
        })
    }
    fn list(&self, _: &str, _: &str, _: Option<&str>) -> io::Result<Vec<ObjectInfo>> {
        let n = self.lists.fetch_add(1, Ordering::Relaxed);
        let long = "\u{4E00}".repeat(600);
        let mp3 = MP3.len() as u64;
        Ok(match self.mode {
            Mode::Huge(size) => vec![obj("big", "big.mp3", false, size)],
            Mode::Tree => vec![
                obj(&format!("{n}a"), format!("{long}0"), true, 0),
                obj(&format!("{n}b"), format!("{long}1"), true, 0),
                obj(&format!("{n}m"), "a.mp3", false, mp3),
            ],
            Mode::SelfLoop => vec![
                obj("loop", "loop", true, 0),
                obj(&format!("{n}m"), "a.mp3", false, mp3),
            ],
            Mode::NotAudio => ["a.mp3", "b.flac", "c.m4a", "d.wav", "e.exe"]
                .map(|n| obj(n, n, false, mp3))
                .into(),
            Mode::BadNames(count) => (0..count)
                .map(|i| obj(&format!("b{i}"), format!("{long}/{i}.mp3"), false, mp3))
                .collect(),
        })
    }
    fn info(&self, _: &str, id: &str) -> io::Result<ObjectInfo> {
        Ok(match self.mode {
            Mode::Huge(size) => obj(id, "big.mp3", false, size),
            _ => obj(id, "a.mp3", false, MP3.len() as u64),
        })
    }
    fn create_folder(&self, _: &str, _: &str, _: Option<&str>, _: &str) -> io::Result<String> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn upload(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &str,
        _: u64,
        _: Option<SystemTime>,
    ) -> io::Result<Box<dyn Upload>> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn read_at(&self, _: &str, _: &str, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.read_bytes
            .fetch_add(buf.len() as u64, Ordering::Relaxed);
        if let Some(c) = &self.cancel_on_read {
            c.store(true, Ordering::Relaxed);
        }
        let size = match self.mode {
            Mode::Huge(size) => size,
            _ => MP3.len() as u64,
        };
        let n = (buf.len() as u64).min(size.saturating_sub(offset)) as usize;
        if self.mode == Mode::NotAudio {
            buf[..n].fill(0);
            if offset == 0 && n >= 2 {
                buf[..2].copy_from_slice(b"MZ");
            }
            return Ok(n);
        }
        for (i, b) in buf[..n].iter_mut().enumerate() {
            *b = usize::try_from(offset)
                .ok()
                .and_then(|o| MP3.get(o + i))
                .copied()
                .unwrap_or(0);
        }
        Ok(n)
    }
    fn delete(&self, _: &str, _: &str) -> io::Result<()> {
        Ok(())
    }
    fn set_modified(&self, _: &str, _: &str, _: SystemTime) -> io::Result<()> {
        Ok(())
    }
    fn rename(&self, _: &str, _: &str, _: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

fn root() -> PathBuf {
    PhonePath::storage_root(&key(), ST).unwrap().to_path()
}

/// SM1: a tag reader searching backwards through a file of zeros used to
/// fetch a fresh megabyte for every kilobyte it stepped back (16.6 GB
/// for a 16 MB file, forever for a 1 TB one). Reading is now cached and
/// capped per file; the file is still added, named from its file name.
#[test]
fn a_hostile_file_cannot_make_tag_reading_endless() {
    for size in [16 * 1024 * 1024, 1u64 << 40] {
        let b = Arc::new(Evil::new(Mode::Huge(size)));
        let fs = PhoneFs::new(Arc::clone(&b) as Arc<dyn PhoneBackend>);
        let t = Instant::now();
        let r = scan_phone(&fs, &[root()], &ScanOptions::default(), &NullSink);
        let asked = b.read_bytes.load(Ordering::Relaxed);
        assert!(
            asked <= TAG_READ_BUDGET + 1024 * 1024,
            "size {size}: {asked} bytes asked for in {} reads",
            b.reads.load(Ordering::Relaxed)
        );
        assert!(t.elapsed().as_secs() < 20);
        assert_eq!(r.files.len(), 1, "{:?}", r.issues);
        assert_eq!(r.files[0].tags.title.as_deref(), Some("big"));
    }
}

/// SM1: adding from a phone can be stopped, even in the middle of a file.
#[test]
fn a_phone_scan_can_be_stopped() {
    let cancel = Arc::new(AtomicBool::new(false));
    let b = Arc::new(Evil {
        cancel_on_read: Some(Arc::clone(&cancel)),
        ..Evil::new(Mode::Huge(1 << 40))
    });
    let fs = PhoneFs::new(Arc::clone(&b) as Arc<dyn PhoneBackend>);
    let r = scan_phone_with(
        &fs,
        &[root()],
        &ScanOptions::default(),
        &NullSink,
        Arc::clone(&cancel),
        &|_| {},
    );
    assert!(b.reads.load(Ordering::Relaxed) <= 1);
    assert!(r.files.len() <= 1);
}

/// SL1: a phone that lists folders without end, with names of 1,800
/// bytes, used to make QFO keep every full path (1.46 GB for 20,000
/// entries). The scan now keeps at most PHONE_SCAN_BYTES of paths and the
/// listing cache at most LISTING_CACHE_BYTES, keyed by object id.
#[test]
fn an_endless_tree_of_long_names_is_bounded() {
    let b = Arc::new(Evil::new(Mode::Tree));
    let fs = PhoneFs::new(Arc::clone(&b) as Arc<dyn PhoneBackend>);
    let opts = ScanOptions {
        read_tags: false,
        ..ScanOptions::default()
    };
    let t = Instant::now();
    let r = scan_phone(&fs, &[root()], &opts, &NullSink);
    let kept: usize = r
        .files
        .iter()
        .map(|f| f.path.as_os_str().len())
        .chain(r.issues.iter().map(|i| i.path.as_os_str().len()))
        .sum();
    assert!(kept <= PHONE_SCAN_BYTES, "{kept} bytes of paths kept");
    assert!(
        r.issues
            .iter()
            .any(|i| i.kind == ScanIssueKind::TooManyFiles),
        "the scan says it stopped"
    );
    assert!(!r.files.is_empty());
    assert!(fs.cached_bytes() <= LISTING_CACHE_BYTES);
    assert!(
        b.lists.load(Ordering::Relaxed) < PHONE_MAX_ENTRIES as u64,
        "{} listings",
        b.lists.load(Ordering::Relaxed)
    );
    assert!(t.elapsed().as_secs() < 60);
}

/// SL1: the entries of a phone scan are capped lower than a drive's.
#[test]
fn a_phone_scan_looks_at_fewer_entries_than_a_drive_scan() {
    assert!(PHONE_MAX_ENTRIES < ScanOptions::default().max_entries);
}

/// SL1: a folder listing itself is entered once.
#[test]
fn a_folder_inside_itself_is_entered_once() {
    let b = Arc::new(Evil::new(Mode::SelfLoop));
    let fs = PhoneFs::new(Arc::clone(&b) as Arc<dyn PhoneBackend>);
    let r = scan_phone(&fs, &[root()], &ScanOptions::default(), &NullSink);
    // The top folder's file and the loop folder's (listed once).
    assert_eq!(r.files.len(), 2, "{:?}", r.issues);
    assert_eq!(b.lists.load(Ordering::Relaxed), 2);
    assert!(r.issues.iter().any(|i| i.kind == ScanIssueKind::LinkLoop));
}

/// SS2: a phone listing 50,000 entries QFO cannot use (with long names)
/// makes it keep only the first MAX_SCAN_ISSUES issues; the rest are
/// counted.
#[test]
fn a_phone_full_of_bad_names_keeps_few_issues() {
    let b = Arc::new(Evil::new(Mode::BadNames(50_000)));
    let fs = PhoneFs::new(Arc::clone(&b) as Arc<dyn PhoneBackend>);
    let r = scan_phone(&fs, &[root()], &ScanOptions::default(), &NullSink);
    assert!(r.files.is_empty());
    assert_eq!(r.issues.len(), MAX_SCAN_ISSUES);
    assert_eq!(r.issue_count(), 50_000);
}

/// Files on a phone are judged by their contents too, not by their names.
#[test]
fn other_files_named_as_audio_on_a_phone_are_refused() {
    let b = Arc::new(Evil::new(Mode::NotAudio));
    let fs = PhoneFs::new(Arc::clone(&b) as Arc<dyn PhoneBackend>);
    let r = scan_phone(&fs, &[root()], &ScanOptions::default(), &NullSink);
    assert!(r.files.is_empty(), "{:?}", r.files);
    assert_eq!(r.issue_count(), 4);
    assert!(r.issues.iter().all(|i| i.kind == ScanIssueKind::NotAudio));
}
