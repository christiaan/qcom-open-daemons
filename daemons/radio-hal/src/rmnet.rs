// SPDX-License-Identifier: Apache-2.0

//! rmnet links for data calls over rtnetlink: `rmnet_dataN` on the modem
//! netdev with a mux id, the equivalent of
//! `ip link add link rmnet_ipa0 name rmnet_data0 type rmnet mux_id 1` and
//! `ip link del rmnet_data0`.
//!
//! From the Linux UAPI headers (`linux/rtnetlink.h`, `linux/if_link.h`:
//! `IFLA_LINK`, `IFLA_IFNAME`, `IFLA_LINKINFO`, `IFLA_INFO_KIND`,
//! `IFLA_INFO_DATA`, `IFLA_RMNET_MUX_ID` = 1) and the kernel's rmnet
//! documentation (`Documentation/networking/device_drivers/cellular/
//! qualcomm/rmnet.rst`). The modem netdev is the IPA driver's `rmnet_ipa0`
//! (doha_android#197).
//!
//! Every link is made with [`RMNET_FLAGS`]: MAPv4 checksum offload both
//! ways, as the IPA driver programs the pipes (see there). The flags are
//! the parent's, not the link's: creating a link without them would turn
//! the offload off for every other link.
//!
//! The link also gets the call's addresses and MTU: Android's contract
//! (`IRadioData.setupDataCall`) is that the radio HAL hands over an
//! interface "configured with one or more addresses", and that it leaves
//! the routes alone; netd adds those. Addresses are therefore added with
//! `IFA_F_NOPREFIXROUTE`. Deleting the link removes its addresses.
//!
//! Needs `CAP_NET_ADMIN` and, under SELinux, `netlink_route_socket`
//! `create bind read write nlmsg_read nlmsg_write`.

use std::io;
use std::net::IpAddr;
use std::time::Duration;

/// How long a netlink request may wait for its answer. The kernel answers
/// at once; this only ends a request the kernel never answers.
pub const RECV_TIMEOUT: Duration = Duration::from_secs(2);

/// Creates and deletes rmnet links. The netlink implementation is
/// [`Rtnl`]; tests use a recorder.
pub trait Links: Send {
    /// Creates the link, brings it (and the parent) up and gives it the
    /// MTU and addresses; returns the MTU it has. A link of that name left
    /// by an earlier run is replaced. No link is left after an error.
    fn create(&mut self, l: &LinkSpec) -> io::Result<u32>;
    /// Removes one address; one that isn't there is not an error.
    fn remove_address(&mut self, name: &str, addr: IpAddr, prefix_len: u8) -> io::Result<()>;
    /// Deletes `name`; a link that isn't there is not an error.
    fn delete(&mut self, name: &str) -> io::Result<()>;
}

/// A link to create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSpec {
    pub name: String,
    pub parent: String,
    pub mux_id: u8,
    /// The MTU the network gave; `None`: as large as the parent allows.
    pub mtu: Option<u32>,
    /// With prefix lengths.
    pub addresses: Vec<(IpAddr, u8)>,
}

/// What rmnet puts in front of each packet with [`RMNET_FLAGS`]: the QMAP
/// header and the MAPv4 uplink checksum header, 4 bytes each.
pub const MAP_OVERHEAD: u32 = 8;

/// The MTU for a link whose parent has `parent_mtu`: `wanted`, at most
/// what leaves room for [`MAP_OVERHEAD`] (rmnet refuses more). The IPA
/// netdev can't go above 1500 (`IPA_MTU`), so this is 1492 there.
pub fn link_mtu(wanted: Option<u32>, parent_mtu: u32) -> u32 {
    let max = parent_mtu.saturating_sub(MAP_OVERHEAD);
    wanted.map_or(max, |w| w.min(max))
}

pub const RTM_NEWADDR: u16 = 20;
pub const RTM_DELADDR: u16 = 21;
pub const RTM_NEWLINK: u16 = 16;
pub const RTM_DELLINK: u16 = 17;
pub const RTM_GETLINK: u16 = 18;
const NLMSG_ERROR: u16 = 2;
const NLM_F_REQUEST: u16 = 0x01;
const NLM_F_ACK: u16 = 0x04;
const NLM_F_EXCL: u16 = 0x200;
const NLM_F_CREATE: u16 = 0x400;
const IFLA_IFNAME: u16 = 3;
const IFLA_MTU: u16 = 4;
const IFLA_LINK: u16 = 5;
const IFLA_LINKINFO: u16 = 18;
const IFLA_INFO_KIND: u16 = 1;
const IFLA_INFO_DATA: u16 = 2;
const IFLA_RMNET_MUX_ID: u16 = 1;
const IFLA_RMNET_FLAGS: u16 = 2;
const IFF_UP: u32 = 1;

const RMNET_FLAGS_INGRESS_DEAGGREGATION: u32 = 1 << 0;
const RMNET_FLAGS_INGRESS_MAP_CKSUMV4: u32 = 1 << 2;
const RMNET_FLAGS_EGRESS_MAP_CKSUMV4: u32 = 1 << 3;
/// The framing between rmnet and the IPA pipes. The mainline IPA driver
/// has `.checksum = true` fixed for both modem pipes (`ipa_data-v4.2.c`),
/// and for IPA versions before 4.5 that is MAPv4 (`ipa_endpoint.c`):
/// - to the modem, the hardware takes an 8-byte header off every packet:
///   the 4-byte QMAP header and a 4-byte checksum header
///   (`ipa_qmap_header_size`). Without EGRESS_MAP_CKSUMV4 rmnet sends only
///   the first, and the IP header loses its first 4 bytes;
/// - from the modem, it appends an 8-byte checksum trailer to each packet
///   (`IPA_CS_OFFLOAD_DL`, `struct rmnet_map_dl_csum_trailer`). Without
///   INGRESS_MAP_CKSUMV4 rmnet looks for the next packet in the trailer.
///
/// ModemManager derives the same flags from the driver's `rx_offload` and
/// `tx_offload` ("MAPv4"); stock uses the same value, 0x0d.
pub const RMNET_FLAGS: u32 = RMNET_FLAGS_INGRESS_DEAGGREGATION
    | RMNET_FLAGS_INGRESS_MAP_CKSUMV4
    | RMNET_FLAGS_EGRESS_MAP_CKSUMV4;
// linux/if_addr.h
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const IFA_FLAGS: u16 = 8;
const IFA_F_NODAD: u32 = 0x02;
const IFA_F_NOPREFIXROUTE: u32 = 0x200;
const NLMSG_HDRLEN: usize = 16;
const IFINFOMSG_LEN: usize = 16;

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// A netlink message under construction: header, `ifinfomsg` or
/// `ifaddrmsg`, attributes.
struct Msg(Vec<u8>);

impl Msg {
    fn header(ty: u16, flags: u16, seq: u32) -> Self {
        let mut b = Vec::with_capacity(128);
        b.extend_from_slice(&0u32.to_ne_bytes()); // length, set by finish
        b.extend_from_slice(&ty.to_ne_bytes());
        b.extend_from_slice(&(flags | NLM_F_REQUEST).to_ne_bytes());
        b.extend_from_slice(&seq.to_ne_bytes());
        b.extend_from_slice(&0u32.to_ne_bytes()); // pid: the kernel
        Msg(b)
    }

    /// Header and `ifinfomsg` (AF_UNSPEC, `index`, `flags`/`change`).
    fn new(ty: u16, flags: u16, seq: u32, index: i32, ifi_flags: u32) -> Self {
        let Msg(mut b) = Self::header(ty, flags, seq);
        b.extend_from_slice(&[0, 0, 0, 0]); // family AF_UNSPEC, pad, type
        b.extend_from_slice(&index.to_ne_bytes());
        b.extend_from_slice(&ifi_flags.to_ne_bytes());
        b.extend_from_slice(&ifi_flags.to_ne_bytes()); // change mask
        Msg(b)
    }

    fn attr(&mut self, ty: u16, val: &[u8]) -> &mut Self {
        let len = 4 + val.len();
        self.0.extend_from_slice(&(len as u16).to_ne_bytes());
        self.0.extend_from_slice(&ty.to_ne_bytes());
        self.0.extend_from_slice(val);
        self.0.resize(align4(self.0.len()), 0);
        self
    }

    fn attr_str(&mut self, ty: u16, s: &str) -> &mut Self {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        self.attr(ty, &v)
    }

    fn begin_nest(&mut self, ty: u16) -> usize {
        let at = self.0.len();
        self.0.extend_from_slice(&[0, 0]);
        self.0.extend_from_slice(&ty.to_ne_bytes());
        at
    }

    fn end_nest(&mut self, at: usize) -> &mut Self {
        let len = (self.0.len() - at) as u16;
        self.0[at..at + 2].copy_from_slice(&len.to_ne_bytes());
        self
    }

    fn finish(mut self) -> Vec<u8> {
        let len = self.0.len() as u32;
        self.0[..4].copy_from_slice(&len.to_ne_bytes());
        self.0
    }
}

/// `RTM_NEWLINK` creating rmnet link `name` on parent ifindex `parent`,
/// up.
pub fn create_msg(seq: u32, name: &str, parent: u32, mux_id: u8) -> Vec<u8> {
    let mut m = Msg::new(
        RTM_NEWLINK,
        NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL,
        seq,
        0,
        IFF_UP,
    );
    m.attr(IFLA_LINK, &parent.to_ne_bytes())
        .attr_str(IFLA_IFNAME, name);
    let li = m.begin_nest(IFLA_LINKINFO);
    m.attr_str(IFLA_INFO_KIND, "rmnet");
    let data = m.begin_nest(IFLA_INFO_DATA);
    m.attr(IFLA_RMNET_MUX_ID, &u16::from(mux_id).to_ne_bytes());
    // struct ifla_rmnet_flags { flags, mask }
    let flags = [RMNET_FLAGS.to_ne_bytes(), RMNET_FLAGS.to_ne_bytes()].concat();
    m.attr(IFLA_RMNET_FLAGS, &flags);
    m.end_nest(data).end_nest(li);
    m.finish()
}

/// `RTM_NEWLINK` without create flags: sets `IFF_UP` on the existing link
/// `name`.
pub fn up_msg(seq: u32, name: &str) -> Vec<u8> {
    let mut m = Msg::new(RTM_NEWLINK, NLM_F_ACK, seq, 0, IFF_UP);
    m.attr_str(IFLA_IFNAME, name);
    m.finish()
}

/// `RTM_NEWLINK` without create flags: sets the MTU of `name`. Apart from
/// creation, because rmnet ignores `IFLA_MTU` there.
pub fn mtu_msg(seq: u32, name: &str, mtu: u32) -> Vec<u8> {
    let mut m = Msg::new(RTM_NEWLINK, NLM_F_ACK, seq, 0, 0);
    m.attr_str(IFLA_IFNAME, name)
        .attr(IFLA_MTU, &mtu.to_ne_bytes());
    m.finish()
}

/// Header, `ifaddrmsg` (global scope, interface `index`) and the address.
fn addr_msg(ty: u16, flags: u16, seq: u32, index: u32, addr: IpAddr, prefix_len: u8) -> Msg {
    let (family, bytes) = match addr {
        IpAddr::V4(a) => (2u8, a.octets().to_vec()), // AF_INET
        IpAddr::V6(a) => (10, a.octets().to_vec()),  // AF_INET6
    };
    let mut m = Msg::header(ty, flags, seq);
    m.0.extend_from_slice(&[family, prefix_len, 0, 0]); // flags, scope
    m.0.extend_from_slice(&index.to_ne_bytes());
    m.attr(IFA_LOCAL, &bytes).attr(IFA_ADDRESS, &bytes);
    m
}

/// `RTM_NEWADDR`: `addr` on interface `index`, without a prefix route and,
/// for IPv6, without duplicate address detection (the network assigned it,
/// on a point-to-point link).
pub fn add_addr_msg(seq: u32, index: u32, addr: IpAddr, prefix_len: u8) -> Vec<u8> {
    let flags = NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL;
    let mut m = addr_msg(RTM_NEWADDR, flags, seq, index, addr, prefix_len);
    let nodad = if addr.is_ipv6() { IFA_F_NODAD } else { 0 };
    m.attr(IFA_FLAGS, &(IFA_F_NOPREFIXROUTE | nodad).to_ne_bytes());
    m.finish()
}

/// `RTM_DELADDR`.
pub fn del_addr_msg(seq: u32, index: u32, addr: IpAddr, prefix_len: u8) -> Vec<u8> {
    addr_msg(RTM_DELADDR, NLM_F_ACK, seq, index, addr, prefix_len).finish()
}

/// `RTM_DELLINK` for `name`.
pub fn delete_msg(seq: u32, name: &str) -> Vec<u8> {
    let mut m = Msg::new(RTM_DELLINK, NLM_F_ACK, seq, 0, 0);
    m.attr_str(IFLA_IFNAME, name);
    m.finish()
}

/// `RTM_GETLINK` for `name` (the answer carries its ifindex and MTU).
pub fn get_msg(seq: u32, name: &str) -> Vec<u8> {
    let mut m = Msg::new(RTM_GETLINK, 0, seq, 0, 0);
    m.attr_str(IFLA_IFNAME, name);
    m.finish()
}

/// What a reply datagram says about request `seq`.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    /// `NLMSG_ERROR` with 0.
    Ack,
    /// `NLMSG_ERROR` with this errno.
    Errno(i32),
    /// `RTM_NEWLINK` (a `RTM_GETLINK` answer).
    Link { index: u32, mtu: Option<u32> },
}

/// The u32 attribute `ty` in a list of attributes.
fn u32_attr(mut b: &[u8], ty: u16) -> Option<u32> {
    while b.len() >= 4 {
        let len = usize::from(u16::from_ne_bytes([b[0], b[1]]));
        if len < 4 || len > b.len() {
            return None;
        }
        if u16::from_ne_bytes([b[2], b[3]]) == ty {
            return Some(u32::from_ne_bytes(b[4..len].try_into().ok()?));
        }
        b = b.get(align4(len)..)?;
    }
    None
}

/// Finds the answer to `seq` in a datagram; `None` if it holds none.
pub fn parse_reply(buf: &[u8], seq: u32) -> Option<Reply> {
    let mut at = 0;
    while at + NLMSG_HDRLEN <= buf.len() {
        let u32_at = |o: usize| u32::from_ne_bytes(buf[o..o + 4].try_into().unwrap());
        let len = u32_at(at) as usize;
        if len < NLMSG_HDRLEN || at + len > buf.len() {
            return None;
        }
        let ty = u16::from_ne_bytes([buf[at + 4], buf[at + 5]]);
        let s = u32_at(at + 8);
        let body = at + NLMSG_HDRLEN;
        if s == seq {
            if ty == NLMSG_ERROR && len >= NLMSG_HDRLEN + 4 {
                let e = u32_at(body) as i32;
                return Some(if e == 0 { Reply::Ack } else { Reply::Errno(-e) });
            }
            if ty == RTM_NEWLINK && len >= NLMSG_HDRLEN + IFINFOMSG_LEN {
                return Some(Reply::Link {
                    index: u32_at(body + 4),
                    mtu: u32_attr(&buf[body + IFINFOMSG_LEN..at + len], IFLA_MTU),
                });
            }
        }
        at += align4(len);
    }
    None
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use sys::Rtnl;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod sys {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::time::Instant;

    fn timed_out() -> io::Error {
        io::Error::new(io::ErrorKind::TimedOut, "no answer from netlink in time")
    }

    /// What a failed `recv` means: `SO_RCVTIMEO` shows as `EAGAIN`.
    pub(super) fn recv_error(e: io::Error) -> io::Error {
        match e.raw_os_error() {
            Some(libc::EAGAIN) => timed_out(),
            _ => e,
        }
    }

    /// [`Links`] over a `NETLINK_ROUTE` socket, opened at first use.
    #[derive(Default)]
    pub struct Rtnl {
        pub(super) fd: Option<OwnedFd>,
        seq: u32,
    }

    impl Rtnl {
        fn socket(&mut self) -> io::Result<i32> {
            if let Some(fd) = &self.fd {
                return Ok(fd.as_raw_fd());
            }
            // SAFETY: plain syscall; the result is checked.
            let fd = unsafe {
                libc::socket(
                    libc::AF_NETLINK,
                    libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                    libc::NETLINK_ROUTE,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a new descriptor nobody else owns.
            let owned = unsafe { OwnedFd::from_raw_fd(fd) };
            // The radio's and the platform's locks are held around these
            // requests: a kernel that never answers must not block them
            // for good. Without the timeout there is no socket.
            let tv = libc::timeval {
                tv_sec: RECV_TIMEOUT.as_secs() as _,
                tv_usec: 0,
            };
            // SAFETY: valid fd and option value of the right size.
            let r = unsafe {
                libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_RCVTIMEO,
                    &tv as *const _ as *const libc::c_void,
                    std::mem::size_of::<libc::timeval>() as libc::socklen_t,
                )
            };
            if r < 0 {
                return Err(io::Error::last_os_error());
            }
            self.fd = Some(owned);
            Ok(fd)
        }

        /// Sends `build(seq)` and waits for its answer.
        fn request(&mut self, build: impl FnOnce(u32) -> Vec<u8>) -> io::Result<Reply> {
            let fd = self.socket()?;
            self.seq = self.seq.wrapping_add(1).max(1);
            let seq = self.seq;
            let msg = build(seq);
            // SAFETY: zeroed sockaddr_nl is valid (pid 0: the kernel).
            let mut sa: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
            sa.nl_family = libc::AF_NETLINK as libc::sa_family_t;
            // SAFETY: valid buffer and address of the given sizes.
            let n = unsafe {
                libc::sendto(
                    fd,
                    msg.as_ptr() as *const libc::c_void,
                    msg.len(),
                    0,
                    &sa as *const _ as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut buf = vec![0u8; 16384];
            // The socket's timeout is per recv; messages that aren't the
            // answer must not keep this going past one timeout in all.
            let deadline = Instant::now() + RECV_TIMEOUT;
            loop {
                // SAFETY: valid buffer of buf.len() bytes.
                let n =
                    unsafe { libc::recv(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
                if n < 0 {
                    return Err(recv_error(io::Error::last_os_error()));
                }
                if Instant::now() >= deadline {
                    return Err(timed_out());
                }
                if let Some(r) = parse_reply(&buf[..n as usize], seq) {
                    return Ok(r);
                }
            }
        }

        fn ack(&mut self, build: impl FnOnce(u32) -> Vec<u8>) -> io::Result<()> {
            match self.request(build)? {
                Reply::Errno(e) => Err(io::Error::from_raw_os_error(e)),
                _ => Ok(()),
            }
        }

        /// The ifindex and MTU of `name`.
        pub(super) fn link(&mut self, name: &str) -> io::Result<(u32, u32)> {
            match self.request(|s| get_msg(s, name))? {
                Reply::Link {
                    index,
                    mtu: Some(mtu),
                } => Ok((index, mtu)),
                Reply::Errno(e) => Err(io::Error::from_raw_os_error(e)),
                _ => Err(io::Error::other("RTM_GETLINK: no link in the answer")),
            }
        }
    }

    impl Rtnl {
        /// MTU, up, then the addresses: the kernel drops IPv6 addresses of
        /// a link that goes down.
        fn configure(&mut self, name: &str, mtu: u32, addrs: &[(IpAddr, u8)]) -> io::Result<()> {
            let (index, _) = self.link(name)?;
            self.ack(|s| mtu_msg(s, name, mtu))?;
            self.ack(|s| up_msg(s, name))?;
            for &(a, len) in addrs {
                self.ack(|s| add_addr_msg(s, index, a, len))?;
            }
            Ok(())
        }
    }

    impl Links for Rtnl {
        fn create(&mut self, l: &LinkSpec) -> io::Result<u32> {
            let name = l.name.as_str();
            let (p, parent_mtu) = self.link(&l.parent)?;
            self.ack(|s| up_msg(s, &l.parent))?;
            match self.ack(|s| create_msg(s, name, p, l.mux_id)) {
                Err(e) if e.raw_os_error() == Some(libc::EEXIST) => {
                    // Left by an earlier run, maybe with another mux id.
                    self.delete(name)?;
                    self.ack(|s| create_msg(s, name, p, l.mux_id))?;
                }
                r => r?,
            }
            let mtu = link_mtu(l.mtu, parent_mtu);
            if let Err(e) = self.configure(name, mtu, &l.addresses) {
                let _ = self.delete(name);
                return Err(e);
            }
            Ok(mtu)
        }

        fn remove_address(&mut self, name: &str, addr: IpAddr, prefix_len: u8) -> io::Result<()> {
            let (index, _) = self.link(name)?;
            match self.ack(|s| del_addr_msg(s, index, addr, prefix_len)) {
                Err(e) if e.raw_os_error() == Some(libc::EADDRNOTAVAIL) => Ok(()),
                r => r,
            }
        }

        fn delete(&mut self, name: &str) -> io::Result<()> {
            match self.ack(|s| delete_msg(s, name)) {
                Err(e) if e.raw_os_error() == Some(libc::ENODEV) => Ok(()),
                r => r,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ne16(v: u16) -> [u8; 2] {
        v.to_ne_bytes()
    }
    fn ne32(v: u32) -> [u8; 4] {
        v.to_ne_bytes()
    }

    #[test]
    fn create_message() {
        let m = create_msg(7, "rmnet_data0", 9, 1);
        let mut want = Vec::new();
        want.extend_from_slice(&ne32(96));
        want.extend_from_slice(&ne16(RTM_NEWLINK));
        want.extend_from_slice(&ne16(0x605)); // REQUEST|ACK|EXCL|CREATE
        want.extend_from_slice(&ne32(7));
        want.extend_from_slice(&ne32(0));
        want.extend_from_slice(&[0, 0, 0, 0]);
        want.extend_from_slice(&0i32.to_ne_bytes());
        want.extend_from_slice(&ne32(1)); // IFF_UP
        want.extend_from_slice(&ne32(1));
        // IFLA_LINK 9
        want.extend_from_slice(&ne16(8));
        want.extend_from_slice(&ne16(5));
        want.extend_from_slice(&ne32(9));
        // IFLA_IFNAME "rmnet_data0\0" (12 bytes)
        want.extend_from_slice(&ne16(16));
        want.extend_from_slice(&ne16(3));
        want.extend_from_slice(b"rmnet_data0\0");
        // IFLA_LINKINFO { KIND "rmnet\0" (pad 2), DATA { MUX_ID 1 (pad 2),
        // FLAGS { 0x0d, mask 0x0d } } }
        want.extend_from_slice(&ne16(40));
        want.extend_from_slice(&ne16(18));
        want.extend_from_slice(&ne16(10));
        want.extend_from_slice(&ne16(1));
        want.extend_from_slice(b"rmnet\0\0\0");
        want.extend_from_slice(&ne16(24));
        want.extend_from_slice(&ne16(2));
        want.extend_from_slice(&ne16(6));
        want.extend_from_slice(&ne16(1));
        want.extend_from_slice(&ne16(1));
        want.extend_from_slice(&[0, 0]);
        want.extend_from_slice(&ne16(12));
        want.extend_from_slice(&ne16(2));
        want.extend_from_slice(&ne32(0x0d));
        want.extend_from_slice(&ne32(0x0d));
        assert_eq!(m, want);
    }

    #[test]
    fn delete_up_and_get_messages() {
        let d = delete_msg(3, "rmnet_data1");
        assert_eq!(
            u32::from_ne_bytes(d[..4].try_into().unwrap()) as usize,
            d.len()
        );
        assert_eq!(u16::from_ne_bytes([d[4], d[5]]), RTM_DELLINK);
        assert_eq!(u16::from_ne_bytes([d[6], d[7]]), 0x05);
        assert_eq!(&d[24..28], &ne32(0)); // no flags
        assert_eq!(&d[36..48], b"rmnet_data1\0");
        let u = up_msg(4, "rmnet_ipa0");
        assert_eq!(u16::from_ne_bytes([u[6], u[7]]), 0x05); // no CREATE
        assert_eq!(&u[24..32], &[ne32(1), ne32(1)].concat());
        let g = get_msg(5, "rmnet_ipa0");
        assert_eq!(u16::from_ne_bytes([g[4], g[5]]), RTM_GETLINK);
        assert_eq!(u16::from_ne_bytes([g[6], g[7]]), 0x01);
    }

    #[test]
    fn mtu_message_and_limit() {
        let m = mtu_msg(6, "rmnet_data0", 1492);
        let want = [
            &ne32(56)[..],
            &ne16(RTM_NEWLINK),
            &ne16(0x05), // REQUEST|ACK
            &ne32(6),
            &[0; 20], // pid, ifinfomsg: nothing but the name and MTU
            &ne16(16),
            &ne16(3), // IFLA_IFNAME
            b"rmnet_data0\0",
            &ne16(8),
            &ne16(4), // IFLA_MTU
            &ne32(1492),
        ]
        .concat();
        assert_eq!(m, want);
        assert_eq!(link_mtu(Some(1500), 1500), 1492);
        assert_eq!(link_mtu(Some(1430), 1500), 1430);
        assert_eq!(link_mtu(None, 1500), 1492);
    }

    #[test]
    fn address_messages() {
        let m = add_addr_msg(8, 12, "192.0.2.10".parse().unwrap(), 29);
        let want = [
            &ne32(48)[..],
            &ne16(20),    // RTM_NEWADDR
            &ne16(0x605), // REQUEST|ACK|EXCL|CREATE
            &ne32(8),
            &ne32(0),
            &[2, 29, 0, 0], // AF_INET, /29, global scope
            &ne32(12),
            &ne16(8),
            &ne16(2), // IFA_LOCAL
            &[192, 0, 2, 10],
            &ne16(8),
            &ne16(1), // IFA_ADDRESS
            &[192, 0, 2, 10],
            &ne16(8),
            &ne16(8), // IFA_FLAGS: NOPREFIXROUTE
            &ne32(0x200),
        ]
        .concat();
        assert_eq!(m, want);

        let a6: std::net::Ipv6Addr = "2001:db8::10".parse().unwrap();
        let m = add_addr_msg(9, 12, a6.into(), 64);
        let want = [
            &ne32(72)[..],
            &ne16(20),
            &ne16(0x605),
            &ne32(9),
            &ne32(0),
            &[10, 64, 0, 0], // AF_INET6, /64
            &ne32(12),
            &ne16(20),
            &ne16(2),
            &a6.octets(),
            &ne16(20),
            &ne16(1),
            &a6.octets(),
            &ne16(8),
            &ne16(8), // IFA_FLAGS: NOPREFIXROUTE|NODAD
            &ne32(0x202),
        ]
        .concat();
        assert_eq!(m, want);

        let m = del_addr_msg(10, 12, "192.0.2.10".parse().unwrap(), 29);
        let want = [
            &ne32(40)[..],
            &ne16(21), // RTM_DELADDR
            &ne16(0x05),
            &ne32(10),
            &ne32(0),
            &[2, 29, 0, 0],
            &ne32(12),
            &ne16(8),
            &ne16(2),
            &[192, 0, 2, 10],
            &ne16(8),
            &ne16(1),
            &[192, 0, 2, 10],
        ]
        .concat();
        assert_eq!(m, want);
    }

    fn reply(ty: u16, seq: u32, body: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&ne32((16 + body.len()) as u32));
        v.extend_from_slice(&ne16(ty));
        v.extend_from_slice(&ne16(0));
        v.extend_from_slice(&ne32(seq));
        v.extend_from_slice(&ne32(0));
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn replies() {
        let ack = reply(NLMSG_ERROR, 5, &[ne32(0), [0; 4]].concat());
        assert_eq!(parse_reply(&ack, 5), Some(Reply::Ack));
        assert_eq!(parse_reply(&ack, 6), None);
        let eexist = reply(NLMSG_ERROR, 6, &(-17i32).to_ne_bytes());
        assert_eq!(parse_reply(&eexist, 6), Some(Reply::Errno(17)));
        let mut ifi = vec![0, 0, 0, 0];
        ifi.extend_from_slice(&42i32.to_ne_bytes());
        ifi.extend_from_slice(&[0; 8]);
        // An unrelated message first, then the link.
        let both = [ack.clone(), reply(RTM_NEWLINK, 7, &ifi)].concat();
        assert_eq!(
            parse_reply(&both, 7),
            Some(Reply::Link {
                index: 42,
                mtu: None
            })
        );
        // Attributes: IFLA_IFNAME "ab" (padded), IFLA_MTU 1500.
        ifi.extend_from_slice(&[ne16(7), ne16(3)].concat());
        ifi.extend_from_slice(b"ab\0\0");
        ifi.extend_from_slice(&[ne16(8), ne16(4)].concat());
        ifi.extend_from_slice(&ne32(1500));
        let link = reply(RTM_NEWLINK, 8, &ifi);
        assert_eq!(
            parse_reply(&link, 8),
            Some(Reply::Link {
                index: 42,
                mtu: Some(1500)
            })
        );
        assert_eq!(parse_reply(&[1, 2, 3], 7), None);
    }

    /// The netlink socket has a receive timeout, and one ends as a
    /// `TimedOut` error; a GETLINK works without privileges.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn netlink_socket_has_a_timeout() {
        use std::os::fd::AsRawFd;
        let mut l = Rtnl::default();
        let (index, mtu) = l.link("lo").unwrap();
        assert!(index > 0 && mtu > 0);
        let fd = l.fd.as_ref().unwrap().as_raw_fd();
        let mut tv = libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        };
        let mut len = std::mem::size_of::<libc::timeval>() as libc::socklen_t;
        // SAFETY: valid fd, and a buffer of the size passed in `len`.
        let r = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                &mut tv as *mut _ as *mut libc::c_void,
                &mut len,
            )
        };
        assert_eq!(r, 0);
        assert_eq!(tv.tv_sec as u64, RECV_TIMEOUT.as_secs());
        // What `recv` gives when the timeout passes.
        let e = sys::recv_error(io::Error::from_raw_os_error(libc::EAGAIN));
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        let e = sys::recv_error(io::Error::from_raw_os_error(libc::ENOBUFS));
        assert_eq!(e.raw_os_error(), Some(libc::ENOBUFS));
    }

    /// [`Rtnl`] against the kernel's own rmnet driver, in a network
    /// namespace with a dummy parent:
    /// `unshare -rn cargo test -p radio-hal-open kernel_rmnet -- --ignored`
    /// (needs the `rmnet` and `dummy` modules and iproute2).
    #[test]
    #[ignore = "needs a network namespace of its own, see above"]
    fn kernel_rmnet() {
        let ip = |args: &str| {
            let o = std::process::Command::new("ip")
                .args(args.split(' '))
                .output()
                .unwrap();
            String::from_utf8_lossy(&o.stdout).into_owned()
        };
        ip("link add ipa_test type dummy");
        ip("link set ipa_test mtu 1500");
        let spec = LinkSpec {
            name: "rmnet_data0".into(),
            parent: "ipa_test".into(),
            mux_id: 1,
            mtu: Some(1500),
            addresses: vec![
                ("192.0.2.10".parse().unwrap(), 29),
                ("2001:db8::10".parse().unwrap(), 64),
            ],
        };
        let mut l = Rtnl::default();
        // Twice: the second replaces the first.
        assert_eq!(l.create(&spec).unwrap(), 1492);
        assert_eq!(l.create(&spec).unwrap(), 1492);
        let link = ip("-d link show rmnet_data0");
        for want in [
            "mtu 1492",
            "UP",
            "mux_id 1 ",
            "INGRESS_DEAGGREGATION",
            "INGRESS_MAP_CKSUMV4",
            "EGRESS_MAP_CKSUMV4",
        ] {
            assert!(link.contains(want), "{want} not in {link}");
        }
        let addr = ip("addr show rmnet_data0");
        assert!(addr.contains("inet 192.0.2.10/29 scope global noprefixroute"));
        assert!(addr.contains("inet6 2001:db8::10/64 scope global nodad noprefixroute"));
        assert!(!ip("route show table all").contains("192.0.2.8/29"));
        for _ in 0..2 {
            l.remove_address("rmnet_data0", spec.addresses[1].0, 64)
                .unwrap();
        }
        assert!(!ip("addr show rmnet_data0").contains("2001:db8"));
        for _ in 0..2 {
            l.delete("rmnet_data0").unwrap();
        }
        assert!(!ip("link").contains("rmnet_data0"));
        assert!(!ip("addr").contains("192.0.2.10"));
    }
}
