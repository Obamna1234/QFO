//! Tests of the MTP client against a fake phone ([`super::fake`]).

use super::fake::{FakePhone, Framing, STORAGE_KEY};
use super::*;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

const KEY: &str = "fakephone";

fn limits() -> Limits {
    Limits {
        io_timeout: Duration::from_millis(300),
        wait_for_session: Duration::from_millis(400),
        transaction: Duration::from_secs(2),
        busy_wait: Duration::from_millis(5),
        idle_close: Duration::from_secs(3600),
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
        .read_at(KEY, &b.id_for(KEY, h), (4 << 30) + 10, &mut buf)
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
    assert_eq!(b.id_for(KEY, h), id);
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
    let id = b.id_for(KEY, h);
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
    let id = b.id_for(KEY, h);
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
    b.rename(KEY, &b.id_for(KEY, h), "a.mp3").unwrap();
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
        b.rename(KEY, &b.id_for(KEY, h), "b.mp3")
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
    let id = b.id_for(KEY, h);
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
        b.info(KEY, &b.id_for(KEY, h)).unwrap().size,
        super::super::UNKNOWN_SIZE
    );
    assert_eq!(b.info(KEY, &b.id_for(KEY, small)).unwrap().size, 3);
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
        let id = b.id_for(KEY, h);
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
    let id = b.id_for(KEY, h);
    let mut buf = [0u8; 100];
    phone.lock().framing.ignore_length = true;
    let e = b.read_at(KEY, &id, 0, &mut buf).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        b.read_at(KEY, &id, 0, &mut buf).unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
}

/// SS1: a phone that drips its answer (each packet just inside the USB
/// timeout) cannot hold a request for ever: each request has a time limit
/// in all, with or without a known length. The session goes on after.
#[test]
fn a_phone_dripping_its_answer_is_cut_off() {
    for unknown_length in [false, true] {
        let phone = FakePhone::new();
        let data = vec![7u8; 128 * 1024];
        let h = phone.file(0, "a.mp3", &data);
        let b = connect(&phone);
        {
            let mut p = phone.lock();
            p.framing.drip = Some(Duration::from_millis(40));
            p.framing.unknown_length = unknown_length;
        }
        let id = b.id_for(KEY, h);
        let mut buf = vec![0u8; data.len()];
        let t = Instant::now();
        let e = b.read_at(KEY, &id, 0, &mut buf).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut, "{e}");
        // 256 packets at 40 ms would take over 10 s.
        assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
        phone.lock().framing.drip = None;
        assert_eq!(b.read_at(KEY, &id, 0, &mut buf).unwrap(), data.len());
    }
}

fn failed_info(state: PhoneState) -> Box<PhoneInfo> {
    Box::new(PhoneInfo {
        key: KEY.into(),
        name: "Fake".into(),
        manufacturer: "Fake".into(),
        model: "Fake".into(),
        state,
        storages: Vec::new(),
    })
}

fn opener(phone: &FakePhone, delay: Duration, opens: &Arc<AtomicUsize>) -> Opener {
    let io = phone.transport();
    let opens = Arc::clone(opens);
    Box::new(move || {
        opens.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(delay);
        Conn::start(io, limits(), KEY, None)
            .map(Arc::new)
            .map_err(failed_info)
    })
}

fn failing(opens: &Arc<AtomicUsize>) -> Opener {
    let opens = Arc::clone(opens);
    Box::new(move || {
        opens.fetch_add(1, Ordering::SeqCst);
        Err(failed_info(PhoneState::Failed))
    })
}

/// Waits until no phone is being opened.
fn settle(p: &Phones) {
    let until = Instant::now() + Duration::from_secs(10);
    while !p.connecting.lock().unwrap().is_empty() {
        assert!(Instant::now() < until, "still opening");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// SS1: a phone that is slow to open does not hold up the device scan:
/// it is opened on a thread of its own and listed once it is open.
#[test]
fn opening_a_phone_does_not_hold_up_the_device_scan() {
    let phone = FakePhone::new();
    let p = Arc::new(Phones::default());
    let opens = Arc::new(AtomicUsize::new(0));
    let t = Instant::now();
    assert!(p
        .track(KEY, opener(&phone, Duration::from_millis(800), &opens))
        .is_none());
    // A second scan while it is being opened neither waits nor opens it
    // twice.
    assert!(p
        .track(KEY, opener(&phone, Duration::ZERO, &opens))
        .is_none());
    assert!(
        t.elapsed() < Duration::from_millis(400),
        "{:?}",
        t.elapsed()
    );
    settle(&p);
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    let info = p.track(KEY, failing(&opens)).unwrap();
    assert_eq!(info.state, PhoneState::Ready);
    assert_eq!(opens.load(Ordering::SeqCst), 1);
}

/// SS1: a phone that cannot be opened is tried again less and less often
/// (4 s, 8 s, ... up to 5 minutes), not on every device scan.
#[test]
fn a_phone_that_fails_is_tried_less_and_less_often() {
    assert_eq!(retry_after(1), Duration::from_secs(4));
    assert_eq!(retry_after(2), Duration::from_secs(8));
    assert_eq!(retry_after(40), MAX_RETRY);
    let p = Arc::new(Phones::default());
    let opens = Arc::new(AtomicUsize::new(0));
    assert!(p.track(KEY, failing(&opens)).is_none());
    settle(&p);
    for _ in 0..20 {
        let info = p.track(KEY, failing(&opens)).unwrap();
        assert_eq!(info.state, PhoneState::Failed);
    }
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    // Its time comes: tried once more, then it waits twice as long.
    p.failed.lock().unwrap().get_mut(KEY).unwrap().retry_at = Instant::now();
    p.track(KEY, failing(&opens)).unwrap();
    settle(&p);
    assert_eq!(opens.load(Ordering::SeqCst), 2);
    let f = p.failed.lock().unwrap().get(KEY).cloned().unwrap();
    assert_eq!(f.count, 2);
    assert!(f.retry_at > Instant::now() + Duration::from_secs(7));
    // Unplugged: forgotten.
    p.keep_only(&[]);
    assert!(p.failed.lock().unwrap().is_empty());
}

/// SS1: a phone whose connection broke (say, it stopped answering) is
/// not opened again on the very next scan.
#[test]
fn a_broken_connection_is_not_reopened_at_once() {
    let phone = FakePhone::new();
    let p = Arc::new(Phones::default());
    let opens = Arc::new(AtomicUsize::new(0));
    p.track(KEY, opener(&phone, Duration::ZERO, &opens));
    settle(&p);
    let c = p.conns.lock().unwrap().get(KEY).cloned().unwrap();
    c.kill();
    let info = p.track(KEY, failing(&opens)).unwrap();
    assert_eq!(info.state, PhoneState::Failed);
    assert_eq!(info.name, c.info.lock().unwrap().name);
    p.track(KEY, failing(&opens)).unwrap();
    settle(&p);
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    assert!(p.conns.lock().unwrap().is_empty());
}

/// R-L1: a phone answering "transaction cancelled" gives an error that
/// readers do not retry for ever (it used to be Interrupted, which
/// `read_exact` and friends retry without end).
#[test]
fn a_cancelled_transaction_is_an_error_not_a_retry() {
    let phone = FakePhone::new();
    let h = phone.file(0, "a.mp3", b"hello");
    let b = connect(&phone);
    phone.lock().refuse.push_back(ptp::RC_TRANSACTION_CANCELLED);
    let mut r = BackendReader {
        b: &b,
        id: b.id_for(KEY, h),
        pos: 0,
    };
    let mut buf = [0u8; 5];
    let e = std::io::Read::read_exact(&mut r, &mut buf).unwrap_err();
    assert_ne!(e.kind(), io::ErrorKind::Interrupted);
    assert!(e.to_string().contains("cancelled"), "{e}");
    // The session goes on.
    std::io::Read::read_exact(&mut r, &mut buf).unwrap();
    assert_eq!(&buf, b"hello");
}

/// A phone file read through `std::io::Read`, as QFO's readers do.
struct BackendReader<'a> {
    b: &'a UsbBackend,
    id: String,
    pos: u64,
}

impl std::io::Read for BackendReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.b.read_at(KEY, &self.id, self.pos, buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

/// R-L3: a phone that is busy for a moment is asked again (at most 5
/// more times) instead of failing the whole transfer.
#[test]
fn a_busy_phone_is_asked_again() {
    let phone = FakePhone::new();
    let h = phone.file(0, "a.mp3", b"x");
    let b = connect(&phone);
    let id = b.id_for(KEY, h);
    let infos = |phone: &FakePhone| {
        phone
            .lock()
            .log
            .iter()
            .filter(|(op, _)| *op == ptp::OP_GET_OBJECT_INFO)
            .count()
    };
    let before = infos(&phone);
    phone.lock().refuse.extend([ptp::RC_DEVICE_BUSY; 3]);
    assert_eq!(b.info(KEY, &id).unwrap().name, "a.mp3");
    assert_eq!(infos(&phone) - before, 4);

    // Busy for good: given up after 1 + 5 tries.
    let before = infos(&phone);
    phone.lock().refuse.extend([ptp::RC_DEVICE_BUSY; 10]);
    let e = b.info(KEY, &id).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::ResourceBusy);
    assert_eq!(infos(&phone) - before, 6);
    phone.lock().refuse.clear();
    assert_eq!(b.info(KEY, &id).unwrap().name, "a.mp3");
}

// ------------------------------------------- open only while it is used

fn quick_idle() -> Limits {
    Limits {
        idle_close: Duration::from_millis(150),
        ..limits()
    }
}

fn reopenable(phone: &FakePhone, refuse: &Arc<AtomicBool>) -> UsbBackend {
    let b = UsbBackend::new();
    let p = phone.clone();
    let refuse = Arc::clone(refuse);
    b.attach_reopenable(
        KEY,
        move || {
            if refuse.load(Ordering::SeqCst) {
                Err(io::Error::new(io::ErrorKind::ResourceBusy, "busy"))
            } else {
                Ok(p.transport())
            }
        },
        quick_idle(),
    )
    .unwrap();
    b
}

fn count(phone: &FakePhone, op: u16) -> usize {
    phone.ops().iter().filter(|o| **o == op).count()
}

#[test]
fn an_unused_phone_is_let_go_and_opened_again_when_needed() {
    let phone = FakePhone::new();
    let music = phone.folder(0, "Music");
    phone.file(music, "a.mp3", b"hello");
    let b = reopenable(&phone, &Arc::new(AtomicBool::new(false)));
    assert_eq!(b.refreshed(KEY).unwrap().state, PhoneState::Ready);
    let old = b.list(KEY, STORAGE_KEY, None).unwrap()[0].id.clone();
    // Device scans alone do not keep it open.
    for _ in 0..4 {
        std::thread::sleep(Duration::from_millis(80));
        b.refreshed(KEY).unwrap();
    }
    assert!(b.is_closed(KEY), "closed after being unused");
    assert_eq!(count(&phone, ptp::OP_CLOSE_SESSION), 1);
    // Closed, the device list still shows what it said last.
    let info = b.refreshed(KEY).unwrap();
    assert_eq!((info.state, info.storages.len()), (PhoneState::Ready, 1));
    // Browsing opens it again.
    let top = b.list(KEY, STORAGE_KEY, None).unwrap();
    assert!(!b.is_closed(KEY));
    assert_eq!(count(&phone, ptp::OP_OPEN_SESSION), 2);
    assert_eq!(top[0].name, "Music");
    // An id from the earlier session is refused, never taken for another file.
    assert_ne!(top[0].id, old);
    let e = b.list(KEY, STORAGE_KEY, Some(&old)).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::NotFound);
    assert_eq!(
        b.list(KEY, STORAGE_KEY, Some(&top[0].id)).unwrap()[0].name,
        "a.mp3"
    );
}

#[test]
fn a_transfer_holds_the_phone_open() {
    let phone = FakePhone::new();
    let b = reopenable(&phone, &Arc::new(AtomicBool::new(false)));
    b.refreshed(KEY).unwrap();
    let hold = b.hold(KEY);
    for _ in 0..4 {
        std::thread::sleep(Duration::from_millis(80));
        b.refreshed(KEY).unwrap();
    }
    assert!(!b.is_closed(KEY), "held open");
    drop(hold);
    // Unused for the idle time after the transfer: let go.
    std::thread::sleep(Duration::from_millis(200));
    b.refreshed(KEY).unwrap();
    assert!(b.is_closed(KEY));
}

#[test]
fn a_locked_phone_stays_open_so_unlocking_is_seen() {
    let phone = FakePhone::new();
    let b = reopenable(&phone, &Arc::new(AtomicBool::new(false)));
    phone
        .lock()
        .refuse
        .extend([ptp::RC_STORE_NOT_AVAILABLE; 64]);
    for _ in 0..4 {
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(b.refreshed(KEY).unwrap().state, PhoneState::Locked);
    }
    assert!(!b.is_closed(KEY));
}

#[test]
fn a_phone_another_program_took_meanwhile_shows_as_busy() {
    let phone = FakePhone::new();
    let refuse = Arc::new(AtomicBool::new(false));
    let b = reopenable(&phone, &refuse);
    b.refreshed(KEY).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    b.refreshed(KEY).unwrap();
    assert!(b.is_closed(KEY));
    refuse.store(true, Ordering::SeqCst);
    let e = b.list(KEY, STORAGE_KEY, None).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::ResourceBusy);
    // Given up; the device scans try it again (as any phone that could not
    // be opened) and show it as busy meanwhile.
    let shown = b.shared.track(KEY, failing(&Arc::new(AtomicUsize::new(0))));
    assert_eq!(shown.map(|i| i.state), Some(PhoneState::Busy));
}
