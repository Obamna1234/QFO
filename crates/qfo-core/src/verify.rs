//! Reading the destination back after a transfer: are all files there with
//! the right contents, and will players see them in the chosen order?

use crate::audio::has_audio_extension;
use crate::destfs::{DestFs, ReadBack};
use crate::journal::{EntryStatus, Journal};
use crate::naming::{fold_key, natural_key};
use crate::transfer::hash_reader;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::SystemTime;
use unicode_normalization::UnicodeNormalization;

/// What went wrong for one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "problem", rename_all = "snake_case")]
pub enum VerifyProblem {
    Missing {
        index: usize,
        name: String,
    },
    SizeMismatch {
        index: usize,
        name: String,
    },
    HashMismatch {
        index: usize,
        name: String,
    },
    Unreadable {
        index: usize,
        name: String,
    },
    /// Sorting by name (the given way) does not give queue order; `index` is
    /// the first queue position that is out of place.
    NameOrder {
        how: &'static str,
        index: usize,
    },
    /// Modification times do not rise in queue order at `index`.
    TimeOrder {
        index: usize,
    },
    /// The transfer has not finished: `pending` files are not copied yet
    /// (finding N4). Only the files already copied were checked.
    Unfinished {
        pending: usize,
    },
    /// The destination folder could not be listed.
    CannotList {
        message: String,
    },
}

/// The result of [`verify_destination`].
#[derive(Debug, Clone, Default, Serialize)]
pub struct VerifyReport {
    pub checked: usize,
    pub hashes_matched: usize,
    /// Matched hashes whose bytes were read from the device rather than the
    /// OS cache (see [`crate::destfs::ReadBack`]).
    pub read_from_device: usize,
    /// Audio files in the destination folder that are not part of this
    /// transfer (an earlier transfer's set, or anything else). They are not a
    /// problem with the transferred files, but a player that plays the
    /// folder mixes them into the order, so "in order" is only true for
    /// the transferred files (finding C1-M4).
    pub other_audio: usize,
    pub problems: Vec<VerifyProblem>,
}

impl VerifyReport {
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }

    /// Whether the transferred files are in order and are the only audio
    /// files in the folder, so the whole folder plays in the chosen order.
    pub fn folder_in_order(&self) -> bool {
        self.ok() && self.other_audio == 0
    }
}

/// How many audio files in `listing` have names not in `ours` (keys made
/// with [`fold_key`]): what a player would mix into the transferred files.
fn count_other_audio(listing: &[crate::destfs::ListedFile], ours: &HashSet<String>) -> usize {
    listing
        .iter()
        .filter(|f| has_audio_extension(Path::new(&f.name)) && !ours.contains(&fold_key(&f.name)))
        .count()
}

fn first_out_of_order<K: Ord>(keys: &[K]) -> Option<usize> {
    keys.windows(2).position(|w| w[0] >= w[1]).map(|p| p + 1)
}

/// Checks the destination against a transfer's journal:
/// (a) every file is present with the recorded size and BLAKE3 hash;
/// (b) for numbered prefixes, name order (byte order, case-insensitive order
///     and natural order) equals queue order; for timestamps, modification
///     times rise strictly in queue order.
///
/// A journal of a transfer that has not finished is never "ok": the report
/// then has an [`VerifyProblem::Unfinished`] problem with the number of
/// files not copied yet.
pub fn verify_destination(journal: &Journal, fs: &dyn DestFs) -> VerifyReport {
    let mut report = VerifyReport::default();
    let pending = journal
        .entries
        .iter()
        .filter(|e| !matches!(e.status, EntryStatus::Done | EntryStatus::Skipped))
        .count();
    if !journal.completed || pending > 0 {
        report.problems.push(VerifyProblem::Unfinished { pending });
    }
    let listing = match fs.list(&journal.dest_dir) {
        Ok(l) => l,
        Err(e) => {
            report.problems.push(VerifyProblem::CannotList {
                message: e.to_string(),
            });
            return report;
        }
    };
    let ours: HashSet<String> = journal
        .entries
        .iter()
        .map(|e| fold_key(e.final_name.as_deref().unwrap_or(&e.planned_name)))
        .collect();
    report.other_audio = count_other_audio(&listing, &ours);
    // Keyed by NFC, because some file systems store names decomposed (NFD).
    let by_name: HashMap<String, &crate::destfs::ListedFile> = listing
        .iter()
        .map(|f| (f.name.nfc().collect(), f))
        .collect();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut names: Vec<&str> = Vec::new();
    let mut times: Vec<(usize, Option<SystemTime>)> = Vec::new();

    for e in &journal.entries {
        if !matches!(e.status, EntryStatus::Done | EntryStatus::Skipped) {
            continue;
        }
        let name = e.final_name.as_deref().unwrap_or(&e.planned_name);
        report.checked += 1;
        let Some(listed) = by_name.get(&name.nfc().collect::<String>()) else {
            report.problems.push(VerifyProblem::Missing {
                index: e.index,
                name: name.to_string(),
            });
            continue;
        };
        names.push(name);
        times.push((e.index, listed.modified));
        let Some(expected) = &e.hash else { continue };
        if listed.size != e.size {
            report.problems.push(VerifyProblem::SizeMismatch {
                index: e.index,
                name: name.to_string(),
            });
            continue;
        }
        match fs
            .open_verify(&journal.dest_dir.join(&listed.name))
            .and_then(|mut v| hash_reader(&mut v.reader, &mut buf).map(|h| (h, v.read_back)))
        {
            Ok((h, rb)) if h.to_hex().as_str() == expected => {
                report.hashes_matched += 1;
                if rb == ReadBack::Device {
                    report.read_from_device += 1;
                }
            }
            Ok(_) => report.problems.push(VerifyProblem::HashMismatch {
                index: e.index,
                name: name.to_string(),
            }),
            Err(_) => report.problems.push(VerifyProblem::Unreadable {
                index: e.index,
                name: name.to_string(),
            }),
        }
    }

    let index_at = |pos: usize| times.get(pos).map(|t| t.0).unwrap_or(pos);
    if journal.method.renames() {
        let bytes: Vec<&[u8]> = names.iter().map(|n| n.as_bytes()).collect();
        if let Some(p) = first_out_of_order(&bytes) {
            report.problems.push(VerifyProblem::NameOrder {
                how: "byte",
                index: index_at(p),
            });
        }
        let folded: Vec<String> = names.iter().map(|n| fold_key(n)).collect();
        if let Some(p) = first_out_of_order(&folded) {
            report.problems.push(VerifyProblem::NameOrder {
                how: "case_insensitive",
                index: index_at(p),
            });
        }
        let natural: Vec<_> = names.iter().map(|n| natural_key(n)).collect();
        if let Some(p) = first_out_of_order(&natural) {
            report.problems.push(VerifyProblem::NameOrder {
                how: "natural",
                index: index_at(p),
            });
        }
    }
    if journal.method.sets_times() {
        for w in times.windows(2) {
            match (w[0].1, w[1].1) {
                (Some(a), Some(b)) if a < b => {}
                _ => {
                    report
                        .problems
                        .push(VerifyProblem::TimeOrder { index: w[1].0 });
                    break;
                }
            }
        }
    }
    report
}
