//! Queue files and resume journals: any bytes either load into something
//! valid or are refused with an error; never a panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use qfo_core::journal::Journal;
use qfo_core::queue::Queue;

fuzz_target!(|data: &[u8]| {
    if let Ok(q) = Queue::from_json(data) {
        for t in q.tracks() {
            assert!(t.path.is_absolute());
        }
        let again = Queue::from_json(q.to_json().as_bytes()).expect("round trip");
        assert_eq!(again.tracks(), q.tracks());
    }
    if let Ok(j) = Journal::from_json(data) {
        for e in &j.entries {
            assert!(qfo_core::naming::is_safe_name(&e.planned_name));
        }
    }
});
