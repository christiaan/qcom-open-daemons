// SPDX-License-Identifier: Apache-2.0

//! QMI Voice (0x09): circuit-switched calls. Dial, answer and end a call,
//! the call list (Get All Call Info and the All Call Status indication)
//! and DTMF.
//!
//! Message and TLV ids from libqmi's `data/qmi-service-voice.json`. libqmi
//! documents only the calling-number TLV of Dial Call; the call type TLV
//! (0x10) is from the QMI Voice message layout oFono's `qmimodem` driver
//! sends and is optional here (to check on the phone). Enum values are
//! libqmi's published `QmiVoiceCallState`, `QmiVoiceCallDirection` and
//! `QmiVoiceCallMode` (recalled from its documentation, not re-checked
//! against a modem: to check on the phone). Call ids are the modem's, 1
//! and up; they stay valid until the call has ended.
//!
//! Remote party numbers are [`Sensitive`]: `Debug` prints nothing of them.

use crate::service::typed_client;
use crate::tlv::{encode_var_array, LenPrefix, Reader};
use crate::{DecodeError, Error, Message, MessageType, Sensitive, TlvWriter, Transport};
use std::time::Duration;

/// Message ids.
pub mod msg {
    pub const INDICATION_REGISTER: u16 = 0x0003;
    pub const DIAL_CALL: u16 = 0x0020;
    pub const END_CALL: u16 = 0x0021;
    pub const ANSWER_CALL: u16 = 0x0022;
    pub const BURST_DTMF: u16 = 0x0028;
    pub const START_CONT_DTMF: u16 = 0x0029;
    pub const STOP_CONT_DTMF: u16 = 0x002a;
    /// Indication.
    pub const ALL_CALL_STATUS: u16 = 0x002e;
    pub const GET_ALL_CALL_INFO: u16 = 0x002f;
}

/// `QmiVoiceCallState`.
pub mod call_state {
    pub const ORIGINATION: u8 = 1;
    pub const INCOMING: u8 = 2;
    pub const CONVERSATION: u8 = 3;
    pub const CC_IN_PROGRESS: u8 = 4;
    pub const ALERTING: u8 = 5;
    pub const HOLD: u8 = 6;
    pub const WAITING: u8 = 7;
    pub const DISCONNECTING: u8 = 8;
    pub const END: u8 = 9;
    pub const SETUP: u8 = 10;

    pub fn name(v: u8) -> &'static str {
        match v {
            ORIGINATION => "origination",
            INCOMING => "incoming",
            CONVERSATION => "conversation",
            CC_IN_PROGRESS => "cc-in-progress",
            ALERTING => "alerting",
            HOLD => "hold",
            WAITING => "waiting",
            DISCONNECTING => "disconnecting",
            END => "end",
            SETUP => "setup",
            _ => "?",
        }
    }
}

/// `QmiVoiceCallType`: the ordinary voice call, and the emergency call
/// (`QMI_VOICE_CALL_TYPE_EMERGENCY` in libqmi's `qmi-enums-voice.h`). An
/// emergency call setup carries no called number: with [`EMERGENCY`] the
/// network connects to the emergency centre whatever number is passed.
/// The guard ([`crate::guard`]) refuses every type but [`VOICE`].
pub mod call_type {
    pub const VOICE: u8 = 0;
    pub const EMERGENCY: u8 = 9;
}

/// `QmiVoiceCallDirection`.
pub mod direction {
    pub const MO: u8 = 1;
    pub const MT: u8 = 2;
}

/// `QmiVoiceCallMode`.
pub mod mode {
    pub const CDMA: u8 = 1;
    pub const GSM: u8 = 2;
    pub const UMTS: u8 = 3;
    pub const LTE: u8 = 4;
    pub const TD_SCDMA: u8 = 5;
    pub const UNKNOWN: u8 = 6;
}

/// `QmiVoicePresentation`.
pub mod presentation {
    pub const ALLOWED: u8 = 0;
    pub const RESTRICTED: u8 = 1;
    pub const UNAVAILABLE: u8 = 2;
}

/// Indication Register request. `call_notification` is TLV 0x13 (Call
/// Notification Events); `dtmf_events` TLV 0x10. Unlisted classes stay as
/// they are.
pub fn indication_register_request(call_notification: bool, dtmf_events: Option<bool>) -> Vec<u8> {
    let mut w = TlvWriter::new();
    if let Some(d) = dtmf_events {
        w.put(0x10, &d);
    }
    w.put(0x13, &call_notification);
    w.finish().expect("small fixed-size TLVs")
}

/// Dial Call request: TLV 0x01 the number as plain ASCII (digits, `*`,
/// `#`, maybe a leading `+`), the whole TLV being the string. The modem
/// takes it as typed; a number that is empty or too long for a TLV is an
/// encode error.
pub fn dial_request(number: &str, call_type: Option<u8>) -> Result<Vec<u8>, crate::EncodeError> {
    let mut w = TlvWriter::new();
    w.put_str(0x01, number);
    if let Some(t) = call_type {
        w.put(0x10, &t);
    }
    w.finish()
}

/// Answer Call and End Call request: TLV 0x01, the call id.
pub fn call_id_request(id: u8) -> Vec<u8> {
    TlvWriter::new().put(0x01, &id).finish().expect("one byte")
}

/// Burst DTMF request: TLV 0x01 the call id and the digits (length-prefixed
/// ASCII: 0-9, `*`, `#`, A-D).
pub fn burst_dtmf_request(id: u8, digits: &str) -> Result<Vec<u8>, crate::EncodeError> {
    let mut w = TlvWriter::new();
    w.put_with(0x01, |out| {
        out.push(id);
        encode_var_array(out, digits.as_bytes(), LenPrefix::U8)
    });
    w.finish()
}

/// Start Continuous DTMF request: TLV 0x01 the call id and one digit.
pub fn start_dtmf_request(id: u8, digit: char) -> Vec<u8> {
    TlvWriter::new()
        .put(0x01, &[id, digit as u8])
        .finish()
        .expect("two bytes")
}

/// Stop Continuous DTMF request: TLV 0x01, the call id.
pub fn stop_dtmf_request(id: u8) -> Vec<u8> {
    call_id_request(id)
}

/// One call of the call list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    pub id: u8,
    /// [`call_state`].
    pub state: u8,
    /// `QmiVoiceCallType` ([`call_type`]).
    pub call_type: u8,
    /// [`direction`].
    pub direction: u8,
    /// [`mode`].
    pub mode: u8,
    /// Part of a multi-party (conference) call.
    pub multipart: bool,
    /// Alternate line service, `QmiVoiceAls`.
    pub als: u8,
}

/// The remote party of a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteParty {
    pub id: u8,
    /// [`presentation`].
    pub presentation: u8,
    pub number: Sensitive<String>,
}

/// The call list: the response of Get All Call Info and the All Call
/// Status indication carry the same data under different TLV numbers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AllCallInfo {
    pub calls: Vec<Call>,
    pub remote_parties: Vec<RemoteParty>,
    /// Why the remote party TLV was dropped, if it didn't decode: the
    /// calls stand without it (`remote_parties` is then empty).
    pub party_error: Option<DecodeError>,
}

impl AllCallInfo {
    /// Parses a Get All Call Info response (TLVs 0x10, 0x11).
    pub fn parse_response(m: &Message) -> Result<Self, DecodeError> {
        Self::parse(m, 0x10, 0x11)
    }

    /// Parses an All Call Status indication (TLVs 0x01, 0x10).
    pub fn parse_indication(m: &Message) -> Result<Self, DecodeError> {
        Self::parse(m, 0x01, 0x10)
    }

    fn parse(m: &Message, calls_tlv: u8, parties_tlv: u8) -> Result<Self, DecodeError> {
        let calls = m
            .decode_tlv(calls_tlv, |r| {
                let n: u8 = r.read()?;
                (0..n)
                    .map(|_| {
                        Ok(Call {
                            id: r.read()?,
                            state: r.read()?,
                            call_type: r.read()?,
                            direction: r.read()?,
                            mode: r.read()?,
                            multipart: r.read()?,
                            als: r.read()?,
                        })
                    })
                    .collect::<Result<Vec<_>, DecodeError>>()
            })?
            .unwrap_or_default();
        // Optional, and of a layout that isn't confirmed on every modem: a
        // TLV that doesn't decode costs the numbers, not the calls. None of
        // it is kept, since a misread entry could name the wrong caller.
        let parties = m.decode_tlv(parties_tlv, |r: &mut Reader<'_>| {
            let n: u8 = r.read()?;
            (0..n)
                .map(|_| {
                    Ok(RemoteParty {
                        id: r.read()?,
                        presentation: r.read()?,
                        number: Sensitive::new(
                            String::from_utf8_lossy(r.prefixed_bytes(LenPrefix::U8)?).into_owned(),
                        ),
                    })
                })
                .collect::<Result<Vec<_>, DecodeError>>()
        });
        let (remote_parties, party_error) = match parties {
            Ok(p) => (p.unwrap_or_default(), None),
            Err(e) => (Vec::new(), Some(e)),
        };
        Ok(AllCallInfo {
            calls,
            remote_parties,
            party_error,
        })
    }

    /// The remote party of call `id`, if the modem named one.
    pub fn party(&self, id: u8) -> Option<&RemoteParty> {
        self.remote_parties.iter().find(|p| p.id == id)
    }
}

typed_client!(
    /// Voice client. [`msg::ALL_CALL_STATUS`] indications (parse with
    /// [`AllCallInfo::parse_indication`]) arrive on the underlying
    /// [`crate::Client`] after [`Voice::register_indications`].
    Voice,
    crate::service::VOICE
);

impl<T: Transport> Voice<T> {
    pub fn register_indications(
        &mut self,
        call_notification: bool,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.client.call(
            msg::INDICATION_REGISTER,
            &indication_register_request(call_notification, None),
            timeout,
        )?;
        Ok(())
    }

    /// Dials; the call id the modem gave the new call.
    pub fn dial(&mut self, number: &str, timeout: Duration) -> Result<u8, Error> {
        self.dial_as(number, None, timeout)
    }

    /// Dials with call type TLV 0x10 ([`call_type`]) if `call_type` is
    /// given; the call id the modem gave the new call.
    pub fn dial_as(
        &mut self,
        number: &str,
        call_type: Option<u8>,
        timeout: Duration,
    ) -> Result<u8, Error> {
        let m = self
            .client
            .call(msg::DIAL_CALL, &dial_request(number, call_type)?, timeout)?;
        Ok(m.require(0x10)?)
    }

    pub fn answer(&mut self, id: u8, timeout: Duration) -> Result<(), Error> {
        self.client
            .call(msg::ANSWER_CALL, &call_id_request(id), timeout)?;
        Ok(())
    }

    /// Ends call `id` (also rejects an incoming one).
    pub fn end(&mut self, id: u8, timeout: Duration) -> Result<(), Error> {
        self.client
            .call(msg::END_CALL, &call_id_request(id), timeout)?;
        Ok(())
    }

    pub fn all_call_info(&mut self, timeout: Duration) -> Result<AllCallInfo, Error> {
        let m = self.client.call(msg::GET_ALL_CALL_INFO, &[], timeout)?;
        Ok(AllCallInfo::parse_response(&m)?)
    }

    pub fn burst_dtmf(&mut self, id: u8, digits: &str, timeout: Duration) -> Result<(), Error> {
        self.client
            .call(msg::BURST_DTMF, &burst_dtmf_request(id, digits)?, timeout)?;
        Ok(())
    }

    pub fn start_dtmf(&mut self, id: u8, digit: char, timeout: Duration) -> Result<(), Error> {
        self.client.call(
            msg::START_CONT_DTMF,
            &start_dtmf_request(id, digit),
            timeout,
        )?;
        Ok(())
    }

    pub fn stop_dtmf(&mut self, id: u8, timeout: Duration) -> Result<(), Error> {
        self.client
            .call(msg::STOP_CONT_DTMF, &stop_dtmf_request(id), timeout)?;
        Ok(())
    }
}

/// Whether `m` is an All Call Status indication.
pub fn is_call_status(m: &Message) -> bool {
    m.msg_type() == MessageType::Indication && m.msg_id() == msg::ALL_CALL_STATUS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::testutil::*;
    use crate::Client;

    /// Call struct bytes: id, state, type, direction, mode, multipart, als.
    fn call(id: u8, state: u8, dir: u8) -> [u8; 7] {
        [id, state, call_type::VOICE, dir, mode::GSM, 0, 0]
    }

    #[test]
    fn requests_encode() {
        assert_eq!(indication_register_request(true, None), [0x13, 1, 0, 1]);
        assert_eq!(
            dial_request("+31612345678", None).unwrap(),
            [&[0x01, 12, 0][..], b"+31612345678"].concat()
        );
        assert_eq!(
            dial_request("112", Some(call_type::VOICE)).unwrap(),
            [&[0x01, 3, 0][..], b"112", &[0x10, 1, 0, 0]].concat()
        );
        // The emergency call: number as typed, then type 9 (#295).
        assert_eq!(
            dial_request("112", Some(call_type::EMERGENCY)).unwrap(),
            [0x01, 3, 0, b'1', b'1', b'2', 0x10, 1, 0, 9]
        );
        assert_eq!(call_id_request(2), [0x01, 1, 0, 2]);
        assert_eq!(
            burst_dtmf_request(1, "12#").unwrap(),
            [0x01, 5, 0, 1, 3, b'1', b'2', b'#']
        );
        assert_eq!(start_dtmf_request(1, '5'), [0x01, 2, 0, 1, b'5']);
        assert_eq!(stop_dtmf_request(1), [0x01, 1, 0, 1]);
    }

    #[test]
    fn call_list_in_response_and_indication() {
        let c = call(1, call_state::INCOMING, direction::MT);
        let num = b"0201234567";
        let mut party = vec![1, 1, presentation::ALLOWED, num.len() as u8];
        party.extend_from_slice(num);

        // Response numbering: 0x10 calls, 0x11 remote parties.
        let mut t = vec![0x10, 8, 0, 1];
        t.extend_from_slice(&c);
        t.extend_from_slice(&[0x11, party.len() as u8, 0]);
        t.extend_from_slice(&party);
        let m = parsed(MessageType::Response, msg::GET_ALL_CALL_INFO, &t);
        let info = AllCallInfo::parse_response(&m).unwrap();
        assert_eq!(info.calls.len(), 1);
        assert_eq!(info.calls[0].state, call_state::INCOMING);
        assert_eq!(info.calls[0].direction, direction::MT);
        assert_eq!(info.party(1).unwrap().number.expose(), "0201234567");
        assert!(info.party(2).is_none());
        assert!(!format!("{info:?}").contains("0201234567"));

        // Indication numbering: 0x01 calls, 0x10 remote parties.
        let mut t = vec![0x01, 8, 0, 1];
        t.extend_from_slice(&c);
        t.extend_from_slice(&[0x10, party.len() as u8, 0]);
        t.extend_from_slice(&party);
        let m = parsed(MessageType::Indication, msg::ALL_CALL_STATUS, &t);
        assert!(is_call_status(&m));
        assert_eq!(AllCallInfo::parse_indication(&m).unwrap(), info);

        // No calls at all: TLV absent or empty list.
        let m = parsed(
            MessageType::Indication,
            msg::ALL_CALL_STATUS,
            &[0x01, 1, 0, 0],
        );
        assert_eq!(
            AllCallInfo::parse_indication(&m).unwrap(),
            AllCallInfo::default()
        );
        let m = parsed(MessageType::Response, msg::GET_ALL_CALL_INFO, &[]);
        assert_eq!(
            AllCallInfo::parse_response(&m).unwrap(),
            AllCallInfo::default()
        );

        // A truncated call struct is an error, not a short list.
        let m = parsed(
            MessageType::Indication,
            msg::ALL_CALL_STATUS,
            &[0x01, 4, 0, 1, 1, 2, 3],
        );
        assert!(AllCallInfo::parse_indication(&m).is_err());

        // A remote party TLV that doesn't decode (number cut short, or
        // bytes left over) doesn't lose the call.
        for bad in [
            &[0x10, 6, 0, 1, 1, 0, 9, b'0', b'6'][..],
            &[0x10, 6, 0, 1, 1, 0, 1, b'0', b'6'],
            &[0x10, 0, 0],
        ] {
            let mut t = vec![0x01, 8, 0, 1];
            t.extend_from_slice(&c);
            t.extend_from_slice(bad);
            let m = parsed(MessageType::Indication, msg::ALL_CALL_STATUS, &t);
            let i = AllCallInfo::parse_indication(&m).unwrap();
            assert_eq!(i.calls, info.calls);
            assert!(i.remote_parties.is_empty());
            assert!(i.party_error.is_some());
        }
    }

    #[test]
    fn client_calls() {
        let mock = service(vec![
            (msg::INDICATION_REGISTER, vec![], vec![]),
            (msg::DIAL_CALL, vec![0x10, 1, 0, 3], vec![]),
            (msg::ANSWER_CALL, vec![0x10, 1, 0, 3], vec![]),
            (msg::END_CALL, vec![0x10, 1, 0, 3], vec![]),
            (msg::START_CONT_DTMF, vec![0x10, 1, 0, 3], vec![]),
            (msg::STOP_CONT_DTMF, vec![0x10, 1, 0, 3], vec![]),
            (msg::BURST_DTMF, vec![0x10, 1, 0, 3], vec![]),
            (
                msg::GET_ALL_CALL_INFO,
                [
                    &[0x10, 8, 0, 1][..],
                    &call(3, call_state::CONVERSATION, direction::MO),
                ]
                .concat(),
                vec![],
            ),
        ]);
        let mut v = Voice::new(Client::new(&mock, SERVER));
        v.register_indications(true, T).unwrap();
        assert_eq!(v.dial("0201234567", T).unwrap(), 3);
        v.answer(3, T).unwrap();
        v.end(3, T).unwrap();
        v.start_dtmf(3, '1', T).unwrap();
        v.stop_dtmf(3, T).unwrap();
        v.burst_dtmf(3, "12", T).unwrap();
        let info = v.all_call_info(T).unwrap();
        assert_eq!(info.calls[0].id, 3);
        assert_eq!(info.calls[0].state, call_state::CONVERSATION);
        assert_eq!(sent_payload(&mock, 1).0, msg::DIAL_CALL);
        assert_eq!(sent_payload(&mock, 1).1[..3], [0x01, 10, 0]);
    }
}
