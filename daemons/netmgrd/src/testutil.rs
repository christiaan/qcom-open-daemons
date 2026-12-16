// SPDX-License-Identifier: Apache-2.0

//! Recording mocks for the daemon's kernel and QMI interfaces. Every mock
//! appends one line per call to a shared [`Log`], so tests can check the
//! order of the whole start-up sequence.

use crate::cmdsock::hex;
use crate::daemon::{QmiConnector, Sysfs};
use crate::events::EventSink;
use crate::ioctl::{ext, NetIoctl, RmnetIoctlExtended};
use crate::qmimsg::service;
use crate::rtnl::{Created, LinkOps, UlAggParams};
use qmi::{Client, Message, MessageType, ResponseResult, TlvWriter, Transport, RESULT_TLV};
use qrtr::Addr;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::rc::Rc;
use std::time::Duration;

#[derive(Clone, Default)]
pub struct Log(Rc<RefCell<Vec<String>>>);

impl Log {
    pub fn push(&self, s: String) {
        self.0.borrow_mut().push(s);
    }

    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.borrow_mut())
    }
}

pub struct MockIoctl {
    log: Log,
    /// Fail every `RMNET_IOCTL_EXTENDED` with this errno.
    pub ext_errno: Option<i32>,
}

impl MockIoctl {
    pub fn new(log: &Log) -> Self {
        MockIoctl {
            log: log.clone(),
            ext_errno: None,
        }
    }
}

impl NetIoctl for MockIoctl {
    fn rmnet_extended(&mut self, ifname: &str, req: &mut RmnetIoctlExtended) -> io::Result<()> {
        let c = req.extended_ioctl;
        let mut s = format!("ioctl {ifname} {}", ext::name(c));
        match c {
            ext::SET_MRU | ext::SET_EGRESS_DATA_FORMAT => s += &format!(" {}", req.data()),
            ext::ADD_MUX_CHANNEL => {
                let name: Vec<u8> = req.u[4..].iter().copied().take_while(|&b| b != 0).collect();
                s += &format!(" {} {}", req.data(), String::from_utf8_lossy(&name));
            }
            _ => {}
        }
        self.log.push(s);
        if let Some(e) = self.ext_errno {
            return Err(io::Error::from_raw_os_error(e));
        }
        if c == ext::GET_EP_PAIR {
            req.u[..4].copy_from_slice(&1u32.to_ne_bytes());
            req.u[4..8].copy_from_slice(&9u32.to_ne_bytes());
        }
        Ok(())
    }

    fn rmnet_plain(&mut self, ifname: &str, cmd: u32) -> io::Result<()> {
        self.log.push(format!("ioctl {ifname} {cmd:#x}"));
        Ok(())
    }

    fn set_up(&mut self, ifname: &str, up: bool) -> io::Result<()> {
        self.log
            .push(format!("{} {ifname}", if up { "up" } else { "down" }));
        Ok(())
    }

    fn exists(&mut self, _ifname: &str) -> bool {
        true
    }
}

pub struct MockLinks {
    log: Log,
    /// Names that already exist (create returns `Existed`).
    pub existing: HashSet<String>,
    /// Names whose creation fails with EPERM.
    pub failing: HashSet<String>,
}

impl MockLinks {
    pub fn new(log: &Log) -> Self {
        MockLinks {
            log: log.clone(),
            existing: HashSet::new(),
            failing: HashSet::new(),
        }
    }
}

impl LinkOps for MockLinks {
    fn ifindex(&mut self, name: &str) -> io::Result<u32> {
        self.log.push(format!("ifindex {name}"));
        Ok(7)
    }

    fn create(&mut self, name: &str, parent: u32, mux_id: u8, txq: u32) -> io::Result<Created> {
        self.log.push(format!(
            "create {name} mux {mux_id} parent {parent} txq {txq}"
        ));
        if self.failing.contains(name) {
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
        Ok(if self.existing.contains(name) {
            Created::Existed
        } else {
            Created::New
        })
    }

    fn set_flags(
        &mut self,
        name: &str,
        _parent: u32,
        mux_id: u8,
        f: u32,
        mask: u32,
    ) -> io::Result<()> {
        self.log
            .push(format!("flags {name} mux {mux_id} {f:#x}/{mask:#x}"));
        Ok(())
    }

    fn set_ul_agg(
        &mut self,
        name: &str,
        _parent: u32,
        mux_id: u8,
        p: UlAggParams,
    ) -> io::Result<()> {
        self.log.push(format!(
            "ul_agg {name} mux {mux_id} size {} count {} time {}",
            p.agg_size, p.agg_count, p.agg_time_ns
        ));
        Ok(())
    }
}

pub struct MockEvents(pub Log);

impl EventSink for MockEvents {
    fn send(&mut self, event_id: u32) -> io::Result<()> {
        self.0.push(format!("event {event_id}"));
        Ok(())
    }
}

pub struct MockSysfs(pub Log);

impl Sysfs for MockSysfs {
    fn write(&mut self, path: &str, value: &str) -> io::Result<()> {
        self.0.push(format!("write {path} {value}"));
        Ok(())
    }
}

/// How the mock modem answers a request: extra response TLVs on success,
/// or a QMI error code.
#[derive(Clone)]
pub enum Answer {
    Ok(Vec<u8>),
    Err(u16),
}

/// Hands out clients whose transport answers like the modem. The address
/// of each service is `(0, service ID)`.
#[derive(Clone)]
pub struct MockQmi {
    log: Log,
    pub answers: Rc<RefCell<HashMap<(u32, u16), Answer>>>,
    /// Services that never appear (connect times out).
    pub missing: Rc<RefCell<HashSet<u32>>>,
}

impl MockQmi {
    pub fn new(log: &Log) -> Self {
        MockQmi {
            log: log.clone(),
            answers: Default::default(),
            missing: Default::default(),
        }
    }

    pub fn answer(&self, svc: u32, msg: u16, a: Answer) {
        self.answers.borrow_mut().insert((svc, msg), a);
    }
}

pub struct MockTransport {
    svc: u32,
    qmi: MockQmi,
    inbox: RefCell<VecDeque<Vec<u8>>>,
}

impl MockTransport {
    /// Queues an indication from the service.
    pub fn indicate(&self, msg_id: u16, payload: Vec<u8>) {
        let m = Message::new(MessageType::Indication, 0, msg_id, payload).unwrap();
        self.inbox.borrow_mut().push_back(m.encode());
    }
}

impl Transport for MockTransport {
    fn send_to(&self, _to: Addr, buf: &[u8]) -> io::Result<()> {
        let req = Message::parse(buf).expect("valid request");
        self.qmi.log.push(format!(
            "qmi {} {:#06x} {}",
            service::name(self.svc),
            req.msg_id(),
            hex(req.payload(), 128)
        ));
        let answer = self
            .qmi
            .answers
            .borrow()
            .get(&(self.svc, req.msg_id()))
            .cloned()
            .unwrap_or(Answer::Ok(Vec::new()));
        let mut w = TlvWriter::new();
        let extra = match answer {
            Answer::Ok(extra) => {
                w.put(RESULT_TLV, &ResponseResult::SUCCESS);
                extra
            }
            Answer::Err(code) => {
                w.put(RESULT_TLV, &ResponseResult::failure(code));
                Vec::new()
            }
        };
        let mut payload = w.finish().unwrap();
        payload.extend(extra);
        let resp =
            Message::new(MessageType::Response, req.txn_id(), req.msg_id(), payload).unwrap();
        self.inbox.borrow_mut().push_back(resp.encode());
        Ok(())
    }

    fn recv_from(
        &self,
        buf: &mut [u8],
        _timeout: Option<Duration>,
    ) -> io::Result<Option<(Addr, usize)>> {
        Ok(self.inbox.borrow_mut().pop_front().map(|d| {
            let n = d.len().min(buf.len());
            buf[..n].copy_from_slice(&d[..n]);
            (Addr::new(0, self.svc), n)
        }))
    }
}

impl QmiConnector for MockQmi {
    type T = MockTransport;

    fn connect(&mut self, svc: u32) -> Result<Client<MockTransport>, qmi::Error> {
        self.log.push(format!("connect {}", service::name(svc)));
        if self.missing.borrow().contains(&svc) {
            return Err(qmi::Error::Timeout);
        }
        let t = MockTransport {
            svc,
            qmi: self.clone(),
            inbox: RefCell::new(VecDeque::new()),
        };
        Ok(Client::new(t, Addr::new(0, svc)).for_service(svc))
    }
}
