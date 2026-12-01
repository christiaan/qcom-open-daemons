// SPDX-License-Identifier: Apache-2.0

//! The datagram transport under [`crate::Client`] and [`crate::Server`].

use qrtr::Addr;
use std::io;
use std::time::Duration;

/// A datagram socket addressed by QRTR `(node, port)`. Implemented by
/// [`qrtr::Socket`] on Linux and Android; tests use an in-memory mock.
pub trait Transport {
    /// Sends one datagram.
    fn send_to(&self, to: Addr, buf: &[u8]) -> io::Result<()>;

    /// Receives one datagram, waiting at most `timeout` (`None`: forever).
    /// `Ok(None)` on timeout.
    fn recv_from(
        &self,
        buf: &mut [u8],
        timeout: Option<Duration>,
    ) -> io::Result<Option<(Addr, usize)>>;
}

impl<T: Transport + ?Sized> Transport for &T {
    fn send_to(&self, to: Addr, buf: &[u8]) -> io::Result<()> {
        (**self).send_to(to, buf)
    }

    fn recv_from(
        &self,
        buf: &mut [u8],
        timeout: Option<Duration>,
    ) -> io::Result<Option<(Addr, usize)>> {
        (**self).recv_from(buf, timeout)
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Transport for qrtr::Socket {
    fn send_to(&self, to: Addr, buf: &[u8]) -> io::Result<()> {
        qrtr::Socket::send_to(self, to, buf)
    }

    fn recv_from(
        &self,
        buf: &mut [u8],
        timeout: Option<Duration>,
    ) -> io::Result<Option<(Addr, usize)>> {
        qrtr::Socket::recv_from(self, buf, timeout)
    }
}

/// In-memory transport for tests: records what is sent and hands out
/// queued datagrams; `recv_from` times out at once when the queue is empty.
#[cfg(test)]
pub(crate) mod mock {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    type Responder = Box<dyn FnMut(Addr, &[u8]) -> Vec<(Addr, Vec<u8>)>>;

    #[derive(Default)]
    pub struct Mock {
        pub sent: RefCell<Vec<(Addr, Vec<u8>)>>,
        pub inbox: RefCell<VecDeque<(Addr, Vec<u8>)>>,
        /// Called for every send; what it returns is queued for receiving.
        pub responder: RefCell<Option<Responder>>,
    }

    impl Mock {
        pub fn push(&self, from: Addr, data: Vec<u8>) {
            self.inbox.borrow_mut().push_back((from, data));
        }

        pub fn respond_with(&self, f: impl FnMut(Addr, &[u8]) -> Vec<(Addr, Vec<u8>)> + 'static) {
            *self.responder.borrow_mut() = Some(Box::new(f));
        }
    }

    impl Transport for Mock {
        fn send_to(&self, to: Addr, buf: &[u8]) -> io::Result<()> {
            self.sent.borrow_mut().push((to, buf.to_vec()));
            if let Some(f) = self.responder.borrow_mut().as_mut() {
                let replies = f(to, buf);
                self.inbox.borrow_mut().extend(replies);
            }
            Ok(())
        }

        fn recv_from(
            &self,
            buf: &mut [u8],
            _timeout: Option<Duration>,
        ) -> io::Result<Option<(Addr, usize)>> {
            Ok(self.inbox.borrow_mut().pop_front().map(|(from, data)| {
                let n = data.len().min(buf.len());
                buf[..n].copy_from_slice(&data[..n]);
                (from, n)
            }))
        }
    }
}
