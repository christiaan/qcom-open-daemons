// SPDX-License-Identifier: Apache-2.0

//! `IRadioSim.iccIoForApp` and `getImsiForApp` on QMI UIM file reads.
//!
//! [`plan`] turns an `IccIo` (TS 27.007 +CRSM: command, file, path,
//! P1-P3, AID) into a [`FileRequest`]; the service sends its
//! [`FileRequest::payload`] with `Client::request` (not `call`: a failed
//! read still carries the card's status words) and passes the response to
//! [`result`] for the `IccIoResult`. Supported: READ BINARY, READ RECORD
//! (absolute mode) and GET RESPONSE; writes and STATUS answer
//! `REQUEST_NOT_SUPPORTED` for now.
//!
//! GET RESPONSE: Android's `IccFileHandler` reads the answer in the 2G
//! layout of 3GPP TS 51.011 section 9.2.1 (file size in bytes 3-4,
//! structure in byte 14, record length in byte 15) for USIMs too, so
//! [`result`] builds that layout from QMI's Get File Attributes rather
//! than passing on a USIM's FCP template.

use crate::aidl::{radio_error, IccIo, IccIoResult};
use crate::files;
use crate::sim::{self, hex_upper, parse_hex};
use qmi::uim::{self, file_type, FileAttributesResponse, FileId, FileRead};
use qmi::{error_code, Message, ResponseResult, Sensitive};

/// +CRSM commands (TS 27.007 section 8.18; ETSI TS 102 221 instruction
/// codes).
pub mod command {
    pub const READ_BINARY: i32 = 0xb0;
    pub const READ_RECORD: i32 = 0xb2;
    pub const GET_RESPONSE: i32 = 0xc0;
    pub const UPDATE_BINARY: i32 = 0xd6;
    pub const UPDATE_RECORD: i32 = 0xdc;
    pub const STATUS: i32 = 0xf2;
}

/// EF IMSI's size (TS 31.102 4.2.2).
const EF_IMSI_LEN: u16 = 9;

/// READ RECORD P2: absolute record number in P1 (ETSI TS 102 221 table
/// 11.11).
const RECORD_ABSOLUTE: i32 = 0x04;

/// The QMI operation behind an `IccIo` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOp {
    /// READ BINARY: Read Transparent.
    ReadBinary { offset: u16, length: u16 },
    /// READ RECORD: Read Record.
    ReadRecord { record: u16, length: u16 },
    /// GET RESPONSE: Get File Attributes.
    GetResponse,
}

/// A planned file request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRequest {
    pub session: uim::Session,
    pub file: FileId,
    pub op: FileOp,
}

impl FileRequest {
    /// `(message id, payload)` for `Client::request`.
    pub fn payload(&self) -> Result<(u16, Vec<u8>), qmi::EncodeError> {
        let (s, f) = (&self.session, &self.file);
        Ok(match self.op {
            FileOp::ReadBinary { offset, length } => (
                uim::msg::READ_TRANSPARENT,
                uim::read_transparent_request(s, f, offset, length)?,
            ),
            FileOp::ReadRecord { record, length } => (
                uim::msg::READ_RECORD,
                uim::read_record_request(s, f, record, length)?,
            ),
            FileOp::GetResponse => (
                uim::msg::GET_FILE_ATTRIBUTES,
                uim::get_file_attributes_request(s, f)?,
            ),
        })
    }
}

/// The path of `IccIo.path` as file ids from the MF: hex, 4 digits per
/// DF, with or without the leading `3F00` (TS 27.007 leaves it out,
/// Android puts it in); empty means the MF.
pub fn parse_path(path: &str) -> Option<Vec<u16>> {
    let bytes = parse_hex(path)?;
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut ids: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|p| u16::from_be_bytes([p[0], p[1]]))
        .collect();
    if ids.first() != Some(&files::MF) {
        ids.insert(0, files::MF);
    }
    Some(ids)
}

/// The session an `IccIo` or `getImsiForApp` addresses on card `slot`:
/// a card session for an empty AID, else [`sim::app_session`].
fn session(card: &uim::CardStatus, slot: u8, aid_hex: &str) -> Result<uim::Session, i32> {
    let aid = parse_hex(aid_hex).ok_or(radio_error::INVALID_ARGUMENTS)?;
    if aid.is_empty() {
        sim::card_session(slot).ok_or(radio_error::INVALID_ARGUMENTS)
    } else {
        sim::app_session(card, slot, &aid).ok_or(radio_error::INVALID_ARGUMENTS)
    }
}

/// Plans an `iccIoForApp` request for card `slot`, or the `RadioError` to
/// answer at once.
pub fn plan(io: &IccIo, card: &uim::CardStatus, slot: u8) -> Result<FileRequest, i32> {
    let bad = radio_error::INVALID_ARGUMENTS;
    let file_id = u16::try_from(io.file_id).map_err(|_| bad)?;
    let p = |v: i32| u8::try_from(v).map_err(|_| bad);
    let (p1, p2) = (p(io.p1)?, p(io.p2)?);
    let op = match io.command {
        // Android's IccFileHandler asks for a whole transparent file in
        // one READ BINARY, with P3 = its size, which can pass 255.
        command::READ_BINARY => FileOp::ReadBinary {
            offset: u16::from_be_bytes([p1, p2]),
            length: u16::try_from(io.p3).map_err(|_| bad)?,
        },
        command::READ_RECORD if io.p2 == RECORD_ABSOLUTE && p1 != 0 => FileOp::ReadRecord {
            record: p1 as u16,
            length: p(io.p3)? as u16,
        },
        // Next/previous record modes need the card's record pointer.
        command::READ_RECORD => return Err(radio_error::REQUEST_NOT_SUPPORTED),
        command::GET_RESPONSE => FileOp::GetResponse,
        _ => return Err(radio_error::REQUEST_NOT_SUPPORTED),
    };
    Ok(FileRequest {
        session: session(card, slot, &io.aid)?,
        file: FileId {
            id: file_id,
            path: parse_path(&io.path).ok_or(bad)?,
        },
        op,
    })
}

/// The `getImsiForApp` read: EF IMSI of the application `aid_hex` (all 9
/// bytes).
pub fn imsi_request(card: &uim::CardStatus, slot: u8, aid_hex: &str) -> Result<FileRequest, i32> {
    let aid = parse_hex(aid_hex).ok_or(radio_error::INVALID_ARGUMENTS)?;
    if card.cards.get(slot as usize).is_none() {
        return Err(radio_error::INVALID_SIM_STATE);
    }
    let (idx, app) = sim::find_app(card, slot, &aid).ok_or(radio_error::INVALID_ARGUMENTS)?;
    let file =
        files::app_file(app.app_type, files::EF_IMSI).ok_or(radio_error::REQUEST_NOT_SUPPORTED)?;
    let session = sim::app_session_at(card, slot, idx).ok_or(radio_error::INVALID_ARGUMENTS)?;
    Ok(FileRequest {
        session,
        file,
        op: FileOp::ReadBinary {
            offset: 0,
            length: EF_IMSI_LEN,
        },
    })
}

/// The answer to `getImsiForApp` from the EF IMSI read: the IMSI, or the
/// `RadioError`.
pub fn imsi_result(m: &Message) -> Result<Sensitive<String>, i32> {
    let read = FileRead::parse(m).map_err(|_| radio_error::INTERNAL_ERR)?;
    let data = read.into_data().map_err(|_| radio_error::SIM_ERR)?;
    files::imsi_from_ef(data.expose()).ok_or(radio_error::SIM_ERR)
}

/// The `iccIoForApp` answer to `op`'s response `m`: `(RadioError,
/// IccIoResult)`.
///
/// When the card answered, its status words go to Android with
/// `RadioError::NONE` even if the read failed (Android's file handler
/// reads the failure from them). Without them, a missing file or denied
/// access gets the status words a card would send (`6A 82`, `69 82`),
/// anything else `SIM_ERR`.
pub fn result(op: FileOp, m: &Message) -> (i32, IccIoResult) {
    let internal = (radio_error::INTERNAL_ERR, IccIoResult::default());
    let (res, card, data) = match op {
        FileOp::ReadBinary { .. } | FileOp::ReadRecord { .. } => match FileRead::parse(m) {
            Ok(r) => (
                r.result,
                r.card_result,
                r.data.map(|d| hex_upper(d.expose())),
            ),
            Err(_) => return internal,
        },
        FileOp::GetResponse => match FileAttributesResponse::parse(m) {
            Ok(r) => (
                r.result,
                r.card_result,
                r.attributes.map(|a| hex_upper(&get_response_2g(&a))),
            ),
            Err(_) => return internal,
        },
    };
    let ok = |sw1: u8, sw2: u8, data: Option<String>| {
        (
            radio_error::NONE,
            IccIoResult {
                sw1: sw1 as i32,
                sw2: sw2 as i32,
                sim_response: Sensitive::new(data.unwrap_or_default()),
            },
        )
    };
    // Status words that report success (ISO 7816-4 normal processing):
    // with a QMI failure they don't describe what went wrong.
    let normal = |c: &uim::CardResult| matches!(c.sw1, 0x90 | 0x91 | 0x9e | 0x9f);
    let sim_err = (radio_error::SIM_ERR, IccIoResult::default());
    match (res.is_success(), card) {
        // GET RESPONSE needs the attributes to answer anything.
        (true, _) if op == FileOp::GetResponse && data.is_none() => sim_err,
        (true, Some(c)) => ok(c.sw1, c.sw2, data),
        (true, None) => ok(0x90, 0x00, data),
        (false, Some(c)) if !normal(&c) => ok(c.sw1, c.sw2, None),
        (false, _) => failure_status(res)
            .map(|(sw1, sw2)| ok(sw1, sw2, None))
            .unwrap_or(sim_err),
    }
}

fn failure_status(r: ResponseResult) -> Option<(u8, u8)> {
    match r.error {
        error_code::SIM_FILE_NOT_FOUND => Some((0x6a, 0x82)),
        error_code::ACCESS_DENIED => Some((0x69, 0x82)),
        _ => None,
    }
}

/// The TS 51.011 section 9.2.1 GET RESPONSE answer for an EF, from QMI's
/// file attributes: file size (bytes 3-4), file id (5-6), type (7: 04 EF,
/// 01 MF, 02 DF), status (12: not invalidated), length of the rest (13),
/// structure (14: 00 transparent, 01 linear fixed, 03 cyclic) and record
/// length (15). Access conditions (9-11) are left at 0: QMI's security
/// attributes don't map onto them one to one and Android doesn't read
/// them.
pub fn get_response_2g(a: &uim::FileAttributes) -> [u8; 15] {
    let size = if a.file_size == 0 {
        a.record_size.saturating_mul(a.record_count)
    } else {
        a.file_size
    };
    let (kind, structure) = match a.file_type {
        file_type::MASTER_FILE => (0x01, 0x00),
        file_type::DEDICATED_FILE => (0x02, 0x00),
        file_type::LINEAR_FIXED => (0x04, 0x01),
        file_type::CYCLIC => (0x04, 0x03),
        _ => (0x04, 0x00),
    };
    let [s1, s2] = size.to_be_bytes();
    let [f1, f2] = a.file_id.to_be_bytes();
    [
        0x00,
        0x00,
        s1,
        s2,
        f1,
        f2,
        kind,
        0x00,
        0x00,
        0x00,
        0x00,
        0x01,
        0x02,
        structure,
        a.record_size.min(0xff) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::tests::{app_bytes, card_status_msg};
    use qmi::uim::{app_state, app_type, card_state, session_type, CardStatus};
    use qmi::{MessageType, TlvWriter, RESULT_TLV};

    const USIM_AID: &[u8] = &[0xa0, 0, 0, 0, 0x87, 0x10, 0x02];
    const ISIM_AID: &[u8] = &[0xa0, 0, 0, 0, 0x87, 0x10, 0x04];

    /// Slot 0: USIM (primary GW) and ISIM.
    fn card() -> CardStatus {
        let m = card_status_msg(
            MessageType::Indication,
            0x0000,
            &[(
                card_state::PRESENT,
                vec![
                    app_bytes(app_type::USIM, app_state::READY, (2, 0), USIM_AID, 0),
                    app_bytes(app_type::ISIM, app_state::DETECTED, (0, 0), ISIM_AID, 0),
                ],
            )],
        );
        CardStatus::parse(&m).unwrap()
    }

    fn io(command: i32, file_id: i32, path: &str, p: (i32, i32, i32), aid: &str) -> IccIo {
        IccIo {
            command,
            file_id,
            path: path.into(),
            p1: p.0,
            p2: p.1,
            p3: p.2,
            aid: aid.into(),
        }
    }

    fn response(result: ResponseResult, tlvs: &[u8]) -> Message {
        let mut p = TlvWriter::new().put(RESULT_TLV, &result).finish().unwrap();
        p.extend_from_slice(tlvs);
        Message::new(MessageType::Response, 1, 0x20, p).unwrap()
    }

    #[test]
    fn paths_and_sessions() {
        assert_eq!(parse_path("3F007FFF"), Some(vec![0x3f00, 0x7fff]));
        assert_eq!(parse_path("7f205f70"), Some(vec![0x3f00, 0x7f20, 0x5f70]));
        assert_eq!(parse_path(""), Some(vec![0x3f00]));
        assert_eq!(parse_path("3F0"), None);
        assert_eq!(parse_path("3F00 7F"), None);
        assert_eq!(parse_path("3F007F"), None);

        let c = card();
        // EF ICCID, no AID: the card session.
        let r = plan(
            &io(command::READ_BINARY, 0x2fe2, "3F00", (0, 0, 10), ""),
            &c,
            0,
        )
        .unwrap();
        assert_eq!(r.session, uim::Session::new(session_type::CARD_SLOT_1));
        assert_eq!(r.file, files::ef_iccid());
        assert_eq!(
            r.op,
            FileOp::ReadBinary {
                offset: 0,
                length: 10
            }
        );
        // The USIM (primary GW application): provisioning session.
        let r = plan(
            &io(
                command::READ_RECORD,
                0x6f40,
                "3F007FFF",
                (1, 4, 28),
                "a0000000871002",
            ),
            &c,
            0,
        )
        .unwrap();
        assert_eq!(
            r.session,
            uim::Session::new(session_type::PRIMARY_GW_PROVISIONING)
        );
        assert_eq!(
            r.op,
            FileOp::ReadRecord {
                record: 1,
                length: 28
            }
        );
        // The ISIM: non-provisioning, by AID.
        let r = plan(
            &io(
                command::GET_RESPONSE,
                0x6f02,
                "3F007FFF",
                (0, 0, 15),
                "A0000000871004",
            ),
            &c,
            0,
        )
        .unwrap();
        assert_eq!(
            r.session,
            uim::Session {
                session_type: session_type::NONPROVISIONING_SLOT_1,
                aid: ISIM_AID.to_vec()
            }
        );
        let (id, payload) = r.payload().unwrap();
        assert_eq!(id, uim::msg::GET_FILE_ATTRIBUTES);
        assert_eq!(&payload[..5], [0x01, 9, 0, 4, 7]);
    }

    #[test]
    fn plan_rejects() {
        let c = card();
        let e = |io: IccIo| plan(&io, &c, 0).unwrap_err();
        // Unknown AID, bad path, out-of-range P3, writes, relative records.
        assert_eq!(
            e(io(
                command::READ_BINARY,
                0x6f07,
                "3F007FFF",
                (0, 0, 9),
                "A000"
            )),
            radio_error::INVALID_ARGUMENTS
        );
        assert_eq!(
            e(io(command::READ_BINARY, 0x6f07, "XYZ0", (0, 0, 9), "")),
            radio_error::INVALID_ARGUMENTS
        );
        assert_eq!(
            e(io(command::READ_BINARY, 0x6f07, "3F00", (0, 0, 65536), "")),
            radio_error::INVALID_ARGUMENTS
        );
        assert_eq!(
            e(io(
                command::READ_RECORD,
                0x6f3a,
                "3F007F10",
                (1, 4, 256),
                ""
            )),
            radio_error::INVALID_ARGUMENTS
        );
        // A transparent file over 255 bytes is read whole.
        assert_eq!(
            plan(
                &io(command::READ_BINARY, 0x6f61, "3F007FFF", (0, 0, 300), ""),
                &c,
                0
            )
            .unwrap()
            .op,
            FileOp::ReadBinary {
                offset: 0,
                length: 300
            }
        );
        assert_eq!(
            e(io(command::UPDATE_BINARY, 0x6f07, "3F00", (0, 0, 1), "")),
            radio_error::REQUEST_NOT_SUPPORTED
        );
        assert_eq!(
            e(io(command::READ_RECORD, 0x6f3a, "3F007F10", (0, 2, 28), "")),
            radio_error::REQUEST_NOT_SUPPORTED
        );
        // No second slot on this card list.
        assert_eq!(
            plan(
                &io(
                    command::READ_BINARY,
                    0x6f07,
                    "3F007FFF",
                    (0, 0, 9),
                    "A0000000871002"
                ),
                &c,
                1
            )
            .unwrap_err(),
            radio_error::INVALID_ARGUMENTS
        );
    }

    #[test]
    fn read_results() {
        let op = FileOp::ReadBinary {
            offset: 0,
            length: 3,
        };
        // Success with status words and data.
        let m = response(
            ResponseResult::SUCCESS,
            &[0x10, 2, 0, 0x90, 0x00, 0x11, 5, 0, 3, 0, 0x98, 0x13, 0x00],
        );
        let (err, r) = result(op, &m);
        assert_eq!((err, r.sw1, r.sw2), (radio_error::NONE, 0x90, 0));
        assert_eq!(r.sim_response.expose(), "981300");
        assert!(!format!("{r:?}").contains("9813"));
        // The card refused: its status words, no error.
        let m = response(
            ResponseResult::failure(error_code::ACCESS_DENIED),
            &[0x10, 2, 0, 0x69, 0x82],
        );
        let (err, r) = result(op, &m);
        assert_eq!((err, r.sw1, r.sw2), (radio_error::NONE, 0x69, 0x82));
        assert_eq!(r.sim_response.expose(), "");
        // No status words: a missing file looks like the card's answer,
        // anything else is SIM_ERR.
        let m = response(ResponseResult::failure(error_code::SIM_FILE_NOT_FOUND), &[]);
        assert_eq!(result(op, &m).1.sw1, 0x6a);
        let m = response(ResponseResult::failure(error_code::INTERNAL), &[]);
        assert_eq!(result(op, &m).0, radio_error::SIM_ERR);
        // A QMI failure with "success" status words isn't a success.
        let m = response(
            ResponseResult::failure(error_code::DEVICE_NOT_READY),
            &[0x10, 2, 0, 0x90, 0x00],
        );
        assert_eq!(result(op, &m).0, radio_error::SIM_ERR);
        // GET RESPONSE without attributes.
        let m = response(ResponseResult::SUCCESS, &[0x10, 2, 0, 0x90, 0x00]);
        assert_eq!(result(FileOp::GetResponse, &m).0, radio_error::SIM_ERR);
        // Malformed.
        let m = response(ResponseResult::SUCCESS, &[0x11, 1, 0, 9]);
        assert_eq!(result(op, &m).0, radio_error::INTERNAL_ERR);
    }

    #[test]
    fn get_response_layout() {
        let mut attrs = vec![
            0x3c,
            0x00,
            0x3a,
            0x6f,
            file_type::LINEAR_FIXED,
            0x1e,
            0x00,
            0x02,
            0x00,
        ];
        attrs.extend_from_slice(&[0; 15]);
        attrs.extend_from_slice(&[0, 0]);
        let mut tlvs = vec![0x11, attrs.len() as u8, 0];
        tlvs.extend_from_slice(&attrs);
        let m = response(ResponseResult::SUCCESS, &tlvs);
        let (err, r) = result(FileOp::GetResponse, &m);
        assert_eq!((err, r.sw1, r.sw2), (radio_error::NONE, 0x90, 0x00));
        // Size 60, EF 6F3A, EF, linear fixed, 30-byte records.
        assert_eq!(r.sim_response.expose(), "0000003C6F3A04000000000102011E");

        let a = uim::FileAttributes {
            file_size: 0,
            file_id: 0x6f46,
            file_type: file_type::TRANSPARENT,
            record_size: 0,
            record_count: 0,
            raw: vec![],
        };
        let g = get_response_2g(&a);
        assert_eq!((g[2], g[3], g[6], g[13], g[14]), (0, 0, 4, 0, 0));
    }

    #[test]
    fn imsi() {
        let c = card();
        for aid in ["", "A0000000871002"] {
            let r = imsi_request(&c, 0, aid).unwrap();
            assert_eq!(
                r.session,
                uim::Session::new(session_type::PRIMARY_GW_PROVISIONING)
            );
            assert_eq!(r.file, FileId::new(files::EF_IMSI, &[0x3f00, 0x7fff]));
        }
        // The ISIM has no EF IMSI.
        assert_eq!(
            imsi_request(&c, 0, "A0000000871004").unwrap_err(),
            radio_error::REQUEST_NOT_SUPPORTED
        );
        assert_eq!(
            imsi_request(&c, 1, "").unwrap_err(),
            radio_error::INVALID_SIM_STATE
        );

        let m = response(
            ResponseResult::SUCCESS,
            &[
                0x10, 2, 0, 0x90, 0, 0x11, 11, 0, 9, 0, 0x08, 0x09, 0x10, 0x10, 0x10, 0x32, 0x54,
                0x76, 0x98,
            ],
        );
        let imsi = imsi_result(&m).unwrap();
        assert_eq!(imsi.expose(), "001010123456789");
        let m = response(ResponseResult::failure(error_code::DEVICE_NOT_READY), &[]);
        assert_eq!(imsi_result(&m).unwrap_err(), radio_error::SIM_ERR);
    }
}
