//! Any text must become one safe, non-empty file name that fits its limit,
//! and sanitising must be stable.
#![no_main]

use libfuzzer_sys::fuzz_target;
use qfo_core::naming::{
    is_deceptive_char, is_reserved_name, sanitize_name, sanitize_name_with_limit, with_counter,
    NameLimit,
};

fn check(n: &str) {
    assert!(!n.is_empty());
    assert!(!n.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*']));
    assert!(n != "." && n != "..");
    assert!(!n.starts_with('.') && !n.ends_with(['.', ' ']));
    assert!(!n.chars().any(|c| c.is_control() || is_deceptive_char(c)));
    assert!(!is_reserved_name(n));
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let n = sanitize_name(&text);
    check(&n);
    assert_eq!(sanitize_name(&n), n);
    let limit = match data.first().map(|b| b % 3) {
        Some(0) => NameLimit::Utf16Units(255),
        Some(1) => NameLimit::Utf8Bytes(40),
        _ => NameLimit::Both(16),
    };
    let short = sanitize_name_with_limit(&text, limit);
    check(&short);
    assert!(limit.fits(&short));
    let counted = with_counter(&short, data.len() + 2, limit);
    check(&counted);
    assert!(limit.fits(&counted));
    let _ = qfo_core::naming::leading_number(&text);
    let _ = qfo_core::naming::natural_key(&text);
});
