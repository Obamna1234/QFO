//! Tests of the MTP client against a fake phone ([`super::fake`]).

use super::fake::{FakePhone, Framing, STORAGE_KEY};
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
    assert_eq!(r.unwrap_err().kind(), io::ErrorKind::ResourceBusy);
    // Commands never interleave with the file's data.
    let n = phone.ops().len();
    up.write(b"56789").unwrap();
    up.finish().unwrap();
    assert_eq!(phone.ops().len(), n);
    assert_eq!(b.list(KEY, STORAGE_KEY, None).unwrap().len(), 1);
}

#[test]
fn an_abandoned_small_file_is_removed() {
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

/// R-M1: a request that times out is cancelled (Cancel Request, then
/// GetDeviceStatus until ready, then the pipes are reset), and the
/// session goes on once the phone answers again.
#[test]
fn a_request_that_times_out_is_cancelled_and_the_session_goes_on() {
    let phone = FakePhone::new();
    let h = phone.file(0, "a.mp3", b"x");
    let b = connect(&phone);
    let resets = phone.lock().resets;
    {
        let mut p = phone.lock();
        p.framing.silent = true;
        p.framing.busy_after_cancel = 2;
    }
    let id = format!("{h:08x}");
    let e = b.info(KEY, &id).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    {
        let p = phone.lock();
        let tid = p.log.len() as u32 - 1;
        assert_eq!(p.cancels, [tid]);
        assert!(p.status_polls >= 3);
        assert!(p.resets > resets);
    }
    phone.lock().framing.silent = false;
    assert_eq!(b.info(KEY, &id).unwrap().name, "a.mp3");
}

/// A phone that cannot even cancel is let go (opened afresh on the next
/// device scan).
#[test]
fn a_phone_that_cannot_cancel_is_dropped() {
    let phone = FakePhone::new();
    let h = phone.file(0, "a.mp3", b"x");
    let b = connect(&phone);
    {
        let mut p = phone.lock();
        p.framing.silent = true;
        p.framing.control_dead = true;
    }
    let id = format!("{h:08x}");
    assert_eq!(
        b.info(KEY, &id).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    assert_eq!(
        b.info(KEY, &id).unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
}

/// R-M1: abandoning a big file no longer sends the rest as zeros (minutes
/// for 1.5 GB): the transaction is cancelled and the partial file deleted.
#[test]
fn an_abandoned_file_is_cancelled_not_padded() {
    let phone = FakePhone::new();
    phone.lock().framing.busy_after_cancel = 3;
    let b = connect(&phone);
    let mut up = b
        .upload(KEY, STORAGE_KEY, None, "big.flac", 1_500_000_000, None)
        .unwrap();
    up.write(&[7u8; 1000]).unwrap();
    let started = std::time::Instant::now();
    drop(up);
    assert!(started.elapsed() < Duration::from_secs(2));
    {
        let p = phone.lock();
        assert_eq!((p.file_bytes, p.zero_bytes), (1000, 0));
        let send = p
            .log
            .iter()
            .position(|(op, _)| *op == ptp::OP_SEND_OBJECT)
            .unwrap() as u32;
        assert_eq!(p.cancels, [send]);
        assert!(p.status_polls >= 4);
    }
    assert!(phone.find("big.flac").is_none());
    assert!(b.list(KEY, STORAGE_KEY, None).unwrap().is_empty());

    // A phone that cannot cancel is let go.
    let phone = FakePhone::new();
    let b = connect(&phone);
    let mut up = b
        .upload(KEY, STORAGE_KEY, None, "big.flac", 1_500_000_000, None)
        .unwrap();
    up.write(&[7u8; 1000]).unwrap();
    phone.lock().framing.control_dead = true;
    drop(up);
    assert_eq!(phone.lock().zero_bytes, 0);
    assert_eq!(
        b.list(KEY, STORAGE_KEY, None).unwrap_err().kind(),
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

/// R-M2: a file of 4 GB or more says 0xFFFFFFFF in its object
/// information; its real size comes from the ObjectSize property, and is
/// unknown (never 4 GB) when the phone cannot tell.
#[test]
fn files_of_4_gb_or_more_report_their_real_size() {
    let phone = FakePhone::new();
    let h = phone.sparse_file(0, "big.flac", b"fLaC", 5 << 30);
    let b = connect(&phone);
    let id = format!("{h:08x}");
    assert_eq!(b.info(KEY, &id).unwrap().size, 5 << 30);
    assert_eq!(b.list(KEY, STORAGE_KEY, None).unwrap()[0].size, 5 << 30);

    let phone = FakePhone::new();
    phone
        .lock()
        .ops
        .retain(|op| *op != ptp::OP_GET_OBJECT_PROP_VALUE);
    let h = phone.sparse_file(0, "big.flac", b"fLaC", 5 << 30);
    let small = phone.file(0, "small.mp3", b"abc");
    let b = connect(&phone);
    assert_eq!(
        b.info(KEY, &format!("{h:08x}")).unwrap().size,
        super::super::UNKNOWN_SIZE
    );
    assert_eq!(b.info(KEY, &format!("{small:08x}")).unwrap().size, 3);
}

/// R-M3: a container is read by the length in its header, not up to a
/// short packet. A data phase that fills its last packet with no
/// zero-length packet after it, a response in the same packet as the end
/// of the data, and a data phase of length 0xFFFFFFFF all read at once
/// (they used to wait 30 s for a short packet, then fail).
#[test]
fn containers_are_read_by_their_length() {
    let data: Vec<u8> = (0..5000u32).map(|i| (i * 7) as u8).collect();
    for (name, framing) in [
        ("zlp", Framing::default()),
        (
            "no zlp",
            Framing {
                no_zlp: true,
                ..Framing::default()
            },
        ),
        (
            "glued",
            Framing {
                glue_response: true,
                ..Framing::default()
            },
        ),
        (
            "unknown length",
            Framing {
                unknown_length: true,
                ..Framing::default()
            },
        ),
    ] {
        let phone = FakePhone::new();
        let h = phone.file(0, "a.mp3", &data);
        let b = connect(&phone);
        phone.lock().framing = framing;
        let id = format!("{h:08x}");
        // 500 bytes: a 512-byte container, exactly one full packet.
        for (off, len) in [(0usize, 500usize), (10, 100), (0, 1012), (1, 4999)] {
            let mut buf = vec![0u8; len];
            let started = std::time::Instant::now();
            let n = b.read_at(KEY, &id, off as u64, &mut buf).unwrap();
            assert!(
                started.elapsed() < Duration::from_millis(250),
                "{name}: waited for a short packet"
            );
            assert_eq!(&buf[..n], &data[off..off + len], "{name} {off}+{len}");
        }
        assert_eq!(b.list(KEY, STORAGE_KEY, None).unwrap().len(), 1, "{name}");
        assert!(phone.lock().cancels.is_empty(), "{name}");
    }
}

/// More data than asked for ends the connection (it is not read away).
#[test]
fn a_container_longer_than_asked_for_is_refused() {
    let phone = FakePhone::new();
    let h = phone.file(0, "a.mp3", &[1u8; 4000]);
    let b = connect(&phone);
    // The phone answers GetPartialObject with the whole file.
    let id = format!("{h:08x}");
    let mut buf = [0u8; 100];
    phone.lock().framing.ignore_length = true;
    let e = b.read_at(KEY, &id, 0, &mut buf).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        b.read_at(KEY, &id, 0, &mut buf).unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
}
