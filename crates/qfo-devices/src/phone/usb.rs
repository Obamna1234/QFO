//! QFO's own MTP client over USB, for macOS and Linux.
//!
//! Built on `nusb` (pure Rust, blocking calls only): the USB device list
//! comes from sysfs (Linux) or IOKit (macOS) without opening anything; a
//! phone is opened only when it shows an MTP interface. QFO then claims
//! that interface (never detaching another program's claim: if a file
//! manager holds the phone, QFO says so, [`PhoneState::Busy`]) and opens an
//! MTP session to learn the phone's name and storages.
//!
//! The session is kept only while QFO uses the phone: once nothing has
//! asked the phone for anything for [`IDLE_CLOSE`] (and no transfer holds
//! it, [`PhoneBackend::hold`]), the session is closed and the interface let
//! go, so a file manager can open the phone meanwhile. The next request
//! (browsing the phone, a transfer) opens it again. A locked phone stays
//! open, so QFO sees it being unlocked. Phones number their files afresh
//! for every session, so the ids QFO hands out name the session they come
//! from: an id from an earlier session is refused ("not found"), never
//! taken for another file.
//!
//! Only the operations QFO needs are used (see [`super::ptp`]): device and
//! storage information, listing a folder, reading a file in 1 MB pieces
//! (GetPartialObject), sending a file (SendObjectInfo + SendObject),
//! deleting a file, creating a folder and setting a file's date. Every
//! transaction is checked: container kind, operation code and transaction
//! id must match, and every dataset size is capped.
//!
//! A file being sent holds the session (other requests wait). If sending
//! is abandoned part way, or a request times out, the transaction is
//! cancelled the way the still-image class defines it (Cancel Request,
//! GetDeviceStatus until the phone is ready, both bulk pipes reset); an
//! abandoned file is then deleted. A phone that cannot cancel is let go
//! and opened afresh on the next device scan.

use super::ptp::{self, Response};
use super::{
    is_apple_mobile, is_mtp_interface, local_offset_secs, not_connected, ObjectId, ObjectInfo,
    PhoneBackend, PhoneCaps, PhoneInfo, PhoneState, StorageInfo, Upload, UNKNOWN_SIZE,
};
use nusb::transfer::{Bulk, ControlIn, ControlOut, ControlType, Direction, In, Out, Recipient};
use nusb::MaybeFuture;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How long one USB transfer may take before the phone counts as gone.
const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a request waits for a file being sent to finish (a paused
/// transfer lets go of the phone, so only a file actually being sent
/// makes others wait).
const WAIT_FOR_SESSION: Duration = Duration::from_secs(15);
/// The most objects QFO lists in one folder.
const MAX_OBJECTS: usize = 500_000;
/// The largest piece read at once.
const MAX_READ: usize = 1024 * 1024;
const TRANSFER_SIZE: usize = 256 * 1024;
/// How long a class request on the control pipe may take.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long QFO waits for a phone to finish cancelling.
const CANCEL_WAIT: Duration = Duration::from_secs(5);
/// How long one request (command, data, answer) may take in all. A read
/// is at most 1 MB, which a phone sends in well under a second.
const TRANSACTION_LIMIT: Duration = Duration::from_secs(60);
/// How often a request a phone answers with "device busy" is asked
/// again, and how long QFO waits before each time (R-L3: Android says
/// busy for a moment, for instance while its media scanner runs).
const BUSY_RETRIES: u32 = 5;
const BUSY_WAIT: Duration = Duration::from_millis(500);
/// How long a phone nobody uses stays open (owner decision: the phone is
/// open only while it is browsed or a transfer runs).
pub const IDLE_CLOSE: Duration = Duration::from_secs(20);

/// Session numbers, unique in this run (see [`Conn::id_out`]).
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

fn usb_err(e: io::Error) -> io::Error {
    match e.kind() {
        io::ErrorKind::ConnectionAborted => not_connected(),
        _ => e,
    }
}

fn too_slow() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "the phone took too long to answer")
}

fn protocol_error(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("the phone answered out of step ({what})"),
    )
}

/// A response from its header and parameters.
fn response_of(h: &ptp::Header, body: &[u8]) -> Response {
    Response {
        code: h.code,
        transaction: h.transaction,
        params: body
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect(),
    }
}

/// What a response code means for QFO.
fn response_error(code: u16) -> io::Error {
    use io::ErrorKind as K;
    let (kind, msg) = match code {
        ptp::RC_STORE_FULL | ptp::RC_OBJECT_TOO_LARGE => {
            (K::StorageFull, "the phone's storage is full")
        }
        ptp::RC_STORE_READ_ONLY | ptp::RC_OBJECT_WRITE_PROTECTED | ptp::RC_ACCESS_DENIED => {
            (K::PermissionDenied, "the phone does not allow this")
        }
        ptp::RC_INVALID_OBJECT_HANDLE | ptp::RC_INVALID_PARENT_OBJECT => {
            (K::NotFound, "the file or folder is no longer on the phone")
        }
        ptp::RC_INVALID_STORAGE_ID | ptp::RC_STORE_NOT_AVAILABLE => (
            K::NotFound,
            "the phone's storage is not available (is it locked?)",
        ),
        ptp::RC_OPERATION_NOT_SUPPORTED
        | ptp::RC_DEVICE_PROP_NOT_SUPPORTED
        | ptp::RC_INVALID_OBJECT_PROP_CODE
        | ptp::RC_OBJECT_PROP_NOT_SUPPORTED => (K::Unsupported, "the phone does not support this"),
        ptp::RC_DEVICE_BUSY => (K::ResourceBusy, "the phone is busy"),
        ptp::RC_SESSION_NOT_OPEN => (K::NotConnected, "the phone closed the connection"),
        // Not Interrupted: readers retry that without end (R-L1).
        ptp::RC_TRANSACTION_CANCELLED => (K::Other, "the phone cancelled the transfer"),
        _ => (K::Other, "the phone reported an error"),
    };
    io::Error::new(kind, format!("{msg} (MTP 0x{code:04X})"))
}

fn handle(id: &str) -> io::Result<u32> {
    u32::from_str_radix(id, 16)
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "bad object id"))
}

fn storage_id(key: &str) -> io::Result<u32> {
    u32::from_str_radix(key, 16).map_err(|_| io::Error::new(io::ErrorKind::NotFound, "bad storage"))
}

// ----------------------------------------------------------- transport

/// The USB side of an MTP session: the interface's two bulk pipes and the
/// still-image class requests on its control pipe. [`NusbTransport`] is the
/// real one; tests use a fake phone that speaks MTP from memory.
pub(crate) trait Transport: Send {
    /// Sends bytes on the bulk OUT pipe (buffered).
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    /// Ends the message being sent (a short or zero-length packet).
    fn end_message(&mut self) -> io::Result<()>;
    /// Reads from the bulk IN pipe as a stream (packet boundaries,
    /// zero-length packets included, are not seen); never returns 0 bytes
    /// for a non-empty `buf`.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    /// Appends what arrives on the bulk IN pipe up to the end of a short
    /// packet, stopping once `out` holds more than `cap` bytes.
    /// Stops with a timeout at `deadline`, whatever the phone sends.
    fn read_to_short(&mut self, out: &mut Vec<u8>, cap: usize, deadline: Instant)
        -> io::Result<()>;
    /// How long one read or write may wait.
    fn set_timeout(&mut self, t: Duration);
    /// A class request with data to the interface (Cancel: 0x64).
    fn control_out(&mut self, request: u8, data: &[u8]) -> io::Result<()>;
    /// A class request reading from the interface (GetDeviceStatus: 0x67).
    fn control_in(&mut self, request: u8, len: u16) -> io::Result<Vec<u8>>;
    /// Drops every pending transfer and what was read but not used, and
    /// clears a halt on both bulk pipes.
    fn reset_pipes(&mut self) -> io::Result<()>;
}

/// The real transport: a claimed interface, through `nusb`.
struct NusbTransport {
    interface: nusb::Interface,
    ep_in: u8,
    ep_out: u8,
    reader: Option<nusb::io::EndpointRead<Bulk>>,
    writer: Option<nusb::io::EndpointWrite<Bulk>>,
    timeout: Duration,
}

impl NusbTransport {
    fn open(dev: &nusb::DeviceInfo, port: &MtpPort) -> io::Result<NusbTransport> {
        let device = dev.open().wait().map_err(io::Error::from)?;
        let interface = device
            .claim_interface(port.iface)
            .wait()
            .map_err(io::Error::from)?;
        let mut t = NusbTransport {
            interface,
            ep_in: port.ep_in,
            ep_out: port.ep_out,
            reader: None,
            writer: None,
            timeout: IO_TIMEOUT,
        };
        t.open_pipes()?;
        Ok(t)
    }

    fn open_pipes(&mut self) -> io::Result<()> {
        self.reader = Some(
            self.interface
                .endpoint::<Bulk, In>(self.ep_in)
                .map_err(io::Error::from)?
                .reader(TRANSFER_SIZE)
                .with_num_transfers(2)
                .with_read_timeout(self.timeout),
        );
        self.writer = Some(
            self.interface
                .endpoint::<Bulk, Out>(self.ep_out)
                .map_err(io::Error::from)?
                .writer(TRANSFER_SIZE)
                .with_num_transfers(4)
                .with_write_timeout(self.timeout),
        );
        Ok(())
    }

    fn reader(&mut self) -> io::Result<&mut nusb::io::EndpointRead<Bulk>> {
        self.reader.as_mut().ok_or_else(not_connected)
    }

    fn writer(&mut self) -> io::Result<&mut nusb::io::EndpointWrite<Bulk>> {
        self.writer.as_mut().ok_or_else(not_connected)
    }

    fn class_request(&self, request: u8) -> (ControlType, Recipient, u8, u16, u16) {
        (
            ControlType::Class,
            Recipient::Interface,
            request,
            0,
            u16::from(self.interface.interface_number()),
        )
    }
}

impl Transport for NusbTransport {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.writer()?.write_all(data).map_err(usb_err)
    }

    fn end_message(&mut self) -> io::Result<()> {
        self.writer()?.flush_end().map_err(usb_err)
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.reader()?.read(buf).map_err(usb_err)? {
            0 if !buf.is_empty() => Err(not_connected()),
            n => Ok(n),
        }
    }

    fn read_to_short(
        &mut self,
        out: &mut Vec<u8>,
        cap: usize,
        deadline: Instant,
    ) -> io::Result<()> {
        let mut msg = self.reader()?.until_short_packet();
        let mut buf = vec![0u8; TRANSFER_SIZE];
        while out.len() <= cap {
            if Instant::now() >= deadline {
                return Err(too_slow());
            }
            let want = buf.len().min(cap + 1 - out.len());
            match msg.read(&mut buf[..want]).map_err(usb_err)? {
                0 => break,
                n => out.extend_from_slice(&buf[..n]),
            }
        }
        if out.len() <= cap {
            msg.consume_end()
                .map_err(|_| protocol_error("no end of message"))?;
        }
        Ok(())
    }

    fn set_timeout(&mut self, t: Duration) {
        self.timeout = t;
        if let Some(r) = self.reader.as_mut() {
            r.set_read_timeout(t);
        }
        if let Some(w) = self.writer.as_mut() {
            w.set_write_timeout(t);
        }
    }

    fn control_out(&mut self, request: u8, data: &[u8]) -> io::Result<()> {
        let (control_type, recipient, request, value, index) = self.class_request(request);
        self.interface
            .control_out(
                ControlOut {
                    control_type,
                    recipient,
                    request,
                    value,
                    index,
                    data,
                },
                CONTROL_TIMEOUT,
            )
            .wait()
            .map_err(|e| usb_err(io::Error::from(e)))
    }

    fn control_in(&mut self, request: u8, len: u16) -> io::Result<Vec<u8>> {
        let (control_type, recipient, request, value, index) = self.class_request(request);
        self.interface
            .control_in(
                ControlIn {
                    control_type,
                    recipient,
                    request,
                    value,
                    index,
                    length: len,
                },
                CONTROL_TIMEOUT,
            )
            .wait()
            .map_err(|e| usb_err(io::Error::from(e)))
    }

    fn reset_pipes(&mut self) -> io::Result<()> {
        let mut result = Ok(());
        if let Some(r) = self.reader.take() {
            let mut ep = r.into_inner();
            ep.cancel_all();
            while ep.pending() > 0 && ep.wait_next_complete(CONTROL_TIMEOUT).is_some() {}
            if let Err(e) = ep.clear_halt().wait() {
                result = Err(usb_err(io::Error::from(e)));
            }
        }
        if let Some(w) = self.writer.take() {
            let mut ep = w.into_inner();
            ep.cancel_all();
            while ep.pending() > 0 && ep.wait_next_complete(CONTROL_TIMEOUT).is_some() {}
            if let Err(e) = ep.clear_halt().wait() {
                result = Err(usb_err(io::Error::from(e)));
            }
        }
        self.open_pipes()?;
        result
    }
}

// ------------------------------------------------------------- session

/// Time limits of a session (shorter in tests).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// How long one USB transfer may take before the phone counts as gone.
    pub io_timeout: Duration,
    /// How long a request waits for a file being sent to finish.
    pub wait_for_session: Duration,
    /// How long one request may take in all, however the phone drips its
    /// answer (finding SS1).
    pub transaction: Duration,
    /// How long to wait before asking a busy phone again.
    pub busy_wait: Duration,
    /// How long a phone nobody uses stays open.
    pub idle_close: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            io_timeout: IO_TIMEOUT,
            wait_for_session: WAIT_FOR_SESSION,
            transaction: TRANSACTION_LIMIT,
            busy_wait: BUSY_WAIT,
            idle_close: IDLE_CLOSE,
        }
    }
}

/// An open MTP session on a claimed interface.
struct Session {
    io: Box<dyn Transport>,
    transaction: u32,
    limits: Limits,
    /// When the request under way must be over.
    deadline: Option<Instant>,
}

impl Session {
    /// Opens a session over a transport (closing one an earlier run left
    /// open).
    fn open(io: Box<dyn Transport>, limits: Limits) -> io::Result<Session> {
        let mut s = Session {
            io,
            transaction: 0,
            limits,
            deadline: None,
        };
        s.io.set_timeout(limits.io_timeout);
        // A clean start: whatever an earlier session left in the pipes
        // (say, after a timeout) is dropped.
        let _ = s.io.reset_pipes();
        let r = s.transact(ptp::OP_OPEN_SESSION, &[1], None, 0)?.0;
        match r.code {
            ptp::RC_OK => {}
            ptp::RC_SESSION_ALREADY_OPEN => {
                // Left open by an earlier run: start afresh.
                let _ = s.transact(ptp::OP_CLOSE_SESSION, &[], None, 0);
                s.transaction = 0;
                s.ok(ptp::OP_OPEN_SESSION, &[1], None, 0)?;
            }
            code => return Err(response_error(code)),
        }
        Ok(s)
    }

    /// Ends the session politely; the interface is let go when the
    /// transport is dropped.
    fn close(mut self) {
        self.io.set_timeout(CONTROL_TIMEOUT);
        let _ = self.ok(ptp::OP_CLOSE_SESSION, &[], None, 0);
    }

    /// Cancels transaction `tid` the way the still-image class defines it:
    /// a Cancel Request on the control pipe, then GetDeviceStatus until the
    /// phone says it is ready, then both bulk pipes are reset (R-M1).
    fn cancel(&mut self, tid: u32) -> io::Result<()> {
        self.io
            .control_out(ptp::USB_CANCEL_REQUEST, &ptp::cancel_request(tid))?;
        let until = Instant::now() + CANCEL_WAIT;
        loop {
            let st = self.io.control_in(ptp::USB_GET_DEVICE_STATUS, 64)?;
            match ptp::device_status_code(&st)? {
                ptp::RC_OK => break,
                // Still busy cancelling (or says the transaction was
                // cancelled): ask again.
                _ if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the phone did not finish cancelling",
                    ))
                }
            }
        }
        self.io.reset_pipes()
    }

    /// After a transaction timed out: cancels it so the session can go on.
    fn recover(&mut self) -> io::Result<()> {
        let tid = self.transaction;
        self.cancel(tid)
    }

    fn next_transaction(&mut self) -> u32 {
        // 0 is only for OpenSession; 0xFFFFFFFF is reserved.
        self.transaction = match self.transaction.wrapping_add(1) {
            0 | 0xFFFF_FFFF => 1,
            n => n,
        };
        self.transaction
    }

    /// Starts the clock for one request ([`Limits::transaction`]).
    fn arm(&mut self) {
        self.deadline = Some(Instant::now() + self.limits.transaction);
    }

    /// The request is over: USB transfers get their usual timeout again.
    fn disarm(&mut self) {
        self.deadline = None;
        self.io.set_timeout(self.limits.io_timeout);
    }

    /// Fails once the request has taken too long; otherwise lets the next
    /// USB transfer wait only for what is left of its time.
    fn time_left(&mut self) -> io::Result<()> {
        if let Some(d) = self.deadline {
            let left = d.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(too_slow());
            }
            self.io.set_timeout(left.min(self.limits.io_timeout));
        }
        Ok(())
    }

    fn send_message(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.time_left()?;
        self.io.write(bytes)?;
        self.io.end_message()
    }

    fn read_exact(&mut self, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            self.time_left()?;
            let n = self.io.read(buf)?;
            buf = &mut buf[n..];
        }
        Ok(())
    }

    /// Reads one container: its header, then exactly the length the header
    /// gives, so packet boundaries do not matter (a missing zero-length
    /// packet, or a response straight after the data, R-M3). A length of
    /// 0xFFFFFFFF ("more than 4 GB") is read up to a short packet. At most
    /// `cap` bytes after the header.
    fn read_container(&mut self, cap: usize) -> io::Result<(ptp::Header, Vec<u8>)> {
        let mut head = [0u8; ptp::HEADER_LEN];
        self.read_exact(&mut head)?;
        let h = ptp::parse_header(&head)?;
        let too_much = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "the phone sent more data than expected",
            )
        };
        if h.length == u32::MAX {
            let mut v = Vec::new();
            self.time_left()?;
            let deadline = self
                .deadline
                .unwrap_or_else(|| Instant::now() + self.limits.transaction);
            self.io.read_to_short(&mut v, cap, deadline)?;
            if v.len() > cap {
                return Err(too_much());
            }
            return Ok((h, v));
        }
        let len = h.length as usize - ptp::HEADER_LEN;
        if len > cap {
            return Err(too_much());
        }
        let mut v = vec![0u8; len];
        self.read_exact(&mut v)?;
        Ok((h, v))
    }

    fn read_response(&mut self, tid: u32) -> io::Result<Response> {
        let (h, body) = self.read_container(5 * 4)?;
        if h.kind != ptp::CT_RESPONSE || h.transaction != tid {
            return Err(protocol_error("transaction id"));
        }
        Ok(response_of(&h, &body))
    }

    /// One transaction: command, optional data out, optional data in (at
    /// most `in_cap` bytes), response; in at most [`Limits::transaction`].
    fn transact(
        &mut self,
        op: u16,
        params: &[u32],
        data_out: Option<&[u8]>,
        in_cap: usize,
    ) -> io::Result<(Response, Vec<u8>)> {
        self.arm();
        let r = self.transact_now(op, params, data_out, in_cap);
        self.disarm();
        r
    }

    fn transact_now(
        &mut self,
        op: u16,
        params: &[u32],
        data_out: Option<&[u8]>,
        in_cap: usize,
    ) -> io::Result<(Response, Vec<u8>)> {
        let tid = if op == ptp::OP_OPEN_SESSION {
            self.transaction = 0;
            0
        } else {
            self.next_transaction()
        };
        self.send_message(&ptp::command(op, tid, params))?;
        if let Some(data) = data_out {
            let mut msg = ptp::data_header(op, tid, data.len() as u64).to_vec();
            msg.extend_from_slice(data);
            self.send_message(&msg)?;
        }
        let (h, body) = self.read_container(in_cap.max(5 * 4))?;
        if h.transaction != tid {
            return Err(protocol_error("transaction id"));
        }
        match h.kind {
            ptp::CT_RESPONSE if body.len() <= 5 * 4 => Ok((response_of(&h, &body), Vec::new())),
            ptp::CT_DATA if h.code == op && in_cap > 0 => Ok((self.read_response(tid)?, body)),
            _ => Err(protocol_error("unexpected container")),
        }
    }

    /// A transaction that must succeed; returns its data and parameters.
    /// A phone that says it is busy is asked again a few times (R-L3).
    fn ok(
        &mut self,
        op: u16,
        params: &[u32],
        data_out: Option<&[u8]>,
        in_cap: usize,
    ) -> io::Result<(Vec<u32>, Vec<u8>)> {
        let mut tries = 0;
        loop {
            let (r, data) = self.transact(op, params, data_out, in_cap)?;
            match r.code {
                ptp::RC_OK => return Ok((r.params, data)),
                ptp::RC_DEVICE_BUSY if tries < BUSY_RETRIES => {
                    tries += 1;
                    std::thread::sleep(self.limits.busy_wait);
                }
                code => return Err(response_error(code)),
            }
        }
    }

    fn device_info(&mut self) -> io::Result<ptp::DeviceInfo> {
        let (_, d) = self.ok(ptp::OP_GET_DEVICE_INFO, &[], None, 64 * 1024)?;
        Ok(ptp::parse_device_info(&d)?)
    }

    fn storage_ids(&mut self) -> io::Result<Vec<u32>> {
        let (_, d) = self.ok(ptp::OP_GET_STORAGE_IDS, &[], None, 64 * 1024)?;
        // A storage id whose low half is 0 is an empty slot (no SD card).
        Ok(ptp::Reader::new(&d)
            .array_u32()?
            .into_iter()
            .filter(|id| id & 0xFFFF != 0)
            .collect())
    }

    fn storage_info(&mut self, id: u32) -> io::Result<StorageInfo> {
        let (_, d) = self.ok(ptp::OP_GET_STORAGE_INFO, &[id], None, 64 * 1024)?;
        let s = ptp::parse_storage_info(&d)?;
        let description = if s.description.trim().is_empty() {
            s.label.clone()
        } else {
            s.description.clone()
        };
        Ok(StorageInfo {
            key: format!("{id:08x}"),
            description: qfo_core::naming::clean_line(description.trim(), 60),
            free_bytes: s.free_bytes,
            total_bytes: s.max_capacity,
            read_only: s.read_only(),
            removable: s.removable(),
        })
    }

    fn object_info(&mut self, h: u32) -> io::Result<ObjectInfo> {
        let (_, d) = self.ok(ptp::OP_GET_OBJECT_INFO, &[h], None, 64 * 1024)?;
        let o = ptp::parse_object_info(&d)?;
        let size = if o.compressed_size == u32::MAX && !o.is_folder() {
            // "4 GB or more": the real size is the ObjectSize property
            // (64 bits). Without it the size is unknown, never 4 GB (R-M2).
            match self.ok(
                ptp::OP_GET_OBJECT_PROP_VALUE,
                &[h, u32::from(ptp::OPC_OBJECT_SIZE)],
                None,
                8,
            ) {
                Ok((_, v)) => ptp::Reader::new(&v).u64().unwrap_or(UNKNOWN_SIZE),
                Err(e) if fatal(&e) => return Err(e),
                Err(_) => UNKNOWN_SIZE,
            }
        } else {
            u64::from(o.compressed_size)
        };
        Ok(ObjectInfo {
            id: format!("{h:08x}"),
            name: o.file_name.clone(),
            is_folder: o.is_folder(),
            size,
            modified: ptp::parse_datetime(&o.date_modified, local_offset_secs),
        })
    }
}

// ---------------------------------------------------------- connections

/// Opens the phone's interface again (after it was closed for idleness).
type Reopen = Box<dyn Fn() -> io::Result<Box<dyn Transport>> + Send + Sync>;

struct Conn {
    /// The session, or `None` while a file is being sent, while the phone
    /// is closed for idleness (`closed`) or being opened again, or once
    /// dead.
    slot: Mutex<Option<Session>>,
    cv: Condvar,
    dead: AtomicBool,
    /// Closed because nobody used it (changed with `slot` locked).
    closed: AtomicBool,
    /// How to open it again (`None`: it cannot be, so it is never closed).
    reopen: Option<Reopen>,
    /// The session number that object ids carry.
    session_no: AtomicU64,
    /// When something last asked the phone for anything.
    last_used: Mutex<Instant>,
    /// Transfers holding the phone open ([`PhoneBackend::hold`]).
    holds: AtomicUsize,
    info: Mutex<PhoneInfo>,
    caps: PhoneCaps,
    partial64: bool,
    limits: Limits,
}

impl Conn {
    fn kill(&self) {
        self.dead.store(true, Ordering::SeqCst);
        self.cv.notify_all();
    }

    fn touch(&self) {
        if let Ok(mut t) = self.last_used.lock() {
            *t = Instant::now();
        }
    }

    /// An object id for handle `h` of the current session.
    fn id_out(&self, h: u32) -> ObjectId {
        format!("{h:08x}-{:x}", self.session_no.load(Ordering::SeqCst))
    }

    /// The handle in an id this session handed out. An id from an earlier
    /// session may name another file now, so it is refused.
    fn id_in(&self, id: &str) -> io::Result<u32> {
        let bad = || io::Error::new(io::ErrorKind::NotFound, "bad object id");
        let (h, no) = id.split_once('-').ok_or_else(bad)?;
        let no = u64::from_str_radix(no, 16).map_err(|_| bad())?;
        if no != self.session_no.load(Ordering::SeqCst) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the phone was opened again since this was listed",
            ));
        }
        handle(h)
    }

    /// Ids in listings for the current session.
    fn ids_out(&self, mut o: ObjectInfo) -> ObjectInfo {
        if let Ok(h) = handle(&o.id) {
            o.id = self.id_out(h);
        }
        o
    }

    /// Closes the phone if nobody has used it for a while (and it is
    /// ready: a locked phone stays open, so QFO sees it unlocked).
    fn close_if_idle(&self) {
        if self.reopen.is_none()
            || self.holds.load(Ordering::SeqCst) > 0
            || self.dead.load(Ordering::SeqCst)
        {
            return;
        }
        let ready = self
            .info
            .lock()
            .map(|i| i.state == PhoneState::Ready)
            .unwrap_or(false);
        let idle = self
            .last_used
            .lock()
            .map(|t| t.elapsed() >= self.limits.idle_close)
            .unwrap_or(false);
        if !ready || !idle {
            return;
        }
        let session = {
            let Ok(mut g) = self.slot.lock() else {
                return;
            };
            let Some(s) = g.take() else {
                return;
            };
            self.closed.store(true, Ordering::SeqCst);
            s
        };
        session.close();
    }

    /// Opens the phone again for a request.
    fn open_again(&self) -> io::Result<Session> {
        let r = self
            .reopen
            .as_ref()
            .ok_or_else(not_connected)
            .and_then(|f| f())
            .and_then(|io| Session::open(io, self.limits));
        match r {
            Ok(s) => {
                self.session_no.store(
                    NEXT_SESSION.fetch_add(1, Ordering::SeqCst),
                    Ordering::SeqCst,
                );
                self.touch();
                Ok(s)
            }
            Err(e) => {
                // Shown as busy or not allowed, and tried again on the
                // device scans like any phone that could not be opened.
                let state = match state_for_open_error(&e) {
                    PhoneState::Busy => PhoneState::Busy,
                    PhoneState::NoAccess => PhoneState::NoAccess,
                    _ => PhoneState::Failed,
                };
                if let Ok(mut i) = self.info.lock() {
                    i.state = state;
                }
                self.kill();
                Err(match state {
                    PhoneState::Busy => io::Error::new(
                        io::ErrorKind::ResourceBusy,
                        "another program is using the phone",
                    ),
                    PhoneState::NoAccess => io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "QFO is not allowed to open the phone",
                    ),
                    _ => not_connected(),
                })
            }
        }
    }

    /// Waits for the session (while a file is sent) and takes it, opening
    /// the phone again if it was closed for idleness. `quiet`: for the
    /// device scan, which neither counts as using the phone nor opens it.
    fn checkout_as(&self, quiet: bool) -> io::Result<Session> {
        let until = Instant::now() + self.limits.wait_for_session;
        let mut g = self.slot.lock().map_err(|_| not_connected())?;
        loop {
            if self.dead.load(Ordering::SeqCst) {
                return Err(not_connected());
            }
            if let Some(s) = g.take() {
                if !quiet {
                    self.touch();
                }
                return Ok(s);
            }
            if self.closed.load(Ordering::SeqCst) {
                if quiet {
                    return Err(io::Error::new(io::ErrorKind::WouldBlock, "closed"));
                }
                // Others wait meanwhile, as for a file being sent.
                self.closed.store(false, Ordering::SeqCst);
                drop(g);
                return self.open_again();
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    "the phone is busy sending a file",
                ));
            }
            g = self
                .cv
                .wait_timeout(g, left.min(Duration::from_secs(1)))
                .map_err(|_| not_connected())?
                .0;
        }
    }

    fn checkout(&self) -> io::Result<Session> {
        self.checkout_as(false)
    }

    fn checkin(&self, s: Session) {
        if let Ok(mut g) = self.slot.lock() {
            *g = Some(s);
        }
        self.touch();
        self.cv.notify_all();
    }

    /// Runs `f` with the session. A USB failure or an out-of-step answer
    /// ends the connection (it is opened again on the next device scan).
    fn with<T>(&self, f: impl FnOnce(&mut Session) -> io::Result<T>) -> io::Result<T> {
        self.with_as(false, f)
    }

    fn with_as<T>(
        &self,
        quiet: bool,
        f: impl FnOnce(&mut Session) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut s = self.checkout_as(quiet)?;
        let r = f(&mut s);
        let back = |s| {
            if quiet {
                self.put_back(s)
            } else {
                self.checkin(s)
            }
        };
        match &r {
            // A phone that was only slow: cancelled, it goes on (R-M1).
            Err(e) if e.kind() == io::ErrorKind::TimedOut && s.recover().is_ok() => back(s),
            Err(e) if fatal(e) => self.kill(),
            _ => back(s),
        }
        r
    }

    /// Returns the session without counting as use.
    fn put_back(&self, s: Session) {
        if let Ok(mut g) = self.slot.lock() {
            *g = Some(s);
        }
        self.cv.notify_all();
    }
}

impl Conn {
    /// Starts a session over a transport and asks the phone what it is
    /// and what it can do.
    fn start(
        io: Box<dyn Transport>,
        limits: Limits,
        key: &str,
        reopen: Option<Reopen>,
    ) -> Result<Conn, PhoneState> {
        let mut s = Session::open(io, limits).map_err(|e| state_for_open_error(&e))?;
        let Ok(di) = s.device_info() else {
            return Err(PhoneState::Failed);
        };
        let friendly = if di.device_props.contains(&ptp::DPC_DEVICE_FRIENDLY_NAME) {
            s.ok(
                ptp::OP_GET_DEVICE_PROP_VALUE,
                &[u32::from(ptp::DPC_DEVICE_FRIENDLY_NAME)],
                None,
                1024,
            )
            .ok()
            .and_then(|(_, d)| ptp::Reader::new(&d).string().ok())
        } else {
            None
        };
        let can_set = di.supports(ptp::OP_SET_OBJECT_PROP_VALUE)
            && di.supports(ptp::OP_GET_OBJECT_PROP_DESC)
            && s.ok(
                ptp::OP_GET_OBJECT_PROP_DESC,
                &[
                    u32::from(ptp::OPC_DATE_MODIFIED),
                    u32::from(ptp::OF_UNDEFINED),
                ],
                None,
                4096,
            )
            .ok()
            .and_then(|(_, d)| ptp::prop_desc_settable(&d, ptp::OPC_DATE_MODIFIED).ok())
            .unwrap_or(false);
        let can_rename = di.supports(ptp::OP_SET_OBJECT_PROP_VALUE)
            && di.supports(ptp::OP_GET_OBJECT_PROP_DESC)
            && s.ok(
                ptp::OP_GET_OBJECT_PROP_DESC,
                &[
                    u32::from(ptp::OPC_OBJECT_FILE_NAME),
                    u32::from(ptp::OF_UNDEFINED),
                ],
                None,
                4096,
            )
            .ok()
            .and_then(|(_, d)| ptp::prop_desc_settable(&d, ptp::OPC_OBJECT_FILE_NAME).ok())
            .unwrap_or(false);
        let partial64 = di.supports(0x95C1);
        let caps = PhoneCaps {
            // Android sets a new file's date from the one sent with it;
            // QFO checks after every file and falls back if not.
            mtime_on_create: true,
            can_set_mtime: can_set,
            arrival_order: true,
            max_file_size: Some(u64::from(u32::MAX) - 1),
            can_rename,
        };
        let info = PhoneInfo {
            key: key.to_string(),
            name: super::display_name(friendly.as_deref(), &di.manufacturer, &di.model),
            manufacturer: qfo_core::naming::clean_line(&di.manufacturer, 60),
            model: qfo_core::naming::clean_line(&di.model, 60),
            state: PhoneState::Locked,
            storages: Vec::new(),
        };
        Ok(Conn {
            slot: Mutex::new(Some(s)),
            cv: Condvar::new(),
            dead: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            reopen,
            session_no: AtomicU64::new(NEXT_SESSION.fetch_add(1, Ordering::SeqCst)),
            last_used: Mutex::new(Instant::now()),
            holds: AtomicUsize::new(0),
            info: Mutex::new(info),
            caps,
            partial64,
            limits,
        })
    }
}

/// Errors after which the session cannot be trusted.
fn fatal(e: &io::Error) -> bool {
    use io::ErrorKind as K;
    matches!(
        e.kind(),
        K::NotConnected
            | K::ConnectionAborted
            | K::ConnectionReset
            | K::TimedOut
            | K::InvalidData
            | K::UnexpectedEof
            | K::BrokenPipe
    )
}

/// The MTP client for macOS and Linux.
#[derive(Default)]
pub struct UsbBackend {
    shared: Arc<Phones>,
}

/// The phones a [`UsbBackend`] knows, shared with the threads that open
/// them.
#[derive(Default)]
struct Phones {
    conns: Mutex<HashMap<String, Arc<Conn>>>,
    /// Phones that could not be opened (or whose connection broke), by
    /// key.
    failed: Mutex<HashMap<String, Failure>>,
    /// Phones being opened on a thread of their own.
    connecting: Mutex<HashSet<String>>,
}

/// A phone that could not be opened or whose connection broke.
#[derive(Clone)]
struct Failure {
    info: PhoneInfo,
    /// Not tried again before this.
    retry_at: Instant,
    /// Failures in a row (since it was last ready).
    count: u32,
}

/// The first wait before a failed phone is tried again; it doubles with
/// each failure in a row, up to [`MAX_RETRY`] (finding SS1: a phone that
/// never answers used to cost 30 s on every device scan).
const FIRST_RETRY: Duration = Duration::from_secs(4);
const MAX_RETRY: Duration = Duration::from_secs(300);

fn retry_after(count: u32) -> Duration {
    FIRST_RETRY
        .saturating_mul(1 << count.saturating_sub(1).min(16))
        .min(MAX_RETRY)
}

/// How a phone is opened (tests: a fake phone).
type Opener = Box<dyn FnOnce() -> Result<Arc<Conn>, Box<PhoneInfo>> + Send>;

impl Phones {
    fn failed(&self, key: &str, info: PhoneInfo) {
        if let Ok(mut f) = self.failed.lock() {
            let count = f.get(key).map_or(0, |x| x.count) + 1;
            f.insert(
                key.to_string(),
                Failure {
                    info,
                    retry_at: Instant::now() + retry_after(count),
                    count,
                },
            );
        }
    }

    /// What to show for the phone `key` that is plugged in, opening it on
    /// a thread of its own if needed (finding SS1: opening a phone can
    /// take a minute, and the device scan must go on meanwhile). `None`:
    /// being opened.
    fn track(self: &Arc<Self>, key: &str, open: Opener) -> Option<PhoneInfo> {
        let existing = self.conns.lock().ok().and_then(|m| m.get(key).cloned());
        if let Some(c) = existing {
            if !c.dead.load(Ordering::SeqCst) {
                let info = UsbBackend::refresh(&c);
                if info.state == PhoneState::Ready {
                    if let Ok(mut f) = self.failed.lock() {
                        f.remove(key);
                    }
                }
                if c.dead.load(Ordering::SeqCst) {
                    // Broke while refreshing: tried again later.
                    self.failed(
                        key,
                        PhoneInfo {
                            state: PhoneState::Failed,
                            ..info.clone()
                        },
                    );
                }
                return Some(info);
            }
            if let Ok(mut m) = self.conns.lock() {
                m.remove(key);
            }
            let info = c.info.lock().map(|i| i.clone()).ok()?;
            // Busy or not allowed when it was opened again: says so.
            let state = match info.state {
                PhoneState::Busy | PhoneState::NoAccess => info.state,
                _ => PhoneState::Failed,
            };
            self.failed(key, PhoneInfo { state, ..info });
        }
        let failure = self.failed.lock().ok().and_then(|f| f.get(key).cloned());
        if let Some(f) = &failure {
            if Instant::now() < f.retry_at {
                return Some(f.info.clone());
            }
        }
        let shown = failure.map(|f| f.info);
        let started = self
            .connecting
            .lock()
            .map(|mut c| c.insert(key.to_string()))
            .unwrap_or(false);
        if !started {
            return shown;
        }
        let me = Arc::clone(self);
        let k = key.to_string();
        let spawned = std::thread::Builder::new()
            .name("qfo-phone-open".into())
            .spawn(move || {
                match open() {
                    Ok(c) => {
                        if let Ok(mut m) = me.conns.lock() {
                            m.insert(k.clone(), c);
                        }
                    }
                    Err(info) => me.failed(&k, *info),
                }
                if let Ok(mut c) = me.connecting.lock() {
                    c.remove(&k);
                }
            });
        if spawned.is_err() {
            if let Ok(mut c) = self.connecting.lock() {
                c.remove(key);
            }
        }
        shown
    }

    /// Unplugged phones: their sessions end and their failures are
    /// forgotten.
    fn keep_only(&self, present: &[String]) {
        if let Ok(mut m) = self.conns.lock() {
            m.retain(|k, c| {
                let keep = present.contains(k);
                if !keep {
                    c.kill();
                }
                keep
            });
        }
        if let Ok(mut f) = self.failed.lock() {
            f.retain(|k, _| present.contains(k));
        }
    }
}

/// An MTP interface on a USB device: its number and bulk endpoints.
struct MtpPort {
    iface: u8,
    ep_in: u8,
    ep_out: u8,
}

fn mtp_port(dev: &nusb::DeviceInfo) -> Option<u8> {
    dev.interfaces()
        .find(|i| {
            is_mtp_interface(i.class(), i.subclass(), i.protocol(), i.interface_string())
                // Android's MTP interface when the system did not read its
                // name: vendor class 0xFF/0xFF/0.
                || (i.interface_string().is_none()
                    && i.class() == 0xFF
                    && i.subclass() == 0xFF
                    && i.protocol() == 0)
        })
        .map(|i| i.interface_number())
}

fn endpoints(device: &nusb::Device, iface: u8) -> Option<MtpPort> {
    let config = device.active_configuration().ok()?;
    let alt = config
        .interface_alt_settings()
        .find(|a| a.interface_number() == iface && a.alternate_setting() == 0)?;
    let mut ep_in = None;
    let mut ep_out = None;
    for ep in alt.endpoints() {
        if ep.transfer_type() != nusb::descriptors::TransferType::Bulk {
            continue;
        }
        match ep.direction() {
            Direction::In => ep_in = ep_in.or(Some(ep.address())),
            Direction::Out => ep_out = ep_out.or(Some(ep.address())),
        }
    }
    Some(MtpPort {
        iface,
        ep_in: ep_in?,
        ep_out: ep_out?,
    })
}

fn key_for(dev: &nusb::DeviceInfo) -> String {
    let serial = dev.serial_number().map(str::to_string).unwrap_or_else(|| {
        // No serial number: the USB port identifies it while plugged in.
        format!(
            "{:04x}:{:04x}@{}:{}",
            dev.vendor_id(),
            dev.product_id(),
            dev.bus_id(),
            dev.device_address()
        )
    });
    qfo_core::phonepath::device_key(
        dev.manufacturer_string().unwrap_or(""),
        dev.product_string().unwrap_or(""),
        &serial,
    )
}

fn state_for_open_error(e: &io::Error) -> PhoneState {
    match e.kind() {
        io::ErrorKind::ResourceBusy => PhoneState::Busy,
        io::ErrorKind::PermissionDenied => PhoneState::NoAccess,
        _ => {
            // nusb reports a claimed interface as "Busy" in its own kinds;
            // through io::Error that is ResourceBusy or Other("busy").
            let m = e.to_string().to_ascii_lowercase();
            if m.contains("busy") || m.contains("in use") || m.contains("exclusive") {
                PhoneState::Busy
            } else if m.contains("permission") || m.contains("access") {
                PhoneState::NoAccess
            } else {
                PhoneState::Failed
            }
        }
    }
}

impl UsbBackend {
    pub fn new() -> UsbBackend {
        UsbBackend::default()
    }

    /// Starts a session over any transport and adds the phone as `key`
    /// (tests: a fake phone).
    #[cfg(test)]
    pub(crate) fn attach(
        &self,
        key: &str,
        io: Box<dyn Transport>,
        limits: Limits,
    ) -> Result<(), PhoneState> {
        let c = Arc::new(Conn::start(io, limits, key, None)?);
        if let Ok(mut m) = self.shared.conns.lock() {
            m.insert(key.to_string(), c);
        }
        Ok(())
    }

    /// Like [`Self::attach`], for a phone that can be opened again after it
    /// was closed for idleness.
    #[cfg(test)]
    pub(crate) fn attach_reopenable(
        &self,
        key: &str,
        open: impl Fn() -> io::Result<Box<dyn Transport>> + Send + Sync + 'static,
        limits: Limits,
    ) -> Result<(), PhoneState> {
        let io = open().map_err(|_| PhoneState::Failed)?;
        let c = Arc::new(Conn::start(io, limits, key, Some(Box::new(open)))?);
        if let Ok(mut m) = self.shared.conns.lock() {
            m.insert(key.to_string(), c);
        }
        Ok(())
    }

    /// The id a phone's handle `h` has now (tests).
    #[cfg(test)]
    pub(crate) fn id_for(&self, key: &str, h: u32) -> String {
        self.conn(key).map(|c| c.id_out(h)).unwrap_or_default()
    }

    /// Whether the phone is closed for idleness (tests).
    #[cfg(test)]
    pub(crate) fn is_closed(&self, key: &str) -> bool {
        self.conn(key)
            .map(|c| c.closed.load(Ordering::SeqCst))
            .unwrap_or(false)
    }

    /// A phone's information and storages, as [`PhoneBackend::devices`]
    /// gives them (tests: without listing USB devices).
    #[cfg(test)]
    pub(crate) fn refreshed(&self, key: &str) -> io::Result<PhoneInfo> {
        Ok(Self::refresh(&*self.conn(key)?))
    }

    fn conn(&self, key: &str) -> io::Result<Arc<Conn>> {
        let c = self
            .shared
            .conns
            .lock()
            .ok()
            .and_then(|m| m.get(key).cloned())
            .ok_or_else(not_connected)?;
        if c.dead.load(Ordering::SeqCst) {
            return Err(not_connected());
        }
        Ok(c)
    }

    /// Opens a phone: claims its MTP interface and starts a session.
    fn connect(dev: &nusb::DeviceInfo, key: &str) -> Result<Arc<Conn>, Box<PhoneInfo>> {
        let maker = dev.manufacturer_string().unwrap_or("").to_string();
        let product = dev.product_string().unwrap_or("").to_string();
        let failed = |state| {
            Box::new(PhoneInfo {
                key: key.to_string(),
                name: super::display_name(None, &maker, &product),
                manufacturer: qfo_core::naming::clean_line(&maker, 60),
                model: qfo_core::naming::clean_line(&product, 60),
                state,
                storages: Vec::new(),
            })
        };
        let Some(iface) = mtp_port(dev) else {
            return Err(failed(PhoneState::Failed));
        };
        let device = match dev.open().wait() {
            Ok(d) => d,
            Err(e) => return Err(failed(state_for_open_error(&io::Error::from(e)))),
        };
        let Some(port) = endpoints(&device, iface) else {
            return Err(failed(PhoneState::Failed));
        };
        drop(device);
        let io = match NusbTransport::open(dev, &port) {
            Ok(t) => t,
            Err(e) => return Err(failed(state_for_open_error(&e))),
        };
        let again = dev.clone();
        let reopen: Reopen = Box::new(move || {
            NusbTransport::open(&again, &port).map(|t| Box::new(t) as Box<dyn Transport>)
        });
        Conn::start(Box::new(io), Limits::default(), key, Some(reopen))
            .map(Arc::new)
            .map_err(failed)
    }

    /// Asks a connected phone for its storages (skipped while a file is
    /// being sent: the last answer stands).
    fn refresh(conn: &Conn) -> PhoneInfo {
        conn.close_if_idle();
        // Closed for idleness: what it said last stands.
        let busy = conn.slot.lock().map(|g| g.is_none()).unwrap_or(true);
        if !busy {
            let storages = conn.with_as(true, |s| {
                let ids = s.storage_ids()?;
                let mut v = Vec::new();
                for id in ids.into_iter().take(16) {
                    if let Ok(i) = s.storage_info(id) {
                        v.push(i);
                    }
                }
                Ok(v)
            });
            if let Ok(mut info) = conn.info.lock() {
                match storages {
                    Ok(v) => {
                        info.state = if v.is_empty() {
                            PhoneState::Locked
                        } else {
                            PhoneState::Ready
                        };
                        info.storages = v;
                    }
                    // A locked Samsung answers "store not available".
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        info.state = PhoneState::Locked;
                        info.storages.clear();
                    }
                    Err(_) => info.state = PhoneState::Failed,
                }
            }
        }
        conn.info
            .lock()
            .map(|i| i.clone())
            .unwrap_or_else(|p| p.into_inner().clone())
    }
}

impl PhoneBackend for UsbBackend {
    fn devices(&self) -> Vec<PhoneInfo> {
        let Ok(list) = nusb::list_devices().wait() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut present = Vec::new();
        for dev in list {
            let classes: Vec<u8> = dev.interfaces().map(|i| i.class()).collect();
            if is_apple_mobile(dev.vendor_id(), &classes) {
                let key = key_for(&dev);
                let product = dev.product_string().unwrap_or("iPhone");
                out.push(PhoneInfo {
                    key,
                    name: super::display_name(None, "", product),
                    manufacturer: "Apple".into(),
                    model: qfo_core::naming::clean_line(product, 60),
                    state: PhoneState::Unsupported,
                    storages: Vec::new(),
                });
                continue;
            }
            if mtp_port(&dev).is_none() {
                continue;
            }
            let key = key_for(&dev);
            present.push(key.clone());
            let k = key.clone();
            let open: Opener = Box::new(move || Self::connect(&dev, &k));
            if let Some(info) = self.shared.track(&key, open) {
                out.push(info);
            }
        }
        self.shared.keep_only(&present);
        out
    }

    fn caps(&self, dev: &str) -> io::Result<PhoneCaps> {
        Ok(self.conn(dev)?.caps)
    }

    fn storage(&self, dev: &str, storage: &str) -> io::Result<StorageInfo> {
        let id = storage_id(storage)?;
        self.conn(dev)?.with(|s| s.storage_info(id))
    }

    fn list(&self, dev: &str, storage: &str, parent: Option<&str>) -> io::Result<Vec<ObjectInfo>> {
        let sid = storage_id(storage)?;
        let conn = self.conn(dev)?;
        let parent = match parent {
            Some(p) => conn.id_in(p)?,
            None => ptp::ROOT_PARENT,
        };
        let list = conn.with(|s| {
            let (_, d) = s.ok(
                ptp::OP_GET_OBJECT_HANDLES,
                &[sid, 0, parent],
                None,
                4 + 4 * MAX_OBJECTS,
            )?;
            let handles = ptp::Reader::new(&d).array_u32()?;
            let mut out = Vec::with_capacity(handles.len());
            for h in handles {
                match s.object_info(h) {
                    Ok(o) => out.push(o),
                    // Deleted meanwhile.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(out)
        })?;
        Ok(list.into_iter().map(|o| conn.ids_out(o)).collect())
    }

    fn info(&self, dev: &str, id: &str) -> io::Result<ObjectInfo> {
        let conn = self.conn(dev)?;
        let h = conn.id_in(id)?;
        conn.with(|s| s.object_info(h)).map(|o| conn.ids_out(o))
    }

    fn create_folder(
        &self,
        dev: &str,
        storage: &str,
        parent: Option<&str>,
        name: &str,
    ) -> io::Result<ObjectId> {
        let sid = storage_id(storage)?;
        let conn = self.conn(dev)?;
        let parent = match parent {
            Some(p) => conn.id_in(p)?,
            None => ptp::ROOT_PARENT,
        };
        let dataset = ptp::object_info_for_new(name, 0, true, None);
        let h = conn.with(|s| {
            let (params, _) = s.ok(ptp::OP_SEND_OBJECT_INFO, &[sid, parent], Some(&dataset), 0)?;
            params
                .get(2)
                .copied()
                .ok_or_else(|| protocol_error("no folder id"))
        })?;
        Ok(conn.id_out(h))
    }

    fn upload(
        &self,
        dev: &str,
        storage: &str,
        parent: Option<&str>,
        name: &str,
        size: u64,
        modified: Option<SystemTime>,
    ) -> io::Result<Box<dyn Upload>> {
        if size >= u64::from(u32::MAX) {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "files of 4 GB or more cannot be sent",
            ));
        }
        let sid = storage_id(storage)?;
        let conn = self.conn(dev)?;
        let parent = match parent {
            Some(p) => conn.id_in(p)?,
            None => ptp::ROOT_PARENT,
        };
        let date = modified.map(|t| {
            let secs = t
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            ptp::format_datetime(t, local_offset_secs(secs))
        });
        let dataset = ptp::object_info_for_new(name, size, false, date.as_deref());
        let mut s = conn.checkout()?;
        let started = (|| {
            let (params, _) = s.ok(ptp::OP_SEND_OBJECT_INFO, &[sid, parent], Some(&dataset), 0)?;
            let h = params
                .get(2)
                .copied()
                .ok_or_else(|| protocol_error("no file id"))?;
            let tid = s.next_transaction();
            s.send_message(&ptp::command(ptp::OP_SEND_OBJECT, tid, &[]))?;
            s.io.write(&ptp::data_header(ptp::OP_SEND_OBJECT, tid, size))?;
            Ok((h, tid))
        })();
        match started {
            Ok((h, tid)) => Ok(Box::new(UsbUpload {
                conn,
                session: Some(s),
                handle: h,
                tid,
                left: size,
            })),
            Err(e) => {
                if fatal(&e) {
                    conn.kill();
                } else {
                    conn.checkin(s);
                }
                Err(e)
            }
        }
    }

    fn read_at(&self, dev: &str, id: &str, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let conn = self.conn(dev)?;
        let h = conn.id_in(id)?;
        let want = buf.len().min(MAX_READ);
        if want == 0 {
            return Ok(0);
        }
        let partial64 = conn.partial64;
        let data = conn.with(|s| {
            let (params, d) = if let Ok(off) = u32::try_from(offset) {
                s.ok(
                    ptp::OP_GET_PARTIAL_OBJECT,
                    &[h, off, want as u32],
                    None,
                    want,
                )?
            } else if partial64 {
                // Android's GetPartialObject64: offset low, high, length.
                s.ok(
                    0x95C1,
                    &[h, offset as u32, (offset >> 32) as u32, want as u32],
                    None,
                    want,
                )?
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "the phone cannot read beyond 4 GB",
                ));
            };
            let _ = params;
            Ok(d)
        })?;
        let n = data.len().min(want);
        buf[..n].copy_from_slice(&data[..n]);
        Ok(n)
    }

    fn delete(&self, dev: &str, id: &str) -> io::Result<()> {
        let conn = self.conn(dev)?;
        let h = conn.id_in(id)?;
        conn.with(|s| s.ok(ptp::OP_DELETE_OBJECT, &[h, 0], None, 0).map(|_| ()))
    }

    fn hold(&self, dev: &str) -> Box<dyn std::any::Any + Send + Sync> {
        match self.conn(dev) {
            Ok(c) => {
                c.holds.fetch_add(1, Ordering::SeqCst);
                Box::new(Hold(c))
            }
            Err(_) => Box::new(()),
        }
    }

    fn rename(&self, dev: &str, id: &str, name: &str) -> io::Result<()> {
        if !self.conn(dev)?.caps.can_rename {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the phone does not rename files",
            ));
        }
        if name.encode_utf16().count() > 254 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the name is too long for the phone",
            ));
        }
        self.set_string_prop(dev, id, ptp::OPC_OBJECT_FILE_NAME, name)
    }

    fn set_modified(&self, dev: &str, id: &str, modified: SystemTime) -> io::Result<()> {
        let conn = self.conn(dev)?;
        let h = conn.id_in(id)?;
        if !conn.caps.can_set_mtime {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the phone does not set dates",
            ));
        }
        let secs = modified
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let mut data = Vec::new();
        ptp::put_string(
            &mut data,
            &ptp::format_datetime(modified, local_offset_secs(secs)),
        );
        conn.with(|s| {
            s.ok(
                ptp::OP_SET_OBJECT_PROP_VALUE,
                &[h, u32::from(ptp::OPC_DATE_MODIFIED)],
                Some(&data),
                0,
            )
            .map(|_| ())
        })
    }
}

impl UsbBackend {
    /// Sets a string property of an object.
    fn set_string_prop(&self, dev: &str, id: &str, code: u16, text: &str) -> io::Result<()> {
        let conn = self.conn(dev)?;
        let h = conn.id_in(id)?;
        let mut data = Vec::new();
        ptp::put_string(&mut data, text);
        conn.with(|s| {
            s.ok(
                ptp::OP_SET_OBJECT_PROP_VALUE,
                &[h, u32::from(code)],
                Some(&data),
                0,
            )
            .map(|_| ())
        })
    }
}

/// Keeps a phone open while a transfer uses it.
struct Hold(Arc<Conn>);

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.touch();
        self.0.holds.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A file being sent over a checked-out session.
struct UsbUpload {
    conn: Arc<Conn>,
    session: Option<Session>,
    handle: u32,
    tid: u32,
    /// Bytes still to send.
    left: u64,
}

impl UsbUpload {
    fn fail(&mut self, e: io::Error) -> io::Error {
        // A timeout keeps the session: dropping the upload cancels the
        // transaction properly. Anything else ends the connection.
        if fatal(&e) && e.kind() != io::ErrorKind::TimedOut {
            self.session = None;
            self.conn.kill();
        }
        e
    }
}

impl Upload for UsbUpload {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        if data.len() as u64 > self.left {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "more data than announced",
            ));
        }
        let s = self.session.as_mut().ok_or_else(not_connected)?;
        match s.io.write(data) {
            Ok(()) => {
                self.left -= data.len() as u64;
                Ok(())
            }
            Err(e) => Err(self.fail(e)),
        }
    }

    fn finish(mut self: Box<Self>) -> io::Result<ObjectId> {
        if self.left != 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "fewer bytes than announced",
            ));
        }
        let tid = self.tid;
        let mut s = self.session.take().ok_or_else(not_connected)?;
        let r = s.io.end_message().and_then(|_| {
            s.arm();
            let r = s.read_response(tid);
            s.disarm();
            r
        });
        match r {
            Ok(r) if r.code == ptp::RC_OK => {
                self.conn.checkin(s);
                Ok(self.conn.id_out(self.handle))
            }
            Ok(r) => {
                // Refused at the end (say, storage full): the phone
                // normally removes the file itself; make sure.
                let _ = s.ok(ptp::OP_DELETE_OBJECT, &[self.handle, 0], None, 0);
                self.conn.checkin(s);
                Err(response_error(r.code))
            }
            Err(e) => {
                if e.kind() == io::ErrorKind::TimedOut && s.cancel(tid).is_ok() {
                    let _ = s.ok(ptp::OP_DELETE_OBJECT, &[self.handle, 0], None, 0);
                    self.conn.checkin(s);
                } else {
                    self.conn.kill();
                }
                Err(e)
            }
        }
    }

    fn id(&self) -> Option<ObjectId> {
        Some(self.conn.id_out(self.handle))
    }
}

impl Drop for UsbUpload {
    fn drop(&mut self) {
        let Some(mut s) = self.session.take() else {
            return;
        };
        // Abandoned part way: the transaction is cancelled (no padding:
        // the rest of a big file is never sent), then the partial file is
        // deleted (R-M1). A phone that cannot cancel is let go; it is
        // opened afresh on the next device scan.
        match s.cancel(self.tid) {
            Ok(()) => {
                let r = s.ok(ptp::OP_DELETE_OBJECT, &[self.handle, 0], None, 0);
                match r {
                    Err(e) if fatal(&e) => self.conn.kill(),
                    _ => self.conn.checkin(s),
                }
            }
            Err(_) => self.conn.kill(),
        }
    }
}

#[cfg(test)]
#[path = "usb_fake.rs"]
pub(crate) mod fake;

#[cfg(test)]
#[path = "usb_tests.rs"]
mod tests;
