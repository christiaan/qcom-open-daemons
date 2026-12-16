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
//! Needs `CAP_NET_ADMIN` and, under SELinux, `netlink_route_socket`
//! `create bind read write nlmsg_read nlmsg_write`.

use std::io;

/// Creates and deletes rmnet links. The netlink implementation is
/// [`Rtnl`]; tests use a recorder.
pub trait Links: Send {
    /// Creates `name` on `parent` with `mux_id` and brings it (and the
    /// parent) up. A link of that name left by an earlier run is replaced.
    fn create(&mut self, name: &str, parent: &str, mux_id: u8) -> io::Result<()>;
    /// Deletes `name`; a link that isn't there is not an error.
    fn delete(&mut self, name: &str) -> io::Result<()>;
}

pub const RTM_NEWLINK: u16 = 16;
pub const RTM_DELLINK: u16 = 17;
pub const RTM_GETLINK: u16 = 18;
const NLMSG_ERROR: u16 = 2;
const NLM_F_REQUEST: u16 = 0x01;
const NLM_F_ACK: u16 = 0x04;
const NLM_F_EXCL: u16 = 0x200;
const NLM_F_CREATE: u16 = 0x400;
const IFLA_IFNAME: u16 = 3;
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
const NLMSG_HDRLEN: usize = 16;
const IFINFOMSG_LEN: usize = 16;

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// A netlink message under construction: header, `ifinfomsg`, attributes.
struct Msg(Vec<u8>);

impl Msg {
    /// Header and `ifinfomsg` (AF_UNSPEC, `index`, `flags`/`change`).
    fn new(ty: u16, flags: u16, seq: u32, index: i32, ifi_flags: u32) -> Self {
        let mut b = Vec::with_capacity(128);
        b.extend_from_slice(&0u32.to_ne_bytes()); // length, set by finish
        b.extend_from_slice(&ty.to_ne_bytes());
        b.extend_from_slice(&(flags | NLM_F_REQUEST).to_ne_bytes());
        b.extend_from_slice(&seq.to_ne_bytes());
        b.extend_from_slice(&0u32.to_ne_bytes()); // pid: the kernel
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

/// `RTM_DELLINK` for `name`.
pub fn delete_msg(seq: u32, name: &str) -> Vec<u8> {
    let mut m = Msg::new(RTM_DELLINK, NLM_F_ACK, seq, 0, 0);
    m.attr_str(IFLA_IFNAME, name);
    m.finish()
}

/// `RTM_GETLINK` for `name` (the answer carries its ifindex).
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
    /// `RTM_NEWLINK` (a `RTM_GETLINK` answer) with this ifindex.
    Link(u32),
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
                return Some(Reply::Link(u32_at(body + 4)));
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

    /// [`Links`] over a `NETLINK_ROUTE` socket, opened at first use.
    #[derive(Default)]
    pub struct Rtnl {
        fd: Option<OwnedFd>,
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
            let tv = libc::timeval {
                tv_sec: 2,
                tv_usec: 0,
            };
            // SAFETY: valid fd and option value of the right size.
            unsafe {
                libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_RCVTIMEO,
                    &tv as *const _ as *const libc::c_void,
                    std::mem::size_of::<libc::timeval>() as libc::socklen_t,
                )
            };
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
            loop {
                // SAFETY: valid buffer of buf.len() bytes.
                let n =
                    unsafe { libc::recv(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
                if n < 0 {
                    return Err(io::Error::last_os_error());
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

        fn ifindex(&mut self, name: &str) -> io::Result<u32> {
            match self.request(|s| get_msg(s, name))? {
                Reply::Link(i) => Ok(i),
                Reply::Errno(e) => Err(io::Error::from_raw_os_error(e)),
                Reply::Ack => Err(io::Error::other("RTM_GETLINK: no link in the answer")),
            }
        }
    }

    impl Links for Rtnl {
        fn create(&mut self, name: &str, parent: &str, mux_id: u8) -> io::Result<()> {
            let p = self.ifindex(parent)?;
            self.ack(|s| up_msg(s, parent))?;
            match self.ack(|s| create_msg(s, name, p, mux_id)) {
                Err(e) if e.raw_os_error() == Some(libc::EEXIST) => {
                    // Left by an earlier run, maybe with another mux id.
                    self.delete(name)?;
                    self.ack(|s| create_msg(s, name, p, mux_id))?;
                }
                r => r?,
            }
            self.ack(|s| up_msg(s, name))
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
        assert_eq!(parse_reply(&both, 7), Some(Reply::Link(42)));
        assert_eq!(parse_reply(&[1, 2, 3], 7), None);
    }
}
