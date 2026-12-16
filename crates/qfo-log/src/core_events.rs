//! Log entries for the core's events and errors.

use crate::entry::{Entry, Severity};
use qfo_core::destfs::ReadBack;
use qfo_core::events::{Event, ScanIssueKind};
use qfo_core::ErrorCode;

/// The code and suggested fix for a scan issue, and whether it is only
/// worth a debug entry.
pub fn scan_issue_code(kind: ScanIssueKind) -> (&'static str, &'static str, &'static str, bool) {
    use ScanIssueKind as K;
    match kind {
        K::LinkOutsideRoots => (
            "QFO-W201",
            "Skipped a link that points outside the chosen folders: ",
            "Add the folder the link points to, if you want those files.",
            true,
        ),
        K::LinkLoop => (
            "QFO-W202",
            "Skipped a link that loops back: ",
            "Nothing to do: the files are added once.",
            true,
        ),
        K::BrokenLink => (
            "QFO-W203",
            "Skipped a broken link: ",
            "The file it pointed to was moved or deleted.",
            false,
        ),
        K::Unreadable => (
            "QFO-W204",
            "Could not read ",
            "Check that you can open the file, and that its drive is still connected.",
            false,
        ),
        K::NotAudio => (
            "QFO-W205",
            "Not an audio file (skipped): ",
            "Only music files are added.",
            true,
        ),
        K::Duplicate => (
            "QFO-W206",
            "Skipped a duplicate: ",
            "Nothing to do: each file is added once.",
            true,
        ),
        K::TooDeep => (
            "QFO-W207",
            "Folders nested too deep (skipped): ",
            "Add the inner folder directly.",
            false,
        ),
        K::TooManyFiles => (
            "QFO-W208",
            "Stopped adding at the file limit: ",
            "Add fewer folders at a time.",
            false,
        ),
        K::Missing => (
            "QFO-W209",
            "Not found: ",
            "Reconnect the drive, or choose the files again.",
            false,
        ),
        K::NotLocal => (
            "QFO-W210",
            "Network path left out: ",
            "Copy the music onto this computer first.",
            false,
        ),
        K::TagsUnreadable => (
            "QFO-W211",
            "Tags could not be read, the file name is used: ",
            "Fix the file's tags in a tag editor to sort it by album and track.",
            true,
        ),
    }
}

fn read_back_text(r: Option<ReadBack>) -> &'static str {
    match r {
        Some(ReadBack::Device) => " (read back from the device)",
        Some(ReadBack::MaybeCached) => " (read back, possibly from the cache)",
        None => "",
    }
}

/// An error code's suggested fix.
pub fn fix_for(code: ErrorCode) -> &'static str {
    code.suggested_fix()
}

/// QFO's own code for a code string from elsewhere (`None` if unknown).
pub fn known_code(code: &str) -> Option<&'static str> {
    ErrorCode::parse(code).map(ErrorCode::as_str)
}

/// The entry for a core event (`None` for progress ticks).
pub fn entry_for(e: &Event) -> Option<Entry> {
    Some(match e {
        Event::ScanStarted { roots } => Entry::debug().t("Scan started: ").n(*roots).t(" chosen"),
        Event::ScanIssue { kind, path } => {
            let (code, what, fix, minor) = scan_issue_code(*kind);
            let sev = if minor {
                Severity::Debug
            } else {
                Severity::Warning
            };
            Entry::new(sev).code(code).t(what).file_path(path).fix(fix)
        }
        Event::ScanFinished { files, issues } => Entry::debug()
            .t("Scan finished: ")
            .n(*files)
            .t(" files, ")
            .n(*issues)
            .t(" skipped"),
        Event::TransferStarted {
            files,
            total_bytes,
            resume_from,
            ..
        } => {
            let e = Entry::info()
                .t("Copying ")
                .n(*files)
                .t(" files (")
                .bytes(*total_bytes)
                .t(")");
            if *resume_from > 0 {
                e.t(", resuming at file ").n(resume_from + 1)
            } else {
                e
            }
        }
        Event::PartCleanedUp { name } => Entry::info()
            .t("Removed a leftover partial file: ")
            .file(name.clone()),
        Event::JournalDamaged { message, backup } => {
            let e = Entry::warning()
                .code(ErrorCode::E113.as_str())
                .t("Resume record damaged, starting afresh: ")
                .msg(message);
            let e = match backup {
                Some(b) => e.t(" (kept as ").file(b.clone()).t(")"),
                None => e,
            };
            e.fix(fix_for(ErrorCode::E113))
        }
        Event::FileStarted { index, name, size } => Entry::debug()
            .t("File ")
            .n(index + 1)
            .t(": copying ")
            .file(name.clone())
            .t(" (")
            .bytes(*size)
            .t(")"),
        Event::Progress { .. } => return None,
        Event::FileDone {
            index,
            name,
            verified,
            read_back,
        } => Entry::debug()
            .t("File ")
            .n(index + 1)
            .t(if *verified {
                ": copied and verified "
            } else {
                ": copied "
            })
            .file(name.clone())
            .t(read_back_text(*read_back)),
        Event::FileSkipped {
            index,
            name,
            identical: true,
            ..
        } => Entry::info()
            .t("File ")
            .n(index + 1)
            .t(" already there (the same file, from an earlier transfer): ")
            .file(name.clone()),
        Event::FileSkipped {
            index,
            name,
            reason,
            identical: false,
        } => Entry::warning()
            .t("File ")
            .n(index + 1)
            .t(" skipped: ")
            .file(name.clone())
            .t(": ")
            .msg(reason),
        Event::Paused => Entry::info().t("Transfer paused"),
        Event::Resumed => Entry::info().t("Transfer resumed"),
        Event::PlaylistWritten { name } => Entry::info().t("Playlist written: ").file(name.clone()),
        Event::EarlierFileRemoved { name } => Entry::debug()
            .t("Removed a file from an earlier QFO transfer: ")
            .file(name.clone()),
        Event::TransferFailed {
            code: ErrorCode::E111,
            ..
        } => Entry::info().t("Transfer cancelled. Files already copied are kept."),
        Event::TransferFailed { code, message } => Entry::error()
            .code(code.as_str())
            .t("Transfer stopped: ")
            .msg(message)
            .fix(fix_for(*code)),
        Event::Notice { code, message } => Entry::warning()
            .code(code.as_str())
            .msg(message)
            .fix(fix_for(*code)),
        Event::TransferFinished {
            copied,
            already_there,
            done_before,
            skipped,
            bytes,
        } => Entry::info()
            .t("Transfer finished: ")
            .n(*copied)
            .t(" copied now, ")
            .n(*already_there)
            .t(" already there, ")
            .n(*done_before)
            .t(" copied before the resume, ")
            .n(*skipped)
            .t(" skipped, ")
            .bytes(*bytes)
            .t(" written"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Log, ScrubContext};

    #[test]
    fn every_scan_issue_has_a_distinct_code() {
        use ScanIssueKind as K;
        let all = [
            K::LinkOutsideRoots,
            K::LinkLoop,
            K::BrokenLink,
            K::Unreadable,
            K::NotAudio,
            K::Duplicate,
            K::TooDeep,
            K::TooManyFiles,
            K::Missing,
            K::NotLocal,
            K::TagsUnreadable,
        ];
        let mut seen = std::collections::HashSet::new();
        for k in all {
            let (code, what, fix, _) = scan_issue_code(k);
            assert!(crate::entry::valid_code(code));
            assert!(seen.insert(code));
            assert!(!what.is_empty() && !fix.is_empty());
        }
    }

    #[test]
    fn transfer_events_become_readable_entries() {
        let log = Log::new(ScrubContext::new(&["/home/bob"], &["bob"]));
        log.set_debug(true);
        let events = [
            Event::TransferStarted {
                files: 120,
                total_bytes: 212_000_000,
                resume_from: 47,
                bytes_done: 0,
            },
            Event::FileDone {
                index: 0,
                name: "001 - Neon Harbour.mp3".into(),
                verified: true,
                read_back: Some(ReadBack::Device),
            },
            Event::Progress {
                index: 0,
                file_bytes: 1,
                file_size: 2,
                bytes_done: 1,
                bytes_total: 2,
                bytes_per_sec: 1,
            },
            Event::TransferFailed {
                code: ErrorCode::E104,
                message: qfo_core::Msg::new()
                    .t("no space left on ")
                    .file_path("/media/bob/SANDISK/Music/Neon Harbour.mp3"),
            },
        ];
        for e in &events {
            if let Some(entry) = entry_for(e) {
                log.record(entry);
            }
        }
        let v = log.view(0, false);
        let texts: Vec<&str> = v.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Copying 120 files (212 MB), resuming at file 48",
                "File 1: copied and verified <file-1>.mp3 (read back from the device)",
                "Transfer stopped: no space left on /media/<USER>/<device-1>/Music/<file-2>.mp3",
            ]
        );
        assert_eq!(v.lines[2].code, Some("QFO-E104"));
        assert!(v.lines[2]
            .fix
            .as_deref()
            .unwrap()
            .starts_with("Free up space"));
    }

    #[test]
    fn typed_messages_never_leak_names() {
        // P-M1: names with apostrophes in a plan problem.
        let log = Log::new(ScrubContext::new(&["/home/bob"], &["bob"]));
        for n in [
            "Guns 'n' Roses - Paradise City.mp3",
            "Don't Stop.mp3",
            "'Til Tuesday.flac",
        ] {
            let m = qfo_core::Msg::new()
                .t("the destination check found problems: '")
                .file(n)
                .t("' is larger than 4 GB, which FAT32 cannot store");
            log.record(Entry::error().code("QFO-E115").msg(&m));
        }
        let texts: Vec<String> = log
            .view(0, false)
            .lines
            .into_iter()
            .map(|l| l.text)
            .collect();
        assert_eq!(
            texts,
            [
                "the destination check found problems: '<file-1>.mp3' is larger than 4 GB, which FAT32 cannot store",
                "the destination check found problems: '<file-2>.mp3' is larger than 4 GB, which FAT32 cannot store",
                "the destination check found problems: '<file-3>.flac' is larger than 4 GB, which FAT32 cannot store",
            ]
        );
    }

    #[test]
    fn known_codes_only() {
        assert_eq!(known_code("QFO-E104"), Some("QFO-E104"));
        assert_eq!(known_code("QFO-E104 extra"), None);
    }
}
