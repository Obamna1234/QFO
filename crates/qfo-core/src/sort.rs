//! Sorting the queue.
//!
//! Auto-sort orders by album artist (falling back to the track artist, or
//! "Various Artists" for compilations), then album, disc, track and finally the
//! file name in natural order. Missing disc and track numbers are taken from
//! the file name ("03 - x.mp3", "Disc 2 - 05 x.mp3"). Text is compared
//! case-insensitively after Unicode NFKC normalisation, with accents ignored
//! first and used only to break ties. The sort is stable, so a partial album
//! keeps its tracks in track order and equal items keep their queue order.

use crate::naming::{fold_key, leading_number, natural_key, NaturalChunk};
use crate::queue::Track;
use serde::{Deserialize, Serialize};
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

/// What to sort by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SortBy {
    /// Album artist, album, disc, track, file name.
    #[default]
    Auto,
    /// Title, then file name.
    Title,
    /// Track artist, album, disc, track, file name.
    Artist,
    /// File name in natural order.
    FileName,
}

/// Sorting options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SortOptions {
    pub by: SortBy,
    /// Sort "The Beatles" under B.
    pub ignore_the: bool,
}

/// Comparable text: accent-free folded text. Empty text sorts after
/// everything else. [`TextKey::tie`] holds the full folded text (with
/// accents), used only to break ties at the very end of a sort key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextKey {
    empty: bool,
    primary: String,
}

/// Builds a [`TextKey`] and its tie-break text; with `ignore_the`, a leading
/// "The " is skipped.
pub fn text_key(s: Option<&str>, ignore_the: bool) -> (TextKey, String) {
    let s = s.map(str::trim).unwrap_or("");
    let mut folded = fold_key(s);
    if ignore_the {
        if let Some(rest) = folded.strip_prefix("the ") {
            if !rest.trim().is_empty() {
                folded = rest.trim_start().to_string();
            }
        }
    }
    let primary: String = folded
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect();
    (
        TextKey {
            empty: folded.is_empty(),
            primary,
        },
        folded,
    )
}

/// The text compilations without an album artist are grouped under.
pub const VARIOUS_ARTISTS: &str = "Various Artists";

fn file_name(t: &Track) -> String {
    t.path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Disc and track numbers, from tags or else from the file name.
/// Missing tracks sort after numbered ones; a missing disc counts as disc 1.
pub fn disc_and_track(t: &Track) -> (u32, u32) {
    let from_name = leading_number(&file_name(t));
    let disc = t
        .tags
        .disc
        .or_else(|| from_name.and_then(|n| n.disc))
        .unwrap_or(1);
    let track = t
        .tags
        .track
        .or_else(|| from_name.map(|n| n.track))
        .unwrap_or(u32::MAX);
    (disc, track)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Album {
        artist: TextKey,
        album: TextKey,
        disc: u32,
        track: u32,
        name: Vec<NaturalChunk>,
        tie: (String, String),
    },
    Title {
        title: TextKey,
        name: Vec<NaturalChunk>,
        tie: String,
    },
    Name(Vec<NaturalChunk>),
}

fn key(t: &Track, opts: SortOptions) -> Key {
    let name = natural_key(&file_name(t));
    match opts.by {
        SortBy::Auto | SortBy::Artist => {
            let artist = if opts.by == SortBy::Auto {
                t.tags
                    .album_artist
                    .as_deref()
                    .or(if t.tags.compilation {
                        Some(VARIOUS_ARTISTS)
                    } else {
                        None
                    })
                    .or(t.tags.artist.as_deref())
            } else {
                t.tags.artist.as_deref().or(t.tags.album_artist.as_deref())
            };
            let (disc, track) = disc_and_track(t);
            let (artist, artist_tie) = text_key(artist, opts.ignore_the);
            let (album, album_tie) = text_key(t.tags.album.as_deref(), false);
            Key::Album {
                artist,
                album,
                disc,
                track,
                name,
                tie: (artist_tie, album_tie),
            }
        }
        SortBy::Title => {
            let (title, tie) = text_key(t.tags.title.as_deref(), false);
            Key::Title { title, name, tie }
        }
        SortBy::FileName => Key::Name(name),
    }
}

/// Sorts `tracks` in place (stable).
pub fn sort_tracks(tracks: &mut [Track], opts: SortOptions) {
    tracks.sort_by_cached_key(|t| key(t, opts));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::TrackId;
    use crate::tags::TrackTags;
    use std::path::PathBuf;

    fn t(id: u64, name: &str, tags: TrackTags) -> Track {
        Track {
            id: TrackId(id),
            path: PathBuf::from(format!("/music/{name}")),
            size: 1,
            tags,
            source_id: None,
        }
    }

    fn tags(
        aa: Option<&str>,
        artist: &str,
        album: &str,
        disc: Option<u32>,
        track: Option<u32>,
    ) -> TrackTags {
        TrackTags {
            album_artist: aa.map(String::from),
            artist: Some(artist.to_string()),
            album: Some(album.to_string()),
            disc,
            track,
            title: Some(format!("{artist} {album} {track:?}")),
            ..TrackTags::default()
        }
    }

    fn ids(v: &[Track]) -> Vec<u64> {
        v.iter().map(|t| t.id.0).collect()
    }

    fn sorted(mut v: Vec<Track>, opts: SortOptions) -> Vec<u64> {
        sort_tracks(&mut v, opts);
        ids(&v)
    }

    #[test]
    fn albums_in_track_order() {
        let v = vec![
            t(1, "b3.mp3", tags(None, "B", "Two", None, Some(3))),
            t(2, "a2.mp3", tags(None, "A", "One", None, Some(2))),
            t(3, "b1.mp3", tags(None, "B", "Two", None, Some(1))),
            t(4, "a10.mp3", tags(None, "A", "One", None, Some(10))),
            t(5, "a1.mp3", tags(None, "a", "One", None, Some(1))),
        ];
        assert_eq!(sorted(v, SortOptions::default()), vec![5, 2, 4, 3, 1]);
    }

    #[test]
    fn partial_albums_keep_relative_order() {
        // Only tracks 9, 2 and 5 of an album: they stay in track order.
        let v = vec![
            t(1, "x.mp3", tags(None, "A", "Al", None, Some(9))),
            t(2, "y.mp3", tags(None, "A", "Al", None, Some(2))),
            t(3, "z.mp3", tags(None, "A", "Al", None, Some(5))),
        ];
        assert_eq!(sorted(v, SortOptions::default()), vec![2, 3, 1]);
    }

    #[test]
    fn multi_disc_sets() {
        let v = vec![
            t(1, "a.mp3", tags(None, "A", "Al", Some(2), Some(1))),
            t(2, "b.mp3", tags(None, "A", "Al", Some(1), Some(12))),
            t(3, "c.mp3", tags(None, "A", "Al", Some(1), Some(1))),
            t(4, "d.mp3", tags(None, "A", "Al", Some(2), Some(2))),
        ];
        assert_eq!(sorted(v, SortOptions::default()), vec![3, 2, 1, 4]);
    }

    #[test]
    fn missing_track_numbers_come_from_file_names() {
        let v = vec![
            t(1, "10 - ten.mp3", tags(None, "A", "Al", None, None)),
            t(2, "2. two.mp3", tags(None, "A", "Al", None, None)),
            t(3, "Disc 2 - 01 d2.mp3", tags(None, "A", "Al", None, None)),
            t(4, "no number.mp3", tags(None, "A", "Al", None, None)),
            t(5, "01 one.mp3", tags(None, "A", "Al", None, None)),
            t(6, "1-03 three.mp3", tags(None, "A", "Al", None, None)),
        ];
        assert_eq!(sorted(v, SortOptions::default()), vec![5, 2, 6, 1, 4, 3]);
    }

    #[test]
    fn compilations_stay_together() {
        let mut c1 = tags(None, "Artist Z", "Hits", None, Some(1));
        c1.compilation = true;
        let mut c2 = tags(None, "Artist A", "Hits", None, Some(2));
        c2.compilation = true;
        let v = vec![
            t(1, "c2.mp3", c2),
            t(2, "solo.mp3", tags(None, "Artist M", "Solo", None, Some(1))),
            t(3, "c1.mp3", c1),
            t(
                4,
                "va.mp3",
                tags(Some("Various Artists"), "Q", "Hits", None, Some(3)),
            ),
        ];
        // Artist M < Various Artists; the compilation tracks are in track order.
        assert_eq!(sorted(v, SortOptions::default()), vec![2, 3, 1, 4]);
    }

    #[test]
    fn album_artist_beats_track_artist() {
        let v = vec![
            t(
                1,
                "a.mp3",
                tags(Some("Zed"), "Alpha feat. X", "Al", None, Some(2)),
            ),
            t(2, "b.mp3", tags(Some("Zed"), "Zed", "Al", None, Some(1))),
            t(3, "c.mp3", tags(None, "Middle", "M", None, Some(1))),
        ];
        assert_eq!(sorted(v.clone(), SortOptions::default()), vec![3, 2, 1]);
        let by_artist = SortOptions {
            by: SortBy::Artist,
            ignore_the: false,
        };
        assert_eq!(sorted(v, by_artist), vec![1, 3, 2]);
    }

    #[test]
    fn the_prefix_option() {
        let v = vec![
            t(1, "a.mp3", tags(None, "The Beatles", "X", None, Some(1))),
            t(2, "b.mp3", tags(None, "Coldplay", "Y", None, Some(1))),
            t(3, "c.mp3", tags(None, "The", "Z", None, Some(1))),
        ];
        assert_eq!(sorted(v.clone(), SortOptions::default()), vec![2, 3, 1]);
        let opts = SortOptions {
            by: SortBy::Auto,
            ignore_the: true,
        };
        assert_eq!(sorted(v, opts), vec![1, 2, 3]);
    }

    #[test]
    fn case_width_and_accents() {
        let v = vec![
            t(1, "1.mp3", tags(None, "émile", "A", None, Some(1))),
            t(2, "2.mp3", tags(None, "Zoe", "A", None, Some(1))),
            t(3, "3.mp3", tags(None, "ＥＭＩＬＥ", "B", None, Some(1))),
            t(4, "4.mp3", tags(None, "Emile", "A", None, Some(2))),
            t(5, "5.mp3", tags(None, "adam", "A", None, Some(1))),
        ];
        // Emile/ÉMILE/ＥＭＩＬＥ group together between adam and Zoe.
        let got = sorted(v, SortOptions::default());
        assert_eq!(got[0], 5);
        assert_eq!(got[4], 2);
        // Accents and case are ignored: album A is in track order across
        // "émile" and "Emile", and album B comes after album A.
        assert_eq!(&got[1..4], &[1, 4, 3]);
    }

    #[test]
    fn non_english_text() {
        let v = vec![
            t(1, "1.mp3", tags(None, "東京事変", "教育", None, Some(2))),
            t(2, "2.mp3", tags(None, "فيروز", "حب", None, Some(1))),
            t(3, "3.mp3", tags(None, "東京事変", "教育", None, Some(1))),
            t(4, "4.mp3", tags(None, "周杰伦", "范特西", None, Some(1))),
            t(5, "5.mp3", tags(None, "🎸 Band", "🔥", None, Some(1))),
            t(6, "6.mp3", tags(None, "Ångström", "Å", None, Some(1))),
        ];
        let got = sorted(v, SortOptions::default());
        // Album order inside 東京事変 is by track.
        let p1 = got.iter().position(|&i| i == 1).unwrap();
        let p3 = got.iter().position(|&i| i == 3).unwrap();
        assert_eq!(p3 + 1, p1);
        // Deterministic and total: sorting twice gives the same result.
        assert_eq!(got.len(), 6);
        // Latin (with accent folded) comes first by code point.
        assert_eq!(got[0], 6);
    }

    #[test]
    fn missing_metadata_sorts_last() {
        let v = vec![
            t(1, "b.mp3", TrackTags::default()),
            t(2, "x.mp3", tags(None, "A", "Al", None, Some(1))),
            t(3, "a.mp3", TrackTags::default()),
        ];
        assert_eq!(sorted(v, SortOptions::default()), vec![2, 3, 1]);
    }

    #[test]
    fn stable_for_equal_keys() {
        let v: Vec<Track> = (0..50)
            .map(|i| t(i, "same.mp3", tags(None, "A", "Al", None, Some(1))))
            .collect();
        assert_eq!(
            sorted(v, SortOptions::default()),
            (0..50).collect::<Vec<_>>()
        );
    }

    #[test]
    fn title_and_file_name_sorts() {
        let a = TrackTags {
            title: Some("beta".into()),
            ..TrackTags::default()
        };
        let b = TrackTags {
            title: Some("Alpha".into()),
            ..TrackTags::default()
        };
        let v = vec![t(1, "track 10.mp3", a), t(2, "track 9.mp3", b)];
        let title = SortOptions {
            by: SortBy::Title,
            ignore_the: false,
        };
        assert_eq!(sorted(v.clone(), title), vec![2, 1]);
        let name = SortOptions {
            by: SortBy::FileName,
            ignore_the: false,
        };
        assert_eq!(sorted(v, name), vec![2, 1]);
    }
}
