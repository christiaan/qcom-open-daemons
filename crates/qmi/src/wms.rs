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
    pub const SEND_ACK: u16 = 0x0037;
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
}
