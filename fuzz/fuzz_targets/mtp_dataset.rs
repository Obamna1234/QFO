//! QFO's own MTP parsers never panic, never allocate more than the input
//! allows, and keep what they return within the limits they promise,
//! whatever a phone sends. The first byte picks the parser.
#![no_main]

use libfuzzer_sys::fuzz_target;
use qfo_devices::phone::ptp;

fuzz_target!(|data: &[u8]| {
    let Some((&which, rest)) = data.split_first() else {
        return;
    };
    match which % 8 {
        0 => {
            if let Ok(h) = ptp::parse_header(rest) {
                assert!(h.length as usize >= ptp::HEADER_LEN);
            }
        }
        1 => {
            if let Ok(r) = ptp::parse_response(rest) {
                assert!(r.params.len() <= 5);
            }
        }
        2 => {
            if let Ok(d) = ptp::parse_device_info(rest) {
                assert!(d.operations.len() <= rest.len() / 2);
                assert!(d.manufacturer.chars().count() <= 255);
            }
        }
        3 => {
            if let Ok(s) = ptp::parse_storage_info(rest) {
                assert!(s.free_bytes <= s.max_capacity);
            }
        }
        4 => {
            if let Ok(o) = ptp::parse_object_info(rest) {
                assert!(o.file_name.chars().count() <= 255);
            }
        }
        5 => {
            let _ = ptp::prop_desc_settable(rest, ptp::OPC_DATE_MODIFIED);
        }
        6 => {
            let mut r = ptp::Reader::new(rest);
            while r.remaining() > 0 {
                if r.array_u32().is_err() && r.string().is_err() && r.u8().is_err() {
                    break;
                }
            }
        }
        _ => {
            let text = String::from_utf8_lossy(rest);
            let _ = ptp::parse_datetime(&text, |_| 3600);
            // A name written by QFO reads back as the same (cut) string.
            let mut out = Vec::new();
            ptp::put_string(&mut out, &text);
            let back = ptp::Reader::new(&out).string().expect("own string");
            assert!(text.starts_with(&back));
        }
    }
});
