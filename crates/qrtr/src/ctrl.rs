// SPDX-License-Identifier: Apache-2.0

//! QRTR control packets (`struct qrtr_ctrl_pkt` in `linux/qrtr.h`).
//!
//! Every control packet is 20 bytes, all fields little-endian `u32`:
//!
//! ```text
//! offset  0   cmd        (QRTR_TYPE_*)
//! offset  4   server.service   | client.node
//! offset  8   server.instance  | client.port
//! offset 12   server.node
//! offset 16   server.port
//! ```
//!
//! `NEW_SERVER`, `DEL_SERVER`, `NEW_LOOKUP` and `DEL_LOOKUP` use the
//! `server` view, `BYE`, `DEL_CLIENT` and `RESUME_TX` the `client` view.
//! Unused bytes are zero.

use crate::Addr;
use std::fmt;

/// Size of `struct qrtr_ctrl_pkt` on the wire.
pub const CTRL_PKT_LEN: usize = 20;

/// QRTR packet types (`enum qrtr_pkt_type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum PacketType {
    Data = 1,
    Hello = 2,
    Bye = 3,
    NewServer = 4,
    DelServer = 5,
    DelClient = 6,
    ResumeTx = 7,
    Exit = 8,
    Ping = 9,
    NewLookup = 10,
    DelLookup = 11,
}

impl PacketType {
    pub fn from_u32(v: u32) -> Option<Self> {
        use PacketType::*;
        Some(match v {
            1 => Data,
            2 => Hello,
            3 => Bye,
            4 => NewServer,
            5 => DelServer,
            6 => DelClient,
            7 => ResumeTx,
            8 => Exit,
            9 => Ping,
            10 => NewLookup,
            11 => DelLookup,
            _ => return None,
        })
    }
}

/// Packs a QMI service version and instance into the 32-bit `instance`
/// field the name service stores: `version | instance << 8`, as the
/// kernel's `qmi_send_new_server()` and Linaro's `qrtr_new_server()` do.
pub const fn service_instance(version: u8, instance: u32) -> u32 {
    (instance << 8) | version as u32
}

/// A service record: the `server` view of a control packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ServerRecord {
    /// Service id (for QMI services, the QMI service number).
    pub service: u32,
    /// Raw instance word; see [`service_instance`].
    pub instance: u32,
    pub node: u32,
    pub port: u32,
}

impl ServerRecord {
    /// Low 8 bits of the instance word (the QMI service version).
    pub const fn version(&self) -> u8 {
        self.instance as u8
    }

    /// Instance word without the version byte.
    pub const fn instance_id(&self) -> u32 {
        self.instance >> 8
    }

    /// Where the service can be reached.
    pub const fn addr(&self) -> Addr {
        Addr::new(self.node, self.port)
    }

    /// The name service ends a lookup reply with a `NEW_SERVER` whose
    /// fields are all zero (`lookup_notify(from, NULL, true)` in `ns.c`).
    pub const fn is_end_of_list(&self) -> bool {
        self.service == 0 && self.instance == 0 && self.node == 0 && self.port == 0
    }

    /// Whether this record passes the name service's lookup filter for
    /// `(service, instance)`: service 0 matches any service, instance 0 any
    /// instance, otherwise the instance word must match exactly
    /// (`server_match()` in `ns.c`).
    pub const fn matches(&self, service: u32, instance: u32) -> bool {
        (service == 0 || self.service == service) && (instance == 0 || self.instance == instance)
    }
}

/// A decoded control packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CtrlPacket {
    Hello,
    /// A remote node went away.
    Bye {
        node: u32,
    },
    /// A service was published (also each lookup reply; see
    /// [`ServerRecord::is_end_of_list`]).
    NewServer(ServerRecord),
    /// A service was withdrawn.
    DelServer(ServerRecord),
    /// A port was closed.
    DelClient {
        node: u32,
        port: u32,
    },
    /// Flow control: the sender may send to `node:port` again.
    ResumeTx {
        node: u32,
        port: u32,
    },
    Exit,
    Ping,
    /// Ask the name service for matching services; it keeps sending updates
    /// for this filter until `DelLookup` or until the socket is closed.
    NewLookup {
        service: u32,
        instance: u32,
    },
    DelLookup {
        service: u32,
        instance: u32,
    },
    /// A command this crate doesn't know; the 16 bytes after `cmd` are kept.
    Unknown {
        cmd: u32,
        body: [u8; 16],
    },
}

/// Error decoding a control packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// Shorter than `struct qrtr_ctrl_pkt`; the kernel and Linaro's library
    /// drop such packets too.
    TooShort { len: usize },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::TooShort { len } => {
                write!(f, "control packet too short: {len} < {CTRL_PKT_LEN} bytes")
            }
        }
    }
}

impl std::error::Error for DecodeError {}

fn le32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

impl CtrlPacket {
    /// The `cmd` field of this packet.
    pub fn cmd(&self) -> u32 {
        use CtrlPacket::*;
        let t = match self {
            Hello => PacketType::Hello,
            Bye { .. } => PacketType::Bye,
            NewServer(_) => PacketType::NewServer,
            DelServer(_) => PacketType::DelServer,
            DelClient { .. } => PacketType::DelClient,
            ResumeTx { .. } => PacketType::ResumeTx,
            Exit => PacketType::Exit,
            Ping => PacketType::Ping,
            NewLookup { .. } => PacketType::NewLookup,
            DelLookup { .. } => PacketType::DelLookup,
            Unknown { cmd, .. } => return *cmd,
        };
        t as u32
    }

    /// Encodes to the 20-byte wire layout.
    pub fn encode(&self) -> [u8; CTRL_PKT_LEN] {
        use CtrlPacket::*;
        let mut out = [0u8; CTRL_PKT_LEN];
        let words: [u32; 4] = match *self {
            Hello | Exit | Ping => [0; 4],
            Bye { node } => [node, 0, 0, 0],
            DelClient { node, port } | ResumeTx { node, port } => [node, port, 0, 0],
            NewServer(r) | DelServer(r) => [r.service, r.instance, r.node, r.port],
            NewLookup { service, instance } | DelLookup { service, instance } => {
                [service, instance, 0, 0]
            }
            Unknown { body, .. } => {
                out[4..].copy_from_slice(&body);
                out[..4].copy_from_slice(&self.cmd().to_le_bytes());
                return out;
            }
        };
        out[..4].copy_from_slice(&self.cmd().to_le_bytes());
        for (i, w) in words.iter().enumerate() {
            out[4 + 4 * i..8 + 4 * i].copy_from_slice(&w.to_le_bytes());
        }
        out
    }

    /// Decodes a control packet. Bytes past the first 20 are ignored.
    pub fn decode(buf: &[u8]) -> Result<Self, DecodeError> {
        if buf.len() < CTRL_PKT_LEN {
            return Err(DecodeError::TooShort { len: buf.len() });
        }
        let w = |i: usize| le32(buf, 4 + 4 * i);
        let record = || ServerRecord {
            service: w(0),
            instance: w(1),
            node: w(2),
            port: w(3),
        };
        let cmd = le32(buf, 0);
        Ok(match PacketType::from_u32(cmd) {
            Some(PacketType::Hello) => CtrlPacket::Hello,
            Some(PacketType::Bye) => CtrlPacket::Bye { node: w(0) },
            Some(PacketType::NewServer) => CtrlPacket::NewServer(record()),
            Some(PacketType::DelServer) => CtrlPacket::DelServer(record()),
            Some(PacketType::DelClient) => CtrlPacket::DelClient {
                node: w(0),
                port: w(1),
            },
            Some(PacketType::ResumeTx) => CtrlPacket::ResumeTx {
                node: w(0),
                port: w(1),
            },
            Some(PacketType::Exit) => CtrlPacket::Exit,
            Some(PacketType::Ping) => CtrlPacket::Ping,
            Some(PacketType::NewLookup) => CtrlPacket::NewLookup {
                service: w(0),
                instance: w(1),
            },
            Some(PacketType::DelLookup) => CtrlPacket::DelLookup {
                service: w(0),
                instance: w(1),
            },
            Some(PacketType::Data) | None => {
                let mut body = [0u8; 16];
                body.copy_from_slice(&buf[4..CTRL_PKT_LEN]);
                CtrlPacket::Unknown { cmd, body }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_lookup_bytes() {
        // What the kernel's qmi_send_new_lookup() sends for WLFW (0x45),
        // version 1, instance 0.
        let pkt = CtrlPacket::NewLookup {
            service: 0x45,
            instance: service_instance(1, 0),
        };
        assert_eq!(
            pkt.encode(),
            [10, 0, 0, 0, 0x45, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn new_server_round_trip() {
        let rec = ServerRecord {
            service: 0x0f,
            instance: service_instance(2, 0x0103),
            node: 0,
            port: 0x4005,
        };
        let bytes = CtrlPacket::NewServer(rec).encode();
        assert_eq!(
            bytes,
            [4, 0, 0, 0, 0x0f, 0, 0, 0, 0x02, 0x03, 0x01, 0, 0, 0, 0, 0, 0x05, 0x40, 0, 0]
        );
        let back = CtrlPacket::decode(&bytes).unwrap();
        assert_eq!(back, CtrlPacket::NewServer(rec));
        assert_eq!(rec.version(), 2);
        assert_eq!(rec.instance_id(), 0x0103);
        assert_eq!(rec.addr(), Addr::new(0, 0x4005));
        assert!(!rec.is_end_of_list());
    }

    #[test]
    fn end_of_list() {
        let bytes = [4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        match CtrlPacket::decode(&bytes).unwrap() {
            CtrlPacket::NewServer(r) => assert!(r.is_end_of_list()),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn client_view_offsets() {
        // BYE carries client.node at offset 4; DEL_CLIENT node and port at 4 and 8.
        let bye = [3, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(CtrlPacket::decode(&bye), Ok(CtrlPacket::Bye { node: 7 }));
        let del = [
            6, 0, 0, 0, 1, 0, 0, 0, 0x10, 0x40, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(
            CtrlPacket::decode(&del),
            Ok(CtrlPacket::DelClient {
                node: 1,
                port: 0x4010
            })
        );
        assert_eq!(
            CtrlPacket::DelClient {
                node: 1,
                port: 0x4010
            }
            .encode(),
            del
        );
        let resume = CtrlPacket::ResumeTx { node: 5, port: 9 };
        assert_eq!(CtrlPacket::decode(&resume.encode()), Ok(resume));
    }

    #[test]
    fn all_known_types_round_trip() {
        let rec = ServerRecord {
            service: 1,
            instance: 2,
            node: 3,
            port: 4,
        };
        for pkt in [
            CtrlPacket::Hello,
            CtrlPacket::Bye { node: 9 },
            CtrlPacket::NewServer(rec),
            CtrlPacket::DelServer(rec),
            CtrlPacket::DelClient { node: 1, port: 2 },
            CtrlPacket::ResumeTx { node: 1, port: 2 },
            CtrlPacket::Exit,
            CtrlPacket::Ping,
            CtrlPacket::NewLookup {
                service: 5,
                instance: 6,
            },
            CtrlPacket::DelLookup {
                service: 5,
                instance: 6,
            },
        ] {
            assert_eq!(CtrlPacket::decode(&pkt.encode()), Ok(pkt));
        }
    }

    #[test]
    fn unknown_and_short() {
        let mut bytes = [0u8; 24];
        bytes[0] = 0x42;
        bytes[4] = 0xaa;
        let pkt = CtrlPacket::decode(&bytes).unwrap();
        assert!(matches!(pkt, CtrlPacket::Unknown { cmd: 0x42, body } if body[0] == 0xaa));
        assert_eq!(&pkt.encode()[..], &bytes[..20]);
        assert_eq!(
            CtrlPacket::decode(&bytes[..19]),
            Err(DecodeError::TooShort { len: 19 })
        );
    }

    #[test]
    fn lookup_filter() {
        let rec = ServerRecord {
            service: 0x45,
            instance: service_instance(1, 0),
            node: 0,
            port: 1,
        };
        assert!(rec.matches(0x45, 0));
        assert!(rec.matches(0, 0));
        assert!(rec.matches(0x45, 1));
        assert!(!rec.matches(0x45, service_instance(2, 0)));
        assert!(!rec.matches(0x46, 0));
    }
}
