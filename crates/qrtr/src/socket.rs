// SPDX-License-Identifier: Apache-2.0

//! `AF_QIPCRTR` datagram sockets (Linux and Android only).

use crate::{Addr, CtrlPacket, ServerRecord, AF_QIPCRTR, PORT_CTRL};
use std::io;
use std::mem;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

/// `struct sockaddr_qrtr` from `linux/qrtr.h`: a `__kernel_sa_family_t`
/// (u16) followed by two `__u32`, 12 bytes with padding.
#[repr(C)]
#[derive(Clone, Copy)]
struct SockaddrQrtr {
    sq_family: libc::sa_family_t,
    sq_node: u32,
    sq_port: u32,
}

const SOCKADDR_LEN: libc::socklen_t = mem::size_of::<SockaddrQrtr>() as libc::socklen_t;

impl SockaddrQrtr {
    fn new(addr: Addr) -> Self {
        SockaddrQrtr {
            sq_family: AF_QIPCRTR as libc::sa_family_t,
            sq_node: addr.node,
            sq_port: addr.port,
        }
    }
    fn zeroed() -> Self {
        SockaddrQrtr {
            sq_family: 0,
            sq_node: 0,
            sq_port: 0,
        }
    }
}

fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

/// Rounds up to whole milliseconds for `poll()`, so a short timeout never
/// becomes a busy loop of zero-length polls.
fn poll_ms(d: Duration) -> libc::c_int {
    let mut ms = d.as_millis();
    if Duration::from_millis(ms as u64) < d {
        ms += 1;
    }
    ms.min(libc::c_int::MAX as u128) as libc::c_int
}

/// A bound `AF_QIPCRTR` datagram socket.
///
/// All calls block; receive calls take a timeout. The socket is
/// close-on-exec and exposes its fd ([`AsFd`]) so an event loop or an async
/// wrapper can poll it.
#[derive(Debug)]
pub struct Socket {
    fd: OwnedFd,
}

impl Socket {
    /// Opens a socket bound to an ephemeral port on the local node.
    pub fn open() -> io::Result<Self> {
        Self::bind(0)
    }

    /// Opens a socket bound to `port` on the local node. Port 0 picks an
    /// ephemeral port; ports below [`crate::MIN_EPHEMERAL_PORT`] need
    /// `CAP_NET_ADMIN`.
    pub fn bind(port: u32) -> io::Result<Self> {
        // SAFETY: plain syscall; the result is checked before use.
        let raw =
            cvt(unsafe { libc::socket(AF_QIPCRTR, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) })?;
        // SAFETY: `raw` is a freshly created fd that nothing else owns.
        let sock = Socket {
            fd: unsafe { OwnedFd::from_raw_fd(raw) },
        };
        // The kernel only accepts a bind to its own node id, which a new
        // socket already reports through getsockname().
        let mut sa = sock.raw_local()?;
        sa.sq_family = AF_QIPCRTR as libc::sa_family_t;
        sa.sq_port = port;
        // SAFETY: `sa` is a valid sockaddr_qrtr of SOCKADDR_LEN bytes.
        cvt(unsafe {
            libc::bind(
                sock.as_raw_fd(),
                &sa as *const SockaddrQrtr as *const libc::sockaddr,
                SOCKADDR_LEN,
            )
        })?;
        Ok(sock)
    }

    fn raw_local(&self) -> io::Result<SockaddrQrtr> {
        let mut sa = SockaddrQrtr::zeroed();
        let mut len = SOCKADDR_LEN;
        // SAFETY: `sa` and `len` are valid for writes of SOCKADDR_LEN bytes.
        cvt(unsafe {
            libc::getsockname(
                self.as_raw_fd(),
                &mut sa as *mut SockaddrQrtr as *mut libc::sockaddr,
                &mut len,
            )
        })?;
        Ok(sa)
    }

    /// This socket's own node and port.
    pub fn local_addr(&self) -> io::Result<Addr> {
        let sa = self.raw_local()?;
        Ok(Addr::new(sa.sq_node, sa.sq_port))
    }

    /// Sends one datagram to `to`.
    pub fn send_to(&self, to: Addr, buf: &[u8]) -> io::Result<()> {
        let sa = SockaddrQrtr::new(to);
        // SAFETY: `buf` and `sa` are valid for reads of the given lengths.
        let n = unsafe {
            libc::sendto(
                self.as_raw_fd(),
                buf.as_ptr() as *const libc::c_void,
                buf.len(),
                0,
                &sa as *const SockaddrQrtr as *const libc::sockaddr,
                SOCKADDR_LEN,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Receives one datagram into `buf`, waiting at most `timeout` (`None`
    /// waits forever). Returns the sender and the length, or `None` on
    /// timeout. A datagram longer than `buf` is truncated, so pass a buffer
    /// that fits the largest expected message (a QMI message is at most
    /// 7 + 65535 bytes).
    pub fn recv_from(
        &self,
        buf: &mut [u8],
        timeout: Option<Duration>,
    ) -> io::Result<Option<(Addr, usize)>> {
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            let ms = match deadline {
                None => -1,
                Some(d) => poll_ms(d.saturating_duration_since(Instant::now())),
            };
            let mut pfd = libc::pollfd {
                fd: self.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd.
            let r = unsafe { libc::poll(&mut pfd, 1, ms) };
            if r < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if r == 0 {
                return Ok(None);
            }
            let mut sa = SockaddrQrtr::zeroed();
            let mut len = SOCKADDR_LEN;
            // SAFETY: `buf`, `sa` and `len` are valid for writes of the given lengths.
            let n = unsafe {
                libc::recvfrom(
                    self.as_raw_fd(),
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                    libc::MSG_DONTWAIT,
                    &mut sa as *mut SockaddrQrtr as *mut libc::sockaddr,
                    &mut len,
                )
            };
            if n < 0 {
                let e = io::Error::last_os_error();
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) {
                    continue;
                }
                return Err(e);
            }
            return Ok(Some((Addr::new(sa.sq_node, sa.sq_port), n as usize)));
        }
    }

    /// Sends a control packet to the name service (local node, [`PORT_CTRL`]).
    pub fn send_ctrl(&self, pkt: &CtrlPacket) -> io::Result<()> {
        let me = self.local_addr()?;
        self.send_to(Addr::new(me.node, PORT_CTRL), &pkt.encode())
    }

    /// Publishes a service at this socket's address (`NEW_SERVER`). `instance`
    /// is the raw instance word, see [`crate::service_instance`]. The name
    /// service drops the record when the socket is closed.
    pub fn publish(&self, service: u32, instance: u32) -> io::Result<()> {
        let me = self.local_addr()?;
        self.send_ctrl(&CtrlPacket::NewServer(ServerRecord {
            service,
            instance,
            node: me.node,
            port: me.port,
        }))
    }

    /// Withdraws a service published with [`Socket::publish`] (`DEL_SERVER`).
    pub fn unpublish(&self, service: u32, instance: u32) -> io::Result<()> {
        let me = self.local_addr()?;
        self.send_ctrl(&CtrlPacket::DelServer(ServerRecord {
            service,
            instance,
            node: me.node,
            port: me.port,
        }))
    }

    /// Registers a lookup (`NEW_LOOKUP`) without waiting for the reply. The
    /// name service answers with one `NEW_SERVER` per match and an
    /// end-of-list record, then keeps sending `NEW_SERVER`/`DEL_SERVER` for
    /// matching services until [`Socket::stop_lookup`] or close. Service 0
    /// or instance 0 match anything.
    pub fn start_lookup(&self, service: u32, instance: u32) -> io::Result<()> {
        self.send_ctrl(&CtrlPacket::NewLookup { service, instance })
    }

    /// Cancels a lookup (`DEL_LOOKUP`).
    pub fn stop_lookup(&self, service: u32, instance: u32) -> io::Result<()> {
        self.send_ctrl(&CtrlPacket::DelLookup { service, instance })
    }

    /// Lists the services matching `(service, instance)` known right now.
    ///
    /// Registers a lookup on this socket and reads replies up to the
    /// end-of-list record; fails with [`io::ErrorKind::TimedOut`] if that
    /// doesn't arrive within `timeout`. Data packets that arrive meanwhile
    /// are dropped, so call this before using the socket for traffic. The
    /// lookup stays registered, so later changes keep arriving here as
    /// control packets.
    pub fn lookup(
        &self,
        service: u32,
        instance: u32,
        timeout: Duration,
    ) -> io::Result<Vec<ServerRecord>> {
        let deadline = Instant::now() + timeout;
        self.start_lookup(service, instance)?;
        let mut found = Vec::new();
        let mut buf = [0u8; 64];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some((from, n)) = self.recv_from(&mut buf, Some(left))? else {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "QRTR lookup: no end-of-list record",
                ));
            };
            if !from.is_ctrl() {
                continue;
            }
            match CtrlPacket::decode(&buf[..n.min(buf.len())]) {
                Ok(CtrlPacket::NewServer(r)) if r.is_end_of_list() => return Ok(found),
                Ok(CtrlPacket::NewServer(r)) if r.matches(service, instance) => found.push(r),
                Ok(CtrlPacket::DelServer(r)) => found.retain(|x| x.addr() != r.addr()),
                _ => {}
            }
        }
    }

    /// Returns the first service matching `(service, instance)`, waiting up
    /// to `timeout` for one to be published. `Ok(None)` means none appeared
    /// in time. Like [`Socket::lookup`], it leaves the lookup registered.
    pub fn wait_for_service(
        &self,
        service: u32,
        instance: u32,
        timeout: Duration,
    ) -> io::Result<Option<ServerRecord>> {
        let deadline = Instant::now() + timeout;
        if let Some(r) = self.lookup(service, instance, timeout)?.first() {
            return Ok(Some(*r));
        }
        let mut buf = [0u8; 64];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some((from, n)) = self.recv_from(&mut buf, Some(left))? else {
                return Ok(None);
            };
            if !from.is_ctrl() {
                continue;
            }
            if let Ok(CtrlPacket::NewServer(r)) = CtrlPacket::decode(&buf[..n.min(buf.len())]) {
                if !r.is_end_of_list() && r.matches(service, instance) {
                    return Ok(Some(r));
                }
            }
        }
    }
}

impl AsFd for Socket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl AsRawFd for Socket {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

/// [`Socket::lookup`] on a temporary socket.
pub fn lookup(service: u32, instance: u32, timeout: Duration) -> io::Result<Vec<ServerRecord>> {
    Socket::open()?.lookup(service, instance, timeout)
}

/// [`Socket::wait_for_service`] on a temporary socket.
pub fn wait_for_service(
    service: u32,
    instance: u32,
    timeout: Duration,
) -> io::Result<Option<ServerRecord>> {
    Socket::open()?.wait_for_service(service, instance, timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sockaddr_layout() {
        // u16 family, 2 bytes padding, u32 node, u32 port.
        assert_eq!(mem::size_of::<SockaddrQrtr>(), 12);
        assert_eq!(mem::offset_of!(SockaddrQrtr, sq_node), 4);
        assert_eq!(mem::offset_of!(SockaddrQrtr, sq_port), 8);
    }

    #[test]
    fn poll_ms_rounds_up() {
        assert_eq!(poll_ms(Duration::ZERO), 0);
        assert_eq!(poll_ms(Duration::from_micros(1)), 1);
        assert_eq!(poll_ms(Duration::from_millis(5)), 5);
        assert_eq!(poll_ms(Duration::from_secs(u64::MAX)), libc::c_int::MAX);
    }

    /// Opens a socket where the kernel has `AF_QIPCRTR` (the qrtr module,
    /// which includes the name service since Linux 5.7); `None` elsewhere,
    /// and the test that asked is skipped.
    fn open_or_skip() -> Option<Socket> {
        match Socket::open() {
            Ok(s) => Some(s),
            Err(e) if e.raw_os_error() == Some(libc::EAFNOSUPPORT) => {
                eprintln!("AF_QIPCRTR not available on this host, skipping");
                None
            }
            Err(e) => panic!("socket: {e}"),
        }
    }

    #[test]
    fn real_socket_if_available() {
        let Some(sock) = open_or_skip() else { return };
        let me = sock.local_addr().unwrap();
        assert!(me.port >= crate::MIN_EPHEMERAL_PORT, "ephemeral port {me}");
        sock.lookup(0, 0, Duration::from_secs(1)).unwrap();
    }

    #[test]
    fn publish_lookup_send_if_available() {
        let Some(server) = open_or_skip() else { return };
        let t = Duration::from_secs(2);
        // A service id nobody else uses, distinct per test process.
        let service = 0x7100_0000 | (std::process::id() & 0xffff);
        let instance = crate::service_instance(1, 2);
        server.publish(service, instance).unwrap();

        let found = wait_for_service(service, instance, t)
            .unwrap()
            .expect("published service");
        assert_eq!(found.addr(), server.local_addr().unwrap());
        assert_eq!((found.version(), found.instance_id()), (1, 2));
        // A different instance doesn't match.
        assert!(lookup(service, crate::service_instance(1, 3), t)
            .unwrap()
            .is_empty());

        let client = Socket::open().unwrap();
        client.send_to(found.addr(), b"ping").unwrap();
        let mut buf = [0u8; 64];
        let (from, n) = loop {
            // The name service may also send us DEL_CLIENT for sockets
            // closed by other tests; skip control packets.
            let (from, n) = server
                .recv_from(&mut buf, Some(t))
                .unwrap()
                .expect("datagram");
            if !from.is_ctrl() {
                break (from, n);
            }
        };
        assert_eq!(&buf[..n], b"ping");
        assert_eq!(from, client.local_addr().unwrap());

        server.unpublish(service, instance).unwrap();
        assert!(lookup(service, instance, t).unwrap().is_empty());
    }
}
