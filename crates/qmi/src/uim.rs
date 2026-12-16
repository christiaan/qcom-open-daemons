// SPDX-License-Identifier: Apache-2.0

//! QMI UIM (User Identity Module service, 0x0b): card and application
//! status and its indication, provisioning session activation (Change
//! Provisioning Session), elementary file reads (Read Transparent, Read
//! Record, Get File Attributes), PIN operations (Verify, Unblock, Change,
//! Set PIN Protection) and logical channels (Open Logical Channel, Send
//! APDU, Logical Channel to close).
//!
//! Message and TLV ids from libqmi's `data/qmi-service-uim.json`; enum
//! values from libqmi's published API documentation. Card status holds no
//! personal data. File contents can (EF ICCID, EF IMSI, phone book), so
//! they decode to [`Sensitive`]; PINs and PUKs only exist as [`Pin`],
//! whose `Debug` shows nothing, and the request payloads carrying them are
//! [`Sensitive`] too.

use crate::service::typed_client;
use crate::tlv::{encode_string, LenPrefix, Reader};
use crate::{
    Decode, DecodeError, Encode, EncodeError, Error, Message, ResponseResult, Sensitive, TlvWriter,
    Transport,
};
use std::fmt;
use std::time::Duration;

/// Message ids.
pub mod msg {
    pub const READ_TRANSPARENT: u16 = 0x0020;
    pub const READ_RECORD: u16 = 0x0021;
    pub const GET_FILE_ATTRIBUTES: u16 = 0x0024;
    pub const SET_PIN_PROTECTION: u16 = 0x0025;
    pub const VERIFY_PIN: u16 = 0x0026;
    pub const UNBLOCK_PIN: u16 = 0x0027;
    pub const CHANGE_PIN: u16 = 0x0028;
    pub const REGISTER_EVENTS: u16 = 0x002e;
    pub const GET_CARD_STATUS: u16 = 0x002f;
    pub const CHANGE_PROVISIONING_SESSION: u16 = 0x0038;
    pub const SEND_APDU: u16 = 0x003b;
    /// Closes a logical channel (opening has its own message).
    pub const LOGICAL_CHANNEL: u16 = 0x003f;
    pub const OPEN_LOGICAL_CHANNEL: u16 = 0x0042;
    /// Indication.
    pub const CARD_STATUS: u16 = 0x0032;
}

/// Register Events mask bits (`QmiUimEventRegistrationFlag`).
pub mod event {
    pub const CARD_STATUS: u32 = 1 << 0;
    pub const SAP_CONNECTION: u32 = 1 << 1;
    pub const EXTENDED_CARD_STATUS: u32 = 1 << 2;
}

/// `QmiUimCardState`.
pub mod card_state {
    pub const ABSENT: u8 = 0;
    pub const PRESENT: u8 = 1;
    pub const ERROR: u8 = 2;

    pub fn name(v: u8) -> &'static str {
        match v {
            ABSENT => "absent",
            PRESENT => "present",
            ERROR => "error",
            _ => "?",
        }
    }
}

/// `QmiUimCardError` (libqmi), the code a card in state ERROR reports.
pub mod card_error {
    pub const UNKNOWN: u8 = 0;
    pub const POWER_DOWN: u8 = 1;
    pub const POLL: u8 = 2;
    pub const NO_ATR_RECEIVED: u8 = 3;
    pub const VOLTAGE_MISMATCH: u8 = 4;
    pub const PARITY: u8 = 5;
    pub const POSSIBLY_REMOVED: u8 = 6;
    pub const TECHNICAL: u8 = 7;
}

/// `QmiUimPinState`.
pub mod pin_state {
    pub const NOT_INITIALIZED: u8 = 0;
    pub const ENABLED_NOT_VERIFIED: u8 = 1;
    pub const ENABLED_VERIFIED: u8 = 2;
    pub const DISABLED: u8 = 3;
    pub const BLOCKED: u8 = 4;
    pub const PERMANENTLY_BLOCKED: u8 = 5;

    pub fn name(v: u8) -> &'static str {
        match v {
            NOT_INITIALIZED => "not-initialized",
            ENABLED_NOT_VERIFIED => "enabled-not-verified",
            ENABLED_VERIFIED => "enabled-verified",
            DISABLED => "disabled",
            BLOCKED => "blocked",
            PERMANENTLY_BLOCKED => "permanently-blocked",
            _ => "?",
        }
    }
}

/// `QmiUimCardApplicationType`.
pub mod app_type {
    pub const UNKNOWN: u8 = 0;
    pub const SIM: u8 = 1;
    pub const USIM: u8 = 2;
    pub const RUIM: u8 = 3;
    pub const CSIM: u8 = 4;
    pub const ISIM: u8 = 5;

    pub fn name(v: u8) -> &'static str {
        match v {
            SIM => "sim",
            USIM => "usim",
            RUIM => "ruim",
            CSIM => "csim",
            ISIM => "isim",
            _ => "unknown",
        }
    }
}

/// `QmiUimCardApplicationState`.
pub mod app_state {
    pub const UNKNOWN: u8 = 0;
    pub const DETECTED: u8 = 1;
    pub const PIN1_OR_UPIN_REQUIRED: u8 = 2;
    pub const PUK1_OR_PUK_REQUIRED: u8 = 3;
    pub const CHECK_PERSONALIZATION: u8 = 4;
    pub const PIN1_BLOCKED: u8 = 5;
    pub const ILLEGAL: u8 = 6;
    pub const READY: u8 = 7;

    pub fn name(v: u8) -> &'static str {
        match v {
            DETECTED => "detected",
            PIN1_OR_UPIN_REQUIRED => "pin-required",
            PUK1_OR_PUK_REQUIRED => "puk-required",
            CHECK_PERSONALIZATION => "check-personalization",
            PIN1_BLOCKED => "pin-blocked",
            ILLEGAL => "illegal",
            READY => "ready",
            _ => "unknown",
        }
    }
}

/// One application on a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    /// [`app_type`].
    pub app_type: u8,
    /// [`app_state`].
    pub state: u8,
    pub personalization_state: u8,
    pub personalization_feature: u8,
    pub personalization_retries: u8,
    pub personalization_unblock_retries: u8,
    /// Application identifier (AID): names the application (e.g. USIM),
    /// not the subscriber.
    pub aid: Vec<u8>,
    pub upin_replaces_pin1: bool,
    pub pin1_state: u8,
    pub pin1_retries: u8,
    pub puk1_retries: u8,
    pub pin2_state: u8,
    pub pin2_retries: u8,
    pub puk2_retries: u8,
}

impl Decode for Application {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Application {
            app_type: r.read()?,
            state: r.read()?,
            personalization_state: r.read()?,
            personalization_feature: r.read()?,
            personalization_retries: r.read()?,
            personalization_unblock_retries: r.read()?,
            aid: r.prefixed_bytes(LenPrefix::U8)?.to_vec(),
            upin_replaces_pin1: r.read()?,
            pin1_state: r.read()?,
            pin1_retries: r.read()?,
            puk1_retries: r.read()?,
            pin2_state: r.read()?,
            pin2_retries: r.read()?,
            puk2_retries: r.read()?,
        })
    }
}

/// One card slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// [`card_state`].
    pub state: u8,
    /// [`pin_state`] of the universal PIN.
    pub upin_state: u8,
    pub upin_retries: u8,
    pub upuk_retries: u8,
    /// `QmiUimCardError`, meaningful when `state` is [`card_state::ERROR`].
    pub error: u8,
    pub applications: Vec<Application>,
}

impl Card {
    /// The slot is empty: ABSENT, or the ERROR the doha modem reports for
    /// an empty slot (error "no ATR received" and no applications; seen at
    /// boot and 13 s after a removal, doha_android#251). Any other error
    /// is a real card fault.
    pub fn is_empty_slot(&self) -> bool {
        self.state == card_state::ABSENT
            || (self.state == card_state::ERROR
                && self.error == card_error::NO_ATR_RECEIVED
                && self.applications.is_empty())
    }
}

impl Decode for Card {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Card {
            state: r.read()?,
            upin_state: r.read()?,
            upin_retries: r.read()?,
            upuk_retries: r.read()?,
            error: r.read()?,
            applications: r.var_array(LenPrefix::U8)?,
        })
    }
}

/// Index of the primary/secondary session application: card (slot) in the
/// high byte, application in the low byte; [`AppIndex::NONE`] for none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppIndex(pub u16);

impl AppIndex {
    pub const NONE: AppIndex = AppIndex(0xffff);

    /// `(card, application)`, or `None` for no application.
    pub fn get(self) -> Option<(u8, u8)> {
        (self != Self::NONE).then_some(((self.0 >> 8) as u8, self.0 as u8))
    }
}

/// Card Status (TLV 0x10 of the Get Card Status response and of the Card
/// Status indication).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardStatus {
    pub index_gw_primary: AppIndex,
    pub index_1x_primary: AppIndex,
    pub index_gw_secondary: AppIndex,
    pub index_1x_secondary: AppIndex,
    pub cards: Vec<Card>,
}

impl Decode for CardStatus {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(CardStatus {
            index_gw_primary: AppIndex(r.read()?),
            index_1x_primary: AppIndex(r.read()?),
            index_gw_secondary: AppIndex(r.read()?),
            index_1x_secondary: AppIndex(r.read()?),
            cards: r.var_array(LenPrefix::U8)?,
        })
    }
}

impl CardStatus {
    /// From a Get Card Status response or a Card Status indication.
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        m.require(0x10)
    }

    /// The application at `index`, if there is one.
    pub fn app(&self, index: AppIndex) -> Option<&Application> {
        let (card, app) = index.get()?;
        self.cards
            .get(card as usize)?
            .applications
            .get(app as usize)
    }
}

/// `QmiUimSessionType`: which application (or the card itself) a file
/// read or PIN operation addresses.
pub mod session_type {
    /// The GSM/UMTS application the modem uses for service (card status'
    /// `index_gw_primary`).
    pub const PRIMARY_GW_PROVISIONING: u8 = 0;
    pub const PRIMARY_1X_PROVISIONING: u8 = 1;
    pub const SECONDARY_GW_PROVISIONING: u8 = 2;
    pub const SECONDARY_1X_PROVISIONING: u8 = 3;
    /// Any application on slot 1, named by its AID.
    pub const NONPROVISIONING_SLOT_1: u8 = 4;
    pub const NONPROVISIONING_SLOT_2: u8 = 5;
    /// The card itself (files under the MF, e.g. EF ICCID).
    pub const CARD_SLOT_1: u8 = 6;
    pub const CARD_SLOT_2: u8 = 7;

    /// [`NONPROVISIONING_SLOT_1`]/`_2` for slot (card index) 0/1.
    pub fn nonprovisioning(slot: u8) -> Option<u8> {
        [NONPROVISIONING_SLOT_1, NONPROVISIONING_SLOT_2]
            .get(slot as usize)
            .copied()
    }

    /// [`CARD_SLOT_1`]/`_2` for slot (card index) 0/1.
    pub fn card(slot: u8) -> Option<u8> {
        [CARD_SLOT_1, CARD_SLOT_2].get(slot as usize).copied()
    }
}

/// `QmiUimPinId`.
pub mod pin_id {
    pub const PIN1: u8 = 1;
    pub const PIN2: u8 = 2;
    pub const UPIN: u8 = 3;
}

/// `QmiUimFileType`, in [`FileAttributes::file_type`].
pub mod file_type {
    pub const TRANSPARENT: u8 = 0;
    pub const CYCLIC: u8 = 1;
    pub const LINEAR_FIXED: u8 = 2;
    pub const DEDICATED_FILE: u8 = 3;
    pub const MASTER_FILE: u8 = 4;
}

/// The Session TLV (0x01) of file and PIN requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// [`session_type`].
    pub session_type: u8,
    /// The application's AID for non-provisioning sessions; empty for
    /// provisioning and card sessions.
    pub aid: Vec<u8>,
}

impl Session {
    pub fn new(session_type: u8) -> Self {
        Session {
            session_type,
            aid: Vec::new(),
        }
    }

    fn encode(&self, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        out.push(self.session_type);
        crate::tlv::encode_var_array(out, &self.aid, LenPrefix::U8)
    }
}

/// An elementary file: its id and the path of DFs leading to it from the
/// MF, e.g. EF IMSI is `0x6F07` under `[0x3F00, 0x7FFF]` (the current
/// USIM ADF). The File TLV (0x02) carries the path as bytes, each file id
/// little-endian like every QMI integer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileId {
    pub id: u16,
    pub path: Vec<u16>,
}

impl FileId {
    pub fn new(id: u16, path: &[u16]) -> Self {
        FileId {
            id,
            path: path.to_vec(),
        }
    }

    fn encode(&self, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        self.id.encode(out);
        let bytes: Vec<u8> = self.path.iter().flat_map(|p| p.to_le_bytes()).collect();
        crate::tlv::encode_var_array(out, &bytes, LenPrefix::U8)
    }
}

/// The card's status words for the command the modem sent it (ISO 7816-4;
/// `90 00` is success). Present in a response whenever the card answered,
/// also when the QMI result is a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardResult {
    pub sw1: u8,
    pub sw2: u8,
}

impl Decode for CardResult {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(CardResult {
            sw1: r.read()?,
            sw2: r.read()?,
        })
    }
}

/// A PIN or PUK, checked for the format the card takes (ETSI TS 102 221
/// section 9.5.1: PINs are 4 to 8 digits, PUKs 8 digits).
///
/// It never shows up in output: `Debug` prints `Pin(..)`, there is no
/// `Display` and no accessor, and the requests carrying it are
/// [`Sensitive`]. The digits are overwritten when it's dropped (copies the
/// transport makes while sending aren't).
#[derive(Clone, PartialEq, Eq)]
pub struct Pin(Vec<u8>);

impl Pin {
    /// A PIN (PIN1, PIN2 or UPIN): 4 to 8 ASCII digits.
    pub fn from_pin(s: &str) -> Option<Pin> {
        Self::digits(s, 4..=8)
    }

    /// A PUK (unblocking key): exactly 8 ASCII digits.
    pub fn from_puk(s: &str) -> Option<Pin> {
        Self::digits(s, 8..=8)
    }

    fn digits(s: &str, len: std::ops::RangeInclusive<usize>) -> Option<Pin> {
        (len.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| Pin(s.as_bytes().to_vec()))
    }

    fn encode(&self, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        let s = std::str::from_utf8(&self.0).expect("ASCII digits");
        encode_string(out, s, LenPrefix::U8)
    }
}

impl fmt::Debug for Pin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Pin(..)")
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        crate::sensitive::wipe(&mut self.0);
    }
}

/// What a PIN request does.
#[derive(Debug, Clone, Copy)]
pub enum PinOperation<'a> {
    /// Verify PIN: enter the PIN.
    Verify(&'a Pin),
    /// Unblock PIN: the PUK and the new PIN.
    Unblock { puk: &'a Pin, new_pin: &'a Pin },
    /// Change PIN: the current PIN and the new one.
    Change { old_pin: &'a Pin, new_pin: &'a Pin },
    /// Set PIN Protection: turn the PIN check on or off, with the PIN.
    Protect { enable: bool, pin: &'a Pin },
}

impl PinOperation<'_> {
    pub fn msg_id(&self) -> u16 {
        match self {
            PinOperation::Verify(_) => msg::VERIFY_PIN,
            PinOperation::Unblock { .. } => msg::UNBLOCK_PIN,
            PinOperation::Change { .. } => msg::CHANGE_PIN,
            PinOperation::Protect { .. } => msg::SET_PIN_PROTECTION,
        }
    }
}

/// Read Transparent request: `length` bytes from `offset`.
pub fn read_transparent_request(
    session: &Session,
    file: &FileId,
    offset: u16,
    length: u16,
) -> Result<Vec<u8>, EncodeError> {
    TlvWriter::new()
        .put_with(0x01, |o| session.encode(o))
        .put_with(0x02, |o| file.encode(o))
        .put_with(0x03, |o| {
            offset.encode(o);
            length.encode(o);
            Ok(())
        })
        .finish()
}

/// Read Record request: record `record` (from 1) of a linear fixed or
/// cyclic file, `length` bytes of it.
pub fn read_record_request(
    session: &Session,
    file: &FileId,
    record: u16,
    length: u16,
) -> Result<Vec<u8>, EncodeError> {
    TlvWriter::new()
        .put_with(0x01, |o| session.encode(o))
        .put_with(0x02, |o| file.encode(o))
        .put_with(0x03, |o| {
            record.encode(o);
            length.encode(o);
            Ok(())
        })
        .finish()
}

/// Get File Attributes request.
pub fn get_file_attributes_request(
    session: &Session,
    file: &FileId,
) -> Result<Vec<u8>, EncodeError> {
    TlvWriter::new()
        .put_with(0x01, |o| session.encode(o))
        .put_with(0x02, |o| file.encode(o))
        .finish()
}

/// Verify, Unblock, Change PIN or Set PIN Protection request for `pin_id` ([`pin_id`]). The
/// payload holds the PIN, so it's [`Sensitive`].
pub fn pin_request(
    session: &Session,
    pin_id: u8,
    op: PinOperation<'_>,
) -> Result<Sensitive<Vec<u8>>, EncodeError> {
    // Session TLV (3 + 2 + AID) and PIN TLV (3 + 1 + up to two
    // length-prefixed codes of at most 8 digits), reserved up front so no
    // copy of the codes is left in a buffer the writer outgrew.
    let mut w = TlvWriter::with_capacity(5 + session.aid.len() + 4 + 2 * 9);
    w.put_with(0x01, |o| session.encode(o)).put_with(0x02, |o| {
        o.push(pin_id);
        match op {
            PinOperation::Verify(pin) => pin.encode(o),
            PinOperation::Unblock { puk, new_pin } => {
                puk.encode(o)?;
                new_pin.encode(o)
            }
            PinOperation::Change { old_pin, new_pin } => {
                old_pin.encode(o)?;
                new_pin.encode(o)
            }
            PinOperation::Protect { enable, pin } => {
                o.push(enable as u8);
                pin.encode(o)
            }
        }
    });
    let out = w.finish();
    w.wipe();
    out.map(Sensitive::new)
}

/// Change Provisioning Session request: activate (or deactivate)
/// `session_type` (a `*_PROVISIONING` [`session_type`]) on the application
/// `aid` of `slot` (QMI's slot number, from 1). On a modem that doesn't
/// pick the subscription application itself, the card status shows the
/// application `DETECTED` and no primary GW index until this is sent.
pub fn change_provisioning_session_request(
    session_type: u8,
    activate: bool,
    slot: u8,
    aid: &[u8],
) -> Result<Vec<u8>, EncodeError> {
    let mut w = TlvWriter::new();
    w.put_with(0x01, |o| {
        o.push(session_type);
        o.push(activate as u8);
        Ok(())
    });
    if activate {
        w.put_with(0x10, |o| {
            o.push(slot);
            crate::tlv::encode_var_array(o, aid, LenPrefix::U8)
        });
    }
    w.finish()
}

/// `QmiUimFileControlInformation`: what Open Logical Channel asks the
/// card's SELECT to return.
pub mod fci {
    pub const NO_DATA: u8 = 0;
    pub const FCP: u8 = 1;
    pub const FCI: u8 = 2;
    pub const FCI_WITH_INTERFACES: u8 = 3;
    pub const FMD: u8 = 4;
}

/// Open Logical Channel request: a channel on `slot` (from 1) with the
/// application `aid` selected on it (no AID TLV for an empty one), asking
/// for `fci` ([`fci`]) if given.
pub fn open_logical_channel_request(
    slot: u8,
    aid: &[u8],
    fci: Option<u8>,
) -> Result<Vec<u8>, EncodeError> {
    let mut w = TlvWriter::new();
    w.put(0x01, &slot);
    if !aid.is_empty() {
        w.put_var_array(0x10, aid, LenPrefix::U8);
    }
    if let Some(f) = fci {
        w.put(0x11, &f);
    }
    w.finish()
}

/// Logical Channel request closing `channel` on `slot` (from 1).
pub fn close_logical_channel_request(slot: u8, channel: u8) -> Result<Vec<u8>, EncodeError> {
    TlvWriter::new()
        .put(0x01, &slot)
        .put(0x11, &channel)
        .finish()
}

/// Send APDU request: `apdu` (a whole command APDU) to `slot` (from 1), on
/// logical `channel` if given, else the basic channel.
pub fn send_apdu_request(
    slot: u8,
    apdu: &[u8],
    channel: Option<u8>,
) -> Result<Vec<u8>, EncodeError> {
    let mut w = TlvWriter::new();
    w.put(0x01, &slot).put_with(0x02, |o| {
        crate::tlv::encode_var_array(o, apdu, LenPrefix::U16)
    });
    if let Some(c) = channel {
        w.put(0x10, &c);
    }
    w.finish()
}

/// Open Logical Channel (or Logical Channel) response. A failure decodes
/// too: the card's status words tell why (e.g. `6A 82`, no such
/// application).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalChannelResponse {
    pub result: ResponseResult,
    /// TLV 0x10.
    pub channel: Option<u8>,
    /// TLV 0x11.
    pub card_result: Option<CardResult>,
    /// TLV 0x12: the card's answer to SELECT (FCP or FCI), without
    /// status words.
    pub select_response: Option<Vec<u8>>,
}

impl LogicalChannelResponse {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(LogicalChannelResponse {
            result: m.result()?,
            channel: m.get(0x10)?,
            card_result: m.get(0x11)?,
            select_response: m
                .decode_tlv(0x12, |r| Ok(r.prefixed_bytes(LenPrefix::U8)?.to_vec()))?,
        })
    }
}

/// Send APDU response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApduResponse {
    pub result: ResponseResult,
    /// TLV 0x10: the response APDU, data then SW1 SW2. [`Sensitive`]: it
    /// can carry any file's contents.
    pub response: Option<Sensitive<Vec<u8>>>,
}

impl ApduResponse {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(ApduResponse {
            result: m.result()?,
            response: m
                .decode_tlv(0x10, |r| Ok(r.prefixed_bytes(LenPrefix::U16)?.to_vec()))?
                .map(Sensitive::new),
        })
    }
}

/// Read Transparent or Read Record response.
///
/// A failed read (QMI result failure) still decodes: `card_result` then
/// tells what the card said, which `iccIoForApp` passes on to Android.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRead {
    pub result: ResponseResult,
    /// TLV 0x10.
    pub card_result: Option<CardResult>,
    /// TLV 0x11: the bytes read. [`Sensitive`]: EF ICCID, EF IMSI and the
    /// phone book are read this way.
    pub data: Option<Sensitive<Vec<u8>>>,
}

impl FileRead {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(FileRead {
            result: m.result()?,
            card_result: m.get(0x10)?,
            data: m
                .decode_tlv(0x11, |r| Ok(r.prefixed_bytes(LenPrefix::U16)?.to_vec()))?
                .map(Sensitive::new),
        })
    }

    /// The bytes, or [`Error::Qmi`] if the read failed.
    pub fn into_data(self) -> Result<Sensitive<Vec<u8>>, Error> {
        if !self.result.is_success() {
            return Err(Error::Qmi(self.result));
        }
        Ok(self.data.unwrap_or_default())
    }
}

/// TLV 0x11 of the Get File Attributes response (the security attributes
/// in between aren't kept).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAttributes {
    /// Bytes: the whole file for a transparent EF, record size times
    /// record count for a record EF.
    pub file_size: u16,
    pub file_id: u16,
    /// [`file_type`].
    pub file_type: u8,
    pub record_size: u16,
    pub record_count: u16,
    /// The card's own answer (the FCP template for a UICC, ETSI TS
    /// 102 221 section 11.1.1.3).
    pub raw: Vec<u8>,
}

impl Decode for FileAttributes {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let file_size = r.read()?;
        let file_id = r.read()?;
        let file_type = r.read()?;
        let record_size = r.read()?;
        let record_count = r.read()?;
        // Read, write, increase, deactivate, activate: logic (u8) and
        // attributes (u16) each.
        r.bytes(5 * 3)?;
        Ok(FileAttributes {
            file_size,
            file_id,
            file_type,
            record_size,
            record_count,
            raw: r.prefixed_bytes(LenPrefix::U16)?.to_vec(),
        })
    }
}

/// Get File Attributes response; like [`FileRead`], a failure decodes too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAttributesResponse {
    pub result: ResponseResult,
    /// TLV 0x10.
    pub card_result: Option<CardResult>,
    pub attributes: Option<FileAttributes>,
}

impl FileAttributesResponse {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(FileAttributesResponse {
            result: m.result()?,
            card_result: m.get(0x10)?,
            attributes: m.get(0x11)?,
        })
    }
}

/// Retries Remaining TLV (0x10) of the PIN responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinRetries {
    /// PIN attempts left.
    pub verify: u8,
    /// PUK attempts left.
    pub unblock: u8,
}

/// Verify, Unblock or Change PIN response. A wrong PIN is a QMI failure
/// that still carries the retries left, so this decodes failures too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinResponse {
    pub result: ResponseResult,
    /// TLV 0x10, sent when the operation failed (libqmi documents it only
    /// for failures; taken whenever present).
    pub retries: Option<PinRetries>,
    /// TLV 0x13.
    pub card_result: Option<CardResult>,
}

impl PinResponse {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(PinResponse {
            result: m.result()?,
            retries: m.decode_tlv(0x10, |r| {
                Ok(PinRetries {
                    verify: r.read()?,
                    unblock: r.read()?,
                })
            })?,
            card_result: m.get(0x13)?,
        })
    }
}

/// Register Events request.
pub fn register_events_request(mask: u32) -> Vec<u8> {
    TlvWriter::new()
        .put(0x01, &mask)
        .finish()
        .expect("fixed size")
}

typed_client!(
    /// UIM client. [`msg::CARD_STATUS`] indications arrive on the
    /// underlying [`crate::Client`] after [`Uim::register_events`] with
    /// [`event::CARD_STATUS`].
    Uim,
    crate::service::UIM
);

impl<T: Transport> Uim<T> {
    /// Registers for `mask` ([`event`] bits); returns the mask the modem
    /// accepted (TLV 0x10), if it says.
    pub fn register_events(&mut self, mask: u32, timeout: Duration) -> Result<Option<u32>, Error> {
        let m = self.client.call(
            msg::REGISTER_EVENTS,
            &register_events_request(mask),
            timeout,
        )?;
        Ok(m.get(0x10)?)
    }

    pub fn card_status(&mut self, timeout: Duration) -> Result<CardStatus, Error> {
        let m = self.client.call(msg::GET_CARD_STATUS, &[], timeout)?;
        Ok(CardStatus::parse(&m)?)
    }

    /// Reads a transparent EF. A failure the card or modem reports is in
    /// the returned [`FileRead`] (with the card's status words), not an
    /// `Err`; see [`FileRead::into_data`].
    pub fn read_transparent(
        &mut self,
        session: &Session,
        file: &FileId,
        offset: u16,
        length: u16,
        timeout: Duration,
    ) -> Result<FileRead, Error> {
        let req = read_transparent_request(session, file, offset, length)?;
        let m = self.client.request(msg::READ_TRANSPARENT, &req, timeout)?;
        Ok(FileRead::parse(&m)?)
    }

    /// Reads one record of a linear fixed or cyclic EF; failures as for
    /// [`Uim::read_transparent`].
    pub fn read_record(
        &mut self,
        session: &Session,
        file: &FileId,
        record: u16,
        length: u16,
        timeout: Duration,
    ) -> Result<FileRead, Error> {
        let req = read_record_request(session, file, record, length)?;
        let m = self.client.request(msg::READ_RECORD, &req, timeout)?;
        Ok(FileRead::parse(&m)?)
    }

    /// Size, structure and record length of a file; failures as for
    /// [`Uim::read_transparent`].
    pub fn file_attributes(
        &mut self,
        session: &Session,
        file: &FileId,
        timeout: Duration,
    ) -> Result<FileAttributesResponse, Error> {
        let req = get_file_attributes_request(session, file)?;
        let m = self
            .client
            .request(msg::GET_FILE_ATTRIBUTES, &req, timeout)?;
        Ok(FileAttributesResponse::parse(&m)?)
    }

    /// Change Provisioning Session (see
    /// [`change_provisioning_session_request`]).
    pub fn change_provisioning_session(
        &mut self,
        session_type: u8,
        activate: bool,
        slot: u8,
        aid: &[u8],
        timeout: Duration,
    ) -> Result<(), Error> {
        let req = change_provisioning_session_request(session_type, activate, slot, aid)?;
        self.client
            .call(msg::CHANGE_PROVISIONING_SESSION, &req, timeout)?;
        Ok(())
    }

    /// Verify, Unblock or Change PIN. A wrong PIN is not an `Err`: the
    /// returned [`PinResponse`] has the failure and the retries left.
    pub fn pin_operation(
        &mut self,
        session: &Session,
        pin_id: u8,
        op: PinOperation<'_>,
        timeout: Duration,
    ) -> Result<PinResponse, Error> {
        let mut req = pin_request(session, pin_id, op)?.into_inner();
        let r = self.client.request(op.msg_id(), &req, timeout);
        crate::sensitive::wipe(&mut req);
        Ok(PinResponse::parse(&r?)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::testutil::*;
    use crate::{Client, MessageType};

    /// One present card with a ready USIM (test AID, not a real card's).
    fn card_status_tlv() -> Vec<u8> {
        let mut app = vec![
            app_type::USIM,
            app_state::READY,
            2, // personalization ready
            0,
            0,
            0,
            4, // AID length
            0xa0,
            0x00,
            0x00,
            0x00,
            0, // UPIN doesn't replace PIN1
            pin_state::DISABLED,
            3,
            10,
            pin_state::ENABLED_NOT_VERIFIED,
            3,
            10,
        ];
        let mut v = vec![
            0x00,
            0x00, // GW primary: card 0, app 0
            0xff,
            0xff, // 1x primary: none
            0xff,
            0xff,
            0xff,
            0xff, //
            1,    // one card
            card_state::PRESENT,
            pin_state::NOT_INITIALIZED,
            0,
            0,
            0,
            1, // one application
        ];
        v.append(&mut app);
        let mut tlv = vec![0x10, v.len() as u8, 0];
        tlv.append(&mut v);
        tlv
    }

    #[test]
    fn card_status() {
        let mock = service(vec![
            (msg::GET_CARD_STATUS, card_status_tlv(), vec![]),
            (
                msg::REGISTER_EVENTS,
                vec![0x10, 4, 0, 1, 0, 0, 0],
                vec![(msg::CARD_STATUS, card_status_tlv())],
            ),
        ]);
        let mut uim = Uim::new(Client::new(&mock, SERVER));
        let cs = uim.card_status(T).unwrap();
        assert_eq!(cs.index_gw_primary.get(), Some((0, 0)));
        assert_eq!(cs.index_1x_primary.get(), None);
        assert_eq!(cs.cards.len(), 1);
        assert_eq!(cs.cards[0].state, card_state::PRESENT);
        let app = cs.app(cs.index_gw_primary).unwrap();
        assert_eq!(
            (app.app_type, app.state),
            (app_type::USIM, app_state::READY)
        );
        assert_eq!(app.aid, [0xa0, 0, 0, 0]);
        assert_eq!(
            (app.pin1_state, app.pin1_retries, app.puk1_retries),
            (3, 3, 10)
        );
        assert_eq!(app.pin2_state, pin_state::ENABLED_NOT_VERIFIED);
        assert!(cs.app(cs.index_1x_primary).is_none());

        assert_eq!(uim.register_events(event::CARD_STATUS, T).unwrap(), Some(1));
        assert_eq!(
            sent_payload(&mock, 1),
            (msg::REGISTER_EVENTS, vec![0x01, 4, 0, 1, 0, 0, 0])
        );
        let ind = uim.client().next_indication(Some(T)).unwrap().unwrap();
        assert_eq!(ind.msg_id(), msg::CARD_STATUS);
        assert_eq!(CardStatus::parse(&ind).unwrap(), cs);
    }

    #[test]
    fn card_absent_and_truncated() {
        let tlv = [
            0x10, 15, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, 0, 0, 0, 0, 0, 0,
        ];
        let m = parsed(MessageType::Response, msg::GET_CARD_STATUS, &tlv);
        let cs = CardStatus::parse(&m).unwrap();
        assert_eq!(cs.cards[0].state, card_state::ABSENT);
        assert!(cs.cards[0].applications.is_empty());
        assert!(cs.app(cs.index_gw_primary).is_none());

        // An application count with no applications behind it.
        let tlv = [
            0x10, 15, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, 1, 0, 0, 0, 0, 1,
        ];
        let m = parsed(MessageType::Response, msg::GET_CARD_STATUS, &tlv);
        assert!(matches!(
            CardStatus::parse(&m),
            Err(DecodeError::Truncated { .. })
        ));
    }

    /// EF IMSI in the USIM ADF, on the primary GW session.
    fn ef_imsi() -> (Session, FileId) {
        (
            Session::new(session_type::PRIMARY_GW_PROVISIONING),
            FileId::new(0x6f07, &[0x3f00, 0x7fff]),
        )
    }

    #[test]
    fn read_transparent_bytes_and_result() {
        let (session, file) = ef_imsi();
        // Card result 90 00, then 9 bytes of a test IMSI (001 01 ...).
        let data = [0x08, 0x09, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x10];
        let mut tlvs = vec![0x10, 2, 0, 0x90, 0x00, 0x11, 11, 0, 9, 0];
        tlvs.extend_from_slice(&data);
        let mock = service(vec![(msg::READ_TRANSPARENT, tlvs, vec![])]);
        let mut uim = Uim::new(Client::new(&mock, SERVER));
        let r = uim.read_transparent(&session, &file, 0, 9, T).unwrap();
        assert_eq!(
            sent_payload(&mock, 0),
            (
                msg::READ_TRANSPARENT,
                vec![
                    0x01, 2, 0, 0, 0, // session: primary GW, no AID
                    0x02, 7, 0, 0x07, 0x6f, 4, 0x00, 0x3f, 0xff, 0x7f, // file
                    0x03, 4, 0, 0, 0, 9, 0, // offset 0, length 9
                ]
            )
        );
        assert_eq!(r.card_result, Some(CardResult { sw1: 0x90, sw2: 0 }));
        assert!(!format!("{r:?}").contains("16, 16"));
        assert_eq!(r.into_data().unwrap().expose(), &data);
    }

    #[test]
    fn failed_read_keeps_status_words() {
        let mock = answering(
            ResponseResult::failure(crate::error_code::SIM_FILE_NOT_FOUND),
            vec![0x10, 2, 0, 0x6a, 0x82],
        );
        let mut uim = Uim::new(Client::new(&mock, SERVER));
        let (session, file) = ef_imsi();
        let r = uim.read_record(&session, &file, 1, 0, T).unwrap();
        assert_eq!(
            sent_payload(&mock, 0).1[15..],
            [0x03, 4, 0, 1, 0, 0, 0] // record 1, length 0
        );
        assert_eq!(
            r.card_result,
            Some(CardResult {
                sw1: 0x6a,
                sw2: 0x82
            })
        );
        assert_eq!(r.data, None);
        assert!(matches!(
            r.into_data(),
            Err(Error::Qmi(ResponseResult { error: 80, .. }))
        ));
    }

    #[test]
    fn session_with_aid_and_card_session() {
        let s = Session {
            session_type: session_type::nonprovisioning(1).unwrap(),
            aid: vec![0xa0, 0, 0, 0, 0x87],
        };
        let req = get_file_attributes_request(&s, &FileId::new(0x2fe2, &[0x3f00])).unwrap();
        assert_eq!(
            req,
            [
                0x01, 7, 0, 5, 5, 0xa0, 0, 0, 0, 0x87, //
                0x02, 5, 0, 0xe2, 0x2f, 2, 0x00, 0x3f,
            ]
        );
        assert_eq!(session_type::card(0), Some(session_type::CARD_SLOT_1));
        assert_eq!(session_type::card(2), None);
    }

    #[test]
    fn file_attributes() {
        let mut v = vec![
            0x10, 2, 0, 0x90, 0x00, // card result
            0x11, 0, 0, // patched below
        ];
        let mut attrs = vec![
            0x3c,
            0x00, // size 60
            0x3a,
            0x6f, // EF ADN
            file_type::LINEAR_FIXED,
            0x1e,
            0x00, // record size 30
            0x02,
            0x00, // 2 records
        ];
        attrs.extend_from_slice(&[0; 15]); // security attributes
        attrs.extend_from_slice(&[3, 0, 0x62, 0x01, 0x00]); // raw FCP (short)
        v[6] = attrs.len() as u8;
        v.extend_from_slice(&attrs);
        let mock = service(vec![(msg::GET_FILE_ATTRIBUTES, v, vec![])]);
        let mut uim = Uim::new(Client::new(&mock, SERVER));
        let (session, _) = ef_imsi();
        let r = uim
            .file_attributes(&session, &FileId::new(0x6f3a, &[0x3f00, 0x7fff]), T)
            .unwrap();
        assert_eq!(
            r.attributes,
            Some(FileAttributes {
                file_size: 60,
                file_id: 0x6f3a,
                file_type: file_type::LINEAR_FIXED,
                record_size: 30,
                record_count: 2,
                raw: vec![0x62, 0x01, 0x00],
            })
        );
    }

    #[test]
    fn pin_format_and_debug() {
        assert!(Pin::from_pin("123").is_none());
        assert!(Pin::from_pin("123456789").is_none());
        assert!(Pin::from_pin("12a4").is_none());
        assert!(Pin::from_pin("0000").is_some());
        assert!(Pin::from_puk("1234567").is_none());
        assert!(Pin::from_puk("12345678").is_some());
        let pin = Pin::from_pin("4321").unwrap();
        assert_eq!(format!("{pin:?}"), "Pin(..)");
        let op = PinOperation::Change {
            old_pin: &pin,
            new_pin: &pin,
        };
        assert!(!format!("{op:?}").contains("4321"));
        let req = pin_request(&Session::new(0), pin_id::PIN1, op).unwrap();
        assert_eq!(format!("{req:?}"), "Sensitive(..)");
    }

    #[test]
    fn verify_pin_wrong_then_right() {
        let mock = answering(
            ResponseResult::failure(crate::error_code::INCORRECT_PIN),
            vec![0x10, 2, 0, 2, 10, 0x13, 2, 0, 0x63, 0xc2],
        );
        let mut uim = Uim::new(Client::new(&mock, SERVER));
        let pin = Pin::from_pin("1234").unwrap();
        let session = Session::new(session_type::PRIMARY_GW_PROVISIONING);
        let r = uim
            .pin_operation(&session, pin_id::PIN1, PinOperation::Verify(&pin), T)
            .unwrap();
        assert_eq!(
            sent_payload(&mock, 0),
            (
                msg::VERIFY_PIN,
                vec![0x01, 2, 0, 0, 0, 0x02, 6, 0, 1, 4, b'1', b'2', b'3', b'4']
            )
        );
        assert!(!r.result.is_success());
        assert_eq!(
            r.retries,
            Some(PinRetries {
                verify: 2,
                unblock: 10
            })
        );
        assert_eq!(
            r.card_result,
            Some(CardResult {
                sw1: 0x63,
                sw2: 0xc2
            })
        );

        let mock = service(vec![(msg::UNBLOCK_PIN, vec![], vec![])]);
        let mut uim = Uim::new(Client::new(&mock, SERVER));
        let puk = Pin::from_puk("87654321").unwrap();
        let r = uim
            .pin_operation(
                &session,
                pin_id::PIN1,
                PinOperation::Unblock {
                    puk: &puk,
                    new_pin: &pin,
                },
                T,
            )
            .unwrap();
        assert!(r.result.is_success());
        assert_eq!(r.retries, None);
        let (id, p) = sent_payload(&mock, 0);
        assert_eq!(id, msg::UNBLOCK_PIN);
        assert_eq!(&p[5..9], [0x02, 15, 0, pin_id::PIN1]);
        assert_eq!(&p[9..10], [8]);
        assert_eq!(&p[18..19], [4]);
    }
}
