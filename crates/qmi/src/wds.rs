// SPDX-License-Identifier: Apache-2.0

//! QMI WDS (Wireless Data Service, 0x01): packet data calls. One client
//! per call and IP family: Bind Mux Data Port ties the client to an rmnet
//! mux id, Set IP Family picks IPv4 or IPv6, Start Network brings the PDN
//! up with an APN, Get Current Settings reads the addresses, Stop Network
//! takes it down. The modem reports a call's state changes to the client
//! that started it with the Packet Service Status indication.
//!
//! Message and TLV ids from libqmi's `data/qmi-service-wds.json`; enum
//! values from libqmi's `qmi-enums-wds.h` and `qmi-enums.h`
//! (`QmiDataEndpointType`). The call sequence follows ModemManager's
//! `mm-bearer-qmi.c` (one client per family for IPv4v6, client type
//! tethered on a mux data port).

use crate::service::typed_client;
use crate::{DecodeError, Encode, Error, Message, Reader, TlvWriter, Transport};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

/// Message ids.
pub mod msg {
    pub const START_NETWORK: u16 = 0x0020;
    pub const STOP_NETWORK: u16 = 0x0021;
    /// Indication.
    pub const PACKET_SERVICE_STATUS: u16 = 0x0022;
    pub const GET_CURRENT_SETTINGS: u16 = 0x002d;
    pub const SET_IP_FAMILY: u16 = 0x004d;
    pub const BIND_MUX_DATA_PORT: u16 = 0x00a2;
}

/// `QmiWdsIpFamily`.
pub mod ip_family {
    pub const IPV4: u8 = 4;
    pub const IPV6: u8 = 6;
    pub const UNSPECIFIED: u8 = 8;
}

/// `QmiWdsAuthentication` bits.
pub mod auth {
    pub const NONE: u8 = 0;
    pub const PAP: u8 = 1 << 0;
    pub const CHAP: u8 = 1 << 1;
}

/// `QmiWdsConnectionStatus`.
pub mod connection_status {
    pub const UNKNOWN: u8 = 0;
    pub const DISCONNECTED: u8 = 1;
    pub const CONNECTED: u8 = 2;
    pub const SUSPENDED: u8 = 3;
    pub const AUTHENTICATING: u8 = 4;
}

/// `QmiWdsVerboseCallEndReasonType`.
pub mod verbose_type {
    pub const MIP: u16 = 1;
    pub const INTERNAL: u16 = 2;
    pub const CM: u16 = 3;
    pub const THREE_GPP: u16 = 6;
    pub const PPP: u16 = 7;
    pub const EHRPD: u16 = 8;
    pub const IPV6: u16 = 9;
}

/// `QmiDataEndpointType`.
pub mod endpoint_type {
    pub const HSUSB: u32 = 0x02;
    pub const PCIE: u32 = 0x03;
    pub const EMBEDDED: u32 = 0x04;
    pub const BAM_DMUX: u32 = 0x05;
}

/// `QmiWdsClientType`.
pub mod client_type {
    pub const TETHERED: u32 = 0x01;
}

/// `QmiWdsRequestedSettings` bits for Get Current Settings.
pub mod settings {
    pub const PDP_TYPE: u32 = 1 << 2;
    pub const DNS_ADDRESS: u32 = 1 << 4;
    pub const IP_ADDRESS: u32 = 1 << 8;
    pub const GATEWAY_INFO: u32 = 1 << 9;
    pub const PCSCF_SERVER_ADDRESS_LIST: u32 = 1 << 11;
    pub const MTU: u32 = 1 << 13;
    pub const IP_FAMILY: u32 = 1 << 15;
}

/// QMI error `CALL_FAILED` (libqmi `QMI_PROTOCOL_ERROR_CALL_FAILED`): a
/// Start Network refused by the modem or the network, with the reason in
/// the response's TLVs.
pub const CALL_FAILED: u16 = 14;

/// Endpoint info `{u32 type, u32 interface number}` of Bind Mux Data Port
/// (and WDA Set Data Format).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoint {
    /// One of [`endpoint_type`].
    pub ep_type: u32,
    pub iface: u32,
}

impl Encode for Endpoint {
    fn encode(&self, out: &mut Vec<u8>) {
        self.ep_type.encode(out);
        self.iface.encode(out);
    }
}

/// Bind Mux Data Port request: endpoint, mux id and client type.
pub fn bind_mux_data_port_request(ep: Endpoint, mux_id: u8, client: u32) -> Vec<u8> {
    TlvWriter::new()
        .put(0x10, &ep)
        .put(0x11, &mux_id)
        .put(0x13, &client)
        .finish()
        .expect("small fixed-size TLVs")
}

/// Set IP Family request.
pub fn set_ip_family_request(family: u8) -> Vec<u8> {
    TlvWriter::new()
        .put(0x01, &family)
        .finish()
        .expect("one byte")
}

/// A Start Network request. The credentials are only borrowed and never
/// printed (`Debug` leaves them out).
#[derive(Clone, Copy, Default)]
pub struct StartNetwork<'a> {
    /// TLV 0x14; empty: let the modem pick (its default profile's APN).
    pub apn: &'a str,
    /// TLV 0x16, [`auth`] bits; `None`: not sent.
    pub auth: Option<u8>,
    /// TLV 0x17, sent when not empty.
    pub username: &'a str,
    /// TLV 0x18, sent when not empty.
    pub password: &'a str,
    /// TLV 0x19, one of [`ip_family`].
    pub ip_family: Option<u8>,
}

impl std::fmt::Debug for StartNetwork<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartNetwork")
            .field("apn", &self.apn)
            .field("auth", &self.auth)
            .field("ip_family", &self.ip_family)
            .finish_non_exhaustive()
    }
}

impl StartNetwork<'_> {
    pub fn encode(&self) -> Result<Vec<u8>, crate::EncodeError> {
        let mut w = TlvWriter::new();
        // Strings without a length prefix: the TLV length is the string's.
        let s = |w: &mut TlvWriter, t: u8, v: &str| {
            w.put_str(t, v);
        };
        if !self.apn.is_empty() {
            s(&mut w, 0x14, self.apn);
        }
        if let Some(a) = self.auth {
            w.put(0x16, &a);
        }
        if !self.username.is_empty() {
            s(&mut w, 0x17, self.username);
        }
        if !self.password.is_empty() {
            s(&mut w, 0x18, self.password);
        }
        if let Some(f) = self.ip_family {
            w.put(0x19, &f);
        }
        w.finish()
    }
}

/// Why a call ended or didn't start: the generic reason (TLV 0x10,
/// `QmiWdsCallEndReason`) and the verbose one (TLV 0x11: type, reason),
/// as Start Network's failure and Packet Service Status carry them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallEnd {
    pub reason: Option<u16>,
    /// (one of [`verbose_type`], reason within that type).
    pub verbose: Option<(u16, i16)>,
}

impl CallEnd {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(CallEnd {
            reason: m.get(0x10)?,
            verbose: m.decode_tlv(0x11, |r| Ok((r.read::<u16>()?, r.read::<u16>()? as i16)))?,
        })
    }
}

/// Start Network's answer: the packet data handle on success, else the
/// QMI error and the call end reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartResult {
    Connected { handle: u32 },
    Failed { error: u16, end: CallEnd },
}

impl StartResult {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        let r = m.result()?;
        if r.is_success() {
            return Ok(StartResult::Connected {
                handle: m.require(0x01)?,
            });
        }
        Ok(StartResult::Failed {
            error: r.error,
            end: CallEnd::parse(m)?,
        })
    }
}

/// Stop Network request.
pub fn stop_network_request(handle: u32) -> Vec<u8> {
    TlvWriter::new()
        .put(0x01, &handle)
        .finish()
        .expect("four bytes")
}

/// The settings this crate asks Get Current Settings for.
pub const CURRENT_SETTINGS_MASK: u32 = settings::PDP_TYPE
    | settings::DNS_ADDRESS
    | settings::IP_ADDRESS
    | settings::GATEWAY_INFO
    | settings::PCSCF_SERVER_ADDRESS_LIST
    | settings::MTU
    | settings::IP_FAMILY;

/// Get Current Settings request for `mask` ([`settings`] bits).
pub fn get_current_settings_request(mask: u32) -> Vec<u8> {
    TlvWriter::new()
        .put(0x10, &mask)
        .finish()
        .expect("four bytes")
}

/// An IPv6 address with its prefix length (TLVs 0x25, 0x26).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv6Prefixed {
    pub addr: Ipv6Addr,
    pub prefix_len: u8,
}

/// The parts of a Get Current Settings response a data call needs.
/// Absent TLVs are `None`/empty. IP addresses are not secrets but do
/// identify the subscriber for a while: log them at debug level only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CurrentSettings {
    /// TLV 0x1E.
    pub ipv4_address: Option<Ipv4Addr>,
    /// TLV 0x20.
    pub ipv4_gateway: Option<Ipv4Addr>,
    /// TLV 0x21.
    pub ipv4_subnet_mask: Option<Ipv4Addr>,
    /// TLVs 0x15, 0x16.
    pub ipv4_dns: Vec<Ipv4Addr>,
    /// TLV 0x25.
    pub ipv6_address: Option<Ipv6Prefixed>,
    /// TLV 0x26.
    pub ipv6_gateway: Option<Ipv6Prefixed>,
    /// TLVs 0x27, 0x28.
    pub ipv6_dns: Vec<Ipv6Addr>,
    /// TLV 0x23 (IPv4 P-CSCF servers).
    pub pcscf_v4: Vec<Ipv4Addr>,
    /// TLV 0x29.
    pub mtu: Option<u32>,
    /// TLV 0x2B, one of [`ip_family`].
    pub ip_family: Option<u8>,
}

/// QMI carries an IPv4 address as a u32 (little-endian on the wire) whose
/// most significant byte is the first octet.
fn v4(r: &mut Reader<'_>) -> Result<Ipv4Addr, DecodeError> {
    Ok(Ipv4Addr::from(r.read::<u32>()?))
}

/// IPv6 addresses are 8 u16 in network order: the 16 bytes as they are.
fn v6(r: &mut Reader<'_>) -> Result<Ipv6Addr, DecodeError> {
    let b: [u8; 16] = r.bytes(16)?.try_into().expect("16 bytes");
    Ok(Ipv6Addr::from(b))
}

fn v6_prefixed(r: &mut Reader<'_>) -> Result<Ipv6Prefixed, DecodeError> {
    Ok(Ipv6Prefixed {
        addr: v6(r)?,
        prefix_len: r.read()?,
    })
}

impl CurrentSettings {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        let mut ipv4_dns = Vec::new();
        for t in [0x15, 0x16] {
            if let Some(a) = m.decode_tlv(t, v4)? {
                ipv4_dns.push(a);
            }
        }
        let mut ipv6_dns = Vec::new();
        for t in [0x27, 0x28] {
            if let Some(a) = m.decode_tlv(t, v6)? {
                ipv6_dns.push(a);
            }
        }
        let pcscf_v4 = m
            .decode_tlv(0x23, |r| {
                let n: u8 = r.read()?;
                (0..n).map(|_| v4(r)).collect::<Result<Vec<_>, _>>()
            })?
            .unwrap_or_default();
        Ok(CurrentSettings {
            ipv4_address: m.decode_tlv(0x1e, v4)?,
            ipv4_gateway: m.decode_tlv(0x20, v4)?,
            ipv4_subnet_mask: m.decode_tlv(0x21, v4)?,
            ipv4_dns,
            ipv6_address: m.decode_tlv(0x25, v6_prefixed)?,
            ipv6_gateway: m.decode_tlv(0x26, v6_prefixed)?,
            ipv6_dns,
            pcscf_v4,
            mtu: m.get(0x29)?,
            ip_family: m.get(0x2b)?,
        })
    }
}

/// Packet Service Status indication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketServiceStatus {
    /// TLV 0x01: one of [`connection_status`].
    pub status: u8,
    pub reconfiguration_required: bool,
    pub end: CallEnd,
    /// TLV 0x12.
    pub ip_family: Option<u8>,
}

impl PacketServiceStatus {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        let (status, reconfiguration_required) = m
            .decode_tlv(0x01, |r| Ok((r.read::<u8>()?, r.read::<u8>()? != 0)))?
            .ok_or(DecodeError::MissingTlv(0x01))?;
        Ok(PacketServiceStatus {
            status,
            reconfiguration_required,
            end: CallEnd::parse(m)?,
            ip_family: m.get(0x12)?,
        })
    }
}

typed_client!(
    /// WDS client. Each client holds at most one call; closing it (its
    /// QRTR port) makes the modem release the call.
    Wds,
    crate::service::WDS
);

impl<T: Transport> Wds<T> {
    /// Binds this client to an rmnet mux id on a data endpoint.
    pub fn bind_mux_data_port(
        &mut self,
        ep: Endpoint,
        mux_id: u8,
        client: u32,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.client.call(
            msg::BIND_MUX_DATA_PORT,
            &bind_mux_data_port_request(ep, mux_id, client),
            timeout,
        )?;
        Ok(())
    }

    pub fn set_ip_family(&mut self, family: u8, timeout: Duration) -> Result<(), Error> {
        self.client
            .call(msg::SET_IP_FAMILY, &set_ip_family_request(family), timeout)?;
        Ok(())
    }

    /// Starts a call. A refusal (QMI error) is a [`StartResult::Failed`],
    /// not an error.
    pub fn start_network(
        &mut self,
        req: &StartNetwork<'_>,
        timeout: Duration,
    ) -> Result<StartResult, Error> {
        let mut payload = req.encode()?;
        let m = self.client.request(msg::START_NETWORK, &payload, timeout);
        crate::wipe(&mut payload);
        Ok(StartResult::parse(&m?)?)
    }

    pub fn stop_network(&mut self, handle: u32, timeout: Duration) -> Result<(), Error> {
        self.client
            .call(msg::STOP_NETWORK, &stop_network_request(handle), timeout)?;
        Ok(())
    }

    pub fn current_settings(&mut self, timeout: Duration) -> Result<CurrentSettings, Error> {
        let m = self.client.call(
            msg::GET_CURRENT_SETTINGS,
            &get_current_settings_request(CURRENT_SETTINGS_MASK),
            timeout,
        )?;
        Ok(CurrentSettings::parse(&m)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::testutil::*;
    use crate::{Client, MessageType, ResponseResult};

    #[test]
    fn requests_encode() {
        let ep = Endpoint {
            ep_type: endpoint_type::EMBEDDED,
            iface: 1,
        };
        assert_eq!(
            bind_mux_data_port_request(ep, 3, client_type::TETHERED),
            [
                &[0x10, 8, 0, 4, 0, 0, 0, 1, 0, 0, 0][..],
                &[0x11, 1, 0, 3],
                &[0x13, 4, 0, 1, 0, 0, 0],
            ]
            .concat()
        );
        assert_eq!(set_ip_family_request(ip_family::IPV6), [0x01, 1, 0, 6]);
        assert_eq!(stop_network_request(0x01020304), [0x01, 4, 0, 4, 3, 2, 1]);
        assert_eq!(
            get_current_settings_request(CURRENT_SETTINGS_MASK),
            [0x10, 4, 0, 0x14, 0xab, 0x00, 0x00]
        );
        let req = StartNetwork {
            apn: "internet",
            auth: Some(auth::PAP | auth::CHAP),
            username: "u",
            password: "pw",
            ip_family: Some(ip_family::IPV4),
        };
        assert_eq!(
            req.encode().unwrap(),
            [
                &[0x14, 8, 0][..],
                b"internet",
                &[0x16, 1, 0, 3],
                &[0x17, 1, 0, b'u'],
                &[0x18, 2, 0, b'p', b'w'],
                &[0x19, 1, 0, 4],
            ]
            .concat()
        );
        // Nothing to send: no APN, no auth, no credentials.
        assert!(StartNetwork::default().encode().unwrap().is_empty());
        let dbg = format!("{req:?}");
        assert!(!dbg.contains("pw") && !dbg.contains("\"u\""), "{dbg}");
    }

    #[test]
    fn start_result_both_ways() {
        let ok = Message::new(
            MessageType::Response,
            1,
            msg::START_NETWORK,
            [
                &[0x02, 4, 0, 0, 0, 0, 0][..],
                &[0x01, 4, 0, 0x78, 0x56, 0x34, 0x12],
            ]
            .concat(),
        )
        .unwrap();
        assert_eq!(
            StartResult::parse(&ok).unwrap(),
            StartResult::Connected { handle: 0x12345678 }
        );
        let mut tlvs = TlvWriter::new()
            .put(crate::RESULT_TLV, &ResponseResult::failure(CALL_FAILED))
            .finish()
            .unwrap();
        // Generic reason 1013 (unknown APN), verbose 3GPP cause 27.
        tlvs.extend_from_slice(&[0x10, 2, 0, 0xf5, 0x03, 0x11, 4, 0, 6, 0, 27, 0]);
        let m = Message::new(MessageType::Response, 1, msg::START_NETWORK, tlvs).unwrap();
        assert_eq!(
            StartResult::parse(&m).unwrap(),
            StartResult::Failed {
                error: CALL_FAILED,
                end: CallEnd {
                    reason: Some(1013),
                    verbose: Some((verbose_type::THREE_GPP, 27)),
                }
            }
        );
    }

    /// Get Current Settings TLVs of an IPv4v6 call (documentation
    /// addresses, RFC 5737 and 3849).
    pub fn settings_tlvs() -> Vec<u8> {
        let mut v = Vec::new();
        let a4 = |v: &mut Vec<u8>, t: u8, a: [u8; 4]| {
            v.extend_from_slice(&[t, 4, 0]);
            v.extend_from_slice(&u32::from_be_bytes(a).to_le_bytes());
        };
        a4(&mut v, 0x15, [192, 0, 2, 53]);
        a4(&mut v, 0x16, [192, 0, 2, 54]);
        a4(&mut v, 0x1e, [192, 0, 2, 10]);
        a4(&mut v, 0x20, [192, 0, 2, 1]);
        a4(&mut v, 0x21, [255, 255, 255, 248]);
        v.extend_from_slice(&[0x23, 5, 0, 1]);
        v.extend_from_slice(&u32::from_be_bytes([192, 0, 2, 99]).to_le_bytes());
        let a6: [u8; 16] = "2001:db8::10".parse::<Ipv6Addr>().unwrap().octets();
        v.extend_from_slice(&[0x25, 17, 0]);
        v.extend_from_slice(&a6);
        v.push(64);
        let g6: [u8; 16] = "2001:db8::1".parse::<Ipv6Addr>().unwrap().octets();
        v.extend_from_slice(&[0x26, 17, 0]);
        v.extend_from_slice(&g6);
        v.push(64);
        let d6: [u8; 16] = "2001:db8::53".parse::<Ipv6Addr>().unwrap().octets();
        v.extend_from_slice(&[0x27, 16, 0]);
        v.extend_from_slice(&d6);
        v.extend_from_slice(&[0x29, 4, 0, 0xdc, 0x05, 0, 0]);
        v.extend_from_slice(&[0x2b, 1, 0, 4]);
        v
    }

    #[test]
    fn current_settings_parse() {
        let m = parsed(
            MessageType::Response,
            msg::GET_CURRENT_SETTINGS,
            &settings_tlvs(),
        );
        let s = CurrentSettings::parse(&m).unwrap();
        assert_eq!(s.ipv4_address, Some(Ipv4Addr::new(192, 0, 2, 10)));
        assert_eq!(s.ipv4_gateway, Some(Ipv4Addr::new(192, 0, 2, 1)));
        assert_eq!(s.ipv4_subnet_mask, Some(Ipv4Addr::new(255, 255, 255, 248)));
        assert_eq!(
            s.ipv4_dns,
            vec![Ipv4Addr::new(192, 0, 2, 53), Ipv4Addr::new(192, 0, 2, 54)]
        );
        assert_eq!(s.pcscf_v4, vec![Ipv4Addr::new(192, 0, 2, 99)]);
        assert_eq!(
            s.ipv6_address,
            Some(Ipv6Prefixed {
                addr: "2001:db8::10".parse().unwrap(),
                prefix_len: 64
            })
        );
        assert_eq!(
            s.ipv6_dns,
            vec!["2001:db8::53".parse::<Ipv6Addr>().unwrap()]
        );
        assert_eq!(s.mtu, Some(1500));
        assert_eq!(s.ip_family, Some(ip_family::IPV4));
        assert_eq!(
            CurrentSettings::parse(&parsed(MessageType::Response, 0x2d, &[])).unwrap(),
            CurrentSettings::default()
        );
    }

    #[test]
    fn packet_service_status_parse() {
        let m = parsed(
            MessageType::Indication,
            msg::PACKET_SERVICE_STATUS,
            &[0x01, 2, 0, 1, 0, 0x10, 2, 0, 0xeb, 0x03, 0x12, 1, 0, 6],
        );
        assert_eq!(
            PacketServiceStatus::parse(&m).unwrap(),
            PacketServiceStatus {
                status: connection_status::DISCONNECTED,
                reconfiguration_required: false,
                end: CallEnd {
                    reason: Some(1003),
                    verbose: None
                },
                ip_family: Some(ip_family::IPV6),
            }
        );
        let m = parsed(MessageType::Indication, msg::PACKET_SERVICE_STATUS, &[]);
        assert_eq!(
            PacketServiceStatus::parse(&m),
            Err(DecodeError::MissingTlv(0x01))
        );
    }

    #[test]
    fn client_calls() {
        let mock = service(vec![
            (msg::BIND_MUX_DATA_PORT, vec![], vec![]),
            (msg::SET_IP_FAMILY, vec![], vec![]),
            (msg::START_NETWORK, vec![0x01, 4, 0, 7, 0, 0, 0], vec![]),
            (msg::GET_CURRENT_SETTINGS, settings_tlvs(), vec![]),
            (msg::STOP_NETWORK, vec![], vec![]),
        ]);
        let mut w = Wds::new(Client::new(&mock, SERVER));
        let ep = Endpoint {
            ep_type: endpoint_type::EMBEDDED,
            iface: 1,
        };
        w.bind_mux_data_port(ep, 1, client_type::TETHERED, T)
            .unwrap();
        w.set_ip_family(ip_family::IPV4, T).unwrap();
        let r = w
            .start_network(
                &StartNetwork {
                    apn: "internet",
                    ..Default::default()
                },
                T,
            )
            .unwrap();
        assert_eq!(r, StartResult::Connected { handle: 7 });
        assert_eq!(w.current_settings(T).unwrap().mtu, Some(1500));
        w.stop_network(7, T).unwrap();
        assert_eq!(
            sent_payload(&mock, 4),
            (msg::STOP_NETWORK, vec![1, 4, 0, 7, 0, 0, 0])
        );
    }
}
