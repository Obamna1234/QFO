//! What the app writes to the activity log: devices coming and going,
//! files added, transfers, and every error the interface is shown. Paths,
//! names and device details go in as typed fields, so the log's scrubber
//! hides them before anything is shown or copied.

use crate::dto::{CmdError, SortKey, TransferEnd, TransferRequest};
use qfo_core::events::{Event, EventSink};
use qfo_core::OrderMethod;
use qfo_devices::phone::{PhoneInfo, PhoneState};
use qfo_devices::{Volume, VolumeKind};
use qfo_log::core_events::{entry_for, known_code};
use qfo_log::{Entry, Log};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The most scan issues logged one by one for one add.
const MAX_SCAN_ISSUES: usize = 50;

fn kind_text(k: VolumeKind) -> &'static str {
    match k {
        VolumeKind::Home => "this computer",
        VolumeKind::Internal => "internal disk",
        VolumeKind::Removable => "USB drive or card",
        VolumeKind::External => "external drive",
        VolumeKind::Phone => "phone",
    }
}

/// Entries for drives that appeared or went away.
pub fn volume_changes(old: &[Volume], new: &[Volume]) -> Vec<Entry> {
    let mut out = Vec::new();
    for v in new {
        if old.iter().any(|o| o.id == v.id) {
            continue;
        }
        let e = match v.kind {
            VolumeKind::Home | VolumeKind::Internal => Entry::debug(),
            _ => Entry::info(),
        };
        out.push(
            e.t("Drive connected: ")
                .device(v.name.clone())
                .t(" (")
                .t(kind_text(v.kind))
                .t(", ")
                .text(v.fs.clone())
                .t(", ")
                .bytes(v.total_bytes)
                .t(")"),
        );
    }
    for o in old {
        if !new.iter().any(|v| v.id == o.id) {
            out.push(Entry::info().t("Drive removed: ").device(o.name.clone()));
        }
    }
    out
}

fn phone_state_entry(p: &PhoneInfo) -> Option<Entry> {
    let (code, what) = match p.state {
        PhoneState::Ready => return None,
        PhoneState::Busy => (qfo_core::ErrorCode::E120, ": another program is using it"),
        PhoneState::Locked => (
            qfo_core::ErrorCode::E121,
            ": locked, or not in \"File transfer\" mode",
        ),
        PhoneState::NoAccess => (
            qfo_core::ErrorCode::E107,
            ": the system did not let QFO open it",
        ),
        PhoneState::Unsupported => (qfo_core::ErrorCode::E123, ": this device cannot be used"),
        PhoneState::Failed => (qfo_core::ErrorCode::E199, ": it stopped answering"),
    };
    Some(
        Entry::warning()
            .code(code.as_str())
            .t("Phone ")
            .device(p.name.clone())
            .t(what)
            .fix(code.suggested_fix()),
    )
}

/// Entries for phones that appeared, went away or changed state.
pub fn phone_changes(old: &[PhoneInfo], new: &[PhoneInfo]) -> Vec<Entry> {
    let mut out = Vec::new();
    for p in new {
        match old.iter().find(|o| o.key == p.key) {
            None => {
                out.push(
                    Entry::info()
                        .t("Phone connected: ")
                        .device(p.name.clone())
                        .t(" (MTP) ")
                        .serial(p.key.clone()),
                );
                out.extend(phone_state_entry(p));
            }
            Some(o) if o.state != p.state => {
                if p.state == PhoneState::Ready {
                    out.push(Entry::info().t("Phone ready: ").device(p.name.clone()));
                } else {
                    out.extend(phone_state_entry(p));
                }
            }
            Some(_) => {}
        }
    }
    for o in old {
        if !new.iter().any(|p| p.key == o.key) {
            out.push(
                Entry::info()
                    .t("Phone disconnected: ")
                    .device(o.name.clone()),
            );
        }
    }
    out
}

/// The entry for an error the interface is shown: its message's names and
/// paths as fields, its fix as QFO's own text.
pub fn error_entry(e: &CmdError) -> Entry {
    let mut entry = Entry::error().msg(&e.message);
    if let Some(code) = known_code(&e.code) {
        entry = entry.code(code);
    }
    if e.fix.is_empty() {
        entry
    } else {
        entry.fix(e.fix)
    }
}

/// Logs the scan's issues (the first few one by one).
pub struct ScanLog<'a> {
    pub log: &'a Log,
    pub issues: AtomicUsize,
}

impl EventSink for ScanLog<'_> {
    fn emit(&self, event: Event) {
        if let Event::ScanIssue { .. } = event {
            if self.issues.fetch_add(1, Ordering::Relaxed) >= MAX_SCAN_ISSUES {
                return;
            }
        }
        if let Some(e) = entry_for(&event) {
            self.log.record(e);
        }
    }
}

/// "Added 48 files from <folder> (2 skipped)".
pub fn added_entry(from: &[impl AsRef<Path>], added: usize, skipped: usize) -> Entry {
    let mut e = Entry::info().t("Added ").n(added).t(" files from ");
    if let Some(first) = from.first() {
        e = if first.as_ref().is_dir() {
            e.folder_path(first)
        } else {
            e.file_path(first)
        };
    }
    if from.len() > 1 {
        e = e.t(" and ").n(from.len() - 1).t(" more");
    }
    if skipped > 0 {
        e = e.t(" (").n(skipped).t(" skipped)");
    }
    e
}

pub fn sort_entry(key: SortKey, ignore_the: bool, tracks: usize) -> Entry {
    let by = match key {
        SortKey::Auto => "artist › album › disc › track",
        SortKey::Title => "title",
        SortKey::Artist => "artist",
        SortKey::FileName => "file name",
    };
    Entry::info()
        .t("Sorted by ")
        .t(by)
        .t(if ignore_the {
            " (ignoring \"The\")"
        } else {
            ""
        })
        .t(" (")
        .n(tracks)
        .t(" tracks)")
}

fn method_text(m: OrderMethod) -> &'static str {
    match m {
        OrderMethod::NumberedPrefix => "numbered",
        OrderMethod::SequentialTimestamps => "dates",
        OrderMethod::Both => "numbered + dates",
    }
}

pub fn transfer_start_entry(files: usize, dest: &Path, req: &TransferRequest) -> Entry {
    Entry::info()
        .t("Transfer started: ")
        .n(files)
        .t(" files to ")
        .folder_path(dest)
        .t(" · ")
        .t(method_text(req.method))
        .t(if req.verify {
            ", verify on"
        } else {
            ", verify off"
        })
        .t(if req.playlist { ", playlist on" } else { "" })
}

pub fn transfer_end_entry(end: &TransferEnd) -> Option<Entry> {
    match (end.outcome, &end.verify) {
        ("finished", Some(v)) if v.ok && v.other_audio > 0 => Some(
            Entry::warning()
                .code(qfo_core::ErrorCode::E117.as_str())
                .t("Read back: ")
                .n(v.checked)
                .t(" files checked, ")
                .n(v.hashes_matched)
                .t(" checksums matched, order kept; ")
                .n(v.other_audio)
                .t(" other audio files in the folder are mixed in")
                .fix(qfo_core::ErrorCode::E117.suggested_fix()),
        ),
        ("finished", Some(v)) if v.ok => Some(
            Entry::info()
                .t("Read back: ")
                .n(v.checked)
                .t(" files checked, ")
                .n(v.hashes_matched)
                .t(" checksums matched, order kept"),
        ),
        ("finished", Some(v)) => Some(
            Entry::error()
                .code(qfo_core::ErrorCode::E108.as_str())
                .t("Read back found ")
                .n(v.problems)
                .t(" problems in ")
                .n(v.checked)
                .t(" files")
                .fix(qfo_core::ErrorCode::E108.suggested_fix()),
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::VerifyDto;
    use qfo_log::ScrubContext;
    use std::path::PathBuf;

    fn vol(id: &str, name: &str, kind: VolumeKind) -> Volume {
        Volume {
            id: id.into(),
            name: name.into(),
            mount: PathBuf::from("/media/bob").join(name),
            fs: "exfat".into(),
            total_bytes: 32_000_000_000,
            free_bytes: 1,
            kind,
        }
    }

    fn phone(key: &str, state: PhoneState) -> PhoneInfo {
        PhoneInfo {
            key: key.into(),
            name: "Bob's Galaxy".into(),
            manufacturer: "Samsung".into(),
            model: "S24".into(),
            state,
            storages: Vec::new(),
        }
    }

    fn texts(log: &Log) -> Vec<String> {
        log.view(0, false)
            .lines
            .into_iter()
            .map(|l| l.text)
            .collect()
    }

    #[test]
    fn devices_coming_and_going_are_logged_without_names() {
        let log = Log::new(ScrubContext::new(&["/home/bob"], &["bob"]));
        let a = vec![vol("1", "Macintosh HD", VolumeKind::Home)];
        let b = vec![
            vol("1", "Macintosh HD", VolumeKind::Home),
            vol("2", "SANDISK USB", VolumeKind::Removable),
        ];
        for e in volume_changes(&a, &b)
            .into_iter()
            .chain(volume_changes(&b, &a))
        {
            log.record(e);
        }
        // A made-up 32-hex-digit phone key, built so it does not look like a
        // credential to secret scanners.
        let key = format!("{:032x}", 0x0123_4567_89ab_cdef_u128);
        let p0 = vec![phone(&key, PhoneState::Locked)];
        let p1 = vec![phone(&key, PhoneState::Ready)];
        for e in phone_changes(&[], &p0)
            .into_iter()
            .chain(phone_changes(&p0, &p1))
            .chain(phone_changes(&p1, &[]))
        {
            log.record(e);
        }
        assert_eq!(
            texts(&log),
            [
                "Drive connected: <device-1> (USB drive or card, exfat, 32 GB)",
                "Drive removed: <device-1>",
                "Phone connected: <device-2> (MTP) <device-serial>",
                "Phone <device-2>: locked, or not in \"File transfer\" mode",
                "Phone ready: <device-2>",
                "Phone disconnected: <device-2>",
            ]
        );
        let v = log.view(0, false);
        assert_eq!(v.lines[3].code, Some("QFO-E121"));
    }

    #[test]
    fn errors_keep_only_qfo_codes() {
        let log = Log::new(ScrubContext::default());
        log.record(error_entry(&CmdError::new(
            "QFO-E104",
            qfo_core::Msg::new()
                .t("no space on ")
                .file_path("/media/bob/USB/a.mp3"),
            "Free up space.",
        )));
        log.record(error_entry(&CmdError::new("QFO-E999\nforged", "x", "")));
        let v = log.view(0, false);
        assert_eq!(v.lines[0].code, Some("QFO-E104"));
        assert_eq!(
            v.lines[0].text,
            "no space on /media/<USER>/<device-1>/<file-1>.mp3"
        );
        assert_eq!(v.lines[0].fix.as_deref(), Some("Free up space."));
        assert_eq!(v.lines[1].code, None);
        assert_eq!(v.lines[1].fix, None);
    }

    /// C1-M4: a read-back with other audio files in the folder is not
    /// logged as plain success.
    #[test]
    fn a_mixed_folder_is_logged_as_a_warning() {
        let end = |other_audio| TransferEnd {
            run: 1,
            outcome: "finished",
            error: None,
            copied: 3,
            already_there: 0,
            done_before: 0,
            skipped: 0,
            bytes: 1,
            verify: Some(VerifyDto {
                ok: true,
                checked: 3,
                hashes_matched: 3,
                problems: 0,
                other_audio,
            }),
        };
        let log = Log::new(ScrubContext::default());
        log.record(transfer_end_entry(&end(0)).unwrap());
        log.record(transfer_end_entry(&end(5)).unwrap());
        let t = texts(&log);
        assert!(t[0].ends_with("order kept"), "{t:?}");
        assert!(
            t[1].ends_with("order kept; 5 other audio files in the folder are mixed in"),
            "{t:?}"
        );
        assert_eq!(log.view(0, false).lines[1].code, Some("QFO-E117"));
    }
}
