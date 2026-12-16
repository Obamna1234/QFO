//! Tests of the MTP client against a fake phone ([`super::fake`]).

use super::fake::{FakePhone, STORAGE_KEY};
use super::*;
use std::time::Duration;

const KEY: &str = "fakephone";

fn limits() -> Limits {
    Limits {
        io_timeout: Duration::from_millis(300),
        wait_for_session: Duration::from_millis(400),
    }
}

fn connect(phone: &FakePhone) -> UsbBackend {
    let b = UsbBackend::new();
    b.attach(KEY, phone.transport(), limits()).unwrap();
    b
}

#[test]
fn a_phone_is_opened_and_listed() {
    let phone = FakePhone::new();
    let music = phone.folder(0, "Music");
    phone.file(music, "a.mp3", b"hello");
    let b = connect(&phone);
    let info = b.refreshed(KEY).unwrap();
    assert_eq!(info.state, PhoneState::Ready);
    assert_eq!(info.name, "Fake phone");
    assert_eq!(info.storages.len(), 1);
    assert_eq!(info.storages[0].key, STORAGE_KEY);
    assert!(b.caps(KEY).unwrap().can_set_mtime);
    let top = b.list(KEY, STORAGE_KEY, None).unwrap();
    assert_eq!(top.len(), 1);
    assert!(top[0].is_folder && top[0].name == "Music");
    let files = b.list(KEY, STORAGE_KEY, Some(&top[0].id)).unwrap();
    assert_eq!((files[0].name.as_str(), files[0].size), ("a.mp3", 5));
    let mut buf = [0u8; 16];
    assert_eq!(b.read_at(KEY, &files[0].id, 1, &mut buf).unwrap(), 4);
    assert_eq!(&buf[..4], b"ello");
}

#[test]
fn reads_beyond_4_gb_use_the_64_bit_request() {
    let phone = FakePhone::new();
    let h = phone.sparse_file(0, "big.flac", b"fLaC", 5 << 30);
    let b = connect(&phone);
    let mut buf = [1u8; 8];
    let n = b
        .read_at(KEY, &format!("{h:08x}"), (4 << 30) + 10, &mut buf)
        .unwrap();
    assert_eq!((n, buf), (8, [0u8; 8]));
    assert!(phone.ops().contains(&0x95C1));
}

#[test]
fn a_file_is_sent_whole() {
    let phone = FakePhone::new();
    let b = connect(&phone);
    let data: Vec<u8> = (0..3000u32).map(|i| i as u8).collect();
    let mut up = b
        .upload(KEY, STORAGE_KEY, None, "a.mp3", data.len() as u64, None)
        .unwrap();
    for c in data.chunks(1000) {
        up.write(c).unwrap();
    }
    let id = up.finish().unwrap();
    let (h, o) = phone.find("a.mp3").unwrap();
    assert_eq!(format!("{h:08x}"), id);
    assert!(o.complete);
    assert_eq!(o.data, data);
    // The session is free again.
    assert_eq!(b.info(KEY, &id).unwrap().size, 3000);
}

#[test]
fn a_file_being_sent_holds_the_session() {
    let phone = FakePhone::new();
    let b = Arc::new(connect(&phone));
    let mut up = b.upload(KEY, STORAGE_KEY, None, "a.mp3", 10, None).unwrap();
    up.write(b"01234").unwrap();
    // Another request waits for the session, then gives up.
    let b2 = Arc::clone(&b);
    let t = std::thread::spawn(move || b2.list(KEY, STORAGE_KEY, None));
    let r = t.join().unwrap();
    assert_eq!(r.unwrap_err().kind(), io::ErrorKind::TimedOut);
    // Commands never interleave with the file's data.
    let n = phone.ops().len();
    up.write(b"56789").unwrap();
    up.finish().unwrap();
    assert_eq!(phone.ops().len(), n);
    assert_eq!(b.list(KEY, STORAGE_KEY, None).unwrap().len(), 1);
}

#[test]
fn an_abandoned_file_is_removed() {
    let phone = FakePhone::new();
    let b = connect(&phone);
    let mut up = b
        .upload(KEY, STORAGE_KEY, None, "a.mp3", 10_000, None)
        .unwrap();
    up.write(&[7u8; 100]).unwrap();
    drop(up);
    assert!(phone.find("a.mp3").is_none());
    assert!(phone.ops().contains(&ptp::OP_DELETE_OBJECT));
    // Still usable.
    assert!(b.list(KEY, STORAGE_KEY, None).unwrap().is_empty());
}

#[test]
fn a_silent_phone_times_out_and_is_dropped() {
    let phone = FakePhone::new();
    let h = phone.file(0, "a.mp3", b"x");
    let b = connect(&phone);
    phone.lock().framing.silent = true;
    let id = format!("{h:08x}");
    let e = b.info(KEY, &id).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    // The connection is closed: it is opened again on the next scan.
    phone.lock().framing.silent = false;
    assert_eq!(
        b.info(KEY, &id).unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
}

#[test]
fn an_answer_out_of_step_ends_the_connection() {
    let phone = FakePhone::new();
    let b = connect(&phone);
    phone.lock().framing.wrong_tid_once = true;
    let e = b.list(KEY, STORAGE_KEY, None).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        b.list(KEY, STORAGE_KEY, None).unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
}

#[test]
fn folders_are_created_and_files_dated_and_deleted() {
    let phone = FakePhone::new();
    let b = connect(&phone);
    let f = b.create_folder(KEY, STORAGE_KEY, None, "Music").unwrap();
    assert!(b.info(KEY, &f).unwrap().is_folder);
    let t = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut up = b
        .upload(KEY, STORAGE_KEY, Some(&f), "a.mp3", 1, Some(t))
        .unwrap();
    up.write(b"x").unwrap();
    let id = up.finish().unwrap();
    b.set_modified(KEY, &id, t).unwrap();
    assert_eq!(b.info(KEY, &id).unwrap().modified, Some(t));
    b.delete(KEY, &id).unwrap();
    assert_eq!(
        b.info(KEY, &id).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
}

#[test]
fn files_are_renamed_through_the_object_file_name() {
    let phone = FakePhone::new();
    let h = phone.file(0, "a.mp3.qfo-part", b"x");
    let b = connect(&phone);
    assert!(b.caps(KEY).unwrap().can_rename);
    b.rename(KEY, &format!("{h:08x}"), "a.mp3").unwrap();
    assert_eq!(phone.lock().objects[&h].name, "a.mp3");
    assert!(phone
        .lock()
        .log
        .iter()
        .any(|(op, p)| *op == ptp::OP_SET_OBJECT_PROP_VALUE
            && p.get(1) == Some(&u32::from(ptp::OPC_OBJECT_FILE_NAME))));

    // A phone whose file names cannot be set says so up front.
    let phone = FakePhone::new();
    phone.lock().can_rename = false;
    let h = phone.file(0, "a.mp3", b"x");
    let b = connect(&phone);
    assert!(!b.caps(KEY).unwrap().can_rename);
    assert_eq!(
        b.rename(KEY, &format!("{h:08x}"), "b.mp3")
            .unwrap_err()
            .kind(),
        io::ErrorKind::Unsupported
    );
}
