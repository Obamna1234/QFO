//! A fake phone for the MTP client's tests: it speaks MTP from memory over
//! a fake transport, packet by packet, so the client's framing, session
//! handling and error paths can be tested without a USB device.
//!
//! The phone answers the operations QFO uses, keeps its files in memory
//! and records what it was sent. Its faults ([`Framing`]) cover what real
//! phones do on the wire: no zero-length packet after a data phase, a
//! response arriving straight after the data, a data phase "longer than
//! 4 GB" (length 0xFFFFFFFF), silence, and data that trickles in.

use super::super::ptp;
use super::Transport;
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The bulk packet size (USB 2.0 high speed).
pub const PACKET: usize = 512;
/// The fake phone's only storage.
pub const STORAGE: u32 = 0x0001_0001;
/// The storage key QFO uses for it.
pub const STORAGE_KEY: &str = "00010001";
const CAPACITY: u64 = 64_000_000_000;

/// How the fake phone frames what it sends.
#[derive(Debug, Clone, Default)]
pub struct Framing {
    /// No zero-length packet after a data phase that fills its last packet.
    pub no_zlp: bool,
    /// Data phases say their length is 0xFFFFFFFF ("4 GB or more").
    pub unknown_length: bool,
    /// The phone stops answering: nothing arrives on the IN pipe.
    pub silent: bool,
    /// Each packet on the IN pipe takes this long to arrive.
    pub drip: Option<Duration>,
    /// The next answer carries this transaction id instead of the right one.
    pub wrong_tid_once: bool,
    /// GetPartialObject sends the whole file, whatever was asked for.
    pub ignore_length: bool,
    /// A response shares the packet the data ended in (no short packet
    /// between them).
    pub glue_response: bool,
    /// The control pipe fails too (the phone is gone or wedged).
    pub control_dead: bool,
    /// After a Cancel Request the phone says "busy" this many times.
    pub busy_after_cancel: u32,
}

/// A file or folder on the fake phone.
#[derive(Debug, Clone)]
pub struct FakeObj {
    /// 0: the storage's top folder.
    pub parent: u32,
    pub name: String,
    pub folder: bool,
    pub data: Vec<u8>,
    /// The size the phone knows (beyond `data`: zeros).
    pub size: u64,
    pub complete: bool,
    pub modified: String,
}

/// A file being received (SendObject).
#[derive(Debug, Clone, Copy)]
struct Receiving {
    tid: u32,
    handle: u32,
    left: u64,
}

/// The fake phone's state.
#[derive(Debug, Default)]
pub struct Phone {
    pub objects: BTreeMap<u32, FakeObj>,
    next: u32,
    /// The operations the phone says it supports.
    pub ops: Vec<u16>,
    pub framing: Framing,
    /// The phone lets files be renamed.
    pub can_rename: bool,
    /// Every command received: operation and parameters.
    pub log: Vec<(u16, Vec<u32>)>,
    /// Bytes of file data received (SendObject), zeros among them.
    pub file_bytes: u64,
    pub zero_bytes: u64,
    /// Cancel Requests received: their transaction ids.
    pub cancels: Vec<u32>,
    /// GetDeviceStatus requests answered.
    pub status_polls: u32,
    /// Pipe resets (clear halt) by the host.
    pub resets: u32,
    /// The next commands are answered with these response codes, in
    /// order, and not carried out.
    pub refuse: VecDeque<u16>,
    busy: u32,
    out: Vec<u8>,
    pending: Option<(u16, u32, Vec<u32>)>,
    receiving: Option<Receiving>,
    last_info: Option<u32>,
    inq: VecDeque<Vec<u8>>,
}

const DEFAULT_OPS: &[u16] = &[
    ptp::OP_GET_DEVICE_INFO,
    ptp::OP_OPEN_SESSION,
    ptp::OP_CLOSE_SESSION,
    ptp::OP_GET_STORAGE_IDS,
    ptp::OP_GET_STORAGE_INFO,
    ptp::OP_GET_OBJECT_HANDLES,
    ptp::OP_GET_OBJECT_INFO,
    ptp::OP_DELETE_OBJECT,
    ptp::OP_SEND_OBJECT_INFO,
    ptp::OP_SEND_OBJECT,
    ptp::OP_GET_DEVICE_PROP_VALUE,
    ptp::OP_GET_PARTIAL_OBJECT,
    ptp::OP_GET_OBJECT_PROP_DESC,
    ptp::OP_GET_OBJECT_PROP_VALUE,
    ptp::OP_SET_OBJECT_PROP_VALUE,
    OP_GET_PARTIAL_OBJECT_64,
];

const OP_GET_PARTIAL_OBJECT_64: u16 = 0x95C1;
const OPC_OBJECT_FILE_NAME: u16 = 0xDC07;

fn u16le(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}

fn u32le(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

fn array16(v: &mut Vec<u8>, a: &[u16]) {
    u32le(v, a.len() as u32);
    for x in a {
        u16le(v, *x);
    }
}

impl Phone {
    fn new_object(&mut self, o: FakeObj) -> u32 {
        self.next += 1;
        let h = self.next;
        self.objects.insert(h, o);
        h
    }

    /// A container on the IN pipe, cut into packets.
    fn send(&mut self, kind: u16, code: u16, tid: u32, payload: &[u8]) {
        let total = ptp::HEADER_LEN + payload.len();
        let length = if kind == ptp::CT_DATA && self.framing.unknown_length {
            u32::MAX
        } else {
            total as u32
        };
        let mut tid = tid;
        if std::mem::take(&mut self.framing.wrong_tid_once) {
            tid = tid.wrapping_add(7);
        }
        let mut c = Vec::with_capacity(total);
        u32le(&mut c, length);
        u16le(&mut c, kind);
        u16le(&mut c, code);
        u32le(&mut c, tid);
        c.extend_from_slice(payload);
        if kind == ptp::CT_RESPONSE && self.framing.glue_response {
            if let Some(last) = self.inq.back_mut() {
                if !last.is_empty() && last.len() + c.len() < PACKET {
                    last.extend_from_slice(&c);
                    return;
                }
            }
        }
        for p in c.chunks(PACKET) {
            self.inq.push_back(p.to_vec());
        }
        if total.is_multiple_of(PACKET) && !self.framing.no_zlp {
            self.inq.push_back(Vec::new());
        }
    }

    fn respond(&mut self, code: u16, tid: u32, params: &[u32]) {
        let mut p = Vec::new();
        for x in params {
            u32le(&mut p, *x);
        }
        self.send(ptp::CT_RESPONSE, code, tid, &p);
    }

    fn data(&mut self, op: u16, tid: u32, payload: &[u8]) {
        self.send(ptp::CT_DATA, op, tid, payload);
    }

    fn device_info(&self) -> Vec<u8> {
        let mut d = Vec::new();
        u16le(&mut d, 100);
        u32le(&mut d, 6);
        u16le(&mut d, 100);
        ptp::put_string(&mut d, "microsoft.com: 1.0; android.com: 1.0;");
        u16le(&mut d, 0);
        array16(&mut d, &self.ops);
        array16(&mut d, &[]);
        array16(&mut d, &[ptp::DPC_DEVICE_FRIENDLY_NAME]);
        array16(&mut d, &[]);
        array16(&mut d, &[]);
        for t in ["Fakemaker", "FK-1", "1.0", "FAKESERIAL"] {
            ptp::put_string(&mut d, t);
        }
        d
    }

    fn object_info(&self, o: &FakeObj) -> Vec<u8> {
        let mut v = ptp::object_info_for_new(&o.name, o.size, o.folder, Some(&o.modified));
        // Storage and parent, which a new object's dataset leaves at 0.
        v[0..4].copy_from_slice(&STORAGE.to_le_bytes());
        v[38..42].copy_from_slice(&o.parent.to_le_bytes());
        v
    }

    /// Bytes of an object from `off` (zeros past its data).
    fn read(&self, o: &FakeObj, off: u64, len: u32) -> Vec<u8> {
        let end = o.size.min(off.saturating_add(u64::from(len)));
        (off..end)
            .map(|i| {
                usize::try_from(i)
                    .ok()
                    .and_then(|i| o.data.get(i))
                    .copied()
                    .unwrap_or(0)
            })
            .collect()
    }

    fn command(&mut self, op: u16, tid: u32, params: Vec<u32>) {
        self.log.push((op, params.clone()));
        let p = |i: usize| params.get(i).copied().unwrap_or(0);
        if !self.ops.contains(&op) {
            return self.respond(ptp::RC_OPERATION_NOT_SUPPORTED, tid, &[]);
        }
        if let Some(code) = self.refuse.pop_front() {
            return self.respond(code, tid, &[]);
        }
        match op {
            ptp::OP_OPEN_SESSION | ptp::OP_CLOSE_SESSION => self.respond(ptp::RC_OK, tid, &[]),
            ptp::OP_GET_DEVICE_INFO => {
                let d = self.device_info();
                self.data(op, tid, &d);
                self.respond(ptp::RC_OK, tid, &[]);
            }
            ptp::OP_GET_STORAGE_IDS => {
                let mut d = Vec::new();
                u32le(&mut d, 1);
                u32le(&mut d, STORAGE);
                self.data(op, tid, &d);
                self.respond(ptp::RC_OK, tid, &[]);
            }
            ptp::OP_GET_STORAGE_INFO => {
                let used: u64 = self.objects.values().map(|o| o.size).sum();
                let mut d = Vec::new();
                u16le(&mut d, 3);
                u16le(&mut d, 2);
                u16le(&mut d, 0);
                d.extend_from_slice(&CAPACITY.to_le_bytes());
                d.extend_from_slice(&CAPACITY.saturating_sub(used).to_le_bytes());
                u32le(&mut d, u32::MAX);
                ptp::put_string(&mut d, "Internal storage");
                ptp::put_string(&mut d, "");
                self.data(op, tid, &d);
                self.respond(ptp::RC_OK, tid, &[]);
            }
            ptp::OP_GET_OBJECT_HANDLES => {
                let parent = if p(2) == ptp::ROOT_PARENT { 0 } else { p(2) };
                let hs: Vec<u32> = self
                    .objects
                    .iter()
                    .filter(|(_, o)| o.parent == parent)
                    .map(|(h, _)| *h)
                    .collect();
                let mut d = Vec::new();
                u32le(&mut d, hs.len() as u32);
                for h in hs {
                    u32le(&mut d, h);
                }
                self.data(op, tid, &d);
                self.respond(ptp::RC_OK, tid, &[]);
            }
            ptp::OP_GET_OBJECT_INFO => match self.objects.get(&p(0)) {
                Some(o) => {
                    let d = self.object_info(o);
                    self.data(op, tid, &d);
                    self.respond(ptp::RC_OK, tid, &[]);
                }
                None => self.respond(ptp::RC_INVALID_OBJECT_HANDLE, tid, &[]),
            },
            ptp::OP_GET_PARTIAL_OBJECT | OP_GET_PARTIAL_OBJECT_64 => {
                let (off, len) = if op == ptp::OP_GET_PARTIAL_OBJECT {
                    (u64::from(p(1)), p(2))
                } else {
                    (u64::from(p(1)) | (u64::from(p(2)) << 32), p(3))
                };
                match self.objects.get(&p(0)) {
                    Some(o) if !o.folder => {
                        let len = if self.framing.ignore_length {
                            u32::try_from(o.size).unwrap_or(u32::MAX)
                        } else {
                            len
                        };
                        let d = self.read(o, off, len);
                        let n = d.len() as u32;
                        self.data(op, tid, &d);
                        self.respond(ptp::RC_OK, tid, &[n]);
                    }
                    _ => self.respond(ptp::RC_INVALID_OBJECT_HANDLE, tid, &[]),
                }
            }
            ptp::OP_DELETE_OBJECT => match self.objects.remove(&p(0)) {
                Some(_) => self.respond(ptp::RC_OK, tid, &[]),
                None => self.respond(ptp::RC_INVALID_OBJECT_HANDLE, tid, &[]),
            },
            ptp::OP_SEND_OBJECT_INFO | ptp::OP_SET_OBJECT_PROP_VALUE | ptp::OP_SEND_OBJECT => {
                // Waits for its data phase.
                self.pending = Some((op, tid, params));
            }
            ptp::OP_GET_OBJECT_PROP_DESC => {
                let code = p(0) as u16;
                if code == ptp::OPC_DATE_MODIFIED
                    || (code == OPC_OBJECT_FILE_NAME && self.can_rename)
                {
                    let mut d = Vec::new();
                    u16le(&mut d, code);
                    u16le(&mut d, ptp::DT_STR);
                    d.push(1);
                    d.push(0);
                    self.data(op, tid, &d);
                    self.respond(ptp::RC_OK, tid, &[]);
                } else {
                    self.respond(ptp::RC_INVALID_OBJECT_PROP_CODE, tid, &[]);
                }
            }
            ptp::OP_GET_OBJECT_PROP_VALUE => match self.objects.get(&p(0)) {
                Some(o) if p(1) == u32::from(ptp::OPC_OBJECT_SIZE) => {
                    let d = o.size.to_le_bytes();
                    self.data(op, tid, &d);
                    self.respond(ptp::RC_OK, tid, &[]);
                }
                Some(_) => self.respond(ptp::RC_INVALID_OBJECT_PROP_CODE, tid, &[]),
                None => self.respond(ptp::RC_INVALID_OBJECT_HANDLE, tid, &[]),
            },
            ptp::OP_GET_DEVICE_PROP_VALUE => {
                let mut d = Vec::new();
                ptp::put_string(&mut d, "Fake phone");
                self.data(op, tid, &d);
                self.respond(ptp::RC_OK, tid, &[]);
            }
            _ => self.respond(ptp::RC_OPERATION_NOT_SUPPORTED, tid, &[]),
        }
    }

    /// A whole data phase (not file data).
    fn data_phase(&mut self, tid: u32, payload: &[u8]) {
        let Some((op, ctid, params)) = self.pending.take() else {
            return self.respond(ptp::RC_GENERAL_ERROR, tid, &[]);
        };
        let p = |i: usize| params.get(i).copied().unwrap_or(0);
        match op {
            ptp::OP_SEND_OBJECT_INFO => {
                let Ok(info) = ptp::parse_object_info(payload) else {
                    return self.respond(ptp::RC_GENERAL_ERROR, ctid, &[]);
                };
                let parent = if p(1) == ptp::ROOT_PARENT { 0 } else { p(1) };
                if parent != 0 && !self.objects.get(&parent).is_some_and(|o| o.folder) {
                    return self.respond(ptp::RC_INVALID_PARENT_OBJECT, ctid, &[]);
                }
                let folder = info.is_folder();
                let h = self.new_object(FakeObj {
                    parent,
                    name: info.file_name,
                    folder,
                    data: Vec::new(),
                    size: u64::from(info.compressed_size),
                    complete: folder,
                    modified: info.date_modified,
                });
                self.last_info = (!folder).then_some(h);
                self.respond(ptp::RC_OK, ctid, &[STORAGE, p(1), h]);
            }
            ptp::OP_SET_OBJECT_PROP_VALUE => {
                let text = ptp::Reader::new(payload).string().unwrap_or_default();
                let code = p(1) as u16;
                match self.objects.get_mut(&p(0)) {
                    Some(o) if code == ptp::OPC_DATE_MODIFIED => {
                        o.modified = text;
                        self.respond(ptp::RC_OK, ctid, &[]);
                    }
                    Some(o) if code == OPC_OBJECT_FILE_NAME && self.can_rename => {
                        o.name = text;
                        self.respond(ptp::RC_OK, ctid, &[]);
                    }
                    Some(_) => self.respond(ptp::RC_OBJECT_PROP_NOT_SUPPORTED, ctid, &[]),
                    None => self.respond(ptp::RC_INVALID_OBJECT_HANDLE, ctid, &[]),
                }
            }
            _ => self.respond(ptp::RC_GENERAL_ERROR, ctid, &[]),
        }
    }

    /// A Cancel Request: the transaction stops, and what it would still
    /// have sent or received is dropped (a partial file stays until the
    /// host deletes it).
    fn cancel(&mut self, data: &[u8]) -> io::Result<()> {
        let code = data.get(0..2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        let tid = data
            .get(2..6)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let (Some(ptp::CANCEL_CODE), Some(tid)) = (code, tid) else {
            return Err(io::Error::other("stall"));
        };
        self.cancels.push(tid);
        self.receiving = None;
        self.pending = None;
        self.last_info = None;
        self.out.clear();
        self.inq.clear();
        self.busy = self.framing.busy_after_cancel;
        Ok(())
    }

    fn status(&mut self) -> Vec<u8> {
        self.status_polls += 1;
        let code = if self.busy > 0 {
            self.busy -= 1;
            ptp::RC_DEVICE_BUSY
        } else {
            ptp::RC_OK
        };
        let mut v = Vec::new();
        u16le(&mut v, 4);
        u16le(&mut v, code);
        v
    }

    /// Bytes from the host on the OUT pipe.
    fn receive(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
        loop {
            if let Some(mut r) = self.receiving {
                let n = (self.out.len() as u64).min(r.left) as usize;
                let chunk: Vec<u8> = self.out.drain(..n).collect();
                self.file_bytes += n as u64;
                self.zero_bytes += chunk.iter().filter(|b| **b == 0).count() as u64;
                if let Some(o) = self.objects.get_mut(&r.handle) {
                    o.data.extend_from_slice(&chunk);
                }
                r.left -= n as u64;
                if r.left > 0 {
                    self.receiving = Some(r);
                    return;
                }
                self.receiving = None;
                if let Some(o) = self.objects.get_mut(&r.handle) {
                    o.complete = true;
                    o.size = o.data.len() as u64;
                }
                self.last_info = None;
                self.respond(ptp::RC_OK, r.tid, &[]);
                continue;
            }
            if self.out.len() < ptp::HEADER_LEN {
                return;
            }
            let Ok(h) = ptp::parse_header(&self.out) else {
                self.out.clear();
                return;
            };
            match h.kind {
                ptp::CT_DATA if h.code == ptp::OP_SEND_OBJECT => {
                    self.out.drain(..ptp::HEADER_LEN);
                    self.pending = None;
                    match self.last_info {
                        Some(handle) => {
                            self.receiving = Some(Receiving {
                                tid: h.transaction,
                                handle,
                                left: u64::from(h.length) - ptp::HEADER_LEN as u64,
                            })
                        }
                        None => self.respond(0x2015, h.transaction, &[]),
                    }
                }
                _ => {
                    let len = h.length as usize;
                    if self.out.len() < len {
                        return;
                    }
                    let c: Vec<u8> = self.out.drain(..len).collect();
                    if h.kind == ptp::CT_COMMAND {
                        let params = c[ptp::HEADER_LEN..]
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|b| u32::from_le_bytes(*b))
                            .collect();
                        self.command(h.code, h.transaction, params);
                    } else {
                        self.data_phase(h.transaction, &c[ptp::HEADER_LEN..]);
                    }
                }
            }
        }
    }
}

/// A fake phone; clones share it.
#[derive(Clone)]
pub struct FakePhone(Arc<(Mutex<Phone>, Condvar)>);

impl FakePhone {
    pub fn new() -> FakePhone {
        let p = Phone {
            ops: DEFAULT_OPS.to_vec(),
            can_rename: true,
            ..Phone::default()
        };
        FakePhone(Arc::new((Mutex::new(p), Condvar::new())))
    }

    pub fn lock(&self) -> MutexGuard<'_, Phone> {
        self.0 .0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A transport connected to this phone.
    pub fn transport(&self) -> Box<dyn Transport> {
        Box::new(FakeTransport {
            phone: self.clone(),
            timeout: Duration::from_secs(1),
            current: Vec::new(),
            current_short: false,
        })
    }

    /// Adds a folder; returns its handle.
    pub fn folder(&self, parent: u32, name: &str) -> u32 {
        self.lock().new_object(FakeObj {
            parent,
            name: name.into(),
            folder: true,
            data: Vec::new(),
            size: 0,
            complete: true,
            modified: "20240102T030405".into(),
        })
    }

    /// Adds a file; returns its handle.
    pub fn file(&self, parent: u32, name: &str, data: &[u8]) -> u32 {
        self.sparse_file(parent, name, data, data.len() as u64)
    }

    /// Adds a file of `size` bytes that starts with `data` (zeros after).
    pub fn sparse_file(&self, parent: u32, name: &str, data: &[u8], size: u64) -> u32 {
        self.lock().new_object(FakeObj {
            parent,
            name: name.into(),
            folder: false,
            data: data.to_vec(),
            size,
            complete: true,
            modified: "20240102T030405".into(),
        })
    }

    /// The commands received, in order.
    pub fn ops(&self) -> Vec<u16> {
        self.lock().log.iter().map(|(op, _)| *op).collect()
    }

    pub fn find(&self, name: &str) -> Option<(u32, FakeObj)> {
        self.lock()
            .objects
            .iter()
            .find(|(_, o)| o.name == name)
            .map(|(h, o)| (*h, o.clone()))
    }
}

/// The host's end of the fake phone's pipes.
struct FakeTransport {
    phone: FakePhone,
    timeout: Duration,
    /// What is left of the packet being read, and whether it was short.
    current: Vec<u8>,
    current_short: bool,
}

impl FakeTransport {
    /// The next packet on the IN pipe, waiting at most the timeout.
    fn packet(&mut self) -> io::Result<Vec<u8>> {
        let until = Instant::now() + self.timeout;
        let (lock, cv) = &*self.phone.0;
        let mut g = lock.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if !g.framing.silent {
                if let Some(drip) = g.framing.drip {
                    drop(g);
                    std::thread::sleep(drip.min(self.timeout));
                    if drip > self.timeout {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "timeout"));
                    }
                    g = lock.lock().unwrap_or_else(|p| p.into_inner());
                }
                if let Some(p) = g.inq.pop_front() {
                    return Ok(p);
                }
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "timeout"));
            }
            g = cv
                .wait_timeout(g, left)
                .map(|r| r.0)
                .unwrap_or_else(|p| p.into_inner().0);
        }
    }
}

impl Transport for FakeTransport {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.phone.lock().receive(data);
        self.phone.0 .1.notify_all();
        Ok(())
    }

    fn end_message(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.current.is_empty() {
            // Zero-length packets are not seen in a stream.
            let p = self.packet()?;
            self.current_short = p.len() < PACKET;
            self.current = p;
        }
        let n = buf.len().min(self.current.len());
        buf[..n].copy_from_slice(&self.current[..n]);
        self.current.drain(..n);
        Ok(n)
    }

    fn read_to_short(
        &mut self,
        out: &mut Vec<u8>,
        cap: usize,
        deadline: Instant,
    ) -> io::Result<()> {
        if !self.current.is_empty() {
            out.append(&mut self.current);
            if self.current_short || out.len() > cap {
                return Ok(());
            }
        }
        loop {
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "deadline"));
            }
            let p = self.packet()?;
            out.extend_from_slice(&p);
            if p.len() < PACKET || out.len() > cap {
                return Ok(());
            }
        }
    }

    fn set_timeout(&mut self, t: Duration) {
        self.timeout = t;
    }

    fn control_out(&mut self, request: u8, data: &[u8]) -> io::Result<()> {
        let mut p = self.phone.lock();
        if p.framing.control_dead || request != ptp::USB_CANCEL_REQUEST {
            return Err(io::Error::other("stall"));
        }
        p.cancel(data)
    }

    fn control_in(&mut self, request: u8, _len: u16) -> io::Result<Vec<u8>> {
        let mut p = self.phone.lock();
        if p.framing.control_dead || request != ptp::USB_GET_DEVICE_STATUS {
            return Err(io::Error::other("stall"));
        }
        Ok(p.status())
    }

    fn reset_pipes(&mut self) -> io::Result<()> {
        let mut p = self.phone.lock();
        if p.framing.control_dead {
            return Err(io::Error::other("stall"));
        }
        p.resets += 1;
        self.current.clear();
        Ok(())
    }
}
