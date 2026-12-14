// SPDX-License-Identifier: Apache-2.0

//! Test helpers: an in-memory modem (one mock QMI service per client) and
//! a [`Callbacks`] that records what it is told. Messages are built by
//! hand from libqmi's TLV layouts, like ril-core's tests.

use crate::radio::{Callbacks, Clients, Radio, SlotStatus};
use qmi::uim::{app_state, app_type, card_state, pin_state};
use qmi::{dms, nas, uim, voice, wms, Message, MessageType, Transport};
use qrtr::{Addr, CtrlPacket, PORT_CTRL};
use ril_core::aidl::{RadioState, SignalStrength};
use ril_core::Config;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::rc::Rc;
use std::time::Duration;

/// One mock QMI service: answers each request from `replies` by message
/// id (a failure `NOT_SUPPORTED` for ids without one), records requests,
/// and hands out queued datagrams.
pub struct MockSvc {
    pub addr: Addr,
    replies: RefCell<HashMap<u16, Vec<u8>>>,
    /// One-shot replies, used before `replies`, in order.
    once: RefCell<HashMap<u16, VecDeque<Vec<u8>>>>,
    sent: RefCell<Vec<(u16, Vec<u8>)>>,
    inbox: RefCell<VecDeque<(Addr, Vec<u8>)>>,
    /// Request ids whose responses are kept back, see [`MockSvc::hold`].
    held_ids: RefCell<Vec<u16>>,
    held: RefCell<Vec<(Addr, Vec<u8>)>>,
    idle: RefCell<Option<Box<dyn FnOnce()>>>,
}

impl MockSvc {
    fn new(port: u32) -> Rc<Self> {
        Rc::new(MockSvc {
            addr: Addr::new(1, port),
            replies: RefCell::default(),
            once: RefCell::default(),
            sent: RefCell::default(),
            inbox: RefCell::default(),
            held_ids: RefCell::default(),
            held: RefCell::default(),
            idle: RefCell::default(),
        })
    }

    /// Keeps back the responses to request `id` until [`MockSvc::release`]:
    /// a modem waiting for the network.
    pub fn hold(&self, id: u16) {
        self.held_ids.borrow_mut().push(id);
    }

    /// Delivers the responses kept back by [`MockSvc::hold`].
    pub fn release(&self) {
        self.held_ids.borrow_mut().clear();
        let held: Vec<_> = self.held.borrow_mut().drain(..).collect();
        self.inbox.borrow_mut().extend(held);
    }

    /// Runs `f` once, the next time a client waits on this service with
    /// nothing to read: what else happens while a request is pending.
    pub fn on_idle(&self, f: impl FnOnce() + 'static) {
        *self.idle.borrow_mut() = Some(Box::new(f));
    }

    /// Answers request `id` with these TLVs from now on (see [`ok`],
    /// [`fail`]).
    pub fn reply(&self, id: u16, tlvs: Vec<u8>) {
        self.replies.borrow_mut().insert(id, tlvs);
    }

    /// Answers the next request `id` (after those queued before) with
    /// these TLVs, once; then [`MockSvc::reply`]'s answer again.
    pub fn reply_once(&self, id: u16, tlvs: Vec<u8>) {
        self.once
            .borrow_mut()
            .entry(id)
            .or_default()
            .push_back(tlvs);
    }

    /// Queues indication `id`.
    pub fn indicate(&self, id: u16, tlvs: &[u8]) {
        let m = Message::new(MessageType::Indication, 0, id, tlvs.to_vec()).unwrap();
        self.inbox.borrow_mut().push_back((self.addr, m.encode()));
    }

    /// Queues the name service's `DEL_SERVER` for this service.
    pub fn gone(&self) {
        let p = CtrlPacket::DelServer(qrtr::ServerRecord {
            service: 0,
            instance: 0,
            node: self.addr.node,
            port: self.addr.port,
        });
        self.inbox
            .borrow_mut()
            .push_back((Addr::new(1, PORT_CTRL), p.encode().to_vec()));
    }

    pub fn sent_ids(&self) -> Vec<u16> {
        self.sent.borrow().iter().map(|(id, _)| *id).collect()
    }

    /// The payloads of every request with id `id`, in order.
    pub fn payloads(&self, id: u16) -> Vec<Vec<u8>> {
        self.sent
            .borrow()
            .iter()
            .filter(|(i, _)| *i == id)
            .map(|(_, p)| p.clone())
            .collect()
    }

    /// The last request with id `id`: (id, payload).
    pub fn last(&self, id: u16) -> (u16, Vec<u8>) {
        self.sent
            .borrow()
            .iter()
            .rev()
            .find(|(i, _)| *i == id)
            .cloned()
            .expect("request not sent")
    }
}

/// Transport handle on a [`MockSvc`].
pub struct MockT(pub Rc<MockSvc>);

impl Transport for MockT {
    fn send_to(&self, to: Addr, buf: &[u8]) -> io::Result<()> {
        let s = &self.0;
        assert_eq!(to, s.addr);
        let req = Message::parse(buf).unwrap();
        s.sent
            .borrow_mut()
            .push((req.msg_id(), req.payload().to_vec()));
        let once = s
            .once
            .borrow_mut()
            .get_mut(&req.msg_id())
            .and_then(|q| q.pop_front());
        let tlvs = once
            .or_else(|| s.replies.borrow().get(&req.msg_id()).cloned())
            .unwrap_or_else(|| fail(qmi::error_code::NOT_SUPPORTED, &[]));
        let resp = Message::new(MessageType::Response, req.txn_id(), req.msg_id(), tlvs).unwrap();
        if s.held_ids.borrow().contains(&req.msg_id()) {
            s.held.borrow_mut().push((s.addr, resp.encode()));
        } else {
            s.inbox.borrow_mut().push_back((s.addr, resp.encode()));
        }
        Ok(())
    }

    fn recv_from(
        &self,
        buf: &mut [u8],
        _timeout: Option<Duration>,
    ) -> io::Result<Option<(Addr, usize)>> {
        if self.0.inbox.borrow().is_empty() {
            let f = self.0.idle.borrow_mut().take();
            if let Some(f) = f {
                f();
            }
        }
        Ok(self.0.inbox.borrow_mut().pop_front().map(|(from, d)| {
            let n = d.len().min(buf.len());
            buf[..n].copy_from_slice(&d[..n]);
            (from, n)
        }))
    }
}

/// A success result TLV, then `tlvs`.
pub fn ok(tlvs: &[u8]) -> Vec<u8> {
    let mut v = vec![0x02, 4, 0, 0, 0, 0, 0];
    v.extend_from_slice(tlvs);
    v
}

/// A failure result TLV with `error`, then `tlvs`.
pub fn fail(error: u16, tlvs: &[u8]) -> Vec<u8> {
    let e = error.to_le_bytes();
    let mut v = vec![0x02, 4, 0, 1, 0, e[0], e[1]];
    v.extend_from_slice(tlvs);
    v
}

/// What a [`Recorder`] was told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cb {
    Radio(RadioState),
    /// Card state of the slot status passed.
    Sim(i32),
    Network,
    Signal,
    /// `newSms` with this PDU.
    NewSms(Vec<u8>),
    StatusReport(Vec<u8>),
    SmsOnSim(i32),
    CallState,
}

#[derive(Default)]
pub struct Recorder {
    log: RefCell<Vec<Cb>>,
    /// Refuse MT SMS (no messaging callback registered).
    pub no_sms: Cell<bool>,
}

impl Recorder {
    pub fn log(&self) -> Vec<Cb> {
        self.log.borrow().clone()
    }

    pub fn clear(&self) {
        self.log.borrow_mut().clear();
    }

    fn push(&self, c: Cb) {
        self.log.borrow_mut().push(c);
    }
}

impl Callbacks for Recorder {
    fn radio_state_changed(&self, state: RadioState) {
        self.push(Cb::Radio(state));
    }
    fn sim_status_changed(&self, slot: &SlotStatus) {
        self.push(Cb::Sim(slot.card_state));
    }
    fn network_state_changed(&self) {
        self.push(Cb::Network);
    }
    fn current_signal_strength(&self, _s: &SignalStrength) {
        self.push(Cb::Signal);
    }
    fn new_sms(&self, pdu: &[u8]) -> bool {
        if self.no_sms.get() {
            return false;
        }
        self.push(Cb::NewSms(pdu.to_vec()));
        true
    }
    fn new_sms_status_report(&self, pdu: &[u8]) -> bool {
        if self.no_sms.get() {
            return false;
        }
        self.push(Cb::StatusReport(pdu.to_vec()));
        true
    }
    fn new_sms_on_sim(&self, record: i32) {
        self.push(Cb::SmsOnSim(record));
    }
    fn call_state_changed(&self) {
        self.push(Cb::CallState);
    }
}

/// A modem with DMS, NAS, UIM, WMS and Voice, answering the start-up requests.
pub struct Modem {
    pub dms: Rc<MockSvc>,
    pub nas: Rc<MockSvc>,
    pub uim: Rc<MockSvc>,
    pub wms: Rc<MockSvc>,
    pub voice: Rc<MockSvc>,
}

impl Modem {
    pub fn new() -> Self {
        let m = Modem {
            dms: MockSvc::new(0x10),
            nas: MockSvc::new(0x11),
            uim: MockSvc::new(0x12),
            wms: MockSvc::new(0x13),
            voice: MockSvc::new(0x14),
        };
        m.voice.reply(voice::msg::INDICATION_REGISTER, ok(&[]));
        m.voice
            .reply(voice::msg::GET_ALL_CALL_INFO, ok(&[0x10, 1, 0, 0]));
        m.wms.reply(wms::msg::EVENT_REPORT, ok(&[]));
        m.wms.reply(wms::msg::SET_ROUTES, ok(&[]));
        m.dms.reply(dms::msg::EVENT_REPORT, ok(&[]));
        let mut rev = vec![0x01, 11, 0];
        rev.extend_from_slice(b"MPSS.TEST.1");
        m.dms.reply(dms::msg::GET_REVISION, ok(&rev));
        m.uim.reply(uim::msg::REGISTER_EVENTS, ok(&[]));
        m.nas.reply(nas::msg::REGISTER_INDICATIONS, ok(&[]));
        m.nas.reply(nas::msg::CONFIG_SIGNAL_INFO, ok(&[]));
        m
    }

    /// Radio online, no card, searching with no service.
    pub fn no_sim_online(&self) {
        self.dms
            .reply(dms::msg::GET_OPERATING_MODE, ok(&[0x01, 1, 0, 0]));
        self.uim
            .reply(uim::msg::GET_CARD_STATUS, ok(&card_status_tlv(None)));
        // Not registered, CS/PS detached, 3GPP, no radio interface.
        self.nas
            .reply(nas::msg::SERVING_SYSTEM, ok(&[0x01, 5, 0, 2, 2, 2, 2, 0]));
    }

    pub fn clients(&self) -> Clients<MockT> {
        let c = |s: &Rc<MockSvc>| qmi::Client::new(MockT(s.clone()), s.addr);
        Clients {
            dms: dms::Dms::new(c(&self.dms)),
            nas: nas::Nas::new(c(&self.nas)),
            uim: uim::Uim::new(c(&self.uim)),
            wms: wms::Wms::new(c(&self.wms)),
            wms_tx: Some(wms::Wms::new(c(&self.wms))),
            voice: Some(voice::Voice::new(c(&self.voice))),
        }
    }

    /// A radio for slot 0, attached to this modem.
    pub fn radio(&self) -> Radio<MockT, Recorder> {
        let mut r = Radio::new(Config::default(), Recorder::default());
        r.attach(self.clients());
        r
    }
}

/// Test USIM AID (not a real card's).
pub const USIM_AID: &[u8] = &[0xa0, 0, 0, 0, 0x87, 0x10, 0x02];

/// A USIM's (application state, PIN1 state).
pub type AppSpec = (u8, u8);
pub const USIM_READY: AppSpec = (app_state::READY, pin_state::DISABLED);
pub const USIM_PIN: AppSpec = (
    app_state::PIN1_OR_UPIN_REQUIRED,
    pin_state::ENABLED_NOT_VERIFIED,
);

/// Card Status TLV 0x10: one slot, absent, or present with one USIM that
/// is the primary GW application.
pub fn card_status_tlv(app: Option<AppSpec>) -> Vec<u8> {
    let gw: u16 = if app.is_some() { 0x0000 } else { 0xffff };
    card_status_tlv_gw(app, gw)
}

/// [`card_status_tlv`] with the primary GW index `gw` (0xffff: the modem
/// hasn't provisioned the USIM).
pub fn card_status_tlv_gw(app: Option<AppSpec>, gw: u16) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&gw.to_le_bytes());
    v.extend_from_slice(&[0xff; 6]);
    v.push(1);
    match app {
        None => v.extend_from_slice(&[card_state::ABSENT, 0, 0, 0, 0, 0]),
        Some((state, pin1)) => {
            v.extend_from_slice(&[card_state::PRESENT, pin_state::NOT_INITIALIZED, 0, 0, 0]);
            v.push(1);
            v.extend_from_slice(&[app_type::USIM, state, 0, 0, 0, 0, USIM_AID.len() as u8]);
            v.extend_from_slice(USIM_AID);
            v.extend_from_slice(&[0, pin1, 3, 10, pin_state::ENABLED_NOT_VERIFIED, 3, 10]);
        }
    }
    let mut t = vec![0x10];
    t.extend_from_slice(&(v.len() as u16).to_le_bytes());
    t.extend_from_slice(&v);
    t
}

/// Get Serving System TLVs: registered on LTE, home, PLMN 204-04
/// "TestNet" (made up).
pub fn lte_home_tlvs() -> Vec<u8> {
    let mut v = vec![0x01, 6, 0, 1, 2, 1, 2, 1, nas::radio_interface::LTE as u8];
    v.extend_from_slice(&[0x10, 1, 0, nas::roaming::OFF]);
    let name = b"TestNet";
    v.extend_from_slice(&[0x12, 5 + name.len() as u8, 0]);
    v.extend_from_slice(&204u16.to_le_bytes());
    v.extend_from_slice(&4u16.to_le_bytes());
    v.push(name.len() as u8);
    v.extend_from_slice(name);
    v
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}
