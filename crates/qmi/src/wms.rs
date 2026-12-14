// SPDX-License-Identifier: Apache-2.0

//! QMI WMS (Wireless Messaging Service, 0x05): SMS as raw PDUs.
//!
//! Message and TLV ids from libqmi's `data/qmi-service-wms.json`; enum
//! values from libqmi's published API documentation. PDUs go in and out
//! as bytes: Android's telephony framework builds and parses them, so
//! nothing here knows the 3GPP TS 23.040 format. PDUs and the SMSC
//! address are [`Sensitive`] (phone numbers and text).

use crate::service::typed_client;
use crate::tlv::{encode_var_array, LenPrefix, Reader};
use crate::{DecodeError, Error, Message, ResponseResult, Sensitive, TlvWriter, Transport};
use std::time::Duration;

/// Message ids.
pub mod msg {
    /// Request (Set Event Report) and indication (Event Report).
    pub const EVENT_REPORT: u16 = 0x0001;
    pub const RAW_SEND: u16 = 0x0020;
    pub const RAW_READ: u16 = 0x0022;
    pub const MODIFY_TAG: u16 = 0x0023;
    pub const DELETE: u16 = 0x0024;
    pub const SET_ROUTES: u16 = 0x0032;
    pub const GET_ROUTES: u16 = 0x0033;
    /// Get and Set SMSC Address aren't in libqmi's JSON (it has only the
    /// SMSC Address indication, 0x0046); ids and layouts from oFono's
    /// `drivers/qmimodem/wms.h`.
    pub const GET_SMSC_ADDRESS: u16 = 0x0034;
    pub const SET_SMSC_ADDRESS: u16 = 0x0035;
    pub const SEND_ACK: u16 = 0x0037;
    pub const SET_BROADCAST_ACTIVATION: u16 = 0x003c;
    pub const SET_BROADCAST_CONFIG: u16 = 0x003d;
    pub const GET_BROADCAST_CONFIG: u16 = 0x003e;
}

/// `QmiWmsMessageFormat`.
pub mod format {
    pub const CDMA: u8 = 0x00;
    /// 3GPP point-to-point (ordinary SMS).
    pub const GSM_WCDMA_POINT_TO_POINT: u8 = 0x06;
    pub const GSM_WCDMA_BROADCAST: u8 = 0x07;
    pub const MWI: u8 = 0x08;
}

/// `QmiWmsStorageType`.
pub mod storage {
    pub const UIM: u8 = 0;
    pub const NV: u8 = 1;
    pub const NONE: u8 = 0xff;
}

/// `QmiWmsMessageType` (routes).
pub mod message_type {
    pub const POINT_TO_POINT: u8 = 0;
}

/// `QmiWmsMessageClass` (routes).
pub mod message_class {
    pub const CLASS_0: u8 = 0;
    pub const CLASS_1: u8 = 1;
    pub const CLASS_2: u8 = 2;
    pub const CLASS_3: u8 = 3;
    pub const NONE: u8 = 4;
    pub const CDMA: u8 = 5;
}

/// `QmiWmsReceiptAction`: what the modem does with an MT message of a
/// route.
pub mod receipt_action {
    pub const DISCARD: u8 = 0;
    /// Store in the route's storage, then Event Report TLV 0x10.
    pub const STORE_AND_NOTIFY: u8 = 1;
    /// Event Report TLV 0x11; the client sends [`super::msg::SEND_ACK`].
    pub const TRANSFER_ONLY: u8 = 2;
    /// Event Report TLV 0x11; the modem acks by itself.
    pub const TRANSFER_AND_ACK: u8 = 3;
}

/// `QmiWmsTransferIndication` (Set Routes TLV 0x10).
pub mod transfer_indication {
    /// Status reports go to the client like MT messages.
    pub const CLIENT: u8 = 1;
}

/// `QmiWmsMessageMode`.
pub mod mode {
    pub const CDMA: u8 = 0;
    pub const GSM_WCDMA: u8 = 1;
}

/// `QmiWmsMessageProtocol` (Send Ack).
pub mod protocol {
    pub const CDMA: u8 = 0;
    pub const WCDMA: u8 = 1;
}

/// `QmiWmsAckIndicator`: whether the client must send [`msg::SEND_ACK`].
pub mod ack_indicator {
    pub const SEND: u8 = 0;
    pub const DO_NOT_SEND: u8 = 1;
}

/// `QmiWmsMessageTagType`.
pub mod tag {
    pub const MT_READ: u8 = 0;
    pub const MT_NOT_READ: u8 = 1;
    pub const MO_SENT: u8 = 2;
    pub const MO_NOT_SENT: u8 = 3;
}

/// Set Event Report request: TLV 0x10, report new MT messages.
pub fn set_event_report_request(new_mt_message: bool) -> Vec<u8> {
    TlvWriter::new()
        .put(0x10, &new_mt_message)
        .finish()
        .expect("one byte")
}

/// An MT message the modem stored (TLV 0x10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredMessage {
    /// [`storage`].
    pub storage: u8,
    pub index: u32,
}

/// An MT message the modem passed through without storing it (TLV 0x11,
/// route "transfer only"). Answer with [`Wms::send_ack`] when
/// `ack_indicator` is [`ack_indicator::SEND`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferredMessage {
    pub ack_indicator: u8,
    pub transaction_id: u32,
    /// [`format`].
    pub format: u8,
    pub pdu: Sensitive<Vec<u8>>,
}

/// Event Report indication.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventReport {
    pub stored: Option<StoredMessage>,
    pub transferred: Option<TransferredMessage>,
    /// TLV 0x12, [`mode`].
    pub message_mode: Option<u8>,
    /// TLV 0x15.
    pub smsc_address: Option<Sensitive<String>>,
    /// TLV 0x16: the message came over IMS.
    pub sms_on_ims: Option<bool>,
}

impl EventReport {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(EventReport {
            stored: m.decode_tlv(0x10, |r| {
                Ok(StoredMessage {
                    storage: r.read()?,
                    index: r.read()?,
                })
            })?,
            transferred: m.decode_tlv(0x11, |r| {
                Ok(TransferredMessage {
                    ack_indicator: r.read()?,
                    transaction_id: r.read()?,
                    format: r.read()?,
                    pdu: Sensitive::new(r.prefixed_bytes(LenPrefix::U16)?.to_vec()),
                })
            })?,
            message_mode: m.get(0x12)?,
            smsc_address: m
                .decode_tlv(0x15, |r| Ok(r.lossy_string()))?
                .map(Sensitive::new),
            sms_on_ims: m.get(0x16)?,
        })
    }
}

/// Raw Send request. `Debug` shows the PDU's length only: it holds the
/// recipient's number and the text.
#[derive(Clone, PartialEq, Eq)]
pub struct RawSend<'a> {
    /// [`format`].
    pub format: u8,
    /// For 3GPP the PDU as in 3GPP TS 27.005 PDU mode, SMSC address first
    /// (a zero length byte means the SIM's SMSC) (to check on the phone).
    pub pdu: &'a [u8],
    /// TLV 0x12, GSM/WCDMA link timer in seconds (keeps the link up for
    /// more messages).
    pub link_timer: Option<u8>,
    /// TLV 0x13.
    pub sms_on_ims: Option<bool>,
}

impl std::fmt::Debug for RawSend<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawSend")
            .field("format", &self.format)
            .field("pdu_len", &self.pdu.len())
            .field("link_timer", &self.link_timer)
            .field("sms_on_ims", &self.sms_on_ims)
            .finish()
    }
}

impl RawSend<'_> {
    pub fn encode(&self) -> Result<Vec<u8>, crate::EncodeError> {
        let mut w = TlvWriter::new();
        w.put_with(0x01, |out| {
            out.push(self.format);
            encode_var_array(out, self.pdu, LenPrefix::U16)
        });
        if let Some(t) = self.link_timer {
            w.put(0x12, &t);
        }
        if let Some(v) = self.sms_on_ims {
            w.put(0x13, &v);
        }
        w.finish()
    }
}

/// GSM/WCDMA failure causes (TS 24.011 RP cause, TS 23.040 TP cause).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GsmCause {
    pub rp_cause: u16,
    pub tp_cause: u8,
}

/// Raw Send response. Unlike the other typed calls, a failure result is
/// returned here, not as [`Error::Qmi`], because the cause TLVs come with
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawSendResponse {
    pub result: ResponseResult,
    /// TLV 0x01, the message reference.
    pub message_id: Option<u16>,
    /// TLV 0x12.
    pub gsm_cause: Option<GsmCause>,
    /// TLV 0x13: 0 temporary, 1 permanent.
    pub delivery_failure_type: Option<u8>,
}

impl RawSendResponse {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(RawSendResponse {
            result: m.result()?,
            message_id: m.get(0x01)?,
            gsm_cause: m.decode_tlv(0x12, |r| {
                Ok(GsmCause {
                    rp_cause: r.read()?,
                    tp_cause: r.read()?,
                })
            })?,
            delivery_failure_type: m.get(0x13)?,
        })
    }
}

/// Raw Read request.
pub fn raw_read_request(storage: u8, index: u32, mode: Option<u8>) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put_with(0x01, |out| {
        out.push(storage);
        out.extend_from_slice(&index.to_le_bytes());
        Ok(())
    });
    if let Some(m) = mode {
        w.put(0x10, &m);
    }
    w.finish().expect("small fixed-size TLVs")
}

/// Raw Read response, TLV 0x01.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMessage {
    /// [`tag`].
    pub tag: u8,
    /// [`format`].
    pub format: u8,
    pub pdu: Sensitive<Vec<u8>>,
}

impl RawMessage {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        m.decode_tlv(0x01, |r: &mut Reader<'_>| {
            Ok(RawMessage {
                tag: r.read()?,
                format: r.read()?,
                pdu: Sensitive::new(r.prefixed_bytes(LenPrefix::U16)?.to_vec()),
            })
        })?
        .ok_or(DecodeError::MissingTlv(0x01))
    }
}

/// Send Ack request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendAck {
    /// From [`TransferredMessage::transaction_id`].
    pub transaction_id: u32,
    /// [`protocol`].
    pub protocol: u8,
    pub success: bool,
    /// TLV 0x11, `(RP cause, TP cause)` when `success` is false (3GPP).
    pub gsm_failure: Option<(u8, u8)>,
    /// TLV 0x12.
    pub sms_on_ims: Option<bool>,
}

impl SendAck {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = TlvWriter::new();
        w.put_with(0x01, |out| {
            out.extend_from_slice(&self.transaction_id.to_le_bytes());
            out.push(self.protocol);
            out.push(self.success as u8);
            Ok(())
        });
        if let Some((rp, tp)) = self.gsm_failure {
            w.put(0x11, &[rp, tp]);
        }
        if let Some(v) = self.sms_on_ims {
            w.put(0x12, &v);
        }
        w.finish().expect("small fixed-size TLVs")
    }
}

/// One entry of the route list (Set Routes / Get Routes TLV 0x01).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    /// [`message_type`].
    pub message_type: u8,
    /// [`message_class`].
    pub message_class: u8,
    /// [`storage`].
    pub storage: u8,
    /// [`receipt_action`].
    pub receipt_action: u8,
}

/// Set Routes request: the route list, and TLV 0x10 when status reports
/// are to reach the client ([`transfer_indication::CLIENT`]).
pub fn set_routes_request(routes: &[Route], status_reports_to_client: bool) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put_with(0x01, |out| {
        let n = u16::try_from(routes.len()).map_err(|_| crate::EncodeError::TooManyElements {
            len: routes.len(),
            max: 65535,
        })?;
        out.extend_from_slice(&n.to_le_bytes());
        for r in routes {
            out.extend_from_slice(&[r.message_type, r.message_class, r.storage, r.receipt_action]);
        }
        Ok(())
    });
    if status_reports_to_client {
        w.put(0x10, &transfer_indication::CLIENT);
    }
    w.finish().expect("a short route list")
}

/// Get Routes response.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Routes {
    pub routes: Vec<Route>,
    /// TLV 0x10, [`transfer_indication`].
    pub transfer_status_report: Option<u8>,
}

impl Routes {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        let routes = m
            .decode_tlv(0x01, |r| {
                let n: u16 = r.read()?;
                (0..n)
                    .map(|_| {
                        Ok(Route {
                            message_type: r.read()?,
                            message_class: r.read()?,
                            storage: r.read()?,
                            receipt_action: r.read()?,
                        })
                    })
                    .collect::<Result<Vec<_>, DecodeError>>()
            })?
            .unwrap_or_default();
        Ok(Routes {
            routes,
            transfer_status_report: m.get(0x10)?,
        })
    }
}

/// The SMSC address (Get SMSC Address TLV 0x01): the TS 24.008 type of
/// number as three decimal digits ("145" international, "129" unknown)
/// and the digits as ASCII, maybe with a leading '+'.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmscAddress {
    pub type_of_address: String,
    pub digits: Sensitive<String>,
}

impl SmscAddress {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        m.decode_tlv(0x01, |r| {
            let ty = String::from_utf8_lossy(r.bytes(3)?).into_owned();
            let digits = String::from_utf8_lossy(r.prefixed_bytes(LenPrefix::U8)?).into_owned();
            Ok(SmscAddress {
                type_of_address: ty.trim_end_matches('\0').to_string(),
                digits: Sensitive::new(digits),
            })
        })?
        .ok_or(DecodeError::MissingTlv(0x01))
    }
}

/// Set SMSC Address request: TLV 0x01 the address (ASCII digits, maybe
/// '+' first), TLV 0x10 the type of address ("145", "129"), both plain
/// strings filling their TLV.
pub fn set_smsc_address_request(digits: &str, type_of_address: Option<&str>) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put_str(0x01, digits);
    if let Some(t) = type_of_address {
        w.put_str(0x10, t);
    }
    w.finish().expect("a short address")
}

/// Delete request: the storage, optionally one index, a tag (all
/// messages with that tag) and the message mode.
pub fn delete_request(
    storage: u8,
    index: Option<u32>,
    tag: Option<u8>,
    mode: Option<u8>,
) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put(0x01, &storage);
    if let Some(i) = index {
        w.put(0x10, &i);
    }
    if let Some(t) = tag {
        w.put(0x11, &t);
    }
    if let Some(m) = mode {
        w.put(0x12, &m);
    }
    w.finish().expect("small fixed-size TLVs")
}

/// Modify Tag request: marks a stored message ([`tag`]).
pub fn modify_tag_request(storage: u8, index: u32, new_tag: u8, mode: Option<u8>) -> Vec<u8> {
    let mut w = TlvWriter::new();
    w.put_with(0x01, |out| {
        out.push(storage);
        out.extend_from_slice(&index.to_le_bytes());
        out.push(new_tag);
        Ok(())
    });
    if let Some(m) = mode {
        w.put(0x10, &m);
    }
    w.finish().expect("small fixed-size TLVs")
}

/// A cell broadcast message id range (3GPP TS 23.041 message
/// identifiers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BroadcastChannel {
    pub start: u16,
    pub end: u16,
    pub selected: bool,
}

fn put_channels(out: &mut Vec<u8>, ch: &[BroadcastChannel]) -> Result<(), crate::EncodeError> {
    let n = u16::try_from(ch.len()).map_err(|_| crate::EncodeError::TooManyElements {
        len: ch.len(),
        max: 65535,
    })?;
    out.extend_from_slice(&n.to_le_bytes());
    for c in ch {
        out.extend_from_slice(&c.start.to_le_bytes());
        out.extend_from_slice(&c.end.to_le_bytes());
        out.push(c.selected as u8);
    }
    Ok(())
}

/// Set Broadcast Config request ([`mode`], channels).
pub fn set_broadcast_config_request(
    mode: u8,
    channels: &[BroadcastChannel],
) -> Result<Vec<u8>, crate::EncodeError> {
    let mut w = TlvWriter::new();
    w.put(0x01, &mode);
    w.put_with(0x10, |out| put_channels(out, channels));
    w.finish()
}

/// Set Broadcast Activation request.
pub fn set_broadcast_activation_request(mode: u8, activate: bool) -> Vec<u8> {
    TlvWriter::new()
        .put(0x01, &[mode, activate as u8])
        .finish()
        .expect("two bytes")
}

/// Get Broadcast Config response, TLV 0x10.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BroadcastConfig {
    pub activated: bool,
    pub channels: Vec<BroadcastChannel>,
}

impl BroadcastConfig {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(m.decode_tlv(0x10, |r| {
            let activated: bool = r.read()?;
            let n: u16 = r.read()?;
            let channels = (0..n)
                .map(|_| {
                    Ok(BroadcastChannel {
                        start: r.read()?,
                        end: r.read()?,
                        selected: r.read()?,
                    })
                })
                .collect::<Result<Vec<_>, DecodeError>>()?;
            Ok(BroadcastConfig {
                activated,
                channels,
            })
        })?
        .unwrap_or_default())
    }
}

typed_client!(
    /// WMS client. [`msg::EVENT_REPORT`] indications (parse with
    /// [`EventReport::parse`]) arrive on the underlying [`crate::Client`]
    /// after [`Wms::set_event_report`].
    Wms,
    crate::service::WMS
);

impl<T: Transport> Wms<T> {
    /// Turns new-MT-message indications on or off.
    pub fn set_event_report(
        &mut self,
        new_mt_message: bool,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.client.call(
            msg::EVENT_REPORT,
            &set_event_report_request(new_mt_message),
            timeout,
        )?;
        Ok(())
    }

    /// Sends an SMS. See [`RawSendResponse`]: a QMI failure is in its
    /// `result`, not an error.
    pub fn raw_send(
        &mut self,
        req: &RawSend<'_>,
        timeout: Duration,
    ) -> Result<RawSendResponse, Error> {
        let m = self
            .client
            .request(msg::RAW_SEND, &req.encode()?, timeout)?;
        Ok(RawSendResponse::parse(&m)?)
    }

    /// Reads a stored message.
    pub fn raw_read(
        &mut self,
        storage: u8,
        index: u32,
        mode: Option<u8>,
        timeout: Duration,
    ) -> Result<RawMessage, Error> {
        let m = self.client.call(
            msg::RAW_READ,
            &raw_read_request(storage, index, mode),
            timeout,
        )?;
        Ok(RawMessage::parse(&m)?)
    }

    pub fn send_ack(&mut self, ack: &SendAck, timeout: Duration) -> Result<(), Error> {
        self.client.call(msg::SEND_ACK, &ack.encode(), timeout)?;
        Ok(())
    }

    pub fn set_routes(
        &mut self,
        routes: &[Route],
        status_reports_to_client: bool,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.client.call(
            msg::SET_ROUTES,
            &set_routes_request(routes, status_reports_to_client),
            timeout,
        )?;
        Ok(())
    }

    pub fn routes(&mut self, timeout: Duration) -> Result<Routes, Error> {
        let m = self.client.call(msg::GET_ROUTES, &[], timeout)?;
        Ok(Routes::parse(&m)?)
    }

    pub fn smsc_address(&mut self, timeout: Duration) -> Result<SmscAddress, Error> {
        let m = self.client.call(msg::GET_SMSC_ADDRESS, &[], timeout)?;
        Ok(SmscAddress::parse(&m)?)
    }

    pub fn set_smsc_address(
        &mut self,
        digits: &str,
        type_of_address: Option<&str>,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.client.call(
            msg::SET_SMSC_ADDRESS,
            &set_smsc_address_request(digits, type_of_address),
            timeout,
        )?;
        Ok(())
    }

    /// Deletes one stored message.
    pub fn delete(
        &mut self,
        storage: u8,
        index: u32,
        mode: Option<u8>,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.client.call(
            msg::DELETE,
            &delete_request(storage, Some(index), None, mode),
            timeout,
        )?;
        Ok(())
    }

    pub fn set_broadcast_config(
        &mut self,
        mode: u8,
        channels: &[BroadcastChannel],
        timeout: Duration,
    ) -> Result<(), Error> {
        self.client.call(
            msg::SET_BROADCAST_CONFIG,
            &set_broadcast_config_request(mode, channels)?,
            timeout,
        )?;
        Ok(())
    }

    pub fn set_broadcast_activation(
        &mut self,
        mode: u8,
        activate: bool,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.client.call(
            msg::SET_BROADCAST_ACTIVATION,
            &set_broadcast_activation_request(mode, activate),
            timeout,
        )?;
        Ok(())
    }

    pub fn broadcast_config(
        &mut self,
        mode: u8,
        timeout: Duration,
    ) -> Result<BroadcastConfig, Error> {
        let req = TlvWriter::new().put(0x01, &mode).finish()?;
        let m = self.client.call(msg::GET_BROADCAST_CONFIG, &req, timeout)?;
        Ok(BroadcastConfig::parse(&m)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::testutil::*;
    use crate::{Client, MessageType, RESULT_TLV};

    // Made-up bytes standing in for PDUs; not real messages.
    const PDU: [u8; 5] = [0x00, 0x11, 0x22, 0x33, 0x44];

    #[test]
    fn raw_send_bytes_and_cause() {
        let req = RawSend {
            format: format::GSM_WCDMA_POINT_TO_POINT,
            pdu: &PDU,
            link_timer: None,
            sms_on_ims: Some(false),
        };
        assert_eq!(
            req.encode().unwrap(),
            [
                0x01, 8, 0, 0x06, 5, 0, 0x00, 0x11, 0x22, 0x33, 0x44, //
                0x13, 1, 0, 0,
            ]
        );
        let dbg = format!("{req:?}");
        assert!(
            dbg.contains("pdu_len: 5") && !dbg.contains("17, 34"),
            "{dbg}"
        );

        let mock = crate::transport::mock::Mock::default();
        mock.respond_with(|_, req| {
            let h = crate::message::Header::decode(req).unwrap();
            let p = TlvWriter::new()
                .put(RESULT_TLV, &ResponseResult::failure(0x24))
                .put(0x12, &[0x2a_u8, 0x00, 0x00])
                .put(0x13, &1u8)
                .finish()
                .unwrap();
            vec![(
                SERVER,
                Message::new(MessageType::Response, h.txn_id, h.msg_id, p)
                    .unwrap()
                    .encode(),
            )]
        });
        let mut wms = Wms::new(Client::new(&mock, SERVER));
        let r = wms.raw_send(&req, T).unwrap();
        assert!(!r.result.is_success());
        assert_eq!(
            r.gsm_cause,
            Some(GsmCause {
                rp_cause: 0x2a,
                tp_cause: 0
            })
        );
        assert_eq!(r.delivery_failure_type, Some(1));
        assert_eq!(r.message_id, None);
    }

    #[test]
    fn event_report_and_ack() {
        let mut tlvs = vec![0x11, 13, 0, ack_indicator::SEND, 7, 0, 0, 0, 0x06, 5, 0];
        tlvs.extend_from_slice(&PDU);
        tlvs.extend_from_slice(&[0x12, 1, 0, 1, 0x16, 1, 0, 0]);
        let m = parsed(MessageType::Indication, msg::EVENT_REPORT, &tlvs);
        let ev = EventReport::parse(&m).unwrap();
        let t = ev.transferred.as_ref().unwrap();
        assert_eq!((t.ack_indicator, t.transaction_id, t.format), (0, 7, 6));
        assert_eq!(t.pdu.expose(), &PDU);
        assert_eq!(ev.message_mode, Some(mode::GSM_WCDMA));
        assert_eq!(ev.sms_on_ims, Some(false));
        assert_eq!(ev.stored, None);
        // The PDU (whose second byte is 17) is not in the debug output.
        assert!(!format!("{ev:?}").contains("17"));

        let stored = parsed(
            MessageType::Indication,
            msg::EVENT_REPORT,
            &[0x10, 5, 0, storage::NV, 3, 0, 0, 0],
        );
        assert_eq!(
            EventReport::parse(&stored).unwrap().stored,
            Some(StoredMessage {
                storage: storage::NV,
                index: 3
            })
        );

        let ack = SendAck {
            transaction_id: 7,
            protocol: protocol::WCDMA,
            success: false,
            gsm_failure: Some((0x6f, 0xff)),
            sms_on_ims: None,
        };
        assert_eq!(
            ack.encode(),
            [0x01, 6, 0, 7, 0, 0, 0, 1, 0, 0x11, 2, 0, 0x6f, 0xff]
        );
    }

    #[test]
    fn client_calls() {
        let mut read = vec![
            0x01,
            9,
            0,
            tag::MT_NOT_READ,
            format::GSM_WCDMA_POINT_TO_POINT,
            5,
            0,
        ];
        read.extend_from_slice(&PDU);
        let mock = service(vec![
            (msg::EVENT_REPORT, vec![], vec![]),
            (msg::RAW_READ, read, vec![]),
            (msg::SEND_ACK, vec![], vec![]),
        ]);
        let mut wms = Wms::new(Client::new(&mock, SERVER));
        wms.set_event_report(true, T).unwrap();
        assert_eq!(
            sent_payload(&mock, 0),
            (msg::EVENT_REPORT, vec![0x10, 1, 0, 1])
        );
        let r = wms
            .raw_read(storage::UIM, 2, Some(mode::GSM_WCDMA), T)
            .unwrap();
        assert_eq!((r.tag, r.format), (tag::MT_NOT_READ, 6));
        assert_eq!(r.pdu.expose(), &PDU);
        assert_eq!(
            sent_payload(&mock, 1),
            (
                msg::RAW_READ,
                vec![0x01, 5, 0, 0, 2, 0, 0, 0, 0x10, 1, 0, 1]
            )
        );
        let ack = SendAck {
            transaction_id: 1,
            protocol: protocol::WCDMA,
            success: true,
            gsm_failure: None,
            sms_on_ims: None,
        };
        wms.send_ack(&ack, T).unwrap();
    }

    #[test]
    fn routes_bytes_and_parse() {
        let routes = [
            Route {
                message_type: message_type::POINT_TO_POINT,
                message_class: message_class::CLASS_0,
                storage: storage::NONE,
                receipt_action: receipt_action::TRANSFER_ONLY,
            },
            Route {
                message_type: message_type::POINT_TO_POINT,
                message_class: message_class::CLASS_2,
                storage: storage::UIM,
                receipt_action: receipt_action::STORE_AND_NOTIFY,
            },
        ];
        let req = set_routes_request(&routes, true);
        assert_eq!(
            req,
            [
                0x01, 10, 0, 2, 0, 0, 0, 0xff, 2, 0, 2, 0, 1, //
                0x10, 1, 0, 1,
            ]
        );
        let m = parsed(MessageType::Response, msg::GET_ROUTES, &req);
        let r = Routes::parse(&m).unwrap();
        assert_eq!(r.routes, routes);
        assert_eq!(r.transfer_status_report, Some(transfer_indication::CLIENT));
    }

    #[test]
    fn smsc_address_get_and_set() {
        // Made-up number.
        let mut t = vec![0x01, 3 + 1 + 12, 0];
        t.extend_from_slice(b"145");
        t.push(12);
        t.extend_from_slice(b"+31600000000");
        let m = parsed(MessageType::Response, msg::GET_SMSC_ADDRESS, &t);
        let a = SmscAddress::parse(&m).unwrap();
        assert_eq!(a.type_of_address, "145");
        assert_eq!(a.digits.expose(), "+31600000000");
        assert!(!format!("{a:?}").contains("316"));
        assert_eq!(
            set_smsc_address_request("+3160", Some("145")),
            [0x01, 5, 0, b'+', b'3', b'1', b'6', b'0', 0x10, 3, 0, b'1', b'4', b'5']
        );
        assert_eq!(
            set_smsc_address_request("0612", None),
            [0x01, 4, 0, b'0', b'6', b'1', b'2']
        );
    }

    #[test]
    fn delete_tag_and_broadcast_bytes() {
        assert_eq!(
            delete_request(storage::NV, Some(3), None, Some(mode::GSM_WCDMA)),
            [0x01, 1, 0, 1, 0x10, 4, 0, 3, 0, 0, 0, 0x12, 1, 0, 1]
        );
        assert_eq!(
            modify_tag_request(storage::UIM, 2, tag::MT_READ, None),
            [0x01, 6, 0, 0, 2, 0, 0, 0, 0]
        );
        let ch = [BroadcastChannel {
            start: 4370,
            end: 4383,
            selected: true,
        }];
        let req = set_broadcast_config_request(mode::GSM_WCDMA, &ch).unwrap();
        assert_eq!(
            req,
            [0x01, 1, 0, 1, 0x10, 7, 0, 1, 0, 0x12, 0x11, 0x1f, 0x11, 1]
        );
        assert_eq!(
            set_broadcast_activation_request(mode::GSM_WCDMA, true),
            [0x01, 2, 0, 1, 1]
        );
        let m = parsed(
            MessageType::Response,
            msg::GET_BROADCAST_CONFIG,
            &[0x10, 8, 0, 1, 1, 0, 0x12, 0x11, 0x1f, 0x11, 1],
        );
        assert_eq!(
            BroadcastConfig::parse(&m).unwrap(),
            BroadcastConfig {
                activated: true,
                channels: ch.to_vec()
            }
        );
    }
}
