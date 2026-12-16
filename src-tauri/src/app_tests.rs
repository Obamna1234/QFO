//! Tests for the command layer: user-granted paths are enforced, the
//! interface only uses ids, and a whole transfer runs through the app.

use crate::app::*;
use crate::dto::*;
use qfo_core::plan::OrderMethod;
use qfo_core::transfer::ConflictPolicy;
use qfo_devices::{Volume, VolumeKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

const MP3: &[u8] = include_bytes!("../../crates/qfo-core/tests/fixtures/tiny.mp3");

type Events = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

fn app(dir: &Path) -> (Arc<App>, Events) {
    let events: Events = Arc::default();
    let e = Arc::clone(&events);
    let emit: Emit = Arc::new(move |name, v| e.lock().unwrap().push((name.to_string(), v)));
    let journal = dir.join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    (Arc::new(App::new(journal, emit)), events)
}

/// The temporary folder as the system's mount table and volume list name
/// it: resolved, since QFO keeps canonical paths for queue entries. On
/// macOS the temp folder is under `/var`, a link to `/private/var`; on
/// Windows `TEMP` may hold an 8.3 short name (`C:\Users\RUNNER~1`) and
/// canonicalising adds `\\?\`, which drive roots and mount points never
/// have, so it is left off here (the app copes with both forms).
fn real(dir: &Path) -> PathBuf {
    let c = std::fs::canonicalize(dir).unwrap();
    qfo_devices::comparable_path(&c).into_owned()
}

fn music(dir: &Path, sub: &str, names: &[&str]) -> PathBuf {
    let d = dir.join(sub);
    std::fs::create_dir_all(&d).unwrap();
    for n in names {
        std::fs::write(d.join(format!("{n}.mp3")), MP3).unwrap();
    }
    d
}

fn request() -> TransferRequest {
    TransferRequest {
        method: OrderMethod::Both,
        playlist: true,
        verify: true,
        conflict: ConflictPolicy::KeepBoth,
        replace_earlier: false,
    }
}

#[test]
fn paths_the_user_did_not_choose_are_refused() {
    let t = tempfile::tempdir().unwrap();
    let (app, _) = app(t.path());
    let chosen = music(t.path(), "chosen", &["a", "b"]);
    let other = music(t.path(), "other", &["c"]);

    // Nothing granted: the interface cannot add a path by itself.
    let e = app.add_paths(std::slice::from_ref(&chosen)).unwrap_err();
    assert_eq!(e.code, "QFO-E107");
    assert!(app.queue_state().order.is_empty());

    // A folder chosen in a dialog (or dropped) can be added...
    app.grant(std::slice::from_ref(&chosen));
    let r = app.add_paths(std::slice::from_ref(&chosen)).unwrap();
    assert_eq!(r.added, 2);
    // ...but not its sibling, its parent, or a way out of it with "..".
    for p in [
        other.clone(),
        t.path().to_path_buf(),
        chosen.join("../other"),
        PathBuf::from("relative/a.mp3"),
    ] {
        assert_eq!(
            app.add_paths(std::slice::from_ref(&p)).unwrap_err().code,
            "QFO-E107",
            "{}",
            p.display()
        );
    }
    // A mix of granted and not granted adds nothing.
    assert!(app.add_paths(&[chosen.clone(), other.clone()]).is_err());
    assert_eq!(app.queue_state().order.len(), 2);

    // The destination must be chosen too.
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    assert_eq!(app.set_destination(&dest).unwrap_err().code, "QFO-E107");
    assert_eq!(app.plan(&request()).unwrap_err().code, "QFO-E116");
    app.grant(std::slice::from_ref(&dest));
    app.set_destination(&dest).unwrap();
    assert!(app.plan(&request()).is_ok());

    // Saving and opening queue files also needs a chosen path.
    let qf = t.path().join("q.qfo.json");
    assert_eq!(app.save_queue(&qf).unwrap_err().code, "QFO-E107");
    assert_eq!(app.load_queue(&qf).unwrap_err().code, "QFO-E107");
}

#[test]
fn an_opened_queue_grants_exactly_the_files_it_lists() {
    let t = tempfile::tempdir().unwrap();
    let src = music(t.path(), "src", &["a", "b"]);
    let qf = t.path().join("saved.qfo.json");
    {
        let (app, _) = app(t.path());
        app.grant(&[src.join("a.mp3"), qf.clone()]);
        app.add_paths(&[src.join("a.mp3")]).unwrap();
        let s = app.save_queue(&qf).unwrap();
        assert_eq!(s.name, "saved.qfo");
    }
    let (app, _) = app(t.path());
    app.grant(std::slice::from_ref(&qf));
    let s = app.load_queue(&qf).unwrap();
    assert_eq!(s.order.len(), 1);
    // The listed file is usable; its neighbour is not.
    assert_eq!(
        app.add_paths(&[src.join("b.mp3")]).unwrap_err().code,
        "QFO-E107"
    );
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    app.grant(std::slice::from_ref(&dest));
    app.set_destination(&dest).unwrap();
    let p = app.plan(&request()).unwrap();
    assert_eq!(p.tracks, 1);
}

/// R5: files, folders, queue files and destinations on network drives and
/// shares are refused with a clear message, before they are touched.
#[test]
fn network_locations_are_refused() {
    let t = tempfile::tempdir().unwrap();
    let root = real(t.path());
    let local = music(&root, "local", &["a"]);
    let share = music(&local, "share", &["b"]);
    let nas = music(&root, "nas", &["c"]);
    let nas_dest = nas.join("dest");
    std::fs::create_dir_all(&nas_dest).unwrap();
    let info = format!(
        "22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
         40 22 0:40 / {} rw - nfs4 host:/music rw\n\
         41 22 0:41 / {} rw - cifs //host/share rw\n",
        nas.display(),
        share.display()
    );
    let places = qfo_core::fsinfo::Places::from_mountinfo(&info);
    let make = || {
        let emit: Emit = Arc::new(|_, _| {});
        let journal = t.path().join("journal");
        std::fs::create_dir_all(&journal).unwrap();
        App::new(journal, emit).with_places(places.clone())
    };
    let app = make();

    // A folder on a share, or a file in it: refused, nothing added.
    app.grant(&[nas.clone(), local.clone()]);
    for p in [nas.clone(), nas.join("c.mp3")] {
        app.grant(std::slice::from_ref(&p));
        let e = app.add_paths(std::slice::from_ref(&p)).unwrap_err();
        assert_eq!(e.code, "QFO-E118", "{}", p.display());
        assert!(e.message.contains("network"), "{}", e.message);
    }
    assert!(app.queue_state().order.is_empty());
    // A share mounted inside a chosen folder is not entered.
    let r = app.add_paths(std::slice::from_ref(&local)).unwrap();
    assert_eq!((r.added, r.skipped), (1, 1));

    // A destination on a share.
    app.grant(std::slice::from_ref(&nas_dest));
    assert_eq!(app.set_destination(&nas_dest).unwrap_err().code, "QFO-E118");
    assert!(app.destination().is_none());

    // A queue file on a share, or one that lists files on a share.
    let listed = root.join("lists-nas.qfo.json");
    let on_nas = nas.join("q.qfo.json");
    {
        let (plain, _) = super::app_tests::app(t.path());
        plain.grant(&[nas.join("c.mp3"), listed.clone(), on_nas.clone()]);
        plain.add_paths(&[nas.join("c.mp3")]).unwrap();
        plain.save_queue(&listed).unwrap();
        plain.save_queue(&on_nas).unwrap();
    }
    for q in [&listed, &on_nas] {
        app.grant(std::slice::from_ref(q));
        let e = app.load_queue(q).unwrap_err();
        assert_eq!(e.code, "QFO-E118", "{}", q.display());
    }
    // Nothing from the refused queues was granted or loaded.
    assert_eq!(app.queue_state().order.len(), 1);
}

/// Q10: one file dialog at a time; the slot frees itself when the guard
/// goes, even if the command fails or panics.
#[test]
fn only_one_dialog_at_a_time() {
    let t = tempfile::tempdir().unwrap();
    let (app, _) = app(t.path());
    let first = app.begin_dialog().expect("free at start");
    assert!(app.begin_dialog().is_none());
    assert!(app.begin_dialog().is_none());
    drop(first);
    let again = app.begin_dialog();
    assert!(again.is_some());
    drop(again);
    let a = Arc::clone(&app);
    let _ = std::thread::spawn(move || {
        let _g = a.begin_dialog().unwrap();
        panic!("a failing dialog command");
    })
    .join();
    assert!(app.begin_dialog().is_some());
}

/// R11: a queue file that lists a non-audio file or a link is refused as a
/// whole, and grants nothing it lists.
#[cfg(unix)]
#[test]
fn a_hostile_queue_file_is_refused_and_grants_nothing() {
    let t = tempfile::tempdir().unwrap();
    // Queue files hold canonical paths (`/private/var/...` on macOS).
    let src = music(&real(t.path()), "src", &["a"]);
    let good = src.join("a.mp3");
    let evil = src.join("evil.mp3");
    std::fs::write(&evil, b"#!/bin/sh\necho not music\n").unwrap();
    let link = src.join("link.mp3");
    std::os::unix::fs::symlink(&good, &link).unwrap();
    let saved = t.path().join("good.qfo.json");
    {
        let (plain, _) = app(t.path());
        plain.grant(&[good.clone(), saved.clone()]);
        plain.add_paths(std::slice::from_ref(&good)).unwrap();
        plain.save_queue(&saved).unwrap();
    }
    let text = std::fs::read_to_string(&saved).unwrap();
    let good_json = serde_json::to_string(&good).unwrap();
    assert!(text.contains(&good_json));
    for (name, bad) in [("evil", &evil), ("link", &link)] {
        let qf = t.path().join(format!("{name}.qfo.json"));
        let bad_json = serde_json::to_string(bad).unwrap();
        std::fs::write(&qf, text.replace(&good_json, &bad_json)).unwrap();
        let (app, _) = app(t.path());
        app.grant(std::slice::from_ref(&qf));
        let e = app.load_queue(&qf).unwrap_err();
        assert_eq!(e.code, "QFO-E114", "{name}: {e:?}");
        assert!(app.queue_state().order.is_empty(), "{name}");
        // Nothing it listed became usable.
        for p in [bad, &good] {
            assert_eq!(
                app.add_paths(std::slice::from_ref(p)).unwrap_err().code,
                "QFO-E107",
                "{name}: {}",
                p.display()
            );
        }
    }
}

/// R11: two starts at the same moment: one runs, the other is refused.
#[test]
fn two_concurrent_starts_run_one_transfer() {
    let t = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let tx = Mutex::new(tx);
    let emit: Emit = Arc::new(move |name, v| {
        if name == EV_TRANSFER_END {
            let _ = tx.lock().unwrap().send(v.clone());
        }
    });
    let journal = t.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let app = Arc::new(App::new(journal, emit));
    let src = music(t.path(), "src", &["one", "two", "three"]);
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    app.grant(&[src.clone(), dest.clone()]);
    app.add_paths(&[src]).unwrap();
    app.set_destination(&dest).unwrap();

    let gate = Arc::new(std::sync::Barrier::new(2));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let (a, g) = (Arc::clone(&app), Arc::clone(&gate));
            std::thread::spawn(move || {
                g.wait();
                a.start(request()).map(|_| ()).map_err(|e| e.code)
            })
        })
        .collect();
    let starts: Vec<_> = threads.into_iter().map(|h| h.join().unwrap()).collect();
    let ok = starts.iter().filter(|r| r.is_ok()).count();
    assert_eq!(ok, 1, "{starts:?}");
    assert!(starts.contains(&Err("QFO-E110".to_string())), "{starts:?}");
    let end = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    assert_eq!(end["copied"], 3);
    // Only one end: only one transfer ran.
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 4);
}

#[test]
fn the_interface_works_with_ids_only() {
    let t = tempfile::tempdir().unwrap();
    let (app, _) = app(t.path());
    let src = music(t.path(), "src", &["a", "b", "c", "d"]);
    app.grant(std::slice::from_ref(&src));
    let s = app.add_paths(std::slice::from_ref(&src)).unwrap().state;
    let ids = s.order.clone();
    assert_eq!(ids.len(), 4);
    let rows = app.rows(&ids);
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|r| !r.title.is_empty() && r.size > 0));

    // Unknown ids change nothing and return nothing.
    assert_eq!(app.move_items(&[999_999], 0).order, ids);
    assert_eq!(app.remove(&[999_999]).order, ids);
    assert!(app.rows(&[999_999]).is_empty());

    // Multi-move: the last two to the front, as a block; then undo/redo.
    let moved = app.move_items(&[ids[2], ids[3]], 0);
    assert_eq!(moved.order, vec![ids[2], ids[3], ids[0], ids[1]]);
    assert!(moved.can_undo && !moved.can_redo);
    assert_eq!(app.undo().order, ids);
    assert_eq!(app.redo().order, moved.order);
    let removed = app.remove(&[ids[0]]);
    assert_eq!(removed.order.len(), 3);
    assert_eq!(app.undo().order.len(), 4);

    // Sorting by file name puts a, b, c, d back in order.
    assert_eq!(app.sort(SortKey::FileName, false).order, ids);
    // Search returns ids.
    let file_b = app.rows(&[ids[1]])[0].file.clone();
    assert_eq!(app.search(&file_b), vec![ids[1]]);
    assert_eq!(app.search("").len(), 4);
}

#[test]
fn volumes_get_roles_from_the_queue_and_the_destination() {
    let t = tempfile::tempdir().unwrap();
    let (app, events) = app(t.path());
    // Volumes are listed by their real mount points.
    let root = real(t.path());
    let usb = root.join("usb");
    let src = music(&usb, "Music", &["a"]);
    let phone = root.join("drive");
    let dest = phone.join("Music/Road Trip");
    std::fs::create_dir_all(&dest).unwrap();
    let vol = |id: &str, mount: &Path, kind| Volume {
        id: id.into(),
        name: id.to_uppercase(),
        mount: mount.to_path_buf(),
        fs: "exfat".into(),
        total_bytes: 100,
        free_bytes: 50,
        kind,
    };
    app.set_volumes(vec![
        vol("usb", &usb, VolumeKind::Removable),
        vol("drive", &phone, VolumeKind::Removable),
        vol("spare", &root.join("spare"), VolumeKind::Internal),
    ]);
    app.grant(&[src.clone(), dest.clone()]);
    app.add_paths(&[src]).unwrap();
    let d = app.set_destination(&dest).unwrap();
    assert_eq!(d.volume_name, "DRIVE");
    assert_eq!(d.folder, "Music/Road Trip");
    let roles: Vec<(String, Role)> = app.volumes().into_iter().map(|v| (v.id, v.role)).collect();
    assert_eq!(
        roles,
        vec![
            ("usb".into(), Role::Source),
            ("drive".into(), Role::Destination),
            ("spare".into(), Role::Ready)
        ]
    );
    let row = &app.rows(&app.queue_state().order)[0];
    assert_eq!(row.source.as_deref(), Some("USB"));
    // A dialog can start on a drive by id; unknown ids give nothing.
    assert_eq!(app.volume_start_dir("usb"), Some(usb));
    assert_eq!(app.volume_start_dir("nope"), None);
    assert!(events.lock().unwrap().iter().any(|(n, _)| n == EV_VOLUMES));
}

#[test]
fn a_dropped_folder_is_granted_and_added() {
    let t = tempfile::tempdir().unwrap();
    let (app, events) = app(t.path());
    let src = music(t.path(), "dropped", &["a", "b", "c"]);
    app.add_dropped(&[src]);
    assert_eq!(app.queue_state().order.len(), 3);
    let ev = events.lock().unwrap();
    assert!(ev
        .iter()
        .any(|(n, v)| n == EV_QUEUE && v["order"].as_array().unwrap().len() == 3));
    assert!(ev
        .iter()
        .any(|(n, v)| n == EV_DROP && v["state"] == "done" && v["added"] == 3));
}

#[test]
fn a_transfer_runs_end_to_end_and_verifies() {
    let t = tempfile::tempdir().unwrap();
    let events: Events = Arc::default();
    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let tx = Mutex::new(tx);
    let e = Arc::clone(&events);
    // R2: when the end event arrives, the app must already accept a new
    // start: the event carries what status() said at that moment.
    let me: Arc<OnceLock<Weak<App>>> = Arc::default();
    let me2 = Arc::clone(&me);
    let emit: Emit = Arc::new(move |name, v| {
        if name == EV_TRANSFER_END {
            let mut v = v.clone();
            let running = me2
                .get()
                .and_then(Weak::upgrade)
                .map(|a| a.status().running);
            v["running_at_end"] = serde_json::json!(running);
            let _ = tx.lock().unwrap().send(v);
        }
        e.lock().unwrap().push((name.to_string(), v));
    });
    let journal = t.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let app = Arc::new(App::new(journal, emit));
    me.set(Arc::downgrade(&app)).unwrap();
    let src = music(t.path(), "src", &["one", "two", "three"]);
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    app.grant(&[src.clone(), dest.clone()]);
    app.add_paths(&[src]).unwrap();
    app.sort(SortKey::FileName, false);
    app.set_destination(&dest).unwrap();

    let plan = app.plan(&request()).unwrap();
    assert!(!plan.blocked && plan.fits);
    assert_eq!(plan.recommended, OrderMethod::Both);
    assert_eq!(plan.examples.len(), 2);
    assert!(plan.examples[0].ends_with("one.mp3"), "{:?}", plan.examples);
    // Q6: the playlist name is the whole file name, shown as it is.
    assert_eq!(plan.playlist_name.as_deref(), Some("dest.m3u8"));

    let info = app.start(request()).unwrap();
    assert_eq!(info.files.len(), 3);
    assert_eq!(info.files[0].name, plan.examples[0]);
    let end = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    // C1-M1: the end names the run its start reported.
    assert_eq!(end["run"], info.run, "{end}");
    assert_eq!(end["running_at_end"], false, "{end}");
    assert_eq!(end["copied"], 3);
    assert_eq!(end["verify"]["ok"], true);
    let mut names: Vec<String> = std::fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names.len(), 4, "{names:?}"); // three tracks and the playlist
    assert!(names.contains(&"dest.m3u8".to_string()), "{names:?}");
    assert_eq!(info.playlist_name.as_deref(), Some("dest.m3u8"));
    assert!(events
        .lock()
        .unwrap()
        .iter()
        .any(|(n, v)| n == EV_TRANSFER && v["event"] == "file_done"));
    // No waiting: right after the end event, verify and start again.
    assert!(!app.status().running);
    assert!(app.verify().unwrap().ok);
    // Resume after a finished run simply finds nothing left to copy.
    app.resume_after_stop().unwrap();
    let again = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    // R11: exactly that: it finishes, copies nothing, finds all three
    // already there. C2-L4: they are not "skipped" (nothing is missing).
    assert_eq!(again["outcome"], "finished", "{again}");
    assert_eq!(again["copied"], 0, "{again}");
    assert_eq!(again["already_there"], 3, "{again}");
    assert_eq!(again["done_before"], 0, "{again}");
    assert_eq!(again["skipped"], 0, "{again}");
    assert_eq!(again["running_at_end"], false, "{again}");
    let after: Vec<String> = std::fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(after.len(), 4, "nothing copied twice: {after:?}");

    // C1-M3: a reloaded interface gets the ended run back until it is
    // dismissed.
    let snap = app.transfer_snapshot().expect("the last run");
    assert!(!snap.running && snap.end.is_some());
    assert_eq!(
        (snap.copied, snap.skipped, snap.already_there),
        (3, 0, 3),
        "the resumed run found all three already there"
    );
    app.dismiss_transfer();
    assert!(app.transfer_snapshot().is_none());

    // C1-M4: sending the same tracks again with "keep names" would leave the
    // numbered set in the folder. The plan counts it; left in place, the
    // read-back reports the other files rather than an unqualified success.
    assert_eq!(app.verify().unwrap().other_audio, 0);
    let keep = TransferRequest {
        method: OrderMethod::SequentialTimestamps,
        ..request()
    };
    let p2 = app.plan(&keep).unwrap();
    // The three numbered tracks and the playlist.
    assert_eq!((p2.earlier_files, p2.other_audio_files), (4, 0));
    app.start(keep).unwrap();
    let mixed = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(mixed["outcome"], "finished", "{mixed}");
    assert_eq!(mixed["verify"]["ok"], true, "{mixed}");
    assert_eq!(mixed["verify"]["other_audio"], 3, "{mixed}");
}

#[test]
fn a_blocked_or_empty_plan_does_not_start() {
    let t = tempfile::tempdir().unwrap();
    let (app, _) = app(t.path());
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    app.grant(std::slice::from_ref(&dest));
    app.set_destination(&dest).unwrap();
    assert_eq!(app.start(request()).unwrap_err().code, "QFO-E115");
    assert!(!app.status().running, "a failed start clears the busy flag");
    // Nothing to resume yet.
    assert_eq!(app.resume_after_stop().unwrap_err().code, "QFO-E111");
}

/// C1-M3: the snapshot follows the run's events like the interface does.
#[test]
fn the_transfer_snapshot_follows_the_run() {
    use qfo_core::events::Event;
    let info = StartInfo {
        run: 1,
        files: Vec::new(),
        total_bytes: 30,
        destination: DestinationDto {
            volume_id: None,
            volume_name: "SD".into(),
            volume_kind: None,
            folder: String::new(),
        },
        method: OrderMethod::Both,
        verify: true,
        playlist_name: None,
        resume: Some(ResumeDto {
            done: 1,
            total: 3,
            bytes: 10,
        }),
    };
    let mut s = TransferSnapshot::new(info, request());
    assert_eq!((s.copied, s.verified, s.bytes_done), (1, 1, 10));
    s.follow(&Event::FileStarted {
        index: 1,
        name: "b".into(),
        size: 10,
    });
    s.follow(&Event::Progress {
        index: 1,
        file_bytes: 5,
        file_size: 10,
        bytes_done: 15,
        bytes_total: 30,
        bytes_per_sec: 1,
    });
    s.follow(&Event::Paused);
    assert!(s.paused);
    s.follow(&Event::Resumed);
    s.follow(&Event::FileDone {
        index: 1,
        name: "b".into(),
        verified: true,
        read_back: None,
    });
    s.follow(&Event::FileSkipped {
        index: 2,
        name: "c".into(),
        reason: "x".into(),
        identical: false,
    });
    assert_eq!(
        (
            s.index,
            s.copied,
            s.verified,
            s.skipped,
            s.bytes_done,
            s.paused
        ),
        (Some(1), 3, 2, 1, 15, false)
    );
}

/// C1-M1: a second QFO sending to the same folder (it holds the
/// destination's journal lock) is refused by the start itself, so the
/// interface never shows a run that cannot happen.
#[test]
fn a_destination_another_qfo_is_sending_to_is_refused_at_start() {
    let t = tempfile::tempdir().unwrap();
    let (app, events) = app(t.path());
    let src = music(t.path(), "src", &["a", "b"]);
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    app.grant(&[src.clone(), dest.clone()]);
    app.add_paths(std::slice::from_ref(&src)).unwrap();
    app.set_destination(&dest).unwrap();
    let held = qfo_core::journal::JournalLock::try_acquire(
        &t.path().join("journal"),
        &std::fs::canonicalize(&dest).unwrap(),
    )
    .unwrap()
    .expect("the other instance's lock");
    let e = app.start(request()).unwrap_err();
    assert_eq!(e.code, "QFO-E110", "{e:?}");
    assert!(!app.status().running);
    assert!(!events
        .lock()
        .unwrap()
        .iter()
        .any(|(n, _)| n == EV_TRANSFER_END));
    drop(held);
    let info = app.start(request()).unwrap();
    assert!(info.run > 0);
    while app.status().running {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// C1-L5: a queued file swapped for a link to a file the user did not
/// choose: the check is refused naming the track and its position, so the
/// interface can offer to take it out.
#[cfg(unix)]
#[test]
fn a_queued_file_swapped_for_a_link_is_named() {
    let t = tempfile::tempdir().unwrap();
    let (app, _) = app(t.path());
    let src = music(t.path(), "src", &["a", "b"]);
    let outside = music(t.path(), "outside", &["x"]);
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    app.grant(&[src.clone(), dest.clone()]);
    app.add_paths(std::slice::from_ref(&src)).unwrap();
    app.sort(SortKey::FileName, false);
    app.set_destination(&dest).unwrap();
    std::fs::remove_file(src.join("b.mp3")).unwrap();
    std::os::unix::fs::symlink(outside.join("x.mp3"), src.join("b.mp3")).unwrap();
    let e = app.plan(&request()).unwrap_err();
    assert_eq!((e.code.as_str(), e.index), ("QFO-E107", Some(1)), "{e:?}");
    let text = e.message.to_string();
    assert!(text.contains("'b.mp3' (track 2)"), "{text}");
    let id = app.queue_state().order[1];
    app.remove(&[id]);
    assert!(app.plan(&request()).is_ok());
}

/// C1-L6: names and tags reach the interface without bidirectional
/// controls ("\u{202E}gnp.exe" must not show as "exe.png").
#[test]
fn rows_carry_no_bidi_controls() {
    let t = tempfile::tempdir().unwrap();
    let (app, _) = app(t.path());
    let src = music(
        t.path(),
        "src",
        &["\u{202E}gnp.exe", "plain\u{2066}x\u{200B}y"],
    );
    app.grant(std::slice::from_ref(&src));
    app.add_paths(std::slice::from_ref(&src)).unwrap();
    let rows = app.rows(&app.queue_state().order);
    assert_eq!(rows.len(), 2);
    for r in &rows {
        for text in [&r.title, &r.artist, &r.album, &r.file] {
            assert!(
                !text.chars().any(
                    |c| matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200B}')
                ),
                "{text:?}"
            );
        }
    }
    assert!(rows.iter().any(|r| r.file == "gnp.exe.mp3"), "{rows:?}");
    assert!(rows.iter().any(|r| r.file == "plainxy.mp3"), "{rows:?}");
}

/// C1-L7: a transfer cancelled (or ended) while paused is not reported as
/// paused afterwards.
#[test]
fn a_transfer_cancelled_while_paused_is_not_paused() {
    let t = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let tx = Mutex::new(tx);
    let emit: Emit = Arc::new(move |name, v| {
        if name == EV_TRANSFER_END {
            let _ = tx.lock().unwrap().send(v);
        }
    });
    let journal = t.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let app = Arc::new(App::new(journal, emit));
    let src = music(t.path(), "src", &["a", "b", "c"]);
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    app.grant(&[src.clone(), dest.clone()]);
    app.add_paths(std::slice::from_ref(&src)).unwrap();
    app.set_destination(&dest).unwrap();
    app.start(request()).unwrap();
    app.pause();
    app.cancel();
    let end = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(
        end["outcome"] == "cancelled" || end["outcome"] == "finished",
        "{end}"
    );
    assert_eq!(
        app.status(),
        TransferStatus {
            running: false,
            paused: false
        }
    );
}

/// C2-L2: a queued file replaced by a link after the queue changed is not a
/// dead end: "Skip this file" takes out that file (not the one that had its
/// place in the last transfer), and "Remove missing files from the queue"
/// takes out replaced and missing files in one undoable step.
#[cfg(unix)]
#[test]
fn a_file_replaced_by_a_link_can_be_skipped_or_removed() {
    let t = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let tx = Mutex::new(tx);
    let emit: Emit = Arc::new(move |name, v| {
        if name == EV_TRANSFER_END {
            let _ = tx.lock().unwrap().send(v);
        }
    });
    let journal = t.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let app = Arc::new(App::new(journal, emit));
    let src = music(t.path(), "src", &["a", "b", "c", "d", "e"]);
    let outside = music(t.path(), "outside", &["x"]);
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    app.grant(&[src.clone(), dest.clone()]);
    app.add_paths(std::slice::from_ref(&src)).unwrap();
    app.sort(SortKey::FileName, false);
    app.set_destination(&dest).unwrap();
    app.start(request()).unwrap();
    let end = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");

    // The queue changes ("a" goes), then "c" is replaced by a link.
    let first = app.queue_state().order[0];
    app.remove(&[first]);
    let swap = |name: &str| {
        std::fs::remove_file(src.join(name)).unwrap();
        std::os::unix::fs::symlink(outside.join("x.mp3"), src.join(name)).unwrap();
    };
    swap("c.mp3");
    let e = app.start(request()).unwrap_err();
    assert_eq!((e.code.as_str(), e.index), ("QFO-E107", Some(1)), "{e:?}");
    let names = |app: &App| -> Vec<String> {
        let order = app.queue_state().order;
        app.rows(&order).into_iter().map(|r| r.file).collect()
    };
    let state = app.skip_file(1).unwrap();
    assert_eq!(state.order.len(), 3);
    assert_eq!(
        names(&app),
        ["b.mp3", "d.mp3", "e.mp3"],
        "the replaced file was skipped"
    );
    // Going on (Resume / Retry, as the interface does after a skip).
    app.resume_after_stop().unwrap();
    let end = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    // C2-L4: the user's skip is counted as skipped (the other three get
    // new numbers in the new order, so they are copied now).
    assert_eq!(
        [&end["copied"], &end["already_there"], &end["skipped"]],
        [3, 0, 1],
        "{end}"
    );

    // "Remove missing files": a replaced one and a missing one, one step.
    swap("d.mp3");
    std::fs::remove_file(src.join("e.mp3")).unwrap();
    assert_eq!(app.start(request()).unwrap_err().code, "QFO-E107");
    let r = app.remove_unavailable().unwrap();
    assert_eq!(r.removed, 2);
    assert_eq!(names(&app), ["b.mp3"]);
    assert_eq!(app.undo().order.len(), 3, "one undo brings both back");
    app.redo();
    app.start(request()).unwrap();
    let end = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");

    // Only replaced files, which leave the queue empty: still removed.
    swap("b.mp3");
    let r = app.remove_unavailable().unwrap();
    assert_eq!((r.removed, r.state.order.len()), (1, 0));
}

/// C1-M2: a queued file that is gone blocks the transfer with an error
/// naming its position; "Remove missing files from the queue" and "Skip
/// this file" take tracks out (undoably) so the transfer can go on.
#[test]
fn missing_files_can_be_removed_or_skipped_and_the_transfer_goes_on() {
    let t = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let tx = Mutex::new(tx);
    let emit: Emit = Arc::new(move |name, v| {
        if name == EV_TRANSFER_END {
            let _ = tx.lock().unwrap().send(v);
        }
    });
    let journal = t.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let app = Arc::new(App::new(journal, emit));
    let src = music(t.path(), "src", &["a", "b", "c", "d"]);
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    app.grant(&[src.clone(), dest.clone()]);
    app.add_paths(std::slice::from_ref(&src)).unwrap();
    app.sort(SortKey::FileName, false);
    app.set_destination(&dest).unwrap();

    // "b" is moved away: the check refuses, naming its position.
    std::fs::rename(src.join("b.mp3"), t.path().join("b-moved.mp3")).unwrap();
    let e = app.start(request()).unwrap_err();
    assert_eq!((e.code.as_str(), e.index), ("QFO-E115", Some(1)), "{e:?}");
    let json = serde_json::to_value(&e).unwrap();
    assert_eq!(json["index"], 1);

    let r = app.remove_unavailable().unwrap();
    assert_eq!((r.removed, r.state.order.len()), (1, 3));
    assert!(r.state.can_undo);
    // Nothing else is missing: a second call removes nothing.
    assert_eq!(app.remove_unavailable().unwrap().removed, 0);

    // Skip: the file at a transfer position is taken out of the queue.
    std::fs::remove_file(src.join("c.mp3")).unwrap();
    let e = app.start(request()).unwrap_err();
    assert_eq!(e.index, Some(1), "c is now second: {e:?}");
    let state = app.skip_file(1).unwrap();
    assert_eq!(state.order.len(), 2);
    assert_eq!(app.skip_file(7).unwrap_err().code, "QFO-E114");

    app.start(request()).unwrap();
    let end = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    assert_eq!(end["copied"], 2, "{end}");
    assert_eq!(end["verify"]["ok"], true, "{end}");
}

/// Q4: the queue, destination and options survive closing QFO; on the next
/// start an unfinished transfer is offered for resuming, the plan says it
/// resumes (QFO's own files are not "already there"), and resuming works.
#[test]
fn the_session_is_kept_and_an_unfinished_transfer_resumes() {
    use qfo_core::journal::{EntryStatus, Journal};
    let t = tempfile::tempdir().unwrap();
    let journal = t.path().join("journal");
    let session = t.path().join("session");
    std::fs::create_dir_all(&journal).unwrap();
    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let tx = Arc::new(Mutex::new(tx));
    let emit = |tx: &Arc<Mutex<mpsc::Sender<serde_json::Value>>>| -> Emit {
        let tx = Arc::clone(tx);
        Arc::new(move |name, v| {
            if name == EV_TRANSFER_END {
                let _ = tx.lock().unwrap().send(v);
            }
        })
    };
    let src = music(t.path(), "src", &["one", "two", "three"]);
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    {
        let app = Arc::new(App::new(journal.clone(), emit(&tx)).with_session_dir(session.clone()));
        assert!(app.restore_session().is_none(), "nothing saved yet");
        app.grant(&[src.clone(), dest.clone()]);
        app.add_paths(std::slice::from_ref(&src)).unwrap();
        app.sort(SortKey::FileName, false);
        app.set_destination(&dest).unwrap();
        app.start(request()).unwrap();
        let end = rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(end["outcome"], "finished", "{end}");
        assert!(app.stop_for_exit(Duration::from_secs(5)));
    }
    // Make it look as if QFO was closed after the second file.
    let canonical = std::fs::canonicalize(&dest).unwrap();
    let mut j = Journal::load_for(&journal, &canonical).unwrap().unwrap();
    j.completed = false;
    let last = j.entries[2].final_name.take().unwrap();
    j.entries[2].status = EntryStatus::Pending;
    j.entries[2].hash = None;
    j.save(&journal).unwrap();
    std::fs::remove_file(dest.join(&last)).unwrap();

    let app = Arc::new(App::new(journal.clone(), emit(&tx)).with_session_dir(session.clone()));
    let s = app.restore_session().unwrap();
    assert_eq!(s.state.order.len(), 3);
    assert_eq!(s.destination.unwrap().folder, "dest");
    let size = std::fs::metadata(dest.join(j.entries[0].final_name.as_deref().unwrap()))
        .unwrap()
        .len();
    let two = Some(ResumeDto {
        done: 2,
        total: 3,
        bytes: size * 2,
    });
    assert_eq!(s.unfinished, two);
    // Restoring twice does nothing.
    assert!(app.restore_session().is_none());
    // The plan resumes, and does not call QFO's own files "already there".
    let p = app.plan(&request()).unwrap();
    assert_eq!(p.resume, two);
    assert!(
        !p.issues.iter().any(|i| i.code == "QFO-E106"),
        "{:?}",
        p.issues
    );
    // Q8: the started transfer says how far it already is.
    let started = app.resume_session().unwrap();
    assert_eq!(started.resume, two);
    let end = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    assert!(dest.join(&last).exists());
    // Nothing left to resume: resuming refuses rather than starting anew.
    assert_eq!(app.resume_session().unwrap_err().code, "QFO-E113");
    // A damaged session file is ignored.
    std::fs::write(session.join("session.json"), b"{ not json").unwrap();
    let fresh = App::new(journal, emit(&tx)).with_session_dir(session);
    assert!(fresh.restore_session().is_none());
}

/// C2-M1: acting during start-up (Add folder within a second of opening a
/// big saved session) neither drops the restored queue nor overwrites the
/// saved session: the change waits for the restore and applies on top.
#[test]
fn a_change_during_start_up_waits_for_the_restored_session() {
    let t = tempfile::tempdir().unwrap();
    let journal = t.path().join("journal");
    let session = t.path().join("session");
    std::fs::create_dir_all(&journal).unwrap();
    let saved = music(t.path(), "saved", &["one", "two", "three", "four"]);
    let later = music(t.path(), "later", &["five", "six"]);
    let emit: Emit = Arc::new(|_, _| {});
    {
        let app = App::new(journal.clone(), Arc::clone(&emit)).with_session_dir(session.clone());
        assert!(app.restore_session().is_none(), "nothing saved yet");
        app.grant(std::slice::from_ref(&saved));
        app.add_paths(std::slice::from_ref(&saved)).unwrap();
        app.save_session().unwrap();
    }
    let session_file = std::fs::read(session.join("session-queue.qfo.json")).unwrap();

    // Closing before the session was read keeps it as it was.
    let early = App::new(journal.clone(), Arc::clone(&emit)).with_session_dir(session.clone());
    early.save_session().unwrap();
    assert_eq!(
        std::fs::read(session.join("session-queue.qfo.json")).unwrap(),
        session_file,
        "an unread session is never overwritten"
    );

    // The user adds a folder before the interface asked for the session.
    let app =
        Arc::new(App::new(journal.clone(), Arc::clone(&emit)).with_session_dir(session.clone()));
    app.grant(std::slice::from_ref(&later));
    let added = app.add_paths(std::slice::from_ref(&later)).unwrap();
    assert_eq!(added.added, 2);
    assert_eq!(app.queue_state().order.len(), 6, "restored 4 + added 2");
    let s = app
        .restore_session()
        .expect("the restored session is still offered");
    assert_eq!(s.state.order.len(), 6, "shown as it is now");
    // Undo takes back the user's addition, not the restored queue.
    assert!(s.state.can_undo);
    assert_eq!(app.undo().order.len(), 4);
    assert_eq!(app.redo().order.len(), 6);
    app.save_session().unwrap();
    drop(app);
    let next = App::new(journal.clone(), Arc::clone(&emit)).with_session_dir(session.clone());
    assert_eq!(next.restore_session().unwrap().state.order.len(), 6);

    // Restoring in the background while changes arrive from other threads:
    // every change lands after the restore, none is lost.
    let app = Arc::new(App::new(journal, emit).with_session_dir(session));
    app.grant(std::slice::from_ref(&later));
    app.start_restore();
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let app = Arc::clone(&app);
            let later = later.clone();
            std::thread::spawn(move || app.add_paths(&[later]).unwrap())
        })
        .collect();
    for w in workers {
        w.join().unwrap();
    }
    let s = app.restore_session().expect("restored");
    assert!(s.state.order.len() >= 6, "{} tracks", s.state.order.len());
    assert!(app.restore_session().is_none(), "offered once");
}

/// C1-L8 (cycle 2 remainder): the transfer dates its files exactly as the
/// Transfer dialog's preview said, even when it starts seconds later; a
/// folder on no listed drive is still named.
#[test]
fn the_dates_are_the_ones_the_dialog_showed() {
    let t = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let tx = Mutex::new(tx);
    let emit: Emit = Arc::new(move |name, v| {
        if name == EV_TRANSFER_END {
            let _ = tx.lock().unwrap().send(v);
        }
    });
    let journal = t.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let app = Arc::new(App::new(journal.clone(), emit));
    let src = music(t.path(), "src", &["a", "b", "c"]);
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    app.grant(&[src.clone(), dest.clone()]);
    app.add_paths(std::slice::from_ref(&src)).unwrap();
    let d = app.set_destination(&dest).unwrap();
    assert_eq!(
        (d.volume_name.as_str(), d.folder.as_str()),
        ("This computer", "dest")
    );
    let shown = app.plan(&request()).unwrap();
    assert!(shown.first_date_secs > 0);
    // The user reads the dialog for a while before starting.
    std::thread::sleep(Duration::from_millis(2100));
    app.start(request()).unwrap();
    let end = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    let canonical = std::fs::canonicalize(&dest).unwrap();
    let j = qfo_core::journal::Journal::load_for(&journal, &canonical)
        .unwrap()
        .unwrap();
    assert_eq!(
        j.base_time_secs, shown.first_date_secs,
        "the previewed dates"
    );
    let first = dest.join(j.entries[0].final_name.as_deref().unwrap());
    let mtime = std::fs::metadata(first)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(mtime, shown.first_date_secs);
}

// ---------------------------------------------------------------- phones

use qfo_devices::phone::mock::MockPhone;
use qfo_devices::phone::{PhoneBackend, PhoneState};

const STORAGE: &str = "00010001";

/// The user agrees to every question.
fn yes() -> Confirm {
    Arc::new(|_| true)
}

fn phone_app(
    dir: &Path,
) -> (
    Arc<App>,
    MockPhone,
    String,
    mpsc::Receiver<serde_json::Value>,
) {
    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let tx = Mutex::new(tx);
    let emit: Emit = Arc::new(move |name, v| {
        if name == EV_TRANSFER_END {
            let _ = tx.lock().unwrap().send(v);
        }
    });
    let journal = dir.join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let phone = MockPhone::new();
    let key = phone.add_galaxy();
    let backend: Arc<dyn PhoneBackend> = Arc::new(phone.clone());
    let app = Arc::new(
        App::new(journal, emit)
            .with_phones(Arc::clone(&backend))
            .with_confirm(yes()),
    );
    app.set_phones(backend.devices());
    (app, phone, key, rx)
}

#[test]
fn phones_are_listed_with_their_state() {
    let t = tempfile::tempdir().unwrap();
    let (app, phone, key, _rx) = phone_app(t.path());
    let v = app.volumes();
    let p = v.iter().find(|v| v.kind == VolumeKind::Phone).unwrap();
    assert_eq!(p.id, format!("phone:{key}"));
    assert_eq!(p.name, "Galaxy S24");
    assert!(p.free_bytes > 0 && p.problem.is_none());
    // The serial number never reaches the interface.
    assert!(!serde_json::to_string(&v).unwrap().contains("MOCKSERIAL"));

    phone.set_state(&key, PhoneState::Locked);
    app.set_phones(phone.devices());
    let v = app.volumes();
    let problem = v[0].problem.clone().unwrap();
    assert_eq!(problem.code, "QFO-E121");
    assert!(problem.fix.contains("File transfer"), "{problem:?}");
    let err = app.phone_browse(&v[0].id, None).unwrap_err();
    assert_eq!(err.code, "QFO-E121");
}

#[test]
fn the_phone_browser_works_with_tokens_only() {
    let t = tempfile::tempdir().unwrap();
    let (app, phone, key, _rx) = phone_app(t.path());
    phone.put(&key, STORAGE, "Music/Album", "a.mp3", MP3);
    phone.put(&key, STORAGE, "Music", ".hidden.mp3", MP3);
    let vid = format!("phone:{key}");
    let top = app.phone_browse(&vid, None).unwrap();
    // One storage: its top folder straight away.
    assert!(top.can_create);
    let music = top.entries.iter().find(|e| e.name == "Music").unwrap();
    assert!(music.folder);
    let level = app.phone_browse(&vid, Some(&music.token)).unwrap();
    assert_eq!(level.entries.len(), 1, "{:?}", level.entries);
    assert_eq!(level.hidden, 1);
    assert_eq!(
        level
            .crumbs
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["Galaxy S24", "Music"]
    );
    // Unknown tokens, and tokens used with another phone, are refused.
    assert_eq!(
        app.phone_browse(&vid, Some("999999")).unwrap_err().code,
        "QFO-E107"
    );
    let other = phone.add(qfo_devices::phone::mock::MockSpec {
        key: qfo_core::phonepath::device_key("samsung", "SM-S921B", "OTHER"),
        ..qfo_devices::phone::mock::MockSpec::galaxy()
    });
    app.set_phones(phone.devices());
    assert_eq!(
        app.phone_browse(&format!("phone:{other}"), Some(&music.token))
            .unwrap_err()
            .code,
        "QFO-E107"
    );
    // Folder names typed by the user are checked.
    for bad in ["", "..", "a/b", "a\\b", "CON", " "] {
        assert!(
            app.phone_create_folder(top.folder.as_deref().unwrap(), bad)
                .is_err(),
            "{bad:?}"
        );
    }
    let made = app
        .phone_create_folder(top.folder.as_deref().unwrap(), "Road Trip")
        .unwrap();
    assert_eq!(made.crumbs.last().unwrap().name, "Road Trip");
    assert!(made.entries.is_empty());
}

/// SM1: adding from a slow (or hostile) phone can be stopped, and then
/// adds nothing.
#[test]
fn adding_from_a_phone_can_be_stopped() {
    let t = tempfile::tempdir().unwrap();
    let (app, phone, key, _rx) = phone_app(t.path());
    for i in 0..20 {
        phone.put(&key, STORAGE, "Music", &format!("{i:02}.mp3"), MP3);
    }
    phone.set_faults(
        &key,
        qfo_devices::phone::mock::MockFaults {
            read_delay: Some(Duration::from_millis(50)),
            ..Default::default()
        },
    );
    let vid = format!("phone:{key}");
    let top = app.phone_browse(&vid, None).unwrap();
    let music = top
        .entries
        .iter()
        .find(|e| e.name == "Music")
        .unwrap()
        .token
        .clone();
    let a = Arc::clone(&app);
    let m = music.clone();
    let adding = std::thread::spawn(move || a.phone_add(&[m]));
    std::thread::sleep(Duration::from_millis(150));
    app.phone_add_stop();
    let started = std::time::Instant::now();
    let r = adding.join().unwrap().unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(r.stopped);
    assert_eq!(r.added, 0);
    assert!(app.queue_state().order.is_empty());
    // Stopping when nothing is being added does nothing; the next add works.
    app.phone_add_stop();
    phone.set_faults(&key, Default::default());
    let r = app.phone_add(&[music]).unwrap();
    assert!(!r.stopped);
    assert_eq!(r.added, 20);
}

#[test]
fn music_goes_from_the_computer_to_a_phone_and_back() {
    let t = tempfile::tempdir().unwrap();
    let (app, phone, key, rx) = phone_app(t.path());
    let vid = format!("phone:{key}");
    let src = music(t.path(), "src", &["one", "two", "three"]);
    app.grant(std::slice::from_ref(&src));
    app.add_paths(&[src]).unwrap();
    app.sort(SortKey::FileName, false);

    // Destination: a new folder on the phone.
    let top = app.phone_browse(&vid, None).unwrap();
    let made = app
        .phone_create_folder(top.folder.as_deref().unwrap(), "QFO")
        .unwrap();
    let d = app
        .phone_set_destination(made.folder.as_deref().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(d.volume_kind, Some(VolumeKind::Phone));
    assert_eq!(d.volume_name, "Galaxy S24");
    assert_eq!(d.folder, "QFO");
    let roles = app.volumes();
    assert_eq!(
        roles.iter().find(|v| v.id == vid).unwrap().role,
        Role::Destination
    );

    let plan = app.plan(&request()).unwrap();
    assert!(!plan.blocked, "{:?}", plan.issues);
    assert_eq!(plan.recommended, OrderMethod::Both);
    assert_eq!(plan.playlist_name.as_deref(), Some("QFO.m3u8"));
    app.start(request()).unwrap();
    let end = rx.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    assert_eq!(end["copied"], 3);
    assert_eq!(end["verify"]["ok"], true, "{end}");
    let on_phone: Vec<String> = phone
        .files(&key, STORAGE, "QFO")
        .into_iter()
        .map(|f| f.name)
        .collect();
    assert_eq!(on_phone.len(), 4, "{on_phone:?}");
    assert!(
        on_phone[0].starts_with("01") || on_phone[0].starts_with("001"),
        "{on_phone:?}"
    );
    assert!(app.verify().unwrap().ok);

    // Back: from the phone to a folder on the computer.
    let back = app.phone_browse(&vid, made.folder.as_deref()).unwrap();
    let audio: Vec<String> = back
        .entries
        .iter()
        .filter(|e| e.audio)
        .map(|e| e.token.clone())
        .collect();
    assert_eq!(audio.len(), 3);
    app.remove(&app.queue_state().order);
    let added = app.phone_add(&audio).unwrap();
    assert_eq!(added.added, 3);
    let rows = app.rows(&added.state.order);
    assert!(rows
        .iter()
        .all(|r| r.source_kind == Some(VolumeKind::Phone)));
    assert!(rows
        .iter()
        .all(|r| r.source.as_deref() == Some("Galaxy S24")));
    let dest = t.path().join("back");
    std::fs::create_dir_all(&dest).unwrap();
    app.grant(std::slice::from_ref(&dest));
    app.set_destination(&dest).unwrap();
    app.start(request()).unwrap();
    let end = rx.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    assert_eq!(end["copied"], 3);
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 4);
}

#[test]
fn a_phone_destination_survives_a_restart_and_its_transfer_resumes() {
    let t = tempfile::tempdir().unwrap();
    let session = t.path().join("session");
    let journal = t.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let phone = MockPhone::new();
    let key = phone.add_galaxy();
    let backend: Arc<dyn PhoneBackend> = Arc::new(phone.clone());
    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let tx = Mutex::new(tx);
    let emit: Emit = Arc::new(move |name, v| {
        if name == EV_TRANSFER_END {
            let _ = tx.lock().unwrap().send(v);
        }
    });
    let src = music(t.path(), "src", &["one", "two", "three", "four"]);
    {
        let app = Arc::new(
            App::new(journal.clone(), Arc::clone(&emit))
                .with_session_dir(session.clone())
                .with_phones(Arc::clone(&backend))
                .with_confirm(yes()),
        );
        app.set_phones(backend.devices());
        app.grant(std::slice::from_ref(&src));
        app.add_paths(std::slice::from_ref(&src)).unwrap();
        let top = app.phone_browse(&format!("phone:{key}"), None).unwrap();
        let made = app
            .phone_create_folder(top.folder.as_deref().unwrap(), "Music")
            .unwrap();
        app.phone_set_destination(made.folder.as_deref().unwrap())
            .unwrap()
            .unwrap();
        // The phone is unplugged during the second file.
        phone.set_faults(
            &key,
            qfo_devices::phone::mock::MockFaults {
                disconnect_after_bytes: Some(MP3.len() as u64 + 10),
                ..Default::default()
            },
        );
        app.start(request()).unwrap();
        let end = rx.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(end["outcome"], "failed", "{end}");
        app.save_session().unwrap();
    }
    phone.reconnect(&key);
    phone.set_faults(&key, Default::default());
    let (confirm, asked) = asking(|_| true);
    let app = Arc::new(
        App::new(journal, emit)
            .with_session_dir(session)
            .with_phones(Arc::clone(&backend))
            .with_confirm(confirm),
    );
    app.set_phones(backend.devices());
    let s = app.restore_session().unwrap();
    let d = s.destination.unwrap();
    assert_eq!(d.volume_kind, Some(VolumeKind::Phone));
    let unfinished = s.unfinished.unwrap();
    assert_eq!(
        (unfinished.done, unfinished.total),
        (1, 4),
        "{unfinished:?}"
    );
    app.resume_session().unwrap();
    // R-L4: a phone destination from the last session is agreed again.
    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(asked[0].message.contains("Galaxy S24: Music"), "{asked:?}");
    }
    let end = rx.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    assert_eq!(end["verify"]["ok"], true, "{end}");
    let names: Vec<String> = phone
        .files(&key, STORAGE, "Music")
        .into_iter()
        .filter(|f| f.complete)
        .map(|f| f.name)
        .collect();
    assert_eq!(names.len(), 5, "{names:?}");
}

/// Records every question and answers it with `answer(title)`.
fn asking(answer: fn(&str) -> bool) -> (Confirm, Asked) {
    let asked: Asked = Arc::default();
    let a = Arc::clone(&asked);
    let c: Confirm = Arc::new(move |q: &Confirmation| {
        a.lock().unwrap().push(q.clone());
        answer(&q.title)
    });
    (c, asked)
}

type Asked = Arc<Mutex<Vec<Confirmation>>>;

fn phone_app_asking(
    dir: &Path,
    answer: fn(&str) -> bool,
) -> (
    Arc<App>,
    MockPhone,
    String,
    mpsc::Receiver<serde_json::Value>,
    Asked,
) {
    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let tx = Mutex::new(tx);
    let emit: Emit = Arc::new(move |name, v| {
        if name == EV_TRANSFER_END {
            let _ = tx.lock().unwrap().send(v);
        }
    });
    let journal = dir.join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let phone = MockPhone::new();
    let key = phone.add_galaxy();
    let backend: Arc<dyn PhoneBackend> = Arc::new(phone.clone());
    let (confirm, asked) = asking(answer);
    let app = Arc::new(
        App::new(journal, emit)
            .with_phones(Arc::clone(&backend))
            .with_confirm(confirm),
    );
    app.set_phones(backend.devices());
    (app, phone, key, rx, asked)
}

/// R-M6 / S-L2: a compromised interface alone cannot give itself a phone.
/// Tokens are random and cannot be guessed, and adding from a phone or
/// sending to one needs the user's yes in a dialog of the system (which
/// the interface cannot answer) naming the phone and the folder.
#[test]
fn the_interface_alone_cannot_use_a_phone() {
    let t = tempfile::tempdir().unwrap();
    let (app, phone, key, _rx, asked) = phone_app_asking(t.path(), |_| false);
    phone.put(&key, STORAGE, "Download", "a.mp3", MP3);
    let vid = format!("phone:{key}");
    let top = app.phone_browse(&vid, None).unwrap();
    let dl = top.entries.iter().find(|e| e.name == "Download").unwrap();
    // Tokens: 128 random bits, never a counter.
    assert_eq!(dl.token.len(), 32);
    assert!(dl.token.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_ne!(Some(&dl.token), top.folder.as_ref());
    for guess in (0..300).map(|n| n.to_string()) {
        assert!(app.phone_browse(&vid, Some(&guess)).is_err());
    }

    // Declined: nothing added, nothing granted, no destination.
    let r = app.phone_add(std::slice::from_ref(&dl.token)).unwrap();
    assert!(r.stopped && r.added == 0);
    assert!(app.queue_state().order.is_empty());
    assert!(app
        .phone_set_destination(top.folder.as_deref().unwrap())
        .unwrap()
        .is_none());
    assert!(app.destination().is_none());
    assert!(app.plan(&request()).is_err());

    // The questions named the phone and what was picked.
    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 2);
    assert!(
        asked[0].message.contains("Galaxy S24: Download"),
        "{asked:?}"
    );
    assert_eq!(asked[0].ok, "Add");
    assert!(asked[1].message.contains("Galaxy S24"), "{asked:?}");
    assert_eq!(asked[1].ok, "Send here");
}

/// R-M6: replacing files on a phone is confirmed in a dialog of the
/// system too.
#[test]
fn replacing_files_on_a_phone_is_confirmed() {
    let t = tempfile::tempdir().unwrap();
    let (app, phone, key, rx, asked) =
        phone_app_asking(t.path(), |title| !title.starts_with("Replace"));
    let mut old = MP3.to_vec();
    old.extend_from_slice(b"OLD");
    phone.put(&key, STORAGE, "Music", "one.mp3", &old);
    let src = music(t.path(), "src", &["one"]);
    app.grant(std::slice::from_ref(&src));
    app.add_paths(&[src]).unwrap();
    let vid = format!("phone:{key}");
    let top = app.phone_browse(&vid, None).unwrap();
    let m = top.entries.iter().find(|e| e.name == "Music").unwrap();
    app.phone_set_destination(&m.token).unwrap().unwrap();
    let mut req = request();
    req.method = OrderMethod::SequentialTimestamps;
    req.playlist = false;
    req.conflict = ConflictPolicy::Replace;
    let e = app.start(req).unwrap_err();
    assert_eq!(e.code, "QFO-E111");
    let q = asked.lock().unwrap().last().unwrap().clone();
    assert!(q.message.contains("Galaxy S24: Music"), "{q:?}");
    assert!(q.message.contains("replace 1 file"), "{q:?}");
    assert_eq!(phone.files(&key, STORAGE, "Music")[0].data, old);

    // Keep both needs no question.
    let n = asked.lock().unwrap().len();
    req.conflict = ConflictPolicy::KeepBoth;
    app.start(req).unwrap();
    let end = rx.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    assert_eq!(asked.lock().unwrap().len(), n);
}

/// S-L3: the salt for phone keys is random, kept in the app's data folder
/// and the same on every start.
#[test]
fn the_phone_key_salt_is_random_and_kept() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("data");
    let a = install_salt(&dir);
    assert_ne!(a, [0; 32]);
    assert_eq!(std::fs::read(dir.join("phone-key-salt")).unwrap(), a);
    assert_eq!(install_salt(&dir), a);
    // Another installation: another salt.
    assert_ne!(install_salt(&t.path().join("other")), a);
    // A damaged salt file is replaced.
    std::fs::write(dir.join("phone-key-salt"), b"short").unwrap();
    let b = install_salt(&dir);
    assert_ne!(b, a);
    assert_eq!(install_salt(&dir), b);
}

/// R-L4 / S-L3: a phone that comes back with the same key (perhaps
/// another device made to look like it) is not sent to until the user
/// agrees again, in a dialog of the system naming the phone.
#[test]
fn a_reconnected_phone_destination_is_confirmed_again() {
    let t = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let tx = Mutex::new(tx);
    let emit: Emit = Arc::new(move |name, v| {
        if name == EV_TRANSFER_END {
            let _ = tx.lock().unwrap().send(v);
        }
    });
    let journal = t.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let phone = MockPhone::new();
    let key = phone.add_galaxy();
    let backend: Arc<dyn PhoneBackend> = Arc::new(phone.clone());
    let say_yes = Arc::new(AtomicBool::new(true));
    let asked: Asked = Arc::default();
    let confirm: Confirm = {
        let (say_yes, asked) = (Arc::clone(&say_yes), Arc::clone(&asked));
        Arc::new(move |q: &Confirmation| {
            asked.lock().unwrap().push(q.clone());
            say_yes.load(Ordering::SeqCst)
        })
    };
    let app = Arc::new(
        App::new(journal, emit)
            .with_phones(Arc::clone(&backend))
            .with_confirm(confirm),
    );
    app.set_phones(backend.devices());
    let src = music(t.path(), "src", &["one"]);
    app.grant(std::slice::from_ref(&src));
    app.add_paths(&[src]).unwrap();
    let top = app.phone_browse(&format!("phone:{key}"), None).unwrap();
    app.phone_set_destination(top.folder.as_deref().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(asked.lock().unwrap().len(), 1);

    // Unplugged, and something with the same key is plugged in.
    phone.unplug(&key);
    app.set_phones(backend.devices());
    assert_eq!(phone.add_galaxy(), key);
    app.set_phones(backend.devices());
    say_yes.store(false, Ordering::SeqCst);
    let mut req = request();
    req.playlist = false;
    let e = app.start(req).unwrap_err();
    assert_eq!(e.code, "QFO-E111");
    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        assert!(asked[1].message.contains("Galaxy S24"), "{asked:?}");
        assert!(asked[1].message.contains("connected again"), "{asked:?}");
    }
    assert!(phone
        .files(&key, STORAGE, "")
        .iter()
        .all(|f| f.name != "one.mp3"));
    assert_eq!(phone.uploaded(&key), 0);

    // Agreed: sent, and not asked again while it stays connected.
    say_yes.store(true, Ordering::SeqCst);
    app.start(req).unwrap();
    let end = rx.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    assert_eq!(asked.lock().unwrap().len(), 3);
    req.conflict = ConflictPolicy::KeepBoth;
    app.start(req).unwrap();
    let end = rx.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    assert_eq!(asked.lock().unwrap().len(), 3);
}

/// The activity log follows a whole session (a phone, files added, a
/// transfer, an error) and never shows the names involved; Copy gets
/// exactly the previewed text, and Save writes the same scrubbed text.
#[test]
fn the_activity_log_records_a_session_and_hides_names() {
    use qfo_log::Severity;
    let t = tempfile::tempdir().unwrap();
    let (app, _phone, key, rx) = phone_app(t.path());
    app.log().set_debug(true);
    let src = music(t.path(), "Secret Album", &["Hidden One", "Hidden Two"]);
    app.grant(std::slice::from_ref(&src));
    app.add_paths(std::slice::from_ref(&src)).unwrap();
    app.sort(SortKey::FileName, false);
    let dest = t.path().join("Private Dest");
    std::fs::create_dir_all(&dest).unwrap();
    app.grant(std::slice::from_ref(&dest));
    app.set_destination(&dest).unwrap();
    app.start(request()).unwrap();
    let end = rx.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    let missing = t.path().join("Gone Folder");
    let e = app.add_paths(std::slice::from_ref(&missing)).unwrap_err();
    app.note_error(&e);

    let v = app.log_view(0, false);
    let all: Vec<String> = v
        .lines
        .iter()
        .map(|l| format!("{} {}", l.code.unwrap_or(""), l.text))
        .collect();
    let has = |s: &str| all.iter().any(|l| l.contains(s));
    assert!(
        has("Phone connected: <device-1> (MTP) <device-serial>"),
        "{all:#?}"
    );
    assert!(has("Added 2 files from "), "{all:#?}");
    assert!(has("Sorted by file name (2 tracks)"), "{all:#?}");
    assert!(has("Transfer started: 2 files to "), "{all:#?}");
    assert!(has("File 1: copied and verified <file-"), "{all:#?}");
    assert!(has("Read back: 2 files checked"), "{all:#?}");
    assert!(has("QFO-E107 QFO only uses files"), "{all:#?}");

    let secrets = [
        "Secret Album",
        "Hidden One",
        "Hidden Two",
        "Private Dest",
        "Galaxy S24",
        "MOCKSERIAL",
        key.as_str(),
    ];
    let tmp = t.path().file_name().unwrap().to_string_lossy().into_owned();
    let p = app.log_preview(false, &Severity::ALL);
    for s in secrets.iter().copied().chain([tmp.as_str()]) {
        assert!(!p.export.text.contains(s), "{s} in\n{}", p.export.text);
    }
    assert!(p.export.hidden > 5);
    assert_eq!(
        app.log_copy_text(p.id + 1, false).unwrap_err().code,
        "QFO-E199"
    );
    assert_eq!(app.log_copy_text(p.id, false).unwrap(), p.export.text);
    // Once only, and not with the names switch the other way (R6, P-L4).
    assert_eq!(app.log_copy_text(p.id, false).unwrap_err().code, "QFO-E199");
    let p2 = app.log_preview(false, &Severity::ALL);
    let e = app.log_copy_text(p2.id, true).unwrap_err();
    assert!(
        e.message.to_string().contains("Include full file names"),
        "{e:?}"
    );

    // Saved: the same scrubbed text (with the debug entries left out).
    let out = t.path().join("saved-log.txt");
    let saved = app
        .log_save(
            &out,
            false,
            &[Severity::Info, Severity::Warning, Severity::Error],
        )
        .unwrap();
    let text = std::fs::read_to_string(&out).unwrap();
    assert_eq!(saved.bytes, text.len());
    assert!(!text.contains("DEBUG"));
    for s in secrets.iter().copied().chain([tmp.as_str()]) {
        assert!(!text.contains(s), "{s} in\n{text}");
    }
    // Full names: file and folder names show; the phone and serial do not.
    let full = app.log_preview(true, &Severity::ALL).export.text;
    assert!(full.contains("Hidden One"), "{full}");
    for s in ["Galaxy S24", "MOCKSERIAL", key.as_str()] {
        assert!(!full.contains(s), "{s} in\n{full}");
    }

    app.log_clear();
    assert_eq!(app.log_view(0, false).lines.len(), 0);
    app.log_set_debug(false);
    assert!(!app.log().debug());
    assert_eq!(app.log_view(0, false).lines[0].text, "Debug logging off");
}

/// Upgrade data test: a session saved by the earliest QFO (session format 1
/// beside a queue file in the earliest queue format, see
/// `crates/qfo-core/tests/fixtures/upgrade/`) is restored by today's app with
/// nothing lost, and its transfer still runs.
#[test]
fn the_earliest_saved_session_is_restored_and_still_transfers() {
    let t = tempfile::tempdir().unwrap();
    let root = real(t.path());
    let esc = root.to_str().unwrap().replace('\\', "\\\\");
    let journal = root.join("journal");
    let session = root.join("session");
    std::fs::create_dir_all(&journal).unwrap();
    std::fs::create_dir_all(&session).unwrap();
    std::fs::create_dir_all(root.join("dest")).unwrap();
    // A Windows checkout may turn line endings into CRLF.
    let queue = include_str!("../../crates/qfo-core/tests/fixtures/upgrade/queue-v1-earliest.json")
        .replace("\r\n", "\n")
        .replace("@ROOT@", &esc);
    // The fixture's file identity came from another computer (where it was
    // saved, it matched): here it would name a different file.
    let id = ",\n      \"source_id\": {\n        \"dev\": 2049,\n        \"ino\": 1311\n      }";
    assert!(queue.contains(id));
    let queue = queue.replace(id, "");
    std::fs::write(session.join("session-queue.qfo.json"), queue).unwrap();
    let saved = include_str!("../../crates/qfo-core/tests/fixtures/upgrade/session-v1.json")
        .replace("@ROOT@", &esc);
    std::fs::write(session.join("session.json"), saved).unwrap();
    for (i, f) in [
        "music/Night Drive/CD1/track 1.mp3",
        "music/Night Drive/CD1/track 10.mp3",
        "music/Voice memos/Voice memo 12.wav",
    ]
    .iter()
    .enumerate()
    {
        let p = root.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut bytes = MP3.to_vec();
        bytes.extend_from_slice(format!("unique {i}").as_bytes());
        std::fs::write(p, bytes).unwrap();
    }

    let (tx, rx) = mpsc::channel::<serde_json::Value>();
    let emit: Emit = Arc::new(move |name, v| {
        if name == EV_TRANSFER_END {
            let _ = tx.send(v);
        }
    });
    let app = Arc::new(App::new(journal, emit).with_session_dir(session));
    let s = app.restore_session().expect("the old session is restored");
    assert_eq!(s.state.name, "Road trip");
    assert_eq!(s.state.order, [1, 3, 2], "the saved order is kept");
    assert_eq!(s.destination.as_ref().unwrap().folder, "dest");
    assert_eq!(s.unfinished, None);
    let req = s.request.expect("the last transfer's options are kept");
    assert_eq!(req, request());
    let rows = app.rows(&s.state.order);
    let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["Ignition", "Tunnel", "Voice memo 12"]);
    assert_eq!(rows[0].album, "Night Drive");
    assert_eq!((rows[0].disc, rows[0].track), (Some(1), Some(1)));
    // The restored session transfers, with the restored options.
    app.start(req).unwrap();
    let end = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(end["outcome"], "finished", "{end}");
    assert_eq!(end["copied"], 3, "{end}");
    assert_eq!(end["verify"]["ok"], true, "{end}");
}
