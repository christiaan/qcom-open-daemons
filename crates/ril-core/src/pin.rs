// SPDX-License-Identifier: Apache-2.0

//! `IRadioSim` PIN requests (`supplyIccPinForApp`, `supplyIccPukForApp`,
//! `supplyIccPin2ForApp`, `supplyIccPuk2ForApp`, `changeIccPinForApp`,
//! `changeIccPin2ForApp`, and `setFacilityLockForApp` for "SC") on QMI
//! UIM Verify, Unblock and Change PIN and Set PIN Protection.
//!
//! [`plan`] checks the codes and picks the session and PIN id; the service
//! sends [`PinRequest::msg_id`] with [`PinRequest::payload`] through
//! `Client::request` (a wrong PIN is a QMI failure that still carries the
//! retries left) and answers with [`result`]. The codes live only in
//! [`qmi::uim::Pin`]s: nothing here prints them.

use crate::aidl::radio_error;
use crate::sim::{self, parse_hex};
use qmi::uim::{self, pin_id, Pin, PinOperation, PinResponse};
use qmi::{error_code, Message, Sensitive};

/// Which code a request is about: PIN1 (or the universal PIN that
/// replaces it) or PIN2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    Pin1,
    Pin2,
}

/// An `IRadioSim` PIN request's codes, as Android passes them.
#[derive(Clone, Copy)]
pub enum Action<'a> {
    /// `supplyIccPin[2]ForApp`.
    Supply(&'a str),
    /// `supplyIccPuk[2]ForApp`: PUK and new PIN.
    Unblock { puk: &'a str, new_pin: &'a str },
    /// `changeIccPin[2]ForApp`: old and new PIN.
    Change { old_pin: &'a str, new_pin: &'a str },
    /// `setFacilityLockForApp("SC")`: turn the PIN check on or off.
    Protect { enable: bool, pin: &'a str },
}

impl std::fmt::Debug for Action<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Action::Supply(_) => "Supply(..)",
            Action::Unblock { .. } => "Unblock(..)",
            Action::Change { .. } => "Change(..)",
            Action::Protect { enable: true, .. } => "Protect(on, ..)",
            Action::Protect { enable: false, .. } => "Protect(off, ..)",
        })
    }
}

/// The codes, checked.
#[derive(Debug, Clone)]
enum Codes {
    Verify(Pin),
    Unblock { puk: Pin, new_pin: Pin },
    Change { old_pin: Pin, new_pin: Pin },
    Protect { enable: bool, pin: Pin },
}

/// A planned PIN request. `Debug` shows the session and PIN id only.
#[derive(Debug, Clone)]
pub struct PinRequest {
    pub session: uim::Session,
    /// [`pin_id`].
    pub pin_id: u8,
    codes: Codes,
}

impl PinRequest {
    fn operation(&self) -> PinOperation<'_> {
        match &self.codes {
            Codes::Verify(p) => PinOperation::Verify(p),
            Codes::Unblock { puk, new_pin } => PinOperation::Unblock { puk, new_pin },
            Codes::Change { old_pin, new_pin } => PinOperation::Change { old_pin, new_pin },
            Codes::Protect { enable, pin } => PinOperation::Protect {
                enable: *enable,
                pin,
            },
        }
    }

    pub fn msg_id(&self) -> u16 {
        self.operation().msg_id()
    }

    /// The request payload. It holds the codes: wipe it with
    /// [`qmi::wipe`] after sending.
    pub fn payload(&self) -> Result<Sensitive<Vec<u8>>, qmi::EncodeError> {
        uim::pin_request(&self.session, self.pin_id, self.operation())
    }

    fn is_unblock(&self) -> bool {
        matches!(self.codes, Codes::Unblock { .. })
    }
}

/// Plans a PIN request for the application `aid_hex` on card `slot` (an
/// empty AID is the primary GW application), or the `RadioError` to
/// answer at once: `INVALID_ARGUMENTS` for a code of the wrong format
/// (PINs are 4 to 8 digits, PUKs 8) or an unknown AID.
///
/// PIN1 is sent as the universal PIN when the card status says it
/// replaces PIN1 for that application.
pub fn plan(
    card: &uim::CardStatus,
    slot: u8,
    aid_hex: &str,
    which: Which,
    action: Action<'_>,
) -> Result<PinRequest, i32> {
    let bad = radio_error::INVALID_ARGUMENTS;
    let codes = match action {
        Action::Supply(p) => Codes::Verify(Pin::from_pin(p).ok_or(bad)?),
        Action::Unblock { puk, new_pin } => Codes::Unblock {
            puk: Pin::from_puk(puk).ok_or(bad)?,
            new_pin: Pin::from_pin(new_pin).ok_or(bad)?,
        },
        Action::Change { old_pin, new_pin } => Codes::Change {
            old_pin: Pin::from_pin(old_pin).ok_or(bad)?,
            new_pin: Pin::from_pin(new_pin).ok_or(bad)?,
        },
        Action::Protect { enable, pin } => Codes::Protect {
            enable,
            pin: Pin::from_pin(pin).ok_or(bad)?,
        },
    };
    let aid = parse_hex(aid_hex).ok_or(bad)?;
    let (idx, app) = sim::find_app(card, slot, &aid).ok_or(radio_error::INVALID_SIM_STATE)?;
    let session = sim::app_session_at(card, slot, idx).ok_or(bad)?;
    let pin_id = match which {
        Which::Pin1 if app.upin_replaces_pin1 => pin_id::UPIN,
        Which::Pin1 => pin_id::PIN1,
        Which::Pin2 => pin_id::PIN2,
    };
    Ok(PinRequest {
        session,
        pin_id,
        codes,
    })
}

/// The answer to a PIN request: `RadioError` and `remainingRetries`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinResult {
    pub error: i32,
    /// PIN attempts left (PUK attempts for an unblock); -1 if unknown.
    pub remaining_retries: i32,
}

/// Maps `req`'s response `m`.
///
/// A wrong code is `PASSWORD_INCORRECT` with the attempts left. A code
/// that is now blocked is `PASSWORD_INCORRECT` with 0 left for PIN1 (the
/// next card status says PUK), `SIM_PUK2` for PIN2, as the AIDL lists.
pub fn result(req: &PinRequest, m: &Message) -> PinResult {
    let Ok(r) = PinResponse::parse(m) else {
        return PinResult {
            error: radio_error::INTERNAL_ERR,
            remaining_retries: -1,
        };
    };
    let left = r
        .retries
        .map_or(-1, |t| if req.is_unblock() { t.unblock } else { t.verify } as i32);
    let pin2 = req.pin_id == pin_id::PIN2;
    let error = if r.result.is_success() {
        radio_error::NONE
    } else {
        match r.result.error {
            error_code::INCORRECT_PIN => radio_error::PASSWORD_INCORRECT,
            error_code::PIN_BLOCKED | error_code::PIN_ALWAYS_BLOCKED if pin2 => {
                radio_error::SIM_PUK2
            }
            error_code::PIN_BLOCKED | error_code::PIN_ALWAYS_BLOCKED => {
                return PinResult {
                    error: radio_error::PASSWORD_INCORRECT,
                    remaining_retries: 0,
                };
            }
            error_code::INVALID_ARGUMENT | error_code::INVALID_PIN_ID => {
                radio_error::INVALID_ARGUMENTS
            }
            error_code::DEVICE_NOT_READY
            | error_code::INCOMPATIBLE_STATE
            | error_code::NO_EFFECT => radio_error::INVALID_SIM_STATE,
            error_code::NO_MEMORY => radio_error::NO_MEMORY,
            _ => radio_error::INTERNAL_ERR,
        }
    };
    PinResult {
        error,
        remaining_retries: left,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::tests::{app_bytes, card_status_msg};
    use qmi::uim::{app_state, app_type, card_state, session_type, CardStatus};
    use qmi::{MessageType, ResponseResult, TlvWriter, RESULT_TLV};

    const USIM_AID: &[u8] = &[0xa0, 0, 0, 0, 0x87, 0x10, 0x02];

    fn card(upin: bool) -> CardStatus {
        let mut usim = app_bytes(
            app_type::USIM,
            app_state::PIN1_OR_UPIN_REQUIRED,
            (0, 0),
            USIM_AID,
            1,
        );
        // upin_replaces_pin1 follows the AID.
        usim[7 + USIM_AID.len()] = upin as u8;
        let m = card_status_msg(
            MessageType::Indication,
            0x0000,
            &[(card_state::PRESENT, vec![usim])],
        );
        CardStatus::parse(&m).unwrap()
    }

    fn response(result: ResponseResult, tlvs: &[u8]) -> Message {
        let mut p = TlvWriter::new().put(RESULT_TLV, &result).finish().unwrap();
        p.extend_from_slice(tlvs);
        Message::new(MessageType::Response, 1, uim::msg::VERIFY_PIN, p).unwrap()
    }

    #[test]
    fn plan_checks_codes_and_picks_session() {
        let c = card(false);
        let r = plan(&c, 0, "", Which::Pin1, Action::Supply("1234")).unwrap();
        assert_eq!(
            r.session,
            uim::Session::new(session_type::PRIMARY_GW_PROVISIONING)
        );
        assert_eq!((r.pin_id, r.msg_id()), (pin_id::PIN1, uim::msg::VERIFY_PIN));
        assert!(!format!("{r:?}").contains("1234"));
        assert!(!format!("{:?}", Action::Supply("1234")).contains("1234"));
        let p = r.payload().unwrap();
        assert_eq!(format!("{p:?}"), "Sensitive(..)");
        assert_eq!(
            p.expose(),
            &[0x01, 2, 0, 0, 0, 0x02, 6, 0, 1, 4, b'1', b'2', b'3', b'4']
        );

        let r = plan(
            &c,
            0,
            "a0000000871002",
            Which::Pin2,
            Action::Change {
                old_pin: "1111",
                new_pin: "22222222",
            },
        )
        .unwrap();
        assert_eq!((r.pin_id, r.msg_id()), (pin_id::PIN2, uim::msg::CHANGE_PIN));
        // UPIN replaces PIN1.
        let r = plan(&card(true), 0, "", Which::Pin1, Action::Supply("1234")).unwrap();
        assert_eq!(r.pin_id, pin_id::UPIN);

        let bad = radio_error::INVALID_ARGUMENTS;
        assert_eq!(
            plan(&c, 0, "", Which::Pin1, Action::Supply("12")).unwrap_err(),
            bad
        );
        assert_eq!(
            plan(
                &c,
                0,
                "",
                Which::Pin1,
                Action::Unblock {
                    puk: "1234",
                    new_pin: "1234"
                }
            )
            .unwrap_err(),
            bad
        );
        assert_eq!(
            plan(&c, 0, "zz", Which::Pin1, Action::Supply("1234")).unwrap_err(),
            bad
        );
        assert_eq!(
            plan(&c, 0, "A0000000871004", Which::Pin1, Action::Supply("1234")).unwrap_err(),
            radio_error::INVALID_SIM_STATE
        );
        assert_eq!(
            plan(&c, 1, "", Which::Pin1, Action::Supply("1234")).unwrap_err(),
            radio_error::INVALID_SIM_STATE
        );
    }

    #[test]
    fn results() {
        let c = card(false);
        let verify = plan(&c, 0, "", Which::Pin1, Action::Supply("1234")).unwrap();
        let unblock = plan(
            &c,
            0,
            "",
            Which::Pin1,
            Action::Unblock {
                puk: "12345678",
                new_pin: "1234",
            },
        )
        .unwrap();
        let pin2 = plan(&c, 0, "", Which::Pin2, Action::Supply("1234")).unwrap();
        let res = |req: &PinRequest, e: Option<u16>, tlvs: &[u8]| {
            let rr = e.map_or(ResponseResult::SUCCESS, ResponseResult::failure);
            result(req, &response(rr, tlvs))
        };
        let retries = [0x10, 2, 0, 2, 9];
        assert_eq!(
            res(&verify, None, &[]),
            PinResult {
                error: radio_error::NONE,
                remaining_retries: -1
            }
        );
        assert_eq!(
            res(&verify, Some(error_code::INCORRECT_PIN), &retries),
            PinResult {
                error: radio_error::PASSWORD_INCORRECT,
                remaining_retries: 2
            }
        );
        assert_eq!(
            res(&unblock, Some(error_code::INCORRECT_PIN), &retries),
            PinResult {
                error: radio_error::PASSWORD_INCORRECT,
                remaining_retries: 9
            }
        );
        assert_eq!(
            res(&verify, Some(error_code::PIN_BLOCKED), &[0x10, 2, 0, 0, 10]),
            PinResult {
                error: radio_error::PASSWORD_INCORRECT,
                remaining_retries: 0
            }
        );
        assert_eq!(
            res(&pin2, Some(error_code::PIN_BLOCKED), &[]).error,
            radio_error::SIM_PUK2
        );
        assert_eq!(
            res(&verify, Some(error_code::DEVICE_NOT_READY), &[]).error,
            radio_error::INVALID_SIM_STATE
        );
        assert_eq!(
            res(&verify, Some(error_code::INTERNAL), &[]).error,
            radio_error::INTERNAL_ERR
        );
        // Malformed retries TLV.
        assert_eq!(
            res(&verify, Some(error_code::INCORRECT_PIN), &[0x10, 1, 0, 2]).error,
            radio_error::INTERNAL_ERR
        );
    }

    #[test]
    fn protect_is_set_pin_protection() {
        let c = card(false);
        let a = Action::Protect {
            enable: false,
            pin: "1234",
        };
        assert!(!format!("{a:?}").contains("1234"));
        let r = plan(&c, 0, "", Which::Pin1, a).unwrap();
        assert_eq!(r.msg_id(), uim::msg::SET_PIN_PROTECTION);
        // PIN TLV: PIN1, disable, "1234".
        assert_eq!(
            r.payload().unwrap().expose(),
            &[0x01, 2, 0, 0, 0, 0x02, 7, 0, 1, 0, 4, b'1', b'2', b'3', b'4']
        );
        assert_eq!(
            plan(
                &c,
                0,
                "",
                Which::Pin1,
                Action::Protect {
                    enable: true,
                    pin: "12"
                }
            )
            .unwrap_err(),
            radio_error::INVALID_ARGUMENTS
        );
    }
}
