//! Crashes become log entries, scrubbed like everything else. (A test
//! binary of its own: the panic hook is global.)

use qfo_log::{install_panic_hook, ExportOptions, Log, ScrubContext, Severity, CRASH_CODE};
use std::sync::Arc;

#[test]
fn a_panic_is_recorded_without_personal_data() {
    let log = Arc::new(Log::new(ScrubContext::new(&["/home/bob"], &["bob"])));
    install_panic_hook(Arc::clone(&log));
    let r = std::thread::Builder::new()
        .name("worker".into())
        .spawn(|| {
            let p = "/home/bob/Music/Mystery Album/Hidden Track.mp3";
            panic!("could not open {p} for bob@example.com");
        })
        .unwrap()
        .join();
    assert!(r.is_err());
    let v = log.view(0, false);
    assert_eq!(v.lines.len(), 1);
    let l = &v.lines[0];
    assert_eq!(l.severity, Severity::Error);
    assert_eq!(l.code, Some(CRASH_CODE));
    assert!(l.text.starts_with("Crash (internal error): could not open <HOME>/Music/<folder-1>/<file-1>.mp3 for <email> at "), "{}", l.text);
    assert!(l.text.ends_with(" in thread worker"), "{}", l.text);
    let text = log.export(ExportOptions::default()).text;
    for canary in ["bob", "Mystery Album", "Hidden Track", "example.com"] {
        assert!(!text.contains(canary), "{canary} in {text}");
    }
    assert!(l.fix.as_deref().unwrap().contains("Copy the log"));
}
