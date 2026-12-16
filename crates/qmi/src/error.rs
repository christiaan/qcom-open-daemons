// SPDX-License-Identifier: Apache-2.0

//! Error types.

use crate::guard::Blocked;
use crate::ResponseResult;
use std::fmt;
use std::io;

/// A message or TLV that can't be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    /// A TLV value longer than its 16-bit length field allows.
    TlvTooLong { tlv_type: u8, len: usize },
    /// A payload longer than the header's 16-bit length field allows.
    MessageTooLong { len: usize },
    /// An array or string longer than its count or length prefix allows.
    TooManyElements { len: usize, max: usize },
    /// A payload passed to [`crate::Message::new`] that isn't a sequence of
    /// whole TLVs.
    MalformedPayload,
}

/// Bytes that aren't a valid QMI message, TLV or value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// Fewer bytes than the next field needs.
    Truncated { needed: usize, available: usize },
    /// A header type byte other than request (0), response (2) or
    /// indication (4).
    UnknownMessageType(u8),
    /// A value didn't use all bytes of its TLV.
    TrailingBytes { len: usize },
    /// A mandatory TLV is missing.
    MissingTlv(u8),
    /// A string that isn't UTF-8.
    InvalidUtf8,
}

/// Errors from the client and server.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// No response (or no service) within the timeout.
    Timeout,
    /// The service was withdrawn or its node went away (`DEL_SERVER`,
    /// `BYE` or `DEL_CLIENT` for its address).
    ServiceGone,
    Encode(EncodeError),
    Decode(DecodeError),
    /// The response's result TLV reports failure.
    Qmi(ResponseResult),
    /// The emergency call guard refused the request; it was not sent.
    Blocked(Blocked),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EncodeError::TlvTooLong { tlv_type, len } => {
                write!(f, "TLV 0x{tlv_type:02x} is {len} bytes, more than 65535")
            }
            EncodeError::MessageTooLong { len } => {
                write!(f, "QMI payload is {len} bytes, more than 65535")
            }
            EncodeError::TooManyElements { len, max } => {
                write!(f, "{len} elements, prefix allows {max}")
            }
            EncodeError::MalformedPayload => write!(f, "payload is not a sequence of TLVs"),
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Truncated { needed, available } => {
                write!(f, "truncated: need {needed} bytes, have {available}")
            }
            DecodeError::UnknownMessageType(t) => write!(f, "unknown QMI message type {t}"),
            DecodeError::TrailingBytes { len } => write!(f, "{len} unused bytes after value"),
            DecodeError::MissingTlv(t) => write!(f, "mandatory TLV 0x{t:02x} missing"),
            DecodeError::InvalidUtf8 => write!(f, "string is not UTF-8"),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Timeout => write!(f, "timed out"),
            Error::ServiceGone => write!(f, "QMI service went away"),
            Error::Encode(e) => write!(f, "encode: {e}"),
            Error::Decode(e) => write!(f, "decode: {e}"),
            Error::Qmi(r) => write!(f, "QMI error: result {} error {}", r.result, r.error),
            Error::Blocked(b) => write!(f, "{b}"),
        }
    }
}

impl std::error::Error for EncodeError {}
impl std::error::Error for DecodeError {}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            Error::Encode(e) => Some(e),
            Error::Decode(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<EncodeError> for Error {
    fn from(e: EncodeError) -> Self {
        Error::Encode(e)
    }
}

impl From<DecodeError> for Error {
    fn from(e: DecodeError) -> Self {
        Error::Decode(e)
    }
}
