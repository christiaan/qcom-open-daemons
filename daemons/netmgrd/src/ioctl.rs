// SPDX-License-Identifier: Apache-2.0

//! Netdev ioctls: interface flags, and the downstream `rmnet_ipa` private
//! ioctls of msm-4.14.
//!
//! Numbers and the `struct rmnet_ioctl_extended_s` layout come from the
//! 4.14 kernel's public UAPI header `include/uapi/linux/msm_rmnet.h`. They
//! go through a `struct ifreq` whose `ifr_data` points at the payload, on an
//! `AF_INET` datagram socket (layer-2 doc, section B).

use std::io;

/// Non-extended `rmnet_ipa` ioctls (`msm_rmnet.h`).
pub const RMNET_IOCTL_SET_LLP_IP: u32 = 0x89f2;
pub const RMNET_IOCTL_OPEN: u32 = 0x89f8;
pub const RMNET_IOCTL_EXTENDED: u32 = 0x89fd;

/// `RMNET_IOCTL_EXTENDED` sub-commands (`msm_rmnet.h`).
pub mod ext {
    pub const GET_SUPPORTED_FEATURES: u32 = 0x00;
    pub const SET_MRU: u32 = 0x01;
    pub const GET_EPID: u32 = 0x03;
    pub const ADD_MUX_CHANNEL: u32 = 0x05;
    pub const SET_EGRESS_DATA_FORMAT: u32 = 0x06;
    pub const GET_EP_PAIR: u32 = 0x10;

    pub fn name(c: u32) -> &'static str {
        match c {
            GET_SUPPORTED_FEATURES => "GET_SUPPORTED_FEATURES",
            SET_MRU => "SET_MRU",
            GET_EPID => "GET_EPID",
            ADD_MUX_CHANNEL => "ADD_MUX_CHANNEL",
            SET_EGRESS_DATA_FORMAT => "SET_EGRESS_DATA_FORMAT",
            GET_EP_PAIR => "GET_EP_PAIR",
            _ => "?",
        }
    }
}

/// `RMNET_IOCTL_EGRESS_FORMAT_*` bits (`msm_rmnet.h`).
pub mod egress {
    pub const MAP: u32 = 1 << 1;
    pub const MUXING: u32 = 1 << 3;
    pub const CHECKSUM: u32 = 1 << 4;
}

/// `IFNAMSIZ`.
pub const IFNAMSIZ: usize = 16;

/// `struct rmnet_ioctl_extended_s`: a u32 sub-command and a 20-byte union
/// (its largest member is `rmnet_mux_val`: u32 `mux_id` + 16-byte name).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RmnetIoctlExtended {
    pub extended_ioctl: u32,
    pub u: [u8; 20],
}

impl RmnetIoctlExtended {
    pub fn new(cmd: u32) -> Self {
        RmnetIoctlExtended {
            extended_ioctl: cmd,
            u: [0; 20],
        }
    }

    /// A command with the generic `u.data` u32.
    pub fn with_data(cmd: u32, data: u32) -> Self {
        let mut s = Self::new(cmd);
        s.u[..4].copy_from_slice(&data.to_ne_bytes());
        s
    }

    /// `ADD_MUX_CHANNEL`: `u.rmnet_mux_val = {mux_id, vchannel_name}`. The
    /// name is cut to 15 bytes so it stays NUL-terminated.
    pub fn add_mux_channel(mux_id: u32, name: &str) -> Self {
        let mut s = Self::new(ext::ADD_MUX_CHANNEL);
        s.u[..4].copy_from_slice(&mux_id.to_ne_bytes());
        let n = name.len().min(IFNAMSIZ - 1);
        s.u[4..4 + n].copy_from_slice(&name.as_bytes()[..n]);
        s
    }

    /// `u.data`.
    pub fn data(&self) -> u32 {
        u32::from_ne_bytes(self.u[..4].try_into().expect("4 bytes"))
    }

    /// `u.ipa_ep_pair = {consumer_pipe_num, producer_pipe_num}`, the
    /// `GET_EP_PAIR` result.
    pub fn ep_pair(&self) -> (u32, u32) {
        (
            self.data(),
            u32::from_ne_bytes(self.u[4..8].try_into().expect("4 bytes")),
        )
    }

    /// The bytes as the kernel sees them.
    #[cfg(test)]
    pub fn as_bytes(&self) -> [u8; 24] {
        let mut b = [0; 24];
        b[..4].copy_from_slice(&self.extended_ioctl.to_ne_bytes());
        b[4..].copy_from_slice(&self.u);
        b
    }
}

/// The ioctls the backends issue, as a trait so tests can record them.
pub trait NetIoctl {
    /// `RMNET_IOCTL_EXTENDED` on `ifname`; the kernel may write results
    /// back into `req`.
    fn rmnet_extended(&mut self, ifname: &str, req: &mut RmnetIoctlExtended) -> io::Result<()>;
    /// A non-extended `rmnet_ipa` ioctl (`SET_LLP_IP`, `OPEN`).
    fn rmnet_plain(&mut self, ifname: &str, cmd: u32) -> io::Result<()>;
    /// Sets or clears `IFF_UP` (`SIOCGIFFLAGS` + `SIOCSIFFLAGS`).
    fn set_up(&mut self, ifname: &str, up: bool) -> io::Result<()>;
    /// Whether the netdev exists.
    fn exists(&mut self, ifname: &str) -> bool;
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use sys::InetIoctl;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod sys {
    use super::*;
    use std::ffi::{c_void, CString};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    /// `struct rmnet_ioctl_data_s`, the (unused) payload for the
    /// non-extended ioctls; passed zeroed so `ifr_data` is always valid.
    #[repr(C)]
    struct RmnetIoctlData {
        u: u32,
    }

    /// `struct ifreq`: name, then a union; 24 bytes covers its largest
    /// member (`struct ifmap`) on 64-bit.
    #[repr(C)]
    union IfrU {
        data: *mut c_void,
        flags: libc::c_short,
        raw: [u8; 24],
    }

    #[repr(C)]
    struct IfReq {
        name: [u8; IFNAMSIZ],
        u: IfrU,
    }

    impl IfReq {
        fn new(ifname: &str) -> io::Result<Self> {
            if ifname.is_empty() || ifname.len() >= IFNAMSIZ || ifname.contains('\0') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("bad interface name {ifname:?}"),
                ));
            }
            let mut name = [0u8; IFNAMSIZ];
            name[..ifname.len()].copy_from_slice(ifname.as_bytes());
            Ok(IfReq {
                name,
                u: IfrU { raw: [0; 24] },
            })
        }
    }

    /// The ioctls on an `AF_INET` datagram socket.
    pub struct InetIoctl {
        fd: OwnedFd,
    }

    impl InetIoctl {
        pub fn open() -> io::Result<Self> {
            // SAFETY: plain socket(2); the fd is owned below.
            let fd =
                unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: fd is a fresh, valid descriptor nobody else owns.
            Ok(InetIoctl {
                fd: unsafe { OwnedFd::from_raw_fd(fd) },
            })
        }

        fn ioctl(&self, req: u32, ifr: &mut IfReq) -> io::Result<()> {
            // SAFETY: ifr is a valid struct ifreq; any pointer in it points
            // at a live buffer owned by the caller for the whole call.
            let r = unsafe { libc::ioctl(self.fd.as_raw_fd(), req as _, ifr as *mut IfReq) };
            if r < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
    }

    impl NetIoctl for InetIoctl {
        fn rmnet_extended(&mut self, ifname: &str, req: &mut RmnetIoctlExtended) -> io::Result<()> {
            let mut ifr = IfReq::new(ifname)?;
            ifr.u.data = req as *mut RmnetIoctlExtended as *mut c_void;
            self.ioctl(RMNET_IOCTL_EXTENDED, &mut ifr)
        }

        fn rmnet_plain(&mut self, ifname: &str, cmd: u32) -> io::Result<()> {
            let mut ifr = IfReq::new(ifname)?;
            let mut data = RmnetIoctlData { u: 0 };
            ifr.u.data = &mut data as *mut RmnetIoctlData as *mut c_void;
            self.ioctl(cmd, &mut ifr)
        }

        fn set_up(&mut self, ifname: &str, up: bool) -> io::Result<()> {
            let mut ifr = IfReq::new(ifname)?;
            self.ioctl(libc::SIOCGIFFLAGS as u32, &mut ifr)?;
            // SAFETY: SIOCGIFFLAGS filled in ifr_flags.
            let mut flags = unsafe { ifr.u.flags };
            let up_bit = libc::IFF_UP as libc::c_short;
            if up {
                flags |= up_bit;
            } else {
                flags &= !up_bit;
            }
            ifr.u.flags = flags;
            self.ioctl(libc::SIOCSIFFLAGS as u32, &mut ifr)
        }

        fn exists(&mut self, ifname: &str) -> bool {
            let Ok(c) = CString::new(ifname) else {
                return false;
            };
            // SAFETY: c is NUL-terminated.
            unsafe { libc::if_nametoindex(c.as_ptr()) != 0 }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_struct_layout() {
        // msm_rmnet.h: u32 + union of at most {u32, char[16]} = 24 bytes.
        assert_eq!(std::mem::size_of::<RmnetIoctlExtended>(), 24);
        assert_eq!(std::mem::align_of::<RmnetIoctlExtended>(), 4);
    }

    #[test]
    fn payload_encodings() {
        // Doc B.2: SET_MRU with data 8192.
        let b = RmnetIoctlExtended::with_data(ext::SET_MRU, 8192).as_bytes();
        let mut want = [0u8; 24];
        want[..4].copy_from_slice(&1u32.to_ne_bytes());
        want[4..8].copy_from_slice(&8192u32.to_ne_bytes());
        assert_eq!(b, want);

        // Doc B.3: SET_EGRESS_DATA_FORMAT 0x1A = MAP | MUXING | CHECKSUM.
        assert_eq!(egress::MAP | egress::MUXING | egress::CHECKSUM, 0x1a);
        let e = RmnetIoctlExtended::with_data(ext::SET_EGRESS_DATA_FORMAT, 0x1a);
        assert_eq!((e.extended_ioctl, e.data()), (6, 0x1a));

        // Doc B.4: ADD_MUX_CHANNEL, mux 3, "rmnet_data2".
        let b = RmnetIoctlExtended::add_mux_channel(3, "rmnet_data2").as_bytes();
        let mut want = [0u8; 24];
        want[..4].copy_from_slice(&5u32.to_ne_bytes());
        want[4..8].copy_from_slice(&3u32.to_ne_bytes());
        want[8..19].copy_from_slice(b"rmnet_data2");
        assert_eq!(b, want);

        // Over-long names keep their terminating NUL.
        let b = RmnetIoctlExtended::add_mux_channel(1, "a_very_long_ifname_x").as_bytes();
        assert_eq!(&b[8..23], b"a_very_long_ifn");
        assert_eq!(b[23], 0);
    }

    #[test]
    fn ep_pair_result() {
        let mut r = RmnetIoctlExtended::new(ext::GET_EP_PAIR);
        r.u[..4].copy_from_slice(&1u32.to_ne_bytes());
        r.u[4..8].copy_from_slice(&9u32.to_ne_bytes());
        assert_eq!(r.ep_pair(), (1, 9));
    }
}
