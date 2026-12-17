// SPDX-License-Identifier: Apache-2.0

//! SMS: `IRadioMessaging` requests mapped to QMI WMS, and WMS's MT
//! messages mapped to `IRadioMessagingIndication`.
//!
//! - Routes ([`routes`]): MT point-to-point messages of every class but 2
//!   are passed through ("transfer only") and acked by the HAL when
//!   Android calls `acknowledgeLastIncomingGsmSms`, as Android expects
//!   (`newSms` ... ack, one at a time). Class 2 (SIM-specific) is stored
//!   on the SIM and announced with `newSmsOnSim`. If the modem refuses
//!   these routes, [`fallback_routes`] store classes 0 and 1 in NV; the
//!   HAL reads, forwards and deletes them, and the modem has acked them
//!   already.
//! - Sending ([`send_payload`], [`send_result`]): Android's SMSC field
//!   (hex, a length byte first, or empty for the SIM's SMSC) and TPDU
//!   (hex) become one PDU as TS 27.005 PDU mode, the SMSC first, which
//!   WMS Raw Send takes in format 6 (GSM/WCDMA point to point).
//! - MT messages: `newSms`/`newSmsStatusReport` want the SMSC address
//!   first, then the TPDU ("The PDU starts with the SMSC address per TS
//!   27.005 (+CMT:)"). On the transfer route WMS gives the bare TPDU and
//!   the address in its own TLV (seen on doha, 2026-12-17), so
//!   [`mt_pdu`] puts them together. A message read from storage is
//!   passed on as it is, with the address in it (not checked on doha).
//!   [`mt_kind`] tells an SMS-DELIVER from an SMS-STATUS-REPORT (TS
//!   23.040 TP-MTI).
//!
//! Privacy: PDUs and SMSC addresses stay [`Sensitive`]; nothing here
//! formats them.
//!
//! Sources: AOSP `hardware/interfaces/radio/aidl` (IRadioMessaging,
//! IRadioMessagingIndication, RadioError), `frameworks/opt/telephony`
//! (RILUtils' GsmSmsMessage, MessagingIndication), libqmi's WMS JSON and
//! enums, oFono's qmimodem `wms.h` (Get/Set SMSC Address), 3GPP TS
//! 23.040, 24.011 and 27.005.

use crate::aidl::radio_error;
use crate::sim::parse_hex;
use qmi::wms::{self, message_class, message_type, receipt_action, storage, Route};
use qmi::{error_code, Sensitive};

/// `RadioError` values for SMS (AIDL `RadioError`).
pub mod error {
    pub const GENERIC_FAILURE: i32 = 2;
    pub const SMS_SEND_FAIL_RETRY: i32 = 10;
    pub const FDN_CHECK_FAILURE: i32 = 14;
    pub const NO_SMS_TO_ACK: i32 = 48;
    pub const INVALID_SMS_FORMAT: i32 = 56;
    pub const INVALID_SMSC_ADDRESS: i32 = 58;
    pub const NOT_PROVISIONED: i32 = 61;
}

/// QMI protocol errors Raw Send answers with (libqmi `QmiProtocolError`).
mod qmi_err {
    pub const NO_NETWORK_FOUND: u16 = 13;
    pub const NOT_PROVISIONED: u16 = 16;
    pub const MISSING_ARGUMENT: u16 = 17;
    pub const NETWORK_NOT_READY: u16 = 53;
    pub const WMS_CAUSE_CODE: u16 = 54;
    pub const NO_RADIO: u16 = 93;
    pub const CARD_CALL_CONTROL_FAILED: u16 = 96;
}

fn route(class: u8, storage: u8, action: u8) -> Route {
    Route {
        message_type: message_type::POINT_TO_POINT,
        message_class: class,
        storage,
        receipt_action: action,
    }
}

/// The routes the HAL asks for: classes 0, 1, 3 and none passed through
/// for the HAL to ack, class 2 stored on the SIM. Status reports are
/// passed through too (Set Routes TLV 0x10).
pub fn routes() -> Vec<Route> {
    let t = |c| route(c, storage::NONE, receipt_action::TRANSFER_ONLY);
    vec![
        t(message_class::CLASS_0),
        t(message_class::CLASS_1),
        route(
            message_class::CLASS_2,
            storage::UIM,
            receipt_action::STORE_AND_NOTIFY,
        ),
        t(message_class::CLASS_3),
        t(message_class::NONE),
    ]
}

/// The routes if the modem refuses [`routes`]: store classes 0 and 1 in
/// NV and notify (the HAL reads and deletes them), class 2 on the SIM.
pub fn fallback_routes() -> Vec<Route> {
    vec![
        route(
            message_class::CLASS_0,
            storage::NV,
            receipt_action::STORE_AND_NOTIFY,
        ),
        route(
            message_class::CLASS_1,
            storage::NV,
            receipt_action::STORE_AND_NOTIFY,
        ),
        route(
            message_class::CLASS_2,
            storage::UIM,
            receipt_action::STORE_AND_NOTIFY,
        ),
    ]
}

/// The PDU for Raw Send from `GsmSmsMessage`: the SMSC field (empty means
/// the SIM's SMSC, sent as a zero length byte), then the TPDU.
/// `INVALID_SMS_FORMAT` for bad hex, an empty TPDU or an SMSC field whose
/// length byte doesn't match it.
pub fn send_payload(smsc_pdu_hex: &str, pdu_hex: &str) -> Result<Sensitive<Vec<u8>>, i32> {
    let mut smsc = if smsc_pdu_hex.is_empty() {
        vec![0]
    } else {
        parse_hex(smsc_pdu_hex).ok_or(error::INVALID_SMS_FORMAT)?
    };
    if smsc.first().map(|&l| l as usize + 1) != Some(smsc.len()) {
        qmi::wipe(&mut smsc);
        return Err(error::INVALID_SMS_FORMAT);
    }
    let Some(mut tpdu) = parse_hex(pdu_hex).filter(|p| !p.is_empty()) else {
        qmi::wipe(&mut smsc);
        return Err(error::INVALID_SMS_FORMAT);
    };
    smsc.append(&mut tpdu);
    Ok(Sensitive::new(smsc))
}

/// `SendSmsResult`'s fields: what `sendSmsResponse` returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendResult {
    /// TP-Message-Reference the modem used (status reports refer to it).
    pub message_ref: i32,
    /// TS 27.005 section 3.2.5 cause (RP cause 0-127, else TP cause), -1
    /// if none.
    pub error_code: i32,
}

/// Maps a Raw Send response to `(RadioError, SendSmsResult)`. A network
/// failure (`WMS_CAUSE_CODE`) marked temporary, or no network or radio
/// yet, answers `SMS_SEND_FAIL_RETRY`, which makes Android try again; a
/// permanent one `GENERIC_FAILURE`.
pub fn send_result(r: &wms::RawSendResponse) -> (i32, SendResult) {
    let error_code = match r.gsm_cause {
        Some(c) if c.rp_cause != 0 => i32::from(c.rp_cause),
        Some(c) if c.tp_cause != 0 => i32::from(c.tp_cause),
        _ => -1,
    };
    let res = SendResult {
        message_ref: r.message_id.map_or(0, i32::from),
        error_code,
    };
    if r.result.is_success() {
        return (
            radio_error::NONE,
            SendResult {
                error_code: -1,
                ..res
            },
        );
    }
    let e = match r.result.error {
        qmi_err::WMS_CAUSE_CODE => match r.delivery_failure_type {
            Some(0) => error::SMS_SEND_FAIL_RETRY,
            _ => error::GENERIC_FAILURE,
        },
        qmi_err::NO_NETWORK_FOUND
        | qmi_err::NETWORK_NOT_READY
        | qmi_err::NO_RADIO
        | error_code::DEVICE_NOT_READY => error::SMS_SEND_FAIL_RETRY,
        error_code::INVALID_ARGUMENT | error_code::ENCODING | qmi_err::MISSING_ARGUMENT => {
            error::INVALID_SMS_FORMAT
        }
        qmi_err::NOT_PROVISIONED => error::NOT_PROVISIONED,
        qmi_err::CARD_CALL_CONTROL_FAILED => error::FDN_CHECK_FAILURE,
        _ => error::GENERIC_FAILURE,
    };
    (e, res)
}

/// The PDU Android takes from a transfer-route message: the SMSC address
/// (TS 24.011 RP address: length, type of address, swapped BCD digits),
/// then `tpdu`. A missing or odd address becomes a zero length byte
/// (unknown), so that the message itself is never lost over it.
pub fn mt_pdu(smsc: Option<&str>, tpdu: &[u8]) -> Sensitive<Vec<u8>> {
    let s = smsc.unwrap_or("").trim_end_matches('\0');
    let (toa, digits) = match s.strip_prefix('+') {
        Some(d) => (0x91, d),
        None => (0x81, s),
    };
    let mut out = Vec::with_capacity(12 + tpdu.len());
    if (1..=20).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
        out.push(1 + digits.len().div_ceil(2) as u8);
        out.push(toa);
        for p in digits.as_bytes().chunks(2) {
            let high = p.get(1).map_or(0xf, |d| d - b'0');
            out.push(high << 4 | (p[0] - b'0'));
        }
    } else {
        out.push(0);
    }
    out.extend_from_slice(tpdu);
    Sensitive::new(out)
}

/// What an MT 3GPP PDU (SMSC address first) is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MtKind {
    /// SMS-DELIVER: `newSms`.
    Deliver,
    /// SMS-STATUS-REPORT: `newSmsStatusReport`.
    StatusReport,
}

/// TP-MTI of the TPDU after the SMSC address (TS 23.040 9.2.3.1): 0
/// SMS-DELIVER, 2 SMS-STATUS-REPORT. `None` for a PDU too short to have a
/// first TPDU octet, or another type (3 is reserved; Android treats it as
/// a DELIVER, so it is passed on as one).
pub fn mt_kind(pdu: &[u8]) -> Option<MtKind> {
    let smsc_len = *pdu.first()? as usize;
    let first = *pdu.get(1 + smsc_len)?;
    match first & 0x03 {
        0 | 3 => Some(MtKind::Deliver),
        2 => Some(MtKind::StatusReport),
        _ => None,
    }
}

/// `SmsAcknowledgeFailCause.MEMORY_CAPACITY_EXCEEDED`.
pub const ACK_MEMORY_EXCEEDED: i32 = 0xd3;

/// The Send Ack 3GPP failure TLV for `acknowledgeLastIncomingGsmSms`:
/// `None` on success; else (RP cause, TP cause): memory capacity
/// exceeded (TS 24.011 RP cause 22, TP-FCS 0xD3), or a protocol error
/// with an unspecified TP cause (RP 111, TP-FCS 0xFF).
pub fn ack_failure(success: bool, cause: i32) -> Option<(u8, u8)> {
    if success {
        None
    } else if cause == ACK_MEMORY_EXCEEDED {
        Some((0x16, 0xd3))
    } else {
        Some((0x6f, 0xff))
    }
}

/// The SMSC address for `getSmscAddressResponse`: the digits, with '+'
/// first when the type of number is international (145, TS 24.008
/// 10.5.4.7) and the modem didn't add it.
pub fn smsc_to_android(a: &wms::SmscAddress) -> Sensitive<String> {
    let d = a.digits.expose().trim();
    if a.type_of_address == "145" && !d.starts_with('+') && !d.is_empty() {
        Sensitive::new(format!("+{d}"))
    } else {
        Sensitive::new(d.to_string())
    }
}

/// `setSmscAddress`'s string to (digits, type of address). Accepts
/// "+31...", "0..." and the TS 27.007 +CSCA form `"+31...",145`.
/// `INVALID_SMSC_ADDRESS` for anything but an optional '+' and 1 to 20
/// digits.
pub fn smsc_from_android(s: &str) -> Result<(Sensitive<String>, &'static str), i32> {
    let s = s.trim();
    let (addr, ty) = match s.rsplit_once(',') {
        Some((a, t)) => (a.trim().trim_matches('"'), Some(t.trim())),
        None => (s.trim_matches('"'), None),
    };
    let digits = addr.strip_prefix('+').unwrap_or(addr);
    if digits.is_empty() || digits.len() > 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(error::INVALID_SMSC_ADDRESS);
    }
    let international = addr.starts_with('+') || ty == Some("145");
    let ty = match ty {
        None | Some("145") | Some("129") => {
            if international {
                "145"
            } else {
                "129"
            }
        }
        Some(_) => return Err(error::INVALID_SMSC_ADDRESS),
    };
    let digits = if international {
        format!("+{digits}")
    } else {
        digits.to_string()
    };
    Ok((Sensitive::new(digits), ty))
}

/// `android.hardware.radio.messaging.GsmBroadcastSmsConfigInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GsmBroadcastConfig {
    pub from_service_id: i32,
    pub to_service_id: i32,
    pub from_code_scheme: i32,
    pub to_code_scheme: i32,
    pub selected: bool,
}

/// Android's cell broadcast ranges as WMS channels (message ids 0 to
/// 0xffff). The data coding scheme ranges have no field in WMS's 3GPP
/// config and are dropped; ranges outside 16 bits are clamped, reversed
/// ones swapped.
pub fn broadcast_channels(cfg: &[GsmBroadcastConfig]) -> Vec<wms::BroadcastChannel> {
    cfg.iter()
        .map(|c| {
            let a = c.from_service_id.clamp(0, 0xffff) as u16;
            let b = c.to_service_id.clamp(0, 0xffff) as u16;
            wms::BroadcastChannel {
                start: a.min(b),
                end: a.max(b),
                selected: c.selected,
            }
        })
        .collect()
}

/// WMS channels back to Android's ranges (all coding schemes, 0-255).
pub fn broadcast_configs(ch: &[wms::BroadcastChannel]) -> Vec<GsmBroadcastConfig> {
    ch.iter()
        .map(|c| GsmBroadcastConfig {
            from_service_id: i32::from(c.start),
            to_service_id: i32::from(c.end),
            from_code_scheme: 0,
            to_code_scheme: 255,
            selected: c.selected,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use qmi::wms::{GsmCause, RawSendResponse};
    use qmi::ResponseResult;

    #[test]
    fn send_payload_joins_smsc_and_tpdu() {
        // Default SMSC: a zero length byte.
        assert_eq!(
            send_payload("", "0100").unwrap().expose(),
            &[0x00, 0x01, 0x00]
        );
        // An SMSC field (made-up number), either hex case.
        assert_eq!(
            send_payload("0791137600000000", "01ab").unwrap().expose(),
            &[7, 0x91, 0x13, 0x76, 0, 0, 0, 0, 0x01, 0xab]
        );
        for (smsc, pdu) in [("", ""), ("", "0g"), ("0791", "01"), ("00", "1")] {
            assert_eq!(
                send_payload(smsc, pdu),
                Err(error::INVALID_SMS_FORMAT),
                "{smsc} {pdu}"
            );
        }
        // Debug shows no bytes.
        assert!(!format!("{:?}", send_payload("", "0111").unwrap()).contains("17"));
    }

    fn resp(result: ResponseResult) -> RawSendResponse {
        RawSendResponse {
            result,
            message_id: None,
            gsm_cause: None,
            delivery_failure_type: None,
        }
    }

    #[test]
    fn send_result_maps() {
        let ok = RawSendResponse {
            message_id: Some(42),
            ..resp(ResponseResult::SUCCESS)
        };
        assert_eq!(
            send_result(&ok),
            (
                radio_error::NONE,
                SendResult {
                    message_ref: 42,
                    error_code: -1
                }
            )
        );
        // Unassigned number (RP cause 1), permanent.
        let perm = RawSendResponse {
            gsm_cause: Some(GsmCause {
                rp_cause: 1,
                tp_cause: 0,
            }),
            delivery_failure_type: Some(1),
            ..resp(ResponseResult::failure(qmi_err::WMS_CAUSE_CODE))
        };
        assert_eq!(
            send_result(&perm),
            (
                error::GENERIC_FAILURE,
                SendResult {
                    message_ref: 0,
                    error_code: 1
                }
            )
        );
        let temp = RawSendResponse {
            gsm_cause: Some(GsmCause {
                rp_cause: 0,
                tp_cause: 0xc0,
            }),
            delivery_failure_type: Some(0),
            ..resp(ResponseResult::failure(qmi_err::WMS_CAUSE_CODE))
        };
        assert_eq!(
            send_result(&temp),
            (
                error::SMS_SEND_FAIL_RETRY,
                SendResult {
                    message_ref: 0,
                    error_code: 0xc0
                }
            )
        );
        for (q, e) in [
            (qmi_err::NETWORK_NOT_READY, error::SMS_SEND_FAIL_RETRY),
            (qmi_err::NO_RADIO, error::SMS_SEND_FAIL_RETRY),
            (error_code::INVALID_ARGUMENT, error::INVALID_SMS_FORMAT),
            (qmi_err::NOT_PROVISIONED, error::NOT_PROVISIONED),
            (qmi_err::CARD_CALL_CONTROL_FAILED, error::FDN_CHECK_FAILURE),
            (error_code::INTERNAL, error::GENERIC_FAILURE),
        ] {
            assert_eq!(send_result(&resp(ResponseResult::failure(q))).0, e, "{q}");
        }
    }

    #[test]
    fn mt_kinds() {
        // SMSC of 7 bytes, then TP-MTI 0 (DELIVER, MMS bit set).
        let mut p = vec![7, 0x91, 1, 2, 3, 4, 5, 6, 0x04, 0x0b];
        assert_eq!(mt_kind(&p), Some(MtKind::Deliver));
        p[8] = 0x06;
        assert_eq!(mt_kind(&p), Some(MtKind::StatusReport));
        p[8] = 0x01;
        assert_eq!(mt_kind(&p), None);
        // No SMSC.
        assert_eq!(mt_kind(&[0, 0x24]), Some(MtKind::Deliver));
        assert_eq!(mt_kind(&[7, 0x91]), None);
        assert_eq!(mt_kind(&[]), None);
    }

    #[test]
    fn ack_causes() {
        assert_eq!(ack_failure(true, 0), None);
        assert_eq!(ack_failure(false, 0xd3), Some((0x16, 0xd3)));
        assert_eq!(ack_failure(false, 0xff), Some((0x6f, 0xff)));
    }

    #[test]
    fn smsc_both_ways() {
        let a = wms::SmscAddress {
            type_of_address: "145".into(),
            digits: Sensitive::new("31600000000".into()),
        };
        assert_eq!(smsc_to_android(&a).expose(), "+31600000000");
        let a = wms::SmscAddress {
            type_of_address: "129".into(),
            digits: Sensitive::new("0600000000".into()),
        };
        assert_eq!(smsc_to_android(&a).expose(), "0600000000");

        let (d, t) = smsc_from_android("+31600000000").unwrap();
        assert_eq!((d.expose().as_str(), t), ("+31600000000", "145"));
        let (d, t) = smsc_from_android("\"+31600000000\",145").unwrap();
        assert_eq!((d.expose().as_str(), t), ("+31600000000", "145"));
        let (d, t) = smsc_from_android("31600000000,145").unwrap();
        assert_eq!((d.expose().as_str(), t), ("+31600000000", "145"));
        let (d, t) = smsc_from_android("0600000000").unwrap();
        assert_eq!((d.expose().as_str(), t), ("0600000000", "129"));
        for bad in ["", "+", "12a", "\"+316\",161", "123456789012345678901"] {
            assert_eq!(
                smsc_from_android(bad).map(|_| ()),
                Err(error::INVALID_SMSC_ADDRESS),
                "{bad}"
            );
        }
    }

    #[test]
    fn broadcast_ranges() {
        let cfg = [
            GsmBroadcastConfig {
                from_service_id: 4370,
                to_service_id: 4383,
                from_code_scheme: 0,
                to_code_scheme: 255,
                selected: true,
            },
            GsmBroadcastConfig {
                from_service_id: 70000,
                to_service_id: 50,
                selected: false,
                ..Default::default()
            },
        ];
        let ch = broadcast_channels(&cfg);
        assert_eq!(
            ch,
            [
                wms::BroadcastChannel {
                    start: 4370,
                    end: 4383,
                    selected: true
                },
                wms::BroadcastChannel {
                    start: 50,
                    end: 0xffff,
                    selected: false
                }
            ]
        );
        assert_eq!(broadcast_configs(&ch[..1]), cfg[..1]);
    }

    #[test]
    fn route_lists() {
        let r = routes();
        assert!(r
            .iter()
            .filter(|r| r.message_class != message_class::CLASS_2)
            .all(
                |r| r.receipt_action == receipt_action::TRANSFER_ONLY && r.storage == storage::NONE
            ));
        assert!(fallback_routes()
            .iter()
            .all(|r| r.receipt_action == receipt_action::STORE_AND_NOTIFY));
    }

    #[test]
    fn mt_pdu_puts_the_smsc_first() {
        let tpdu = [0x04, 0x0b, 0x91];
        assert_eq!(
            mt_pdu(Some("+31600000001"), &tpdu).expose().as_slice(),
            [0x07, 0x91, 0x13, 0x06, 0x00, 0x00, 0x00, 0xf1, 0x04, 0x0b, 0x91]
        );
        assert_eq!(
            mt_pdu(Some("1234"), &tpdu).expose().as_slice(),
            [0x03, 0x81, 0x21, 0x43, 0x04, 0x0b, 0x91]
        );
        for bad in [
            None,
            Some(""),
            Some("+"),
            Some("12a"),
            Some("123456789012345678901"),
        ] {
            assert_eq!(
                mt_pdu(bad, &tpdu).expose().as_slice(),
                [0x00, 0x04, 0x0b, 0x91]
            );
        }
        assert_eq!(
            mt_kind(mt_pdu(Some("+316"), &tpdu).expose()),
            Some(MtKind::Deliver)
        );
    }
}
