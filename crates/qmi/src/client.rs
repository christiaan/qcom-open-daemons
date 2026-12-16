// SPDX-License-Identifier: Apache-2.0

//! A blocking QMI client for one service.

use crate::message::{MessageType, MAX_MESSAGE_LEN};
use crate::{guard, service, Error, Message, Transport};
use qrtr::{Addr, CtrlPacket};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Callback for indications, see [`Client::set_indication_handler`].
pub type IndicationHandler = Box<dyn FnMut(Message) + Send>;

/// Talks to one QMI service at a fixed QRTR address.
///
/// One request is outstanding at a time ([`Client::request`] blocks until
/// its response). Responses are matched by transaction id and message id
/// and must come from the service's address; anything else (stale
/// responses after a timeout, datagrams from other ports, malformed
/// messages) is dropped. Indications that arrive while waiting, or during
/// [`Client::process`], go to the indication handler if one is set, else to
/// a queue read by [`Client::next_indication`].
///
/// When the service goes away (`DEL_SERVER` for its address, `BYE` for its
/// node, `DEL_CLIENT` for its port) every call fails with
/// [`Error::ServiceGone`]; make a new client once it is back. The name
/// service only sends `DEL_SERVER` to sockets with a lookup registered,
/// which [`Client::connect`] does.
pub struct Client<T: Transport> {
    transport: T,
    server: Addr,
    /// The QMI service at `server`, for the emergency call guard.
    service: Option<u32>,
    next_txn: u16,
    gone: bool,
    indications: VecDeque<Message>,
    handler: Option<IndicationHandler>,
    /// Indication id [`Client::wait_for_indication`] is waiting for; it is
    /// queued even when a handler is set.
    awaiting: Option<u16>,
    buf: Vec<u8>,
}

impl<T: Transport> Client<T> {
    /// A client for the service at `server`, over `transport`. Until it is
    /// told which service that is (by a typed client's `new`, or
    /// [`Client::for_service`]), the emergency call guard treats it as Voice
    /// and refuses most requests.
    pub fn new(transport: T, server: Addr) -> Self {
        Client {
            transport,
            server,
            service: None,
            next_txn: 1,
            gone: false,
            indications: VecDeque::new(),
            handler: None,
            awaiting: None,
            buf: vec![0; MAX_MESSAGE_LEN],
        }
    }

    /// Says which QMI service this client talks to, see [`crate::guard`].
    /// A Voice client stays one.
    pub fn for_service(mut self, service: u32) -> Self {
        if self.service != Some(service::VOICE) {
            self.service = Some(service);
        }
        self
    }

    pub fn server(&self) -> Addr {
        self.server
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// True once the service went away.
    pub fn is_gone(&self) -> bool {
        self.gone
    }

    /// Sends indications to `f` instead of the queue.
    pub fn set_indication_handler(&mut self, f: impl FnMut(Message) + Send + 'static) {
        self.handler = Some(Box::new(f));
    }

    /// Transaction ids count up from 1 and wrap, skipping 0.
    fn alloc_txn(&mut self) -> u16 {
        let t = self.next_txn;
        self.next_txn = self.next_txn.wrapping_add(1).max(1);
        t
    }

    /// Sends request `msg_id` with `payload` (TLVs) and waits up to
    /// `timeout` for the matching response. The response's result TLV is
    /// not checked; see [`Message::check_result`]. Every request passes the
    /// emergency call guard first; [`Error::Blocked`] means nothing was sent.
    pub fn request(
        &mut self,
        msg_id: u16,
        payload: &[u8],
        timeout: Duration,
    ) -> Result<Message, Error> {
        if self.gone {
            return Err(Error::ServiceGone);
        }
        let deadline = Instant::now() + timeout;
        let txn = self.alloc_txn();
        let msg = Message::new(MessageType::Request, txn, msg_id, payload.to_vec())?;
        let datagram = msg.encode();
        guard::check(self.service, &datagram).map_err(Error::Blocked)?;
        self.transport.send_to(self.server, &datagram)?;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Timeout);
            }
            match self.transport.recv_from(&mut self.buf, Some(left))? {
                None => return Err(Error::Timeout),
                Some((from, n)) => {
                    if let Some(resp) = self.handle(from, n, Some((txn, msg_id)))? {
                        return Ok(resp);
                    }
                }
            }
        }
    }

    /// [`Client::request`], then [`Message::check_result`]: a response
    /// reporting failure is [`Error::Qmi`].
    pub fn call(
        &mut self,
        msg_id: u16,
        payload: &[u8],
        timeout: Duration,
    ) -> Result<Message, Error> {
        let resp = self.request(msg_id, payload, timeout)?;
        resp.check_result()?;
        Ok(resp)
    }

    /// [`Client::call`] for request `msg_id`, then waits for indication
    /// `ind_id` carrying its outcome, all within `timeout`; `Ok(None)` when
    /// the response came but the indication didn't. Services that answer a
    /// request with a plain response and report the outcome in a later
    /// indication (QMI LOC) need this.
    ///
    /// `ind_id` indications already queued are dropped before sending:
    /// they belong to an earlier request (one that timed out, say), not to
    /// this one. Indications carry no transaction id, so a late one that
    /// arrives after this request was sent can't be told apart. From the
    /// send on, `ind_id` indications are queued for this call even when a
    /// handler is set, so one that comes with the response isn't lost to
    /// the handler.
    pub fn call_and_wait(
        &mut self,
        msg_id: u16,
        payload: &[u8],
        ind_id: u16,
        timeout: Duration,
    ) -> Result<Option<Message>, Error> {
        let deadline = Instant::now() + timeout;
        self.indications.retain(|m| m.msg_id() != ind_id);
        self.awaiting = Some(ind_id);
        let r = self.call(msg_id, payload, timeout).and_then(|_| {
            let left = deadline.saturating_duration_since(Instant::now());
            self.wait_for_indication(ind_id, left)
        });
        self.awaiting = None;
        r
    }

    /// Waits up to `timeout` for an indication with id `msg_id` and returns
    /// it (`Ok(None)` on timeout); one already queued is returned at once.
    /// Other indications keep their way: to the handler if one is set, else
    /// to the queue, in order. For a request whose outcome comes in an
    /// indication, use [`Client::call_and_wait`].
    pub fn wait_for_indication(
        &mut self,
        msg_id: u16,
        timeout: Duration,
    ) -> Result<Option<Message>, Error> {
        let deadline = Instant::now() + timeout;
        let outer = self.awaiting.replace(msg_id);
        let r = loop {
            if let Some(i) = self.indications.iter().position(|m| m.msg_id() == msg_id) {
                break Ok(self.indications.remove(i));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Ok(None);
            }
            match self.process(Some(left)) {
                Ok(true) => {}
                Ok(false) => break Ok(None),
                Err(e) => break Err(e),
            }
        };
        self.awaiting = outer;
        r
    }

    /// Handles at most one incoming datagram, waiting up to `timeout`
    /// (`None`: forever). Returns whether one arrived. Use this to receive
    /// indications while no request is outstanding.
    pub fn process(&mut self, timeout: Option<Duration>) -> Result<bool, Error> {
        if self.gone {
            return Err(Error::ServiceGone);
        }
        match self.transport.recv_from(&mut self.buf, timeout)? {
            None => Ok(false),
            Some((from, n)) => {
                self.handle(from, n, None)?;
                Ok(true)
            }
        }
    }

    /// The next queued indication, waiting up to `timeout` for one
    /// (`None`: forever). Always times out when a handler is set.
    pub fn next_indication(&mut self, timeout: Option<Duration>) -> Result<Option<Message>, Error> {
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            if let Some(m) = self.indications.pop_front() {
                return Ok(Some(m));
            }
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if left.is_some_and(|l| l.is_zero()) {
                return Ok(None);
            }
            if !self.process(left)? {
                return Ok(None);
            }
        }
    }

    /// Handles one received datagram; returns the response if it matches
    /// `expect` (`(txn_id, msg_id)`), `Ok(None)` for anything else.
    fn handle(
        &mut self,
        from: Addr,
        n: usize,
        expect: Option<(u16, u16)>,
    ) -> Result<Option<Message>, Error> {
        let data = &self.buf[..n.min(self.buf.len())];
        if from.is_ctrl() {
            let server = self.server;
            let gone = match CtrlPacket::decode(data) {
                Ok(CtrlPacket::DelServer(r)) => r.addr() == server,
                Ok(CtrlPacket::Bye { node }) => node == server.node,
                Ok(CtrlPacket::DelClient { node, port }) => Addr::new(node, port) == server,
                _ => false,
            };
            if gone {
                self.gone = true;
                return Err(Error::ServiceGone);
            }
            return Ok(None);
        }
        if from != self.server {
            return Ok(None);
        }
        let Ok(msg) = Message::parse(data) else {
            return Ok(None);
        };
        match msg.msg_type() {
            MessageType::Response => {
                if expect == Some((msg.txn_id(), msg.msg_id())) {
                    return Ok(Some(msg));
                }
            }
            MessageType::Indication => match self.handler.as_mut() {
                Some(f) if self.awaiting != Some(msg.msg_id()) => f(msg),
                _ => self.indications.push_back(msg),
            },
            MessageType::Request => {}
        }
        Ok(None)
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Client<qrtr::Socket> {
    /// Finds service `(service, instance)` through the QRTR name service,
    /// waiting up to `timeout` for it to appear, and returns a client for
    /// the first match. `instance` is the raw instance word
    /// ([`qrtr::service_instance`]); 0 matches any. The lookup stays
    /// registered on the client's socket, so the client notices when the
    /// service goes away.
    pub fn connect(service: u32, instance: u32, timeout: Duration) -> Result<Self, Error> {
        let sock = qrtr::Socket::open()?;
        match sock.wait_for_service(service, instance, timeout)? {
            Some(rec) => Ok(Client::new(sock, rec.addr()).for_service(rec.service)),
            None => Err(Error::Timeout),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Header;
    use crate::transport::mock::Mock;
    use crate::{ResponseResult, TlvWriter, RESULT_TLV};
    use qrtr::{ServerRecord, PORT_CTRL};
    use std::sync::{Arc, Mutex};

    const SERVER: Addr = Addr::new(0, 0x4100);
    const T: Duration = Duration::from_millis(100);

    fn msg(t: MessageType, txn: u16, id: u16, payload: &[u8]) -> Vec<u8> {
        Message::new(t, txn, id, payload.to_vec()).unwrap().encode()
    }

    fn ok_payload(extra: u32) -> Vec<u8> {
        let mut w = TlvWriter::new();
        w.put(RESULT_TLV, &ResponseResult::SUCCESS)
            .put(0x10, &extra);
        w.finish().unwrap()
    }

    #[test]
    fn request_matches_txn_and_queues_indications() {
        let mock = Mock::default();
        mock.respond_with(|to, req| {
            let h = Header::decode(req).unwrap();
            assert_eq!(to, SERVER);
            assert_eq!(h.msg_type, MessageType::Request);
            vec![
                // Stale response to an older transaction: dropped.
                (
                    SERVER,
                    msg(
                        MessageType::Response,
                        h.txn_id.wrapping_sub(1),
                        h.msg_id,
                        &ok_payload(1),
                    ),
                ),
                // Right txn but from another port: dropped.
                (
                    Addr::new(0, 0x4999),
                    msg(MessageType::Response, h.txn_id, h.msg_id, &ok_payload(2)),
                ),
                // Right txn, wrong message id: dropped.
                (
                    SERVER,
                    msg(
                        MessageType::Response,
                        h.txn_id,
                        h.msg_id + 1,
                        &ok_payload(3),
                    ),
                ),
                // Garbage from the server: dropped.
                (SERVER, vec![9, 9]),
                // An indication: queued.
                (SERVER, msg(MessageType::Indication, 77, 0x30, &[])),
                // The response.
                (
                    SERVER,
                    msg(MessageType::Response, h.txn_id, h.msg_id, &ok_payload(4)),
                ),
            ]
        });
        let mut c = Client::new(&mock, SERVER).for_service(service::DMS);
        let resp = c.request(0x20, &[], T).unwrap();
        resp.check_result().unwrap();
        assert_eq!(resp.get::<u32>(0x10), Ok(Some(4)));
        let ind = c.next_indication(Some(T)).unwrap().unwrap();
        assert_eq!((ind.msg_id(), ind.txn_id()), (0x30, 77));
        assert!(c.next_indication(Some(T)).unwrap().is_none());

        // The request on the wire: type 0, txn 1, msg id 0x20, empty payload.
        assert_eq!(
            mock.sent.borrow()[0],
            (SERVER, vec![0, 1, 0, 0x20, 0, 0, 0])
        );
    }

    #[test]
    fn timeout_without_response() {
        let mock = Mock::default();
        let mut c = Client::new(&mock, SERVER).for_service(service::DMS);
        assert!(matches!(c.request(1, &[], T), Err(Error::Timeout)));
        // The late response for txn 1 is dropped by the next request (txn 2).
        mock.push(SERVER, msg(MessageType::Response, 1, 1, &ok_payload(0)));
        mock.respond_with(|_, req| {
            let h = Header::decode(req).unwrap();
            vec![(
                SERVER,
                msg(MessageType::Response, h.txn_id, h.msg_id, &ok_payload(9)),
            )]
        });
        let r = c.request(1, &[], T).unwrap();
        assert_eq!((r.txn_id(), r.get::<u32>(0x10).unwrap()), (2, Some(9)));
    }

    #[test]
    fn service_gone() {
        let mock = Mock::default();
        let rec = ServerRecord {
            service: 0x45,
            instance: 1,
            node: SERVER.node,
            port: SERVER.port,
        };
        // DEL_SERVER for another service is ignored, ours ends the client.
        let other = ServerRecord {
            port: 0x4200,
            ..rec
        };
        mock.push(
            Addr::new(0, PORT_CTRL),
            CtrlPacket::DelServer(other).encode().to_vec(),
        );
        mock.push(
            Addr::new(0, PORT_CTRL),
            CtrlPacket::DelServer(rec).encode().to_vec(),
        );
        let mut c = Client::new(&mock, SERVER).for_service(service::DMS);
        assert!(matches!(c.request(1, &[], T), Err(Error::ServiceGone)));
        assert!(c.is_gone());
        assert!(matches!(c.request(1, &[], T), Err(Error::ServiceGone)));
        assert_eq!(mock.sent.borrow().len(), 1);

        // BYE for the server's node too.
        let mock = Mock::default();
        mock.push(
            Addr::new(0, PORT_CTRL),
            CtrlPacket::Bye { node: SERVER.node }.encode().to_vec(),
        );
        let mut c = Client::new(&mock, SERVER).for_service(service::DMS);
        assert!(matches!(c.process(Some(T)), Err(Error::ServiceGone)));
    }

    #[test]
    fn indication_handler() {
        let mock = Mock::default();
        mock.push(SERVER, msg(MessageType::Indication, 1, 0x31, &[]));
        mock.push(SERVER, msg(MessageType::Indication, 2, 0x32, &[]));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut c = Client::new(&mock, SERVER).for_service(service::DMS);
        let s = seen.clone();
        c.set_indication_handler(move |m| s.lock().unwrap().push(m.msg_id()));
        assert!(c.process(Some(T)).unwrap());
        assert!(c.process(Some(T)).unwrap());
        assert!(!c.process(Some(T)).unwrap());
        assert_eq!(*seen.lock().unwrap(), [0x31, 0x32]);
    }

    #[test]
    fn call_checks_result() {
        let mock = Mock::default();
        mock.respond_with(|_, req| {
            let h = Header::decode(req).unwrap();
            let r = if h.msg_id == 1 {
                ResponseResult::SUCCESS
            } else {
                ResponseResult::failure(crate::error_code::NOT_SUPPORTED)
            };
            let p = TlvWriter::new().put(RESULT_TLV, &r).finish().unwrap();
            vec![(SERVER, msg(MessageType::Response, h.txn_id, h.msg_id, &p))]
        });
        let mut c = Client::new(&mock, SERVER).for_service(service::DMS);
        c.call(1, &[], T).unwrap();
        assert!(matches!(c.call(2, &[], T), Err(Error::Qmi(r)) if r.error == 94));
    }

    #[test]
    fn wait_for_indication_keeps_others() {
        let mock = Mock::default();
        mock.push(SERVER, msg(MessageType::Indication, 1, 0x26, &[]));
        mock.push(SERVER, msg(MessageType::Indication, 2, 0x4a, &[]));
        mock.push(SERVER, msg(MessageType::Indication, 3, 0x26, &[]));
        let mut c = Client::new(&mock, SERVER).for_service(service::DMS);
        let m = c.wait_for_indication(0x4a, T).unwrap().unwrap();
        assert_eq!(m.txn_id(), 2);
        // The one before it is still queued; the one after is not read yet.
        assert_eq!(c.next_indication(Some(T)).unwrap().unwrap().txn_id(), 1);
        assert_eq!(c.next_indication(Some(T)).unwrap().unwrap().txn_id(), 3);
        assert!(c.wait_for_indication(0x4a, T).unwrap().is_none());

        // With a handler, others go to it and the awaited one is returned.
        mock.push(SERVER, msg(MessageType::Indication, 4, 0x26, &[]));
        mock.push(SERVER, msg(MessageType::Indication, 5, 0x4a, &[]));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        c.set_indication_handler(move |m| s.lock().unwrap().push(m.txn_id()));
        assert_eq!(c.wait_for_indication(0x4a, T).unwrap().unwrap().txn_id(), 5);
        assert_eq!(*seen.lock().unwrap(), [4]);
        // After the wait, 0x4a goes to the handler again.
        mock.push(SERVER, msg(MessageType::Indication, 6, 0x4a, &[]));
        assert!(c.process(Some(T)).unwrap());
        assert_eq!(*seen.lock().unwrap(), [4, 6]);
    }

    #[test]
    fn txn_ids_wrap_and_skip_zero() {
        let mock = Mock::default();
        let mut c = Client::new(&mock, SERVER).for_service(service::DMS);
        c.next_txn = u16::MAX;
        assert_eq!(c.alloc_txn(), u16::MAX);
        assert_eq!(c.alloc_txn(), 1);
        assert_eq!(c.alloc_txn(), 2);
    }
}
