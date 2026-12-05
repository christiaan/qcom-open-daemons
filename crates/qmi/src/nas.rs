// SPDX-License-Identifier: Apache-2.0

//! QMI NAS (Network Access Service, 0x03): registration (serving system),
//! signal strength and their indications.
//!
//! Message and TLV ids from libqmi's `data/qmi-service-nas.json`; enum
//! values from libqmi's published API documentation. The Serving System
//! indication numbers its TLVs from 0x19 on differently from the Get
//! Serving System response (it inserts TLVs 0x19 and 0x1c), so
//! [`ServingSystem::parse`] is told which of the two it reads.

use crate::service::typed_client;
use crate::tlv::{LenPrefix, Reader};
use crate::{Decode, DecodeError, Error, Message, MessageType, Sensitive, TlvWriter, Transport};
use std::time::Duration;

/// Message ids.
pub mod msg {
    pub const REGISTER_INDICATIONS: u16 = 0x0003;
    /// Request, response and the indication share the id.
    pub const SERVING_SYSTEM: u16 = 0x0024;
    pub const GET_SIGNAL_INFO: u16 = 0x004f;
    pub const CONFIG_SIGNAL_INFO: u16 = 0x0050;
    /// Indication.
    pub const SIGNAL_INFO: u16 = 0x0051;
}

/// `QmiNasRegistrationState`.
pub mod registration_state {
    pub const NOT_REGISTERED: u8 = 0;
    pub const REGISTERED: u8 = 1;
    pub const SEARCHING: u8 = 2;
    pub const DENIED: u8 = 3;
    pub const UNKNOWN: u8 = 4;

    pub fn name(v: u8) -> &'static str {
        match v {
            NOT_REGISTERED => "not-registered",
            REGISTERED => "registered",
            SEARCHING => "searching",
            DENIED => "denied",
            _ => "unknown",
        }
    }
}

/// `QmiNasAttachState`.
pub mod attach_state {
    pub const UNKNOWN: u8 = 0;
    pub const ATTACHED: u8 = 1;
    pub const DETACHED: u8 = 2;

    pub fn name(v: u8) -> &'static str {
        match v {
            ATTACHED => "attached",
            DETACHED => "detached",
            _ => "unknown",
        }
    }
}

/// `QmiNasNetworkType`.
pub mod network_type {
    pub const UNKNOWN: u8 = 0;
    pub const THREEGPP2: u8 = 1;
    pub const THREEGPP: u8 = 2;
}

/// `QmiNasRadioInterface` (signed: -1 is unknown).
pub mod radio_interface {
    pub const UNKNOWN: i8 = -1;
    pub const NONE: i8 = 0;
    pub const CDMA_1X: i8 = 1;
    pub const CDMA_1XEVDO: i8 = 2;
    pub const AMPS: i8 = 3;
    pub const GSM: i8 = 4;
    pub const UMTS: i8 = 5;
    pub const LTE: i8 = 8;
    pub const TD_SCDMA: i8 = 9;
    pub const NR5G: i8 = 12;

    pub fn name(v: i8) -> &'static str {
        match v {
            NONE => "none",
            CDMA_1X => "cdma-1x",
            CDMA_1XEVDO => "cdma-1xevdo",
            AMPS => "amps",
            GSM => "gsm",
            UMTS => "umts",
            LTE => "lte",
            TD_SCDMA => "td-scdma",
            NR5G => "5gnr",
            _ => "unknown",
        }
    }
}

/// `QmiNasServiceStatus`.
pub mod service_status {
    pub const NONE: u8 = 0;
    pub const LIMITED: u8 = 1;
    pub const AVAILABLE: u8 = 2;
    pub const LIMITED_REGIONAL: u8 = 3;
    pub const POWER_SAVE: u8 = 4;

    pub fn name(v: u8) -> &'static str {
        match v {
            NONE => "none",
            LIMITED => "limited",
            AVAILABLE => "available",
            LIMITED_REGIONAL => "limited-regional",
            POWER_SAVE => "power-save",
            _ => "?",
        }
    }
}

/// `QmiNasRoamingIndicatorStatus`: note that 0 means roaming.
pub mod roaming {
    pub const ON: u8 = 0;
    pub const OFF: u8 = 1;
}

/// Register Indications request. `None` fields are left out (the modem
/// keeps its setting).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndicationRegistration {
    /// TLV 0x10.
    pub system_selection_preference: Option<bool>,
    /// TLV 0x13: Serving System indications.
    pub serving_system: Option<bool>,
    /// TLV 0x17.
    pub network_time: Option<bool>,
    /// TLV 0x18: System Info indications.
    pub system_info: Option<bool>,
    /// TLV 0x19: Signal Info indications.
    pub signal_info: Option<bool>,
    /// TLV 0x1e.
    pub current_plmn_name: Option<bool>,
}

impl IndicationRegistration {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = TlvWriter::new();
        for (t, v) in [
            (0x10, self.system_selection_preference),
            (0x13, self.serving_system),
            (0x17, self.network_time),
            (0x18, self.system_info),
            (0x19, self.signal_info),
            (0x1e, self.current_plmn_name),
        ] {
            if let Some(v) = v {
                w.put(t, &v);
            }
        }
        w.finish().expect("small fixed-size TLVs")
    }
}

/// Config Signal Info request: the levels whose crossing sends a Signal
/// Info indication. The modem sends none until thresholds are set (libqmi
/// docs). Empty lists are left out (the modem keeps its setting).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignalThresholds {
    /// TLV 0x10, RSSI in dBm (GSM, WCDMA, LTE).
    pub rssi: Vec<i8>,
    /// TLV 0x15, LTE RSRQ in dB.
    pub rsrq: Vec<i8>,
    /// TLV 0x16, LTE RSRP in dBm.
    pub rsrp: Vec<i16>,
}

impl SignalThresholds {
    pub fn encode(&self) -> Result<Vec<u8>, crate::EncodeError> {
        let mut w = TlvWriter::new();
        if !self.rssi.is_empty() {
            w.put_var_array(0x10, &self.rssi, LenPrefix::U8);
        }
        if !self.rsrq.is_empty() {
            w.put_var_array(0x15, &self.rsrq, LenPrefix::U8);
        }
        if !self.rsrp.is_empty() {
            w.put_var_array(0x16, &self.rsrp, LenPrefix::U8);
        }
        w.finish()
    }
}

/// TLV 0x01 of the serving system: registration and attach state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Registration {
    pub state: u8,
    pub cs_attach: u8,
    pub ps_attach: u8,
    /// [`network_type`].
    pub selected_network: u8,
    /// [`radio_interface`] values in use.
    pub radio_interfaces: Vec<i8>,
}

impl Decode for Registration {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Registration {
            state: r.read()?,
            cs_attach: r.read()?,
            ps_attach: r.read()?,
            selected_network: r.read()?,
            radio_interfaces: r.var_array(LenPrefix::U8)?,
        })
    }
}

/// The current PLMN (TLV 0x12): the operator, not the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plmn {
    pub mcc: u16,
    pub mnc: u16,
    /// Operator name as the network sends it; not always UTF-8, decoded
    /// lossily.
    pub description: String,
}

/// Detailed Service Status TLV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetailedStatus {
    /// [`service_status`].
    pub status: u8,
    /// `QmiNasNetworkServiceDomain`: 0 none, 1 CS, 2 PS, 3 CS+PS, 4 camped.
    pub capability: u8,
    pub hdr_status: u8,
    pub hdr_hybrid: bool,
    pub forbidden: bool,
}

/// Get Serving System response or Serving System indication.
///
/// Cell location (LAC, cell id, tracking area code) is [`Sensitive`]:
/// with the PLMN it locates the phone.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServingSystem {
    /// TLV 0x01, mandatory.
    pub registration: Registration,
    /// TLV 0x10, [`roaming`].
    pub roaming: Option<u8>,
    /// TLV 0x11, `QmiNasDataCapability` values.
    pub data_capabilities: Option<Vec<u8>>,
    /// TLV 0x12.
    pub plmn: Option<Plmn>,
    pub detailed_status: Option<DetailedStatus>,
    pub lac: Option<Sensitive<u16>>,
    pub cell_id: Option<Sensitive<u32>>,
    pub lte_tac: Option<Sensitive<u16>>,
    /// TLV 0x27 (indication 0x29): whether [`Plmn::mnc`] has three digits
    /// (so 1 is `001`, not `01`).
    pub mnc_three_digits: Option<bool>,
}

impl ServingSystem {
    /// Parses a Get Serving System response or, if `m` is an indication,
    /// a Serving System indication.
    ///
    /// Only TLV 0x01 (registration) must decode. An optional TLV that
    /// doesn't (a size other than the one libqmi documents, as a newer or
    /// older modem might send) is left out as if absent, so the
    /// registration state still gets through.
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        // (detailed status, LAC, cell id, LTE TAC, MNC PCS digit)
        let (ds, lac, cid, tac, pcs) = match m.msg_type() {
            MessageType::Indication => (0x22, 0x1d, 0x1e, 0x25, 0x29),
            _ => (0x21, 0x1c, 0x1d, 0x24, 0x27),
        };
        fn opt<T>(r: Result<Option<T>, DecodeError>) -> Option<T> {
            r.ok().flatten()
        }
        Ok(ServingSystem {
            registration: m.require(0x01)?,
            roaming: opt(m.get(0x10)),
            data_capabilities: opt(m.decode_tlv(0x11, |r| r.var_array(LenPrefix::U8))),
            plmn: opt(m.decode_tlv(0x12, |r| {
                Ok(Plmn {
                    mcc: r.read()?,
                    mnc: r.read()?,
                    description: String::from_utf8_lossy(r.prefixed_bytes(LenPrefix::U8)?)
                        .into_owned(),
                })
            })),
            detailed_status: opt(m.decode_tlv(ds, |r| {
                Ok(DetailedStatus {
                    status: r.read()?,
                    capability: r.read()?,
                    hdr_status: r.read()?,
                    hdr_hybrid: r.read()?,
                    forbidden: r.read()?,
                })
            })),
            lac: opt(m.get::<u16>(lac)).map(Sensitive::new),
            cell_id: opt(m.get::<u32>(cid)).map(Sensitive::new),
            lte_tac: opt(m.get::<u16>(tac)).map(Sensitive::new),
            // (MCC, MNC, includes PCS digit)
            mnc_three_digits: opt(m.decode_tlv(pcs, |r| {
                let (_, _): (u16, u16) = (r.read()?, r.read()?);
                r.read::<bool>()
            })),
        })
    }
}

/// LTE signal (TLV 0x14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LteSignal {
    /// dBm.
    pub rssi: i8,
    /// dB.
    pub rsrq: i8,
    /// dBm.
    pub rsrp: i16,
    /// 0.1 dB.
    pub snr: i16,
}

/// 5G NR signal (TLV 0x17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NrSignal {
    /// dBm.
    pub rsrp: i16,
    /// 0.1 dB.
    pub snr: i16,
}

/// RSSI (dBm) and Ec/Io (raw, as the modem reports it) for CDMA and
/// WCDMA.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RssiEcio {
    pub rssi: i8,
    pub ecio: i16,
}

/// Get Signal Info response or Signal Info indication (same TLV ids).
/// Only the radio technologies in use are present.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SignalInfo {
    /// TLV 0x10.
    pub cdma: Option<RssiEcio>,
    /// TLV 0x12, RSSI dBm.
    pub gsm_rssi: Option<i8>,
    /// TLV 0x13.
    pub wcdma: Option<RssiEcio>,
    /// TLV 0x14.
    pub lte: Option<LteSignal>,
    /// TLV 0x17.
    pub nr5g: Option<NrSignal>,
    /// TLV 0x18, 5G RSRQ dB.
    pub nr5g_rsrq: Option<i16>,
}

impl SignalInfo {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        let rssi_ecio = |r: &mut Reader<'_>| {
            Ok(RssiEcio {
                rssi: r.read()?,
                ecio: r.read()?,
            })
        };
        Ok(SignalInfo {
            cdma: m.decode_tlv(0x10, rssi_ecio)?,
            gsm_rssi: m.get(0x12)?,
            wcdma: m.decode_tlv(0x13, rssi_ecio)?,
            lte: m.decode_tlv(0x14, |r| {
                Ok(LteSignal {
                    rssi: r.read()?,
                    rsrq: r.read()?,
                    rsrp: r.read()?,
                    snr: r.read()?,
                })
            })?,
            nr5g: m.decode_tlv(0x17, |r| {
                Ok(NrSignal {
                    rsrp: r.read()?,
                    snr: r.read()?,
                })
            })?,
            nr5g_rsrq: m.get(0x18)?,
        })
    }
}

typed_client!(
    /// NAS client. Indications ([`msg::SERVING_SYSTEM`],
    /// [`msg::SIGNAL_INFO`]) arrive on the underlying [`crate::Client`]
    /// after [`Nas::register_indications`].
    Nas,
    crate::service::NAS
);

impl<T: Transport> Nas<T> {
    pub fn register_indications(
        &mut self,
        reg: &IndicationRegistration,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.client
            .call(msg::REGISTER_INDICATIONS, &reg.encode(), timeout)?;
        Ok(())
    }

    /// Sets the Signal Info indication thresholds.
    pub fn config_signal_info(
        &mut self,
        th: &SignalThresholds,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.client
            .call(msg::CONFIG_SIGNAL_INFO, &th.encode()?, timeout)?;
        Ok(())
    }

    pub fn serving_system(&mut self, timeout: Duration) -> Result<ServingSystem, Error> {
        let m = self.client.call(msg::SERVING_SYSTEM, &[], timeout)?;
        Ok(ServingSystem::parse(&m)?)
    }

    pub fn signal_info(&mut self, timeout: Duration) -> Result<SignalInfo, Error> {
        let m = self.client.call(msg::GET_SIGNAL_INFO, &[], timeout)?;
        Ok(SignalInfo::parse(&m)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::testutil::*;
    use crate::Client;

    /// Serving system TLVs shared by the response and the indication.
    fn common() -> Vec<u8> {
        let mut v = vec![
            // 0x01: registered, CS detached, PS attached, 3GPP, [LTE]
            0x01, 6, 0, 1, 2, 1, 2, 1, 8, //
            // 0x10: roaming off
            0x10, 1, 0, 1, //
            // 0x11: data capability [LTE]
            0x11, 2, 0, 1, 11, //
            // 0x12: PLMN 001/01 "Test"
            0x12, 9, 0, 0x01, 0, 0x01, 0, 4,
        ];
        v.extend_from_slice(b"Test");
        v
    }

    #[test]
    fn serving_system_response_and_indication() {
        let mut resp = common();
        resp.extend_from_slice(&[
            0x1c, 2, 0, 0x34, 0x12, // LAC
            0x1d, 4, 0, 1, 2, 3, 4, // cell id
            0x21, 5, 0, 2, 3, 0, 0, 0, // detailed: available, CS+PS
            0x24, 2, 0, 0x78, 0x56, // TAC
            0x27, 5, 0, 0x01, 0, 0x01, 0, 1, // MNC has 3 digits
        ]);
        let mock = service(vec![(msg::SERVING_SYSTEM, resp, vec![])]);
        let mut nas = Nas::new(Client::new(&mock, SERVER));
        let ss = nas.serving_system(T).unwrap();
        assert_eq!(
            ss.registration,
            Registration {
                state: registration_state::REGISTERED,
                cs_attach: attach_state::DETACHED,
                ps_attach: attach_state::ATTACHED,
                selected_network: network_type::THREEGPP,
                radio_interfaces: vec![radio_interface::LTE],
            }
        );
        assert_eq!(ss.roaming, Some(roaming::OFF));
        assert_eq!(ss.data_capabilities, Some(vec![11]));
        assert_eq!(
            ss.plmn,
            Some(Plmn {
                mcc: 1,
                mnc: 1,
                description: "Test".into()
            })
        );
        assert_eq!(
            ss.detailed_status.unwrap().status,
            service_status::AVAILABLE
        );
        assert_eq!(ss.detailed_status.unwrap().capability, 3);
        assert_eq!(*ss.lac.unwrap().expose(), 0x1234);
        assert_eq!(*ss.cell_id.unwrap().expose(), 0x0403_0201);
        assert_eq!(*ss.lte_tac.unwrap().expose(), 0x5678);
        assert_eq!(ss.mnc_three_digits, Some(true));
        let dbg = format!("{ss:?}");
        assert!(!dbg.contains("4660") && !dbg.contains("67305985"));

        // The indication's ids from 0x19 on: 0x1c is the time zone there.
        let mut ind = common();
        ind.extend_from_slice(&[
            0x1c, 1, 0, 0, // universal time (shortened; not decoded)
            0x1d, 2, 0, 0x34, 0x12, // LAC
            0x1e, 4, 0, 1, 2, 3, 4, // cell id
            0x22, 5, 0, 1, 1, 0, 0, 0, // detailed: limited, CS
            0x25, 2, 0, 0x78, 0x56, // TAC
            0x27, 1, 0, 0, // PLMN not changed: not the PCS digit TLV
            0x29, 5, 0, 0x01, 0, 0x01, 0, 0, // MNC has 2 digits
        ]);
        let m = parsed(MessageType::Indication, msg::SERVING_SYSTEM, &ind);
        let si = ServingSystem::parse(&m).unwrap();
        assert_eq!(*si.lac.unwrap().expose(), 0x1234);
        assert_eq!(*si.cell_id.unwrap().expose(), 0x0403_0201);
        assert_eq!(*si.lte_tac.unwrap().expose(), 0x5678);
        assert_eq!(si.detailed_status.unwrap().status, service_status::LIMITED);
        assert_eq!(si.mnc_three_digits, Some(false));

        // An optional TLV of an unexpected size is dropped, the
        // registration state is kept.
        let mut odd = common();
        odd.extend_from_slice(&[0x1c, 3, 0, 0x34, 0x12, 0, 0x21, 4, 0, 2, 3, 0, 0]);
        let m = parsed(MessageType::Response, msg::SERVING_SYSTEM, &odd);
        let ss = ServingSystem::parse(&m).unwrap();
        assert_eq!(ss.registration.state, registration_state::REGISTERED);
        assert_eq!(ss.lac, None);
        assert_eq!(ss.detailed_status, None);
        assert!(ss.plmn.is_some());
    }

    #[test]
    fn serving_system_minimal_and_broken() {
        // Not registered, no radio: only TLV 0x01.
        let m = parsed(
            MessageType::Response,
            msg::SERVING_SYSTEM,
            &[0x01, 5, 0, 0, 0, 0, 0, 0],
        );
        let ss = ServingSystem::parse(&m).unwrap();
        assert_eq!(ss.registration.radio_interfaces, Vec::<i8>::new());
        assert_eq!(ss.plmn, None);
        assert_eq!(ss.lac, None);
        // Missing TLV 0x01.
        let m = parsed(MessageType::Response, msg::SERVING_SYSTEM, &[]);
        assert_eq!(ServingSystem::parse(&m), Err(DecodeError::MissingTlv(0x01)));
        // Radio interface count past the TLV.
        let m = parsed(
            MessageType::Response,
            msg::SERVING_SYSTEM,
            &[0x01, 5, 0, 0, 0, 0, 0, 3],
        );
        assert!(matches!(
            ServingSystem::parse(&m),
            Err(DecodeError::Truncated { .. })
        ));
    }

    #[test]
    fn signal_thresholds_bytes() {
        let th = SignalThresholds {
            rssi: vec![-100, -80],
            rsrq: vec![],
            rsrp: vec![-110, -90],
        };
        assert_eq!(
            th.encode().unwrap(),
            [
                0x10, 3, 0, 2, 0x9c, 0xb0, //
                0x16, 5, 0, 2, 0x92, 0xff, 0xa6, 0xff,
            ]
        );
        let mock = service(vec![(msg::CONFIG_SIGNAL_INFO, vec![], vec![])]);
        let mut nas = Nas::new(Client::new(&mock, SERVER));
        nas.config_signal_info(&th, T).unwrap();
        assert_eq!(sent_payload(&mock, 0).0, msg::CONFIG_SIGNAL_INFO);
    }

    #[test]
    fn signal_info() {
        let tlvs = [
            0x12, 1, 0, 0xb5, // GSM -75
            0x14, 6, 0, 0xc0, 0xf6, 0x9c, 0xff, 0x7b, 0x00, // LTE -64, -10, -100, 12.3 dB
        ];
        let mock = service(vec![(msg::GET_SIGNAL_INFO, tlvs.to_vec(), vec![])]);
        let mut nas = Nas::new(Client::new(&mock, SERVER));
        let s = nas.signal_info(T).unwrap();
        assert_eq!(s.gsm_rssi, Some(-75));
        assert_eq!(
            s.lte,
            Some(LteSignal {
                rssi: -64,
                rsrq: -10,
                rsrp: -100,
                snr: 123
            })
        );
        assert_eq!(s.wcdma, None);
        // The indication has the same layout.
        let m = parsed(MessageType::Indication, msg::SIGNAL_INFO, &tlvs);
        assert_eq!(SignalInfo::parse(&m).unwrap(), s);
    }

    #[test]
    fn register_indications_bytes() {
        let reg = IndicationRegistration {
            serving_system: Some(true),
            signal_info: Some(true),
            system_info: Some(false),
            ..Default::default()
        };
        assert_eq!(reg.encode(), [0x13, 1, 0, 1, 0x18, 1, 0, 0, 0x19, 1, 0, 1]);
        let mock = service(vec![(msg::REGISTER_INDICATIONS, vec![], vec![])]);
        let mut nas = Nas::new(Client::new(&mock, SERVER));
        nas.register_indications(&reg, T).unwrap();
        assert_eq!(
            sent_payload(&mock, 0),
            (msg::REGISTER_INDICATIONS, reg.encode())
        );
    }
}
