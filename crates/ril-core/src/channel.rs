// SPDX-License-Identifier: Apache-2.0

//! `IRadioSim` logical channels and APDUs (`iccOpenLogicalChannel`,
//! `iccTransmitApduLogicalChannel`, `iccTransmitApduBasicChannel`,
//! `iccCloseLogicalChannel[WithSessionInfo]`) on QMI UIM Open Logical
//! Channel, Send APDU and Logical Channel.
//!
//! Android uses them for the carrier privilege rules (ARA-M, then the
//! PKCS#15 ARF) and OMAPI. Command APDUs are built as ISO/IEC 7816-4
//! section 5.1 lays them out (case 1 to 3: header, then Le, or Lc and the
//! data); the logical channel goes into the class byte (section 5.4.1).
//! APDU data and responses can hold any file's contents, so they only
//! travel as [`Sensitive`].

use crate::aidl::{radio_error, IccIoResult, SimApdu};
use crate::sim::{hex_upper, parse_hex};
use qmi::uim::{self, fci, ApduResponse, LogicalChannelResponse};
use qmi::{error_code, Message, Sensitive};

/// The QMI slot number (from 1) for card index `slot` (from 0).
pub fn qmi_slot(slot: u8) -> u8 {
    slot + 1
}

/// What SELECT should return, from the P2 Android passes (ISO/IEC 7816-4
/// table 40, bits 4-3); `None` (no TLV, the modem's default) for a
/// negative P2.
pub fn fci_for_p2(p2: i32) -> Option<u8> {
    if p2 < 0 {
        return None;
    }
    Some(match p2 & 0x0c {
        0x00 => fci::FCI,
        0x04 => fci::FCP,
        0x08 => fci::FMD,
        _ => fci::NO_DATA,
    })
}

/// The Open Logical Channel payload for the application `aid_hex` on card
/// `slot`, or `INVALID_ARGUMENTS`.
pub fn open_request(slot: u8, aid_hex: &str, p2: i32) -> Result<Vec<u8>, i32> {
    let aid = parse_hex(aid_hex).ok_or(radio_error::INVALID_ARGUMENTS)?;
    if aid.len() > 16 || p2 > 0xff {
        return Err(radio_error::INVALID_ARGUMENTS);
    }
    uim::open_logical_channel_request(qmi_slot(slot), &aid, fci_for_p2(p2))
        .map_err(|_| radio_error::INVALID_ARGUMENTS)
}

/// The `RadioError` for a failed open: no such application (`6A 82`),
/// no channel or memory left (`6A 81`, `6A 84`, `68 81`), else `SIM_ERR`.
fn open_error(r: &LogicalChannelResponse) -> i32 {
    match r.card_result.map(|c| (c.sw1, c.sw2)) {
        Some((0x6a, 0x82)) => radio_error::NO_SUCH_ELEMENT,
        Some((0x6a, 0x81 | 0x84) | (0x68, 0x81)) => radio_error::MISSING_RESOURCE,
        _ => match r.result.error {
            error_code::SIM_FILE_NOT_FOUND => radio_error::NO_SUCH_ELEMENT,
            error_code::NO_MEMORY => radio_error::MISSING_RESOURCE,
            _ => radio_error::SIM_ERR,
        },
    }
}

/// `(channel, selectResponse)` from an Open Logical Channel response:
/// the SELECT answer followed by its status words (`90 00` if the modem
/// doesn't give them), as `iccOpenLogicalChannelResponse` returns it.
pub fn open_result(m: &Message) -> Result<(i32, Vec<u8>), i32> {
    let r = LogicalChannelResponse::parse(m).map_err(|_| radio_error::INTERNAL_ERR)?;
    if !r.result.is_success() {
        return Err(open_error(&r));
    }
    let channel = r.channel.ok_or(radio_error::INTERNAL_ERR)?;
    let mut select = r.select_response.unwrap_or_default();
    let sw = r.card_result.map_or([0x90, 0x00], |c| [c.sw1, c.sw2]);
    select.extend_from_slice(&sw);
    Ok((channel as i32, select))
}

/// The Logical Channel payload closing `channel` on card `slot`.
pub fn close_request(slot: u8, channel: i32) -> Result<Vec<u8>, i32> {
    let ch = valid_channel(channel)?;
    uim::close_logical_channel_request(qmi_slot(slot), ch)
        .map_err(|_| radio_error::INVALID_ARGUMENTS)
}

/// The `RadioError` for a Logical Channel (close) response.
pub fn close_result(m: &Message) -> i32 {
    match LogicalChannelResponse::parse(m) {
        Ok(r) if r.result.is_success() => radio_error::NONE,
        Ok(r) if r.result.error == error_code::INVALID_ARGUMENT => radio_error::INVALID_ARGUMENTS,
        Ok(_) => radio_error::SIM_ERR,
        Err(_) => radio_error::INTERNAL_ERR,
    }
}

/// Logical channels are 1 to 19 (ISO/IEC 7816-4 section 5.4.1).
fn valid_channel(channel: i32) -> Result<u8, i32> {
    match channel {
        1..=19 => Ok(channel as u8),
        _ => Err(radio_error::INVALID_ARGUMENTS),
    }
}

/// `cla` with logical channel `channel` in it: bits 2-1 for channels
/// 0-3 (first interindustry class), bit 7 and bits 4-1 for 4-19 (further
/// interindustry class). Bit 8 (proprietary class), chaining and secure
/// messaging bits are kept. Idempotent, so a class that already names the
/// channel is left as it is.
pub fn class_with_channel(cla: u8, channel: u8) -> u8 {
    match channel {
        0..=3 => (cla & 0xbc) | channel,
        _ => (cla & 0xb0) | 0x40 | (channel - 4),
    }
}

/// The command APDU bytes for `a` on `channel` (0 for the basic
/// channel): CLA INS P1 P2, then nothing (P3 negative), Le (P3, no data)
/// or Lc and the data. `INVALID_ARGUMENTS` for a field out of range or
/// data that isn't hex or is over 255 bytes.
pub fn command_apdu(a: &SimApdu, channel: u8) -> Result<Sensitive<Vec<u8>>, i32> {
    let bad = radio_error::INVALID_ARGUMENTS;
    let byte = |v: i32| u8::try_from(v).map_err(|_| bad);
    let data = parse_hex(a.data.expose()).ok_or(bad)?;
    let mut v = Vec::with_capacity(5 + data.len());
    v.extend_from_slice(&[
        class_with_channel(byte(a.cla)?, channel),
        byte(a.instruction)?,
        byte(a.p1)?,
        byte(a.p2)?,
    ]);
    if data.is_empty() {
        if a.p3 >= 0 {
            v.push(byte(a.p3)?);
        }
    } else {
        v.push(u8::try_from(data.len()).map_err(|_| bad)?);
        v.extend_from_slice(&data);
    }
    Ok(Sensitive::new(v))
}

/// The Send APDU payload for `a` on card `slot`: on its logical channel
/// (`sessionId`) if `logical`, else the basic channel.
pub fn apdu_request(slot: u8, a: &SimApdu, logical: bool) -> Result<Sensitive<Vec<u8>>, i32> {
    let channel = if logical {
        Some(valid_channel(a.session_id)?)
    } else {
        None
    };
    let apdu = command_apdu(a, channel.unwrap_or(0))?;
    uim::send_apdu_request(qmi_slot(slot), apdu.expose(), channel)
        .map(Sensitive::new)
        .map_err(|_| radio_error::INVALID_ARGUMENTS)
}

/// The GET RESPONSE command that fetches what a `61 xx` answer announced
/// (`xx` bytes, 0 meaning 256), on `channel`.
pub fn get_response(channel: u8, sw2: u8) -> SimApdu {
    SimApdu {
        session_id: channel as i32,
        cla: class_with_channel(0x00, channel) as i32,
        instruction: 0xc0,
        p1: 0,
        p2: 0,
        p3: sw2 as i32,
        data: Sensitive::default(),
    }
}

/// The response APDU from a Send APDU response: `(data, sw1, sw2)`, or
/// the `RadioError` for a failure without one.
pub fn apdu_response(m: &Message) -> Result<(Sensitive<Vec<u8>>, u8, u8), i32> {
    let r = ApduResponse::parse(m).map_err(|_| radio_error::INTERNAL_ERR)?;
    match r.response {
        Some(resp) if resp.expose().len() >= 2 => {
            let b = resp.expose();
            let n = b.len() - 2;
            Ok((Sensitive::new(b[..n].to_vec()), b[n], b[n + 1]))
        }
        _ if r.result.is_success() => Err(radio_error::INTERNAL_ERR),
        _ => Err(match r.result.error {
            error_code::INVALID_ARGUMENT => radio_error::INVALID_ARGUMENTS,
            _ => radio_error::SIM_ERR,
        }),
    }
}

/// An `IccIoResult` from a response APDU's data and status words.
pub fn icc_io_result(data: &[u8], sw1: u8, sw2: u8) -> IccIoResult {
    IccIoResult {
        sw1: sw1 as i32,
        sw2: sw2 as i32,
        sim_response: Sensitive::new(hex_upper(data)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qmi::{MessageType, ResponseResult, TlvWriter, RESULT_TLV};

    fn response(id: u16, result: ResponseResult, tlvs: &[u8]) -> Message {
        let mut p = TlvWriter::new().put(RESULT_TLV, &result).finish().unwrap();
        p.extend_from_slice(tlvs);
        Message::new(MessageType::Response, 1, id, p).unwrap()
    }

    fn apdu(cla: i32, ins: i32, p3: i32, data: &str) -> SimApdu {
        SimApdu {
            session_id: 1,
            cla,
            instruction: ins,
            p1: 0xff,
            p2: 0x40,
            p3,
            data: Sensitive::new(data.into()),
        }
    }

    #[test]
    fn p2_to_fci() {
        assert_eq!(fci_for_p2(0x00), Some(fci::FCI));
        assert_eq!(fci_for_p2(0x04), Some(fci::FCP));
        assert_eq!(fci_for_p2(0x08), Some(fci::FMD));
        assert_eq!(fci_for_p2(0x0c), Some(fci::NO_DATA));
        assert_eq!(fci_for_p2(-1), None);
    }

    #[test]
    fn open_payload_and_results() {
        // ARA-M AID (GlobalPlatform, public).
        let p = open_request(0, "A00000015141434C00", 0x00).unwrap();
        let mut want = vec![0x01, 1, 0, 1, 0x10, 10, 0, 9];
        want.extend_from_slice(&[0xa0, 0, 0, 0x01, 0x51, 0x41, 0x43, 0x4c, 0x00]);
        want.extend_from_slice(&[0x11, 1, 0, fci::FCI]);
        assert_eq!(p, want);
        assert_eq!(
            open_request(0, "A0F", 0),
            Err(radio_error::INVALID_ARGUMENTS)
        );

        let id = uim::msg::OPEN_LOGICAL_CHANNEL;
        let ok = response(
            id,
            ResponseResult::SUCCESS,
            &[
                0x10, 1, 0, 2, 0x11, 2, 0, 0x90, 0x00, 0x12, 3, 0, 2, 0x6f, 0x00,
            ],
        );
        assert_eq!(open_result(&ok), Ok((2, vec![0x6f, 0x00, 0x90, 0x00])));
        let missing = response(
            id,
            ResponseResult::failure(error_code::INTERNAL),
            &[0x11, 2, 0, 0x6a, 0x82],
        );
        assert_eq!(open_result(&missing), Err(radio_error::NO_SUCH_ELEMENT));
        let full = response(
            id,
            ResponseResult::failure(error_code::INTERNAL),
            &[0x11, 2, 0, 0x68, 0x81],
        );
        assert_eq!(open_result(&full), Err(radio_error::MISSING_RESOURCE));
        let other = response(id, ResponseResult::failure(error_code::INTERNAL), &[]);
        assert_eq!(open_result(&other), Err(radio_error::SIM_ERR));
    }

    #[test]
    fn close() {
        assert_eq!(
            close_request(0, 3).unwrap(),
            vec![0x01, 1, 0, 1, 0x11, 1, 0, 3]
        );
        assert_eq!(close_request(0, 0), Err(radio_error::INVALID_ARGUMENTS));
        let id = uim::msg::LOGICAL_CHANNEL;
        assert_eq!(
            close_result(&response(id, ResponseResult::SUCCESS, &[])),
            radio_error::NONE
        );
        assert_eq!(
            close_result(&response(
                id,
                ResponseResult::failure(error_code::INVALID_ARGUMENT),
                &[]
            )),
            radio_error::INVALID_ARGUMENTS
        );
    }

    #[test]
    fn class_byte_channels() {
        assert_eq!(class_with_channel(0x80, 1), 0x81);
        assert_eq!(class_with_channel(0x81, 1), 0x81);
        assert_eq!(class_with_channel(0x00, 3), 0x03);
        assert_eq!(class_with_channel(0x80, 4), 0xc0);
        assert_eq!(class_with_channel(0x00, 19), 0x4f);
        assert_eq!(class_with_channel(0x0c, 0), 0x0c);
    }

    #[test]
    fn command_apdus() {
        // GET DATA (ARA-M "get all"), case 2: Le only.
        let a = apdu(0x80, 0xca, 0, "");
        assert_eq!(
            command_apdu(&a, 1).unwrap().expose(),
            &[0x81, 0xca, 0xff, 0x40, 0x00]
        );
        // Case 1: no P3.
        assert_eq!(
            command_apdu(&apdu(0x00, 0x70, -1, ""), 0).unwrap().expose(),
            &[0x00, 0x70, 0xff, 0x40]
        );
        // Case 3: Lc from the data.
        assert_eq!(
            command_apdu(&apdu(0x00, 0xa4, 2, "3f00"), 2)
                .unwrap()
                .expose(),
            &[0x02, 0xa4, 0xff, 0x40, 0x02, 0x3f, 0x00]
        );
        assert_eq!(
            command_apdu(&apdu(0x100, 0xa4, 0, ""), 0).unwrap_err(),
            radio_error::INVALID_ARGUMENTS
        );
        assert_eq!(
            command_apdu(&apdu(0x00, 0xa4, 0, "zz"), 0).unwrap_err(),
            radio_error::INVALID_ARGUMENTS
        );
        // Send APDU payload: slot, APDU (u16 length), channel.
        let p = apdu_request(0, &a, true).unwrap();
        assert_eq!(format!("{p:?}"), "Sensitive(..)");
        assert_eq!(
            p.expose(),
            &[0x01, 1, 0, 1, 0x02, 7, 0, 5, 0, 0x81, 0xca, 0xff, 0x40, 0x00, 0x10, 1, 0, 1]
        );
        let mut basic = a.clone();
        basic.session_id = 0;
        assert_eq!(
            apdu_request(0, &basic, false).unwrap().expose(),
            &[0x01, 1, 0, 1, 0x02, 7, 0, 5, 0, 0x80, 0xca, 0xff, 0x40, 0x00]
        );
        assert_eq!(
            apdu_request(0, &basic, true).unwrap_err(),
            radio_error::INVALID_ARGUMENTS
        );
        let g = get_response(5, 0x10);
        assert_eq!(
            command_apdu(&g, 5).unwrap().expose(),
            &[0x41, 0xc0, 0x00, 0x00, 0x10]
        );
    }

    #[test]
    fn apdu_responses() {
        let id = uim::msg::SEND_APDU;
        let m = response(
            id,
            ResponseResult::SUCCESS,
            &[0x10, 6, 0, 4, 0, 0xff, 0x40, 0x90, 0x00],
        );
        let (d, sw1, sw2) = apdu_response(&m).unwrap();
        assert_eq!(
            (d.expose().as_slice(), sw1, sw2),
            (&[0xff, 0x40][..], 0x90, 0x00)
        );
        let r = icc_io_result(d.expose(), sw1, sw2);
        assert_eq!(
            (r.sw1, r.sw2, r.sim_response.expose().as_str()),
            (0x90, 0, "FF40")
        );
        let m = response(id, ResponseResult::failure(error_code::INTERNAL), &[]);
        assert_eq!(apdu_response(&m).unwrap_err(), radio_error::SIM_ERR);
        let m = response(id, ResponseResult::SUCCESS, &[]);
        assert_eq!(apdu_response(&m).unwrap_err(), radio_error::INTERNAL_ERR);
    }
}
