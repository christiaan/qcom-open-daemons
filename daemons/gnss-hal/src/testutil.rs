// SPDX-License-Identifier: Apache-2.0

//! Test helpers: an in-memory LOC service, a [`Callbacks`] that records
//! what it is told, and LOC indications built by hand from libqmi's TLV
//! layouts (`qmi-service-loc.json`). Coordinates are made up (a point in
//! the Atlantic Ocean), never a real place.

use crate::gnss::{Callbacks, Gnss};
use gnss_core::{Callback, Now};
use qmi::loc::{self, Loc};
use qmi::{Client, Message, MessageType, ResponseResult, TlvWriter, Transport, RESULT_TLV};
use qrtr::{Addr, CtrlPacket, PORT_CTRL};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::rc::Rc;
use std::time::Duration;

pub const LOC_ADDR: Addr = Addr::new(0, 0x4a);

pub const NOW: Now = Now {
    elapsed_realtime_ns: 7_000_000_000,
    unix_time_ms: 1_800_000_000_000,
};

pub fn clock() -> Now {
    NOW
}

/// Made-up fix values.
pub const FIX_LAT: f64 = 12.5;
pub const FIX_LON: f64 = -45.25;
pub const FIX_ALT: f32 = 20.0;
pub const FIX_UTC_MS: u64 = 1_799_999_999_000;

/// A GPS satellites-in-view sentence with a valid checksum.
pub const GSV: &str = "$GPGSV,1,1,01,05,45,180,38*4E";

/// Indications `(id, TLVs)`.
type Indications = Vec<(u16, Vec<u8>)>;

/// An in-memory LOC service: answers every request with success (or a
/// queued failure), Set Operation Mode also with an outcome indication,
/// records the requests and hands out queued datagrams.
#[derive(Default)]
pub struct MockLoc {
    sent: RefCell<Vec<Message>>,
    inbox: RefCell<VecDeque<(Addr, Vec<u8>)>>,
    failures: RefCell<HashMap<u16, VecDeque<u16>>>,
    after: RefCell<HashMap<u16, Indications>>,
    mode_outcome: RefCell<u32>,
}

impl MockLoc {
    /// A mock that lives for the rest of the test (so `Gnss` can borrow
    /// it without lifetimes in every test).
    pub fn leak() -> &'static MockLoc {
        Box::leak(Box::default())
    }

    pub fn loc(&'static self) -> Loc<&'static MockLoc> {
        Loc::new(Client::new(self, LOC_ADDR))
    }

    /// The next request `id` fails with QMI error `error`.
    pub fn fail_once(&self, id: u16, error: u16) {
        self.failures
            .borrow_mut()
            .entry(id)
            .or_default()
            .push_back(error);
    }

    /// Set Operation Mode's outcome from now on ([`loc::status`]).
    pub fn set_mode_outcome(&self, status: u32) {
        *self.mode_outcome.borrow_mut() = status;
    }

    /// Sends indication `ind` right before the response to request `id`.
    pub fn indicate_after(&self, id: u16, ind: u16, tlvs: Vec<u8>) {
        self.after
            .borrow_mut()
            .entry(id)
            .or_default()
            .push((ind, tlvs));
    }

    /// Queues indication `id`.
    pub fn indicate(&self, id: u16, tlvs: &[u8]) {
        self.push(MessageType::Indication, 0, id, tlvs.to_vec());
    }

    /// Queues the name service's `DEL_SERVER` for the LOC service.
    pub fn gone(&self) {
        let p = CtrlPacket::DelServer(qrtr::ServerRecord {
            service: 0x10,
            instance: 0,
            node: LOC_ADDR.node,
            port: LOC_ADDR.port,
        });
        self.inbox
            .borrow_mut()
            .push_back((Addr::new(0, PORT_CTRL), p.encode().to_vec()));
    }

    pub fn sent_ids(&self) -> Vec<u16> {
        self.sent.borrow().iter().map(|m| m.msg_id()).collect()
    }

    /// Request `n` (from 0).
    pub fn sent(&self, n: usize) -> Message {
        self.sent.borrow()[n].clone()
    }

    fn push(&self, t: MessageType, txn: u16, id: u16, tlvs: Vec<u8>) {
        let m = Message::new(t, txn, id, tlvs).unwrap();
        self.inbox.borrow_mut().push_back((LOC_ADDR, m.encode()));
    }
}

impl Transport for MockLoc {
    fn send_to(&self, to: Addr, buf: &[u8]) -> io::Result<()> {
        assert_eq!(to, LOC_ADDR);
        let m = Message::parse(buf).unwrap();
        let (txn, id) = (m.txn_id(), m.msg_id());
        self.sent.borrow_mut().push(m);
        for (ind, tlvs) in self.after.borrow_mut().remove(&id).unwrap_or_default() {
            self.push(MessageType::Indication, 0, ind, tlvs);
        }
        let failure = self
            .failures
            .borrow_mut()
            .get_mut(&id)
            .and_then(|q| q.pop_front());
        let result = failure.map_or(ResponseResult::SUCCESS, ResponseResult::failure);
        let tlvs = TlvWriter::new().put(RESULT_TLV, &result).finish().unwrap();
        self.push(MessageType::Response, txn, id, tlvs);
        if id == loc::msg::SET_OPERATION_MODE && failure.is_none() {
            let st = *self.mode_outcome.borrow();
            let tlvs = TlvWriter::new().put(0x01, &st).finish().unwrap();
            self.push(MessageType::Indication, 0, id, tlvs);
        }
        Ok(())
    }

    fn recv_from(
        &self,
        buf: &mut [u8],
        _timeout: Option<Duration>,
    ) -> io::Result<Option<(Addr, usize)>> {
        Ok(self.inbox.borrow_mut().pop_front().map(|(from, d)| {
            buf[..d.len()].copy_from_slice(&d);
            (from, d.len())
        }))
    }
}

/// Records the callbacks.
#[derive(Clone, Default)]
pub struct Recorder(Rc<RefCell<Vec<Callback>>>);

impl Recorder {
    /// The callbacks so far, emptying the record.
    pub fn take(&self) -> Vec<Callback> {
        std::mem::take(&mut self.0.borrow_mut())
    }
}

impl Callbacks for Recorder {
    fn notify(&self, cb: Callback) {
        self.0.borrow_mut().push(cb);
    }
}

/// A service attached to `mock` (Register Events sent), nothing started.
pub fn gnss(mock: &'static MockLoc, rec: &Recorder) -> Gnss<&'static MockLoc, Recorder> {
    let mut g = Gnss::new(rec.clone(), clock);
    g.attach(mock.loc());
    g
}

/// Position Report TLVs with only the session status and id (what a
/// failed or timed-out fix carries).
pub fn position_status(session: u8, status: u32) -> Vec<u8> {
    TlvWriter::new()
        .put(0x01, &status)
        .put(0x02, &session)
        .finish()
        .unwrap()
}

/// A final fix for `session` at the made-up position, with `used` the
/// satellite ids in it.
pub fn fix(session: u8, used: &[u16]) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put(0x01, &loc::session_status::SUCCESS)
        .put(0x02, &session)
        .put(0x10, &FIX_LAT)
        .put(0x11, &FIX_LON)
        .put(0x12, &8.0f32) // horizontal uncertainty, m
        .put(0x18, &1.5f32) // horizontal speed, m/s
        .put(0x1a, &FIX_ALT) // altitude above the ellipsoid, m
        .put(0x1c, &12.0f32) // vertical uncertainty, m
        .put(0x20, &90.0f32) // heading, degrees
        .put(0x23, &loc::technology::SATELLITE)
        .put(0x25, &FIX_UTC_MS)
        .put_var_array(0x2c, used, qmi::LenPrefix::U8);
    w.finish().unwrap()
}

/// GNSS SV Info TLVs: `(system, id, elevation, azimuth, C/N0)` per
/// satellite, all fields valid, tracked and healthy.
pub fn sv_info(svs: &[(u32, u16, f32, f32, f32)]) -> Vec<u8> {
    use loc::sv_valid as v;
    let valid = v::SYSTEM
        | v::GNSS_SVID
        | v::HEALTH_STATUS
        | v::PROCESS_STATUS
        | v::ELEVATION
        | v::AZIMUTH
        | v::SNR;
    let mut list = vec![u8::try_from(svs.len()).unwrap()];
    for &(system, id, el, az, snr) in svs {
        list.extend(valid.to_le_bytes());
        list.extend(system.to_le_bytes());
        list.extend(id.to_le_bytes());
        list.push(loc::health::HEALTHY);
        list.extend(loc::sv_status::TRACK.to_le_bytes());
        list.push(0); // navigation data: none
        list.extend(el.to_le_bytes());
        list.extend(az.to_le_bytes());
        list.extend(snr.to_le_bytes());
    }
    TlvWriter::new()
        .put(0x01, &false) // altitude not assumed
        .put_bytes(0x10, &list)
        .finish()
        .unwrap()
}

/// NMEA indication TLVs.
pub fn nmea(text: &str) -> Vec<u8> {
    TlvWriter::new().put_str(0x01, text).finish().unwrap()
}

/// Engine State indication TLVs ([`loc::engine_state`]).
pub fn engine_state(state: u32) -> Vec<u8> {
    TlvWriter::new().put(0x01, &state).finish().unwrap()
}
