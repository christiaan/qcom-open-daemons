// SPDX-License-Identifier: Apache-2.0

//! Sends [`Command`]s with a [`Loc`] client.

use crate::{Command, Event};
use qmi::loc::{self, Loc};
use qmi::Transport;
use std::fmt;
use std::time::Duration;

/// Why a command failed.
#[derive(Debug)]
pub enum CommandError {
    /// The request failed (error response, timeout, service gone, I/O).
    Qmi(qmi::Error),
    /// Set Operation Mode's outcome indication reported this
    /// [`loc::status`] instead of success.
    Status(u32),
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CommandError::Qmi(e) => write!(f, "{e}"),
            CommandError::Status(s) => write!(f, "LOC status {s}"),
        }
    }
}

impl std::error::Error for CommandError {}

/// The first command of a batch that failed; the ones after it weren't
/// sent.
#[derive(Debug)]
pub struct Failure {
    pub command: Command,
    pub error: CommandError,
}

impl Failure {
    /// The event to apply: [`Event::ServiceGone`] when the service left,
    /// else [`Event::CommandFailed`].
    pub fn event(&self) -> Event {
        match self.error {
            CommandError::Qmi(qmi::Error::ServiceGone) => Event::ServiceGone,
            _ => Event::CommandFailed(self.command),
        }
    }
}

/// Sends one command, waiting up to `timeout` for its response (and for
/// Set Operation Mode, its outcome).
pub fn send<T: Transport>(
    loc: &mut Loc<T>,
    command: &Command,
    timeout: Duration,
) -> Result<(), CommandError> {
    match command {
        Command::RegisterEvents(mask) => loc.register_events(*mask, timeout),
        Command::SetOperationMode(mode) => match loc.set_operation_mode(*mode, timeout) {
            Ok(loc::status::SUCCESS) => Ok(()),
            Ok(s) => return Err(CommandError::Status(s)),
            Err(e) => Err(e),
        },
        Command::Start(req) => loc.start(req, timeout),
        Command::Stop(id) => loc.stop(*id, timeout),
    }
    .map_err(CommandError::Qmi)
}

/// Sends `commands` in order and stops at the first failure.
/// Indications that arrive meanwhile stay queued in the client (or go to
/// its handler) for the service's indication loop.
pub fn send_all<'a, T: Transport>(
    loc: &mut Loc<T>,
    commands: impl IntoIterator<Item = &'a Command>,
    timeout: Duration,
) -> Result<(), Failure> {
    for c in commands {
        send(loc, c, timeout).map_err(|error| Failure { command: *c, error })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::EVENTS;
    use qmi::{Client, Header, Message, MessageType, ResponseResult, TlvWriter, RESULT_TLV};
    use qrtr::Addr;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::io;

    const SERVER: Addr = Addr::new(0, 0x4100);
    const T: Duration = Duration::from_millis(100);

    /// A LOC service that answers every request with success, and Set
    /// Operation Mode also with an outcome indication of `op_status`.
    #[derive(Default)]
    struct FakeLoc {
        op_status: u32,
        sent: RefCell<Vec<Message>>,
        inbox: RefCell<VecDeque<Vec<u8>>>,
    }

    fn encode(t: MessageType, txn: u16, id: u16, tlvs: Vec<u8>) -> Vec<u8> {
        Message::new(t, txn, id, tlvs).unwrap().encode()
    }

    impl Transport for FakeLoc {
        fn send_to(&self, _to: Addr, buf: &[u8]) -> io::Result<()> {
            let m = Message::parse(buf).unwrap();
            let h: Header = *m.header();
            let ok = TlvWriter::new()
                .put(RESULT_TLV, &ResponseResult::SUCCESS)
                .finish()
                .unwrap();
            let mut inbox = self.inbox.borrow_mut();
            inbox.push_back(encode(MessageType::Response, h.txn_id, h.msg_id, ok));
            if h.msg_id == loc::msg::SET_OPERATION_MODE {
                let st = TlvWriter::new()
                    .put(0x01, &self.op_status)
                    .finish()
                    .unwrap();
                inbox.push_back(encode(MessageType::Indication, 0, h.msg_id, st));
            }
            self.sent.borrow_mut().push(m);
            Ok(())
        }

        fn recv_from(
            &self,
            buf: &mut [u8],
            _timeout: Option<Duration>,
        ) -> io::Result<Option<(Addr, usize)>> {
            Ok(self.inbox.borrow_mut().pop_front().map(|d| {
                buf[..d.len()].copy_from_slice(&d);
                (SERVER, d.len())
            }))
        }
    }

    fn ids(fake: &FakeLoc) -> Vec<u16> {
        fake.sent.borrow().iter().map(|m| m.msg_id()).collect()
    }

    #[test]
    fn sends_in_order() {
        let fake = FakeLoc::default();
        let mut loc = Loc::new(Client::new(&fake, SERVER));
        let start = crate::state::start_request(3, &Default::default());
        let cmds = [
            Command::RegisterEvents(EVENTS),
            Command::SetOperationMode(loc::operation_mode::STANDALONE),
            Command::Start(start),
            Command::Stop(3),
        ];
        send_all(&mut loc, &cmds, T).unwrap();
        assert_eq!(
            ids(&fake),
            [
                loc::msg::REGISTER_EVENTS,
                loc::msg::SET_OPERATION_MODE,
                loc::msg::START,
                loc::msg::STOP
            ]
        );
        let sent = fake.sent.borrow();
        assert_eq!(sent[0].get::<u64>(0x01), Ok(Some(EVENTS)));
        assert_eq!(sent[1].get::<u32>(0x01), Ok(Some(4)));
        assert_eq!(sent[2].payload(), start.encode());
        assert_eq!(sent[3].get::<u8>(0x01), Ok(Some(3)));
    }

    #[test]
    fn stops_at_refused_mode() {
        let fake = FakeLoc {
            op_status: loc::status::ENGINE_BUSY,
            ..Default::default()
        };
        let mut loc = Loc::new(Client::new(&fake, SERVER));
        let op = Command::SetOperationMode(loc::operation_mode::STANDALONE);
        let cmds = [
            op,
            Command::Start(crate::state::start_request(1, &Default::default())),
        ];
        let f = send_all(&mut loc, &cmds, T).unwrap_err();
        assert_eq!(f.command, op);
        assert!(matches!(
            f.error,
            CommandError::Status(loc::status::ENGINE_BUSY)
        ));
        assert_eq!(f.event(), Event::CommandFailed(op));
        // Start wasn't sent.
        assert_eq!(ids(&fake), [loc::msg::SET_OPERATION_MODE]);
    }

    #[test]
    fn gone_is_service_gone() {
        let f = Failure {
            command: Command::Stop(1),
            error: CommandError::Qmi(qmi::Error::ServiceGone),
        };
        assert_eq!(f.event(), Event::ServiceGone);
        let f = Failure {
            command: Command::Stop(1),
            error: CommandError::Qmi(qmi::Error::Timeout),
        };
        assert_eq!(f.event(), Event::CommandFailed(Command::Stop(1)));
    }
}
