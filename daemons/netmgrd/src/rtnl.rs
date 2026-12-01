// SPDX-License-Identifier: Apache-2.0

//! rmnet links over rtnetlink (`RTM_NEWLINK`, kind `rmnet`).
//!
//! Message layout: `struct nlmsghdr` + `struct ifinfomsg` (all zero) +
//! attributes, as in the layer-2 doc, section D. Attribute numbers are from
//! `include/uapi/linux/if_link.h` (`IFLA_*`, `IFLA_INFO_*`,
//! `IFLA_RMNET_MUX_ID` = 1, `IFLA_RMNET_FLAGS` = 2) and, for the 4.14-only
//! UL aggregation attribute (4), from the 4.14 kernel's
//! `drivers/net/ethernet/qualcomm/rmnet/rmnet_config.{c,h}`.

use std::io;

pub const NLMSG_HDRLEN: usize = 16;
pub const NLMSG_NOOP: u16 = 1;
pub const NLMSG_ERROR: u16 = 2;
pub const RTM_NEWLINK: u16 = 16;

pub const NLM_F_REQUEST: u16 = 0x001;
pub const NLM_F_ACK: u16 = 0x004;
pub const NLM_F_EXCL: u16 = 0x200;
pub const NLM_F_CREATE: u16 = 0x400;

const IFINFOMSG_LEN: usize = 16;

const IFLA_IFNAME: u16 = 3;
const IFLA_LINK: u16 = 5;
const IFLA_LINKINFO: u16 = 18;
const IFLA_NUM_TX_QUEUES: u16 = 31;
const IFLA_INFO_KIND: u16 = 1;
const IFLA_INFO_DATA: u16 = 2;
const IFLA_RMNET_MUX_ID: u16 = 1;
const IFLA_RMNET_FLAGS: u16 = 2;
/// 4.14 only (`rmnet_config.c`: `IFLA_RMNET_DFC_QOS` = 3 is next to it).
const IFLA_RMNET_UL_AGG_PARAMS: u16 = 4;

/// `RMNET_FLAGS_*` bits 0-3, the same on 4.14 and mainline.
pub mod flags {
    pub const INGRESS_DEAGGREGATION: u32 = 1 << 0;
    pub const INGRESS_MAP_CKSUMV4: u32 = 1 << 2;
    pub const EGRESS_MAP_CKSUMV4: u32 = 1 << 3;
}

/// 4.14 `struct rmnet_egress_agg_params`: u16 size, u8 count, u8
/// features, u32 time in ns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UlAggParams {
    pub agg_size: u16,
    pub agg_count: u8,
    pub agg_features: u8,
    pub agg_time_ns: u32,
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// Builds one netlink message; attributes are 4-byte aligned, nests patch
/// their length when closed.
pub struct NlMsg {
    buf: Vec<u8>,
}

impl NlMsg {
    pub fn new(msg_type: u16, flags: u16, seq: u32, pid: u32) -> Self {
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(&0u32.to_ne_bytes());
        buf.extend_from_slice(&msg_type.to_ne_bytes());
        buf.extend_from_slice(&flags.to_ne_bytes());
        buf.extend_from_slice(&seq.to_ne_bytes());
        buf.extend_from_slice(&pid.to_ne_bytes());
        NlMsg { buf }
    }

    pub fn raw(&mut self, b: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(b);
        self
    }

    pub fn attr(&mut self, ty: u16, val: &[u8]) -> &mut Self {
        let len = 4 + val.len();
        self.buf.extend_from_slice(&(len as u16).to_ne_bytes());
        self.buf.extend_from_slice(&ty.to_ne_bytes());
        self.buf.extend_from_slice(val);
        self.buf.resize(align4(self.buf.len()), 0);
        self
    }

    pub fn attr_u32(&mut self, ty: u16, v: u32) -> &mut Self {
        self.attr(ty, &v.to_ne_bytes())
    }

    pub fn attr_u16(&mut self, ty: u16, v: u16) -> &mut Self {
        self.attr(ty, &v.to_ne_bytes())
    }

    /// A NUL-terminated string.
    pub fn attr_str(&mut self, ty: u16, s: &str) -> &mut Self {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        self.attr(ty, &v)
    }

    /// Opens a nested attribute; pass the result to [`NlMsg::end_nest`].
    pub fn begin_nest(&mut self, ty: u16) -> usize {
        let start = self.buf.len();
        self.buf.extend_from_slice(&0u16.to_ne_bytes());
        self.buf.extend_from_slice(&ty.to_ne_bytes());
        start
    }

    pub fn end_nest(&mut self, start: usize) -> &mut Self {
        let len = (self.buf.len() - start) as u16;
        self.buf[start..start + 2].copy_from_slice(&len.to_ne_bytes());
        self
    }

    pub fn finish(mut self) -> Vec<u8> {
        let len = self.buf.len() as u32;
        self.buf[..4].copy_from_slice(&len.to_ne_bytes());
        self.buf
    }
}

/// The common head of every rmnet `RTM_NEWLINK`: ifinfomsg, `IFLA_LINK`,
/// `IFLA_IFNAME`, and `IFLA_LINKINFO` { kind "rmnet", data { mux ID, extra } }.
fn rmnet_newlink(
    flags: u16,
    seq: u32,
    txq: Option<u32>,
    name: &str,
    parent: u32,
    mux_id: u8,
    extra: impl FnOnce(&mut NlMsg),
) -> Vec<u8> {
    let mut m = NlMsg::new(RTM_NEWLINK, flags, seq, 0);
    m.raw(&[0u8; IFINFOMSG_LEN]);
    if let Some(q) = txq {
        m.attr_u32(IFLA_NUM_TX_QUEUES, q);
    }
    m.attr_u32(IFLA_LINK, parent).attr_str(IFLA_IFNAME, name);
    let li = m.begin_nest(IFLA_LINKINFO);
    m.attr_str(IFLA_INFO_KIND, "rmnet");
    let data = m.begin_nest(IFLA_INFO_DATA);
    m.attr_u16(IFLA_RMNET_MUX_ID, mux_id.into());
    extra(&mut m);
    m.end_nest(data);
    m.end_nest(li);
    m.finish()
}

/// Doc D.1: create a link (`NLM_F_CREATE | NLM_F_EXCL`).
pub fn create_link_msg(seq: u32, name: &str, parent: u32, mux_id: u8, txq: u32) -> Vec<u8> {
    rmnet_newlink(
        NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL,
        seq,
        Some(txq),
        name,
        parent,
        mux_id,
        |_| {},
    )
}

/// Doc D.2: set `IFLA_RMNET_FLAGS` {flags, mask} on an existing link.
pub fn set_flags_msg(seq: u32, name: &str, parent: u32, mux_id: u8, f: u32, mask: u32) -> Vec<u8> {
    rmnet_newlink(
        NLM_F_REQUEST | NLM_F_ACK,
        seq,
        None,
        name,
        parent,
        mux_id,
        |m| {
            let mut v = f.to_ne_bytes().to_vec();
            v.extend_from_slice(&mask.to_ne_bytes());
            m.attr(IFLA_RMNET_FLAGS, &v);
        },
    )
}

/// Doc D.3 (4.14 only): `IFLA_RMNET_UL_AGG_PARAMS` on an existing link.
pub fn ul_agg_msg(seq: u32, name: &str, parent: u32, mux_id: u8, p: UlAggParams) -> Vec<u8> {
    rmnet_newlink(
        NLM_F_REQUEST | NLM_F_ACK,
        seq,
        None,
        name,
        parent,
        mux_id,
        |m| {
            let mut v = p.agg_size.to_ne_bytes().to_vec();
            v.push(p.agg_count);
            v.push(p.agg_features);
            v.extend_from_slice(&p.agg_time_ns.to_ne_bytes());
            m.attr(IFLA_RMNET_UL_AGG_PARAMS, &v);
        },
    )
}

/// Finds the ack for `seq` in a received buffer: `Some(Ok)` for error 0,
/// `Some(Err)` for a negative errno, `None` if the buffer holds no ack for
/// `seq`.
pub fn parse_ack(buf: &[u8], seq: u32) -> Option<io::Result<()>> {
    let mut off = 0;
    while off + NLMSG_HDRLEN <= buf.len() {
        let len = u32::from_ne_bytes(buf[off..off + 4].try_into().ok()?) as usize;
        let ty = u16::from_ne_bytes(buf[off + 4..off + 6].try_into().ok()?);
        let s = u32::from_ne_bytes(buf[off + 8..off + 12].try_into().ok()?);
        if len < NLMSG_HDRLEN || off + len > buf.len() {
            return None;
        }
        if ty == NLMSG_ERROR && s == seq && len >= NLMSG_HDRLEN + 4 {
            let err = i32::from_ne_bytes(buf[off + 16..off + 20].try_into().ok()?);
            return Some(if err == 0 {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(-err))
            });
        }
        off += align4(len);
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Created {
    New,
    /// `EEXIST`: left over from an earlier instance (doc, Lifecycle).
    Existed,
}

/// What the daemon does with links, as a trait so tests can record it.
pub trait LinkOps {
    fn ifindex(&mut self, name: &str) -> io::Result<u32>;
    fn create(&mut self, name: &str, parent: u32, mux_id: u8, txq: u32) -> io::Result<Created>;
    fn set_flags(
        &mut self,
        name: &str,
        parent: u32,
        mux_id: u8,
        f: u32,
        mask: u32,
    ) -> io::Result<()>;
    fn set_ul_agg(&mut self, name: &str, parent: u32, mux_id: u8, p: UlAggParams)
        -> io::Result<()>;
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use sys::Rtnl;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod sys {
    use super::*;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    /// A `NETLINK_ROUTE` socket for requests (no multicast groups).
    pub struct Rtnl {
        fd: OwnedFd,
        seq: u32,
    }

    impl Rtnl {
        pub fn open() -> io::Result<Self> {
            // SAFETY: plain socket(2); the fd is owned below.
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
            // SAFETY: fresh descriptor, owned from here on.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            // SAFETY: sockaddr_nl is plain data; zero is a valid value.
            let mut sa: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
            sa.nl_family = libc::AF_NETLINK as libc::sa_family_t;
            // SAFETY: sa is a valid sockaddr_nl of the given length.
            let r = unsafe {
                libc::bind(
                    fd.as_raw_fd(),
                    &sa as *const libc::sockaddr_nl as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
                )
            };
            if r < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Rtnl { fd, seq: 0 })
        }

        fn next_seq(&mut self) -> u32 {
            self.seq = self.seq.wrapping_add(1);
            self.seq
        }

        /// Sends `msg` and waits for its ack.
        fn request(&mut self, seq: u32, msg: &[u8]) -> io::Result<()> {
            // SAFETY: sockaddr_nl is plain data; zero = the kernel.
            let mut sa: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
            sa.nl_family = libc::AF_NETLINK as libc::sa_family_t;
            // SAFETY: msg and sa are valid for the given lengths.
            let r = unsafe {
                libc::sendto(
                    self.fd.as_raw_fd(),
                    msg.as_ptr() as *const libc::c_void,
                    msg.len(),
                    0,
                    &sa as *const libc::sockaddr_nl as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
                )
            };
            if r < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut buf = vec![0u8; 8192];
            loop {
                let mut pfd = libc::pollfd {
                    fd: self.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one valid pollfd.
                let n = unsafe { libc::poll(&mut pfd, 1, 5000) };
                if n < 0 {
                    let e = io::Error::last_os_error();
                    if e.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(e);
                }
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "no rtnetlink ack"));
                }
                // SAFETY: buf is writable for its length.
                let n = unsafe {
                    libc::recv(
                        self.fd.as_raw_fd(),
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                        0,
                    )
                };
                if n < 0 {
                    return Err(io::Error::last_os_error());
                }
                if let Some(r) = parse_ack(&buf[..n as usize], seq) {
                    return r;
                }
            }
        }
    }

    impl LinkOps for Rtnl {
        fn ifindex(&mut self, name: &str) -> io::Result<u32> {
            let c = CString::new(name).map_err(|_| io::ErrorKind::InvalidInput)?;
            // SAFETY: c is NUL-terminated.
            match unsafe { libc::if_nametoindex(c.as_ptr()) } {
                0 => Err(io::Error::last_os_error()),
                i => Ok(i),
            }
        }

        fn create(&mut self, name: &str, parent: u32, mux_id: u8, txq: u32) -> io::Result<Created> {
            let seq = self.next_seq();
            match self.request(seq, &create_link_msg(seq, name, parent, mux_id, txq)) {
                Ok(()) => Ok(Created::New),
                Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(Created::Existed),
                Err(e) => Err(e),
            }
        }

        fn set_flags(
            &mut self,
            name: &str,
            parent: u32,
            mux_id: u8,
            f: u32,
            mask: u32,
        ) -> io::Result<()> {
            let seq = self.next_seq();
            self.request(seq, &set_flags_msg(seq, name, parent, mux_id, f, mask))
        }

        fn set_ul_agg(
            &mut self,
            name: &str,
            parent: u32,
            mux_id: u8,
            p: UlAggParams,
        ) -> io::Result<()> {
            let seq = self.next_seq();
            self.request(seq, &ul_agg_msg(seq, name, parent, mux_id, p))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn le16(v: u16) -> [u8; 2] {
        v.to_ne_bytes()
    }
    fn le32(v: u32) -> [u8; 4] {
        v.to_ne_bytes()
    }

    /// The expected message, built field by field.
    fn expect(flags: u16, seq: u32, attrs: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&le32((16 + 16 + attrs.len()) as u32));
        v.extend_from_slice(&le16(RTM_NEWLINK));
        v.extend_from_slice(&le16(flags));
        v.extend_from_slice(&le32(seq));
        v.extend_from_slice(&le32(0));
        v.extend_from_slice(&[0; 16]);
        v.extend_from_slice(attrs);
        v
    }

    /// IFLA_LINK, IFLA_IFNAME "rmnet_data0" (12 bytes with NUL), then the
    /// LINKINFO nest whose data nest holds `data`.
    fn link_attrs(parent: u32, data: &[u8]) -> Vec<u8> {
        let mut a = Vec::new();
        a.extend_from_slice(&le16(8));
        a.extend_from_slice(&le16(5));
        a.extend_from_slice(&le32(parent));
        a.extend_from_slice(&le16(16));
        a.extend_from_slice(&le16(3));
        a.extend_from_slice(b"rmnet_data0\0");
        let data_len = 4 + data.len();
        let li_len = 4 + 12 + data_len; // kind "rmnet\0" = 4 + 6 -> 12 aligned
        a.extend_from_slice(&le16(li_len as u16));
        a.extend_from_slice(&le16(18));
        a.extend_from_slice(&le16(10));
        a.extend_from_slice(&le16(1));
        a.extend_from_slice(b"rmnet\0\0\0");
        a.extend_from_slice(&le16(data_len as u16));
        a.extend_from_slice(&le16(2));
        a.extend_from_slice(data);
        a
    }

    fn mux_attr(mux: u16) -> Vec<u8> {
        // IFLA_RMNET_MUX_ID u16, padded to 8.
        let mut a = le16(6).to_vec();
        a.extend_from_slice(&le16(1));
        a.extend_from_slice(&le16(mux));
        a.extend_from_slice(&[0, 0]);
        a
    }

    #[test]
    fn create_message() {
        // Doc D.1: IFLA_NUM_TX_QUEUES 31, IFLA_LINK, IFLA_IFNAME, LINKINFO.
        let mut attrs = Vec::new();
        attrs.extend_from_slice(&le16(8));
        attrs.extend_from_slice(&le16(31));
        attrs.extend_from_slice(&le32(31));
        attrs.extend(link_attrs(7, &mux_attr(1)));
        let want = expect(0x605, 1, &attrs);
        assert_eq!(create_link_msg(1, "rmnet_data0", 7, 1, 31), want);
    }

    #[test]
    fn flags_message() {
        // Doc D.2: flags 0x0D, mask 0x0D, no CREATE.
        assert_eq!(
            flags::INGRESS_DEAGGREGATION | flags::INGRESS_MAP_CKSUMV4 | flags::EGRESS_MAP_CKSUMV4,
            0x0d
        );
        let mut data = mux_attr(1);
        data.extend_from_slice(&le16(12));
        data.extend_from_slice(&le16(2));
        data.extend_from_slice(&le32(0x0d));
        data.extend_from_slice(&le32(0x0d));
        let want = expect(0x005, 9, &link_attrs(7, &data));
        assert_eq!(set_flags_msg(9, "rmnet_data0", 7, 1, 0x0d, 0x0d), want);
    }

    #[test]
    fn ul_agg_message() {
        // Doc D.3: {size 0, count 0, features 0, time 3000000 ns}, attribute 4.
        let mut data = mux_attr(1);
        data.extend_from_slice(&le16(12));
        data.extend_from_slice(&le16(4));
        data.extend_from_slice(&le16(0));
        data.extend_from_slice(&[0, 0]);
        data.extend_from_slice(&le32(3_000_000));
        let want = expect(0x005, 2, &link_attrs(7, &data));
        let p = UlAggParams {
            agg_size: 0,
            agg_count: 0,
            agg_features: 0,
            agg_time_ns: 3_000_000,
        };
        assert_eq!(ul_agg_msg(2, "rmnet_data0", 7, 1, p), want);
    }

    fn ack(seq: u32, err: i32) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&le32(36));
        v.extend_from_slice(&le16(NLMSG_ERROR));
        v.extend_from_slice(&le16(0));
        v.extend_from_slice(&le32(seq));
        v.extend_from_slice(&le32(0));
        v.extend_from_slice(&err.to_ne_bytes());
        v.extend_from_slice(&[0; 16]); // the echoed request header
        v
    }

    #[test]
    fn acks() {
        let mut two = ack(4, 0);
        two.extend(ack(5, -libc::EEXIST));
        assert!(parse_ack(&two, 4).unwrap().is_ok());
        assert_eq!(
            parse_ack(&two, 5).unwrap().unwrap_err().raw_os_error(),
            Some(libc::EEXIST)
        );
        assert!(parse_ack(&two, 6).is_none());
        assert!(parse_ack(&two[..20], 4).is_none());
        assert!(parse_ack(&[], 1).is_none());
    }
}
