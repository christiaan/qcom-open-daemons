// SPDX-License-Identifier: Apache-2.0

//! A blocking QMI server.

use crate::message::{Header, MessageType, MAX_MESSAGE_LEN};
use crate::{Error, Message, Transport};
use qrtr::{Addr, CtrlPacket};
use std::time::{Duration, Instant};

/// Something a server has to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A request from a client; answer with [`Server::respond`].
    Request { from: Addr, msg: Message },
    /// A client's port was closed (`DEL_CLIENT`); drop its state.
    ClientGone(Addr),
    /// A whole node went away (`BYE`); drop the state of all its clients.
    NodeGone(u32),
}

/// Serves requests arriving on one transport. The server doesn't track
/// clients; it reports requests and departures as [`Event`]s and the daemon
/// keeps whatever per-client state it needs.
pub struct Server<T: Transport> {
    transport: T,
    next_txn: u16,
    buf: Vec<u8>,
}

impl<T: Transport> Server<T> {
    pub fn new(transport: T) -> Self {
        Server {
            transport,
            next_txn: 1,
            buf: vec![0; MAX_MESSAGE_LEN],
        }
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Waits up to `timeout` (`None`: forever) for the next event.
    /// Malformed messages, responses, indications and other control
    /// packets are skipped. `Ok(None)` on timeout.
    pub fn next_event(&mut self, timeout: Option<Duration>) -> Result<Option<Event>, Error> {
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            let Some((from, n)) = self.transport.recv_from(&mut self.buf, left)? else {
                return Ok(None);
            };
            let data = &self.buf[..n.min(self.buf.len())];
            if from.is_ctrl() {
                match CtrlPacket::decode(data) {
                    Ok(CtrlPacket::DelClient { node, port }) => {
                        return Ok(Some(Event::ClientGone(Addr::new(node, port))))
                    }
                    Ok(CtrlPacket::Bye { node }) => return Ok(Some(Event::NodeGone(node))),
                    _ => continue,
                }
            }
            if let Ok(msg) = Message::parse(data) {
                if msg.msg_type() == MessageType::Request {
                    return Ok(Some(Event::Request { from, msg }));
                }
            }
        }
    }

    /// Sends the response to `request` (same transaction and message id).
    /// `payload` should start with the result TLV ([`crate::RESULT_TLV`]).
    pub fn respond(&self, to: Addr, request: &Header, payload: &[u8]) -> Result<(), Error> {
        let msg = Message::new(
            MessageType::Response,
            request.txn_id,
            request.msg_id,
            payload.to_vec(),
        )?;
        self.transport.send_to(to, &msg.encode())?;
        Ok(())
    }

    /// Sends indication `msg_id` to a client, with a transaction id from
    /// the server's own counter.
    pub fn indicate(&mut self, to: Addr, msg_id: u16, payload: &[u8]) -> Result<(), Error> {
        let txn = self.next_txn;
        self.next_txn = self.next_txn.wrapping_add(1).max(1);
        let msg = Message::new(MessageType::Indication, txn, msg_id, payload.to_vec())?;
        self.transport.send_to(to, &msg.encode())?;
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Server<qrtr::Socket> {
    /// Opens a socket on an ephemeral port and publishes service
    /// `(service, instance)` on it (`instance` from
    /// [`qrtr::service_instance`]). The name service withdraws it when the
    /// server is dropped.
    pub fn publish(service: u32, instance: u32) -> Result<Self, Error> {
        let sock = qrtr::Socket::open()?;
        sock.publish(service, instance)?;
        Ok(Server::new(sock))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::mock::Mock;
    use crate::{ResponseResult, TlvWriter, RESULT_TLV};
    use qrtr::PORT_CTRL;

    const CLIENT: Addr = Addr::new(0, 0x4321);
    const T: Duration = Duration::from_millis(10);

    #[test]
    fn requests_and_departures() {
        let mock = Mock::default();
        let req = Message::new(MessageType::Request, 0x0102, 0x20, vec![0x01, 1, 0, 5]).unwrap();
        mock.push(CLIENT, vec![1, 2, 3]); // malformed: skipped
        mock.push(
            CLIENT,
            Message::new(MessageType::Response, 1, 1, vec![])
                .unwrap()
                .encode(),
        ); // skipped
        mock.push(Addr::new(0, PORT_CTRL), CtrlPacket::Hello.encode().to_vec()); // skipped
        mock.push(CLIENT, req.encode());
        mock.push(
            Addr::new(0, PORT_CTRL),
            CtrlPacket::DelClient {
                node: 0,
                port: 0x4321,
            }
            .encode()
            .to_vec(),
        );
        mock.push(
            Addr::new(0, PORT_CTRL),
            CtrlPacket::Bye { node: 3 }.encode().to_vec(),
        );

        let mut s = Server::new(&mock);
        let Some(Event::Request { from, msg }) = s.next_event(Some(T)).unwrap() else {
            panic!("no request")
        };
        assert_eq!((from, &msg), (CLIENT, &req));
        assert_eq!(msg.get::<u8>(0x01), Ok(Some(5)));
        assert_eq!(
            s.next_event(Some(T)).unwrap(),
            Some(Event::ClientGone(CLIENT))
        );
        assert_eq!(s.next_event(Some(T)).unwrap(), Some(Event::NodeGone(3)));
        assert_eq!(s.next_event(Some(T)).unwrap(), None);

        let mut w = TlvWriter::new();
        w.put(RESULT_TLV, &ResponseResult::SUCCESS);
        s.respond(from, msg.header(), &w.finish().unwrap()).unwrap();
        s.indicate(CLIENT, 0x40, &[]).unwrap();
        s.indicate(CLIENT, 0x40, &[]).unwrap();
        let sent = mock.sent.borrow();
        assert_eq!(
            sent[0],
            (
                CLIENT,
                vec![2, 0x02, 0x01, 0x20, 0, 7, 0, 0x02, 4, 0, 0, 0, 0, 0]
            )
        );
        assert_eq!(sent[1], (CLIENT, vec![4, 1, 0, 0x40, 0, 0, 0]));
        assert_eq!(sent[2], (CLIENT, vec![4, 2, 0, 0x40, 0, 0, 0]));
    }
}
