// SPDX-License-Identifier: Apache-2.0

//! The QMI requests netmgrd sends at start-up and the responses and
//! indications it reads.
//!
//! Message and TLV IDs with names come from libqmi's service definitions
//! (`data/qmi-service-{dpm,wda,wds}.json`, commit `1cad4859`). IDs libqmi
//! doesn't have (DPM 0x0022, WDA TLVs 0x19/0x1a, WDS Indication Register
//! TLV 0x1f) are the observed bytes from the layer-2 doc (sections A, C, E);
//! their meaning is open question 4 there.

use qmi::{Encode, LenPrefix, Message, Reader, TlvWriter};

/// QMI service IDs (layer-2 doc, "Interfaces it uses"; libqmi).
pub mod service {
    pub const WDS: u32 = 0x01;
    pub const DMS: u32 = 0x02;
    pub const QOS: u32 = 0x04;
    pub const WDA: u32 = 0x1a;
    pub const DSD: u32 = 0x2a;
    pub const DPM: u32 = 0x2f;
    pub const DFS: u32 = 0x30;

    pub fn name(s: u32) -> &'static str {
        match s {
            WDS => "WDS",
            DMS => "DMS",
            QOS => "QOS",
            WDA => "WDA",
            DSD => "DSD",
            DPM => "DPM",
            DFS => "DFS",
            _ => "?",
        }
    }
}

pub mod msg {
    /// DPM: unnamed, sent before Open Port; empty request (doc, A.1).
    pub const DPM_QUERY_0022: u16 = 0x0022;
    pub const DPM_OPEN_PORT: u16 = 0x0020;
    pub const WDA_SET_DATA_FORMAT: u16 = 0x0020;
    pub const WDA_GET_DATA_FORMAT: u16 = 0x0021;
    pub const WDS_SET_EVENT_REPORT: u16 = 0x0001;
    pub const WDS_INDICATION_REGISTER: u16 = 0x0003;
    pub const WDS_SET_IP_FAMILY: u16 = 0x004d;
    pub const WDS_BIND_MUX_DATA_PORT: u16 = 0x00a2;
    pub const WDS_BIND_SUBSCRIPTION: u16 = 0x00af;
    /// Indications.
    pub const WDS_PACKET_SERVICE_STATUS: u16 = 0x0022;
    pub const WDS_EXTENDED_IP_CONFIG: u16 = 0x008c;
}

/// Endpoint info `{u32 endpoint type, u32 interface number}`
/// (libqmi `QmiDataEndpointType`; doha: `{4 = EMBEDDED, 1}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub ep_type: u32,
    pub iface: u32,
}

impl Encode for Endpoint {
    fn encode(&self, out: &mut Vec<u8>) {
        self.ep_type.encode(out);
        self.iface.encode(out);
    }
}

/// One DPM Open Port "Hardware Data Ports" element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HwDataPort {
    pub ep: Endpoint,
    pub rx_ep: u32,
    pub tx_ep: u32,
}

impl Encode for HwDataPort {
    fn encode(&self, out: &mut Vec<u8>) {
        self.ep.encode(out);
        self.rx_ep.encode(out);
        self.tx_ep.encode(out);
    }
}

fn finish(w: &TlvWriter) -> Vec<u8> {
    // Only fixed-size values below; they can't exceed the TLV limits.
    w.finish().expect("small fixed-size TLVs")
}

/// DPM Open Port: TLV 0x11 Hardware Data Ports, u8 count + elements.
pub fn dpm_open_port(port: HwDataPort) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put_var_array(0x11, &[port], LenPrefix::U8);
    finish(&w)
}

/// WDA Set Data Format request values (doc, section C).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataFormat {
    pub link_layer: u32,
    pub ul_agg_protocol: u32,
    pub dl_agg_protocol: u32,
    pub dl_max_datagrams: u32,
    pub dl_max_size: u32,
    pub ep: Endpoint,
    /// The unnamed TLVs 0x19 (u32 0) and 0x1a (u8 1).
    pub extra_tlvs: bool,
    pub ul_max_datagrams: u32,
    pub ul_max_size: u32,
}

/// WDA Set Data Format, TLVs in the observed order.
pub fn wda_set_data_format(f: &DataFormat) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put(0x11, &f.link_layer)
        .put(0x12, &f.ul_agg_protocol)
        .put(0x13, &f.dl_agg_protocol)
        .put(0x15, &f.dl_max_datagrams)
        .put(0x16, &f.dl_max_size)
        .put(0x17, &f.ep);
    if f.extra_tlvs {
        w.put(0x19, &0u32).put(0x1a, &1u8);
    }
    w.put(0x1b, &f.ul_max_datagrams).put(0x1c, &f.ul_max_size);
    finish(&w)
}

/// WDA Get Data Format: TLV 0x10 endpoint info.
pub fn wda_get_data_format(ep: Endpoint) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put(0x10, &ep);
    finish(&w)
}

/// The fields of a WDA Set/Get Data Format response netmgrd uses. Missing
/// TLVs are `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DataFormatResp {
    pub link_layer: Option<u32>,
    pub ul_agg_protocol: Option<u32>,
    pub dl_agg_protocol: Option<u32>,
    pub dl_max_datagrams: Option<u32>,
    pub dl_max_size: Option<u32>,
    pub ul_max_datagrams: Option<u32>,
    pub ul_max_size: Option<u32>,
    pub flow_control: Option<u8>,
}

impl DataFormatResp {
    pub fn parse(m: &Message) -> Result<Self, qmi::DecodeError> {
        Ok(DataFormatResp {
            link_layer: m.get(0x11)?,
            ul_agg_protocol: m.get(0x12)?,
            dl_agg_protocol: m.get(0x13)?,
            dl_max_datagrams: m.get(0x15)?,
            dl_max_size: m.get(0x16)?,
            ul_max_datagrams: m.get(0x17)?,
            ul_max_size: m.get(0x18)?,
            flow_control: m.get(0x1b)?,
        })
    }
}

/// WDS Bind Mux Data Port: 0x10 endpoint info, 0x11 u8 mux ID. (Reverse
/// links add the unnamed TLV 0x12; not sent in this milestone.)
pub fn wds_bind_mux_data_port(ep: Endpoint, mux_id: u8) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put(0x10, &ep).put(0x11, &mux_id);
    finish(&w)
}

/// WDS Set IP Family: 0x01 u8 (4 or 6).
pub fn wds_set_ip_family(family: u8) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put(0x01, &family);
    finish(&w)
}

/// WDS Indication Register: 0x12 Report Extended IP Configuration Change =
/// 1, and for the first client the unnamed 0x1f = 1.
pub fn wds_indication_register(tlv_1f: bool) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put(0x12, &1u8);
    if tlv_1f {
        w.put(0x1f, &1u8);
    }
    finish(&w)
}

/// WDS Bind Subscription: 0x01 u32 subscription (0xff = any).
pub fn wds_bind_subscription(sub: u32) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put(0x01, &sub);
    finish(&w)
}

/// WDS Set Event Report: 0x1e Extended Data Bearer Technology = 1.
pub fn wds_set_event_report() -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put(0x1e, &1u8);
    finish(&w)
}

/// libqmi `QmiWdsConnectionStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnStatus {
    Unknown,
    Disconnected,
    Connected,
    Suspended,
    Authenticating,
    Other(u8),
}

impl From<u8> for ConnStatus {
    fn from(v: u8) -> Self {
        match v {
            0 => ConnStatus::Unknown,
            1 => ConnStatus::Disconnected,
            2 => ConnStatus::Connected,
            3 => ConnStatus::Suspended,
            4 => ConnStatus::Authenticating,
            x => ConnStatus::Other(x),
        }
    }
}

/// WDS Packet Service Status indication (0x0022): TLV 0x01 {u8 status, u8
/// reconfiguration required}, optional 0x10 u16 call end reason, 0x12 u8
/// IP family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketServiceStatus {
    pub status: ConnStatus,
    pub reconfiguration_required: bool,
    pub call_end_reason: Option<u16>,
    pub ip_family: Option<u8>,
}

impl PacketServiceStatus {
    pub fn parse(m: &Message) -> Result<Self, qmi::DecodeError> {
        let (status, reconf) = m
            .decode_tlv(0x01, |r: &mut Reader<'_>| {
                Ok((r.read::<u8>()?, r.read::<bool>()?))
            })?
            .ok_or(qmi::DecodeError::MissingTlv(0x01))?;
        Ok(PacketServiceStatus {
            status: status.into(),
            reconfiguration_required: reconf,
            call_end_reason: m.get(0x10)?,
            ip_family: m.get(0x12)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qmi::{MessageType, ResponseResult, RESULT_TLV};

    const EP: Endpoint = Endpoint {
        ep_type: 4,
        iface: 1,
    };

    #[test]
    fn dpm_open_port_bytes() {
        // Doc A.2: count 1, {EP type 4, iface 1, RX endpoint 1, TX endpoint 9}.
        let p = dpm_open_port(HwDataPort {
            ep: EP,
            rx_ep: 1,
            tx_ep: 9,
        });
        assert_eq!(
            p,
            [
                0x11, 17, 0, // TLV 0x11, length 17
                1, // count
                4, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 9, 0, 0, 0,
            ]
        );
    }

    fn doha_format() -> DataFormat {
        DataFormat {
            link_layer: 2,
            ul_agg_protocol: 8,
            dl_agg_protocol: 8,
            dl_max_datagrams: 10,
            dl_max_size: 8192,
            ep: EP,
            extra_tlvs: true,
            ul_max_datagrams: 0,
            ul_max_size: 0,
        }
    }

    #[test]
    fn wda_set_data_format_bytes() {
        // Doc C: the observed request TLVs, in order.
        let p = wda_set_data_format(&doha_format());
        #[rustfmt::skip]
        let want = [
            0x11, 4, 0, 2, 0, 0, 0,          // link layer RAW_IP
            0x12, 4, 0, 8, 0, 0, 0,          // UL agg QMAPv4
            0x13, 4, 0, 8, 0, 0, 0,          // DL agg QMAPv4
            0x15, 4, 0, 10, 0, 0, 0,         // DL max datagrams
            0x16, 4, 0, 0x00, 0x20, 0, 0,    // DL max size 8192
            0x17, 8, 0, 4, 0, 0, 0, 1, 0, 0, 0, // EP
            0x19, 4, 0, 0, 0, 0, 0,          // unnamed u32 0
            0x1a, 1, 0, 1,                   // unnamed u8 1
            0x1b, 4, 0, 0, 0, 0, 0,          // UL max datagrams
            0x1c, 4, 0, 0, 0, 0, 0,          // UL max size
        ];
        assert_eq!(p, want);

        let mut f = doha_format();
        f.extra_tlvs = false;
        let p = wda_set_data_format(&f);
        assert_eq!(p.len(), want.len() - 11);
        assert!(!p.windows(3).any(|w| w == [0x19, 4, 0]));
    }

    #[test]
    fn wda_response_observed_values() {
        // Doc C: the observed Set Data Format response.
        let mut w = TlvWriter::new();
        w.put(RESULT_TLV, &ResponseResult::SUCCESS)
            .put(0x10, &0u8)
            .put(0x11, &2u32)
            .put(0x12, &8u32)
            .put(0x13, &8u32)
            .put(0x14, &0u32)
            .put(0x15, &10u32)
            .put(0x16, &63u32)
            .put(0x17, &1u32)
            .put(0x18, &31744u32)
            .put(0x1a, &0u32)
            .put(0x1b, &1u8);
        let m = Message::new(
            MessageType::Response,
            1,
            msg::WDA_SET_DATA_FORMAT,
            w.finish().unwrap(),
        )
        .unwrap();
        let r = DataFormatResp::parse(&m).unwrap();
        assert_eq!(
            r,
            DataFormatResp {
                link_layer: Some(2),
                ul_agg_protocol: Some(8),
                dl_agg_protocol: Some(8),
                dl_max_datagrams: Some(10),
                dl_max_size: Some(63),
                ul_max_datagrams: Some(1),
                ul_max_size: Some(31744),
                flow_control: Some(1),
            }
        );
    }

    #[test]
    fn wds_requests_bytes() {
        // Doc E, forward link, mux 1.
        assert_eq!(
            wds_bind_mux_data_port(EP, 1),
            [0x10, 8, 0, 4, 0, 0, 0, 1, 0, 0, 0, 0x11, 1, 0, 1]
        );
        assert_eq!(wds_set_ip_family(6), [0x01, 1, 0, 6]);
        assert_eq!(wds_indication_register(false), [0x12, 1, 0, 1]);
        assert_eq!(
            wds_indication_register(true),
            [0x12, 1, 0, 1, 0x1f, 1, 0, 1]
        );
        assert_eq!(wds_bind_subscription(0xff), [0x01, 4, 0, 0xff, 0, 0, 0]);
        assert_eq!(wds_set_event_report(), [0x1e, 1, 0, 1]);
        assert_eq!(
            wda_get_data_format(EP),
            [0x10, 8, 0, 4, 0, 0, 0, 1, 0, 0, 0]
        );
    }

    #[test]
    fn packet_service_status() {
        let mut w = TlvWriter::new();
        w.put(0x01, &[2u8, 0u8]).put(0x12, &4u8);
        let m = Message::new(
            MessageType::Indication,
            0,
            msg::WDS_PACKET_SERVICE_STATUS,
            w.finish().unwrap(),
        )
        .unwrap();
        let s = PacketServiceStatus::parse(&m).unwrap();
        assert_eq!(s.status, ConnStatus::Connected);
        assert_eq!(s.ip_family, Some(4));
        assert_eq!(s.call_end_reason, None);

        let mut w = TlvWriter::new();
        w.put(0x01, &[1u8, 0u8]).put(0x10, &2u16);
        let m = Message::new(MessageType::Indication, 0, 0x22, w.finish().unwrap()).unwrap();
        let s = PacketServiceStatus::parse(&m).unwrap();
        assert_eq!(
            (s.status, s.call_end_reason),
            (ConnStatus::Disconnected, Some(2))
        );

        let m = Message::new(MessageType::Indication, 0, 0x22, vec![]).unwrap();
        assert!(PacketServiceStatus::parse(&m).is_err());
    }
}
