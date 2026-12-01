// SPDX-License-Identifier: Apache-2.0

//! QRTR (`AF_QIPCRTR`) sockets and name-service messages.
//!
//! QRTR is the IPC router Qualcomm SoCs use between the application
//! processor and the remote processors (modem, DSPs). Linux exposes it as
//! the `AF_QIPCRTR` socket family: datagram sockets addressed by
//! `(node, port)`. A name service bound to [`PORT_CTRL`] keeps the list of
//! published services; clients find a service by sending it a
//! [`CtrlPacket::NewLookup`] and servers announce themselves with
//! [`CtrlPacket::NewServer`].
//!
//! The packet layouts and constants come from the Linux UAPI header
//! `include/uapi/linux/qrtr.h`; the name-service behaviour (lookup replies
//! end with an all-zero record, instance filtering, which control packets
//! reach whom) from `net/qrtr/ns.c` and `net/qrtr/af_qrtr.c`, and from
//! Linaro's userspace `qrtr` (`lib/qrtr.c`, `src/lookup.c`). No code was
//! copied from either.
//!
//! The packet types ([`ctrl`]) build on every host, so they can be tested
//! anywhere. The socket ([`Socket`]) exists only on Linux and Android.

pub mod ctrl;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod socket;

pub use ctrl::{service_instance, CtrlPacket, DecodeError, PacketType, ServerRecord, CTRL_PKT_LEN};
#[cfg(any(target_os = "linux", target_os = "android"))]
pub use socket::{lookup, wait_for_service, Socket};

use std::fmt;

/// Address family number of QRTR sockets (`AF_QIPCRTR`).
pub const AF_QIPCRTR: i32 = 42;

/// Node id that addresses every node (`QRTR_NODE_BCAST`).
pub const NODE_BCAST: u32 = 0xffff_ffff;

/// Port of the name service and of control packets (`QRTR_PORT_CTRL`).
pub const PORT_CTRL: u32 = 0xffff_fffe;

/// Lowest ephemeral port. Binding a lower port needs `CAP_NET_ADMIN`
/// (`QRTR_MIN_EPH_SOCKET` in `net/qrtr/af_qrtr.c`).
pub const MIN_EPHEMERAL_PORT: u32 = 0x4000;

/// A QRTR endpoint: the `sq_node` and `sq_port` of a `sockaddr_qrtr`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Addr {
    pub node: u32,
    pub port: u32,
}

impl Addr {
    pub const fn new(node: u32, port: u32) -> Self {
        Addr { node, port }
    }

    /// True for the control port, where name-service and other control
    /// packets come from.
    pub const fn is_ctrl(&self) -> bool {
        self.port == PORT_CTRL
    }
}

impl fmt::Display for Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.node, self.port)
    }
}

/// A received datagram, sorted by where it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packet<'a> {
    /// Payload from a normal port (for QMI services, a QMI message).
    Data(&'a [u8]),
    /// A control packet (sent from [`PORT_CTRL`]).
    Control(CtrlPacket),
}

/// Sorts a received datagram: anything sent from [`PORT_CTRL`] is a control
/// packet, the rest is data. This is the rule both the kernel's QMI helpers
/// and Linaro's `qrtr_decode()` apply.
pub fn classify(from: Addr, buf: &[u8]) -> Result<Packet<'_>, DecodeError> {
    if from.is_ctrl() {
        CtrlPacket::decode(buf).map(Packet::Control)
    } else {
        Ok(Packet::Data(buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_by_source_port() {
        let pkt = CtrlPacket::Bye { node: 3 }.encode();
        assert_eq!(
            classify(Addr::new(1, PORT_CTRL), &pkt),
            Ok(Packet::Control(CtrlPacket::Bye { node: 3 }))
        );
        // The same bytes from a normal port are just data.
        assert_eq!(
            classify(Addr::new(1, 0x4001), &pkt),
            Ok(Packet::Data(&pkt[..]))
        );
        // A short packet from the control port is an error.
        assert!(classify(Addr::new(1, PORT_CTRL), &pkt[..8]).is_err());
    }

    #[test]
    fn addr_display() {
        assert_eq!(Addr::new(0, 0x4000).to_string(), "0:16384");
    }
}
