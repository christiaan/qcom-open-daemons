// SPDX-License-Identifier: Apache-2.0

//! The netmgr event stream: a plain netlink multicast on the
//! `NETLINK_GENERIC` protocol number (not a registered genetlink family),
//! group mask `0x40000000` (layer-2 doc, "Interfaces it provides", 1).
//!
//! Each event is an `nlmsghdr` with type `NLMSG_NOOP`, flags 0, a sequence
//! number counting up from 1 and the sender's pid, followed by netlink
//! attributes. Only attribute `0x1000` (u32 event ID) is known; the doc
//! saw event 10, once per link at start-up, with nothing else.
//!
//! TODO(doc open question 1): the numeric IDs of the named events
//! (`NETMGR_KIF_OPENED_EV`, `NETMGR_WDS_CONNECTED_EV`, ...) and the meaning
//! of attributes `0x1001`-`0x100a` are unknown, so no call-time events are
//! sent. Clients such as `libdsi_netctrl` won't learn about calls from
//! this daemon until they are documented.

use crate::rtnl::{NlMsg, NLMSG_NOOP};
use std::io;

/// Attribute: u32 event ID.
pub const ATTR_EVENT_ID: u16 = 0x1000;

/// One event message carrying only the event ID.
pub fn encode_event(seq: u32, pid: u32, event_id: u32) -> Vec<u8> {
    let mut m = NlMsg::new(NLMSG_NOOP, 0, seq, pid);
    m.attr_u32(ATTR_EVENT_ID, event_id);
    m.finish()
}

pub trait EventSink {
    fn send(&mut self, event_id: u32) -> io::Result<()>;
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use sys::GenlMulticast;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod sys {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    /// The sending side of the event stream.
    pub struct GenlMulticast {
        fd: OwnedFd,
        group: u32,
        seq: u32,
        pid: u32,
    }

    fn sockaddr(groups: u32) -> libc::sockaddr_nl {
        // SAFETY: sockaddr_nl is plain data; zero is a valid value.
        let mut sa: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        sa.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        sa.nl_groups = groups;
        sa
    }

    impl GenlMulticast {
        /// Opens the socket and binds it to `group` (as observed).
        pub fn open(group: u32) -> io::Result<Self> {
            // SAFETY: plain socket(2); the fd is owned below.
            let fd = unsafe {
                libc::socket(
                    libc::AF_NETLINK,
                    libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                    libc::NETLINK_GENERIC,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: fresh descriptor, owned from here on.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let sa = sockaddr(group);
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
            Ok(GenlMulticast {
                fd,
                group,
                seq: 0,
                pid: std::process::id(),
            })
        }
    }

    impl EventSink for GenlMulticast {
        fn send(&mut self, event_id: u32) -> io::Result<()> {
            self.seq = self.seq.wrapping_add(1);
            let msg = encode_event(self.seq, self.pid, event_id);
            let sa = sockaddr(self.group);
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
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_10_bytes() {
        // nlmsghdr {len 24, type NLMSG_NOOP, flags 0, seq 1, pid}, then
        // nlattr {len 8, type 0x1000, u32 10}.
        let m = encode_event(1, 1234, 10);
        let mut want = Vec::new();
        want.extend_from_slice(&24u32.to_ne_bytes());
        want.extend_from_slice(&1u16.to_ne_bytes());
        want.extend_from_slice(&0u16.to_ne_bytes());
        want.extend_from_slice(&1u32.to_ne_bytes());
        want.extend_from_slice(&1234u32.to_ne_bytes());
        want.extend_from_slice(&8u16.to_ne_bytes());
        want.extend_from_slice(&0x1000u16.to_ne_bytes());
        want.extend_from_slice(&10u32.to_ne_bytes());
        assert_eq!(m, want);
    }
}
