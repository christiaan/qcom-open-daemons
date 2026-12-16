// SPDX-License-Identifier: Apache-2.0

//! QMI messages: header, payload, and the standard result TLV.
//!
//! Over QRTR every datagram to or from a QMI service is one message: a
//! 7-byte header (`struct qmi_header` in the kernel's
//! `include/linux/soc/qcom/qmi.h`) followed by the TLV payload:
//!
//! ```text
//! offset 0  type     u8      0 request, 2 response, 4 indication
//! offset 1  txn_id   u16 LE  a response carries its request's txn_id
//! offset 3  msg_id   u16 LE
//! offset 5  msg_len  u16 LE  payload length
//! ```

use crate::tlv::{check_tlvs, Decode, Encode, Reader, TlvIter};
use crate::{DecodeError, EncodeError, Error};
use std::fmt;

/// Size of the QMI header.
pub const HEADER_LEN: usize = 7;

/// Largest QMI message: header plus a payload of 65535 bytes.
pub const MAX_MESSAGE_LEN: usize = HEADER_LEN + u16::MAX as usize;

/// Type of the standard result TLV in every response.
pub const RESULT_TLV: u8 = 0x02;

/// The header's type byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MessageType {
    Request,
    Response,
    Indication,
}

impl MessageType {
    pub const fn to_u8(self) -> u8 {
        match self {
            MessageType::Request => 0,
            MessageType::Response => 2,
            MessageType::Indication => 4,
        }
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(MessageType::Request),
            2 => Some(MessageType::Response),
            4 => Some(MessageType::Indication),
            _ => None,
        }
    }
}

/// The QMI header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub msg_type: MessageType,
    pub txn_id: u16,
    pub msg_id: u16,
    /// Payload length.
    pub msg_len: u16,
}

impl Header {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let t = self.txn_id.to_le_bytes();
        let m = self.msg_id.to_le_bytes();
        let l = self.msg_len.to_le_bytes();
        [self.msg_type.to_u8(), t[0], t[1], m[0], m[1], l[0], l[1]]
    }

    pub fn decode(buf: &[u8]) -> Result<Self, DecodeError> {
        if buf.len() < HEADER_LEN {
            return Err(DecodeError::Truncated {
                needed: HEADER_LEN,
                available: buf.len(),
            });
        }
        let msg_type =
            MessageType::from_u8(buf[0]).ok_or(DecodeError::UnknownMessageType(buf[0]))?;
        let le16 = |i: usize| u16::from_le_bytes([buf[i], buf[i + 1]]);
        Ok(Header {
            msg_type,
            txn_id: le16(1),
            msg_id: le16(3),
            msg_len: le16(5),
        })
    }
}

/// `struct qmi_response_type_v01`: the result TLV (0x02) of every
/// response, two `u16`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResponseResult {
    /// [`result_code::SUCCESS`] or [`result_code::FAILURE`].
    pub result: u16,
    /// One of [`error_code`] when `result` is failure.
    pub error: u16,
}

/// Values of [`ResponseResult::result`] (`QMI_RESULT_*_V01`).
pub mod result_code {
    pub const SUCCESS: u16 = 0;
    pub const FAILURE: u16 = 1;
}

/// Common values of [`ResponseResult::error`] (`QMI_ERR_*_V01` in the
/// kernel's `qmi.h`; the PIN and SIM file ones are libqmi's
/// `QmiProtocolError`). Services define more.
pub mod error_code {
    pub const NONE: u16 = 0;
    pub const MALFORMED_MSG: u16 = 1;
    pub const NO_MEMORY: u16 = 2;
    pub const INTERNAL: u16 = 3;
    pub const CLIENT_IDS_EXHAUSTED: u16 = 5;
    pub const INVALID_PIN_ID: u16 = 11;
    pub const INCORRECT_PIN: u16 = 12;
    /// No call (libqmi `OUT_OF_CALL`).
    pub const OUT_OF_CALL: u16 = 15;
    pub const NO_EFFECT: u16 = 26;
    pub const PIN_BLOCKED: u16 = 35;
    pub const PIN_ALWAYS_BLOCKED: u16 = 36;
    pub const INVALID_ID: u16 = 41;
    pub const INVALID_ARGUMENT: u16 = 48;
    /// libqmi `NO_ENTRY`.
    pub const NO_ENTRY: u16 = 50;
    pub const DEVICE_NOT_READY: u16 = 52;
    pub const ENCODING: u16 = 58;
    /// DMS Set Operating Mode: the modem can't go from its current mode
    /// to the one asked for (libqmi `INVALID_TRANSITION`, 0x3c).
    pub const INVALID_TRANSITION: u16 = 60;
    pub const DISABLED: u16 = 69;
    pub const SIM_FILE_NOT_FOUND: u16 = 80;
    pub const ACCESS_DENIED: u16 = 82;
    pub const INCOMPATIBLE_STATE: u16 = 90;
    pub const NOT_SUPPORTED: u16 = 94;
    pub const PIN_RESTRICTION: u16 = 104;
    pub const PIN2_RESTRICTION: u16 = 105;
}

impl ResponseResult {
    pub const SUCCESS: Self = ResponseResult {
        result: result_code::SUCCESS,
        error: error_code::NONE,
    };

    pub const fn failure(error: u16) -> Self {
        ResponseResult {
            result: result_code::FAILURE,
            error,
        }
    }

    pub const fn is_success(&self) -> bool {
        self.result == result_code::SUCCESS
    }
}

impl Encode for ResponseResult {
    fn encode(&self, out: &mut Vec<u8>) {
        self.result.encode(out);
        self.error.encode(out);
    }
}

impl Decode for ResponseResult {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(ResponseResult {
            result: r.read()?,
            error: r.read()?,
        })
    }
}

/// A QMI message: header and a payload of whole TLVs.
///
/// `Debug` shows the header and each TLV's type and length, never the
/// values: payloads carry IMSIs, numbers, SMS PDUs and positions.
#[derive(Clone, PartialEq, Eq)]
pub struct Message {
    header: Header,
    payload: Vec<u8>,
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct Id(u8);
        impl fmt::Debug for Id {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{:#04x}", self.0)
            }
        }
        struct Tlvs<'a>(&'a Message);
        impl fmt::Debug for Tlvs<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_map()
                    .entries(self.0.tlvs().map(|(t, v)| (Id(t), v.len())))
                    .finish()
            }
        }
        f.debug_struct("Message")
            .field("header", &self.header)
            .field("tlv_lens", &Tlvs(self))
            .finish()
    }
}

impl Message {
    /// Builds a message; `payload` is usually [`crate::TlvWriter::finish`]'s
    /// output.
    pub fn new(
        msg_type: MessageType,
        txn_id: u16,
        msg_id: u16,
        payload: Vec<u8>,
    ) -> Result<Self, EncodeError> {
        if payload.len() > u16::MAX as usize {
            return Err(EncodeError::MessageTooLong { len: payload.len() });
        }
        check_tlvs(&payload).map_err(|_| EncodeError::MalformedPayload)?;
        let header = Header {
            msg_type,
            txn_id,
            msg_id,
            msg_len: payload.len() as u16,
        };
        Ok(Message { header, payload })
    }

    /// Parses a received datagram. Bytes after `msg_len` are ignored; a
    /// payload that isn't a sequence of whole TLVs is an error.
    pub fn parse(buf: &[u8]) -> Result<Self, DecodeError> {
        let header = Header::decode(buf)?;
        let avail = buf.len() - HEADER_LEN;
        let len = header.msg_len as usize;
        if len > avail {
            return Err(DecodeError::Truncated {
                needed: len,
                available: avail,
            });
        }
        let payload = &buf[HEADER_LEN..HEADER_LEN + len];
        check_tlvs(payload)?;
        Ok(Message {
            header,
            payload: payload.to_vec(),
        })
    }

    /// Header and payload, ready to send.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.payload.len());
        out.extend_from_slice(&self.header.encode());
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn msg_type(&self) -> MessageType {
        self.header.msg_type
    }

    pub fn txn_id(&self) -> u16 {
        self.header.txn_id
    }

    pub fn msg_id(&self) -> u16 {
        self.header.msg_id
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// The TLVs in order.
    pub fn tlvs(&self) -> TlvIter<'_> {
        TlvIter::new(&self.payload)
    }

    /// The value of the first TLV of type `tlv_type`.
    pub fn tlv(&self, tlv_type: u8) -> Option<&[u8]> {
        self.tlvs().find(|(t, _)| *t == tlv_type).map(|(_, v)| v)
    }

    /// Decodes TLV `tlv_type` with `f`, which must use every byte of it.
    /// `Ok(None)` if the TLV is absent (optional TLVs).
    pub fn decode_tlv<T>(
        &self,
        tlv_type: u8,
        f: impl FnOnce(&mut Reader<'_>) -> Result<T, DecodeError>,
    ) -> Result<Option<T>, DecodeError> {
        let Some(v) = self.tlv(tlv_type) else {
            return Ok(None);
        };
        let mut r = Reader::new(v);
        let out = f(&mut r)?;
        r.finish()?;
        Ok(Some(out))
    }

    /// Decodes an optional TLV holding one [`Decode`] value.
    pub fn get<T: Decode>(&self, tlv_type: u8) -> Result<Option<T>, DecodeError> {
        self.decode_tlv(tlv_type, |r| r.read())
    }

    /// Decodes a mandatory TLV holding one [`Decode`] value.
    pub fn require<T: Decode>(&self, tlv_type: u8) -> Result<T, DecodeError> {
        self.get(tlv_type)?.ok_or(DecodeError::MissingTlv(tlv_type))
    }

    /// Decodes a string TLV (the whole value is the string).
    pub fn get_str(&self, tlv_type: u8) -> Result<Option<String>, DecodeError> {
        self.tlv(tlv_type)
            .map(|v| String::from_utf8(v.to_vec()).map_err(|_| DecodeError::InvalidUtf8))
            .transpose()
    }

    /// The result TLV (0x02), mandatory in responses.
    pub fn result(&self) -> Result<ResponseResult, DecodeError> {
        self.require(RESULT_TLV)
    }

    /// `Ok` if the result TLV reports success, [`Error::Qmi`] if it reports
    /// failure.
    pub fn check_result(&self) -> Result<(), Error> {
        let r = self.result()?;
        if r.is_success() {
            Ok(())
        } else {
            Err(Error::Qmi(r))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TlvWriter;

    #[test]
    fn debug_hides_tlv_values() {
        let p = TlvWriter::new()
            .put_bytes(0x01, b"204080000000001")
            .put(0x10, &7u8)
            .finish()
            .unwrap();
        let m = Message::new(MessageType::Indication, 0, 0x26, p).unwrap();
        let s = format!("{m:?}");
        assert!(!s.contains("204080") && !s.contains("50, 48"), "{s}");
        assert!(s.contains("0x01: 15") && s.contains("0x10: 1"), "{s}");
    }

    #[test]
    fn header_bytes() {
        let h = Header {
            msg_type: MessageType::Request,
            txn_id: 0x1234,
            msg_id: 0x0020,
            msg_len: 5,
        };
        assert_eq!(h.encode(), [0, 0x34, 0x12, 0x20, 0, 5, 0]);
        assert_eq!(Header::decode(&h.encode()), Ok(h));
        assert_eq!(
            Header::decode(&[2, 0, 0, 0, 0, 0, 0]).unwrap().msg_type,
            MessageType::Response
        );
        assert_eq!(
            Header::decode(&[4, 0, 0, 0, 0, 0, 0]).unwrap().msg_type,
            MessageType::Indication
        );
        assert_eq!(
            Header::decode(&[1, 0, 0, 0, 0, 0, 0]),
            Err(DecodeError::UnknownMessageType(1))
        );
        assert!(matches!(
            Header::decode(&[0; 6]),
            Err(DecodeError::Truncated { .. })
        ));
    }

    #[test]
    fn response_with_result_tlv() {
        let mut w = TlvWriter::new();
        w.put(
            RESULT_TLV,
            &ResponseResult::failure(error_code::NOT_SUPPORTED),
        )
        .put(0x10, &7u32);
        let msg = Message::new(MessageType::Response, 9, 0x22, w.finish().unwrap()).unwrap();
        let bytes = msg.encode();
        assert_eq!(
            bytes,
            [
                2, 9, 0, 0x22, 0, 14, 0, // header
                0x02, 4, 0, 1, 0, 94, 0, // result: failure, NOT_SUPPORTED
                0x10, 4, 0, 7, 0, 0, 0,
            ]
        );
        let back = Message::parse(&bytes).unwrap();
        assert_eq!(back, msg);
        assert_eq!(
            back.result().unwrap(),
            ResponseResult {
                result: 1,
                error: 94
            }
        );
        assert!(matches!(back.check_result(), Err(Error::Qmi(r)) if r.error == 94));
        assert_eq!(back.get::<u32>(0x10), Ok(Some(7)));
        assert_eq!(back.get::<u32>(0x11), Ok(None));
        assert_eq!(
            back.require::<u32>(0x11),
            Err(DecodeError::MissingTlv(0x11))
        );
    }

    #[test]
    fn strict_tlv_length() {
        let mut w = TlvWriter::new();
        w.put_bytes(0x10, &[1, 2, 3])
            .put_bytes(0x11, &[1, 2, 3, 4, 5]);
        let msg = Message::new(MessageType::Indication, 1, 1, w.finish().unwrap()).unwrap();
        assert!(matches!(
            msg.get::<u32>(0x10),
            Err(DecodeError::Truncated { .. })
        ));
        assert_eq!(
            msg.get::<u32>(0x11),
            Err(DecodeError::TrailingBytes { len: 1 })
        );
        assert_eq!(msg.tlv(0x11), Some(&[1, 2, 3, 4, 5][..]));
    }

    #[test]
    fn missing_result_and_strings() {
        let mut w = TlvWriter::new();
        w.put_str(0x01, "fw-1.0");
        let msg = Message::new(MessageType::Response, 1, 1, w.finish().unwrap()).unwrap();
        assert_eq!(msg.result(), Err(DecodeError::MissingTlv(RESULT_TLV)));
        assert_eq!(msg.get_str(0x01), Ok(Some("fw-1.0".to_string())));
    }

    #[test]
    fn parse_rejects_bad_lengths() {
        // msg_len larger than the datagram.
        assert!(matches!(
            Message::parse(&[0, 1, 0, 1, 0, 5, 0, 0x10, 1, 0]),
            Err(DecodeError::Truncated {
                needed: 5,
                available: 3
            })
        ));
        // TLV length past the payload.
        assert!(matches!(
            Message::parse(&[0, 1, 0, 1, 0, 4, 0, 0x10, 2, 0, 9]),
            Err(DecodeError::Truncated { .. })
        ));
        // Trailing bytes after msg_len are ignored.
        let m = Message::parse(&[0, 1, 0, 1, 0, 0, 0, 0xff]).unwrap();
        assert!(m.payload().is_empty());
        // Message::new refuses broken payloads.
        assert_eq!(
            Message::new(MessageType::Request, 1, 1, vec![0x10, 5, 0]),
            Err(EncodeError::MalformedPayload)
        );
    }
}
