//! R11: the interface moves tracks locally for instant feedback
//! (`applyMove` in ui/src/lib/reorder.ts) and the core moves them for real
//! (`Queue::move_items`). Both are checked against the same cases, in
//! tests/fixtures/reorder-cases.json, so they can never disagree.

use qfo_core::queue::{NewTrack, Queue};
use qfo_core::tags::TrackTags;
use serde_json::Value;
use std::path::PathBuf;

#[test]
fn core_moves_match_the_shared_cases() {
    let text = include_str!("fixtures/reorder-cases.json");
    let doc: Value = serde_json::from_str(text).unwrap();
    let cases = doc["cases"].as_array().unwrap();
    assert!(cases.len() >= 40);
    for (k, c) in cases.iter().enumerate() {
        let n = c["n"].as_u64().unwrap() as usize;
        let mut q = Queue::new();
        let ids = q.push(
            (0..n)
                .map(|i| NewTrack {
                    path: PathBuf::from(format!("/m/{i}.mp3")),
                    size: 1,
                    tags: TrackTags::default(),
                    source_id: None,
                })
                .collect(),
        );
        let selected: Vec<_> = c["selected"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| ids[v.as_u64().unwrap() as usize])
            .collect();
        q.move_items(&selected, c["to"].as_u64().unwrap() as usize);
        let got: Vec<usize> = q
            .ids()
            .iter()
            .map(|id| ids.iter().position(|x| x == id).unwrap())
            .collect();
        let want: Vec<usize> = c["expected"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as usize)
            .collect();
        assert_eq!(got, want, "case {k} ({})", c["note"]);
    }
}
