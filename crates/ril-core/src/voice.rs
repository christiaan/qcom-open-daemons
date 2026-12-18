// SPDX-License-Identifier: Apache-2.0

//! Voice calls: `IRadioVoice` requests mapped to QMI Voice, and the
//! modem's call list mapped to `getCurrentCalls` / `callStateChanged`.
//!
//! - [`dial_string`]: Android's `Dial` (address, CLIR) becomes the string
//!   Dial Call takes. CLIR invocation and suppression are the GSM
//!   supplementary-service prefixes `#31#` and `*31#` (3GPP TS 22.030);
//!   whether the modem honours them is to be checked on the phone. 112
//!   and 911 never get one: `*31#112` may not be recognised as an
//!   emergency call.
//! - [`emergency_plan`]: how `emergencyDial` places a call (doha_android
//!   #295): as an emergency call (QMI call type 9), as a normal one, or
//!   not at all when Android says it is a test with an emergency number.
//! - [`calls`]: QMI calls to AIDL calls. A call in a state Android has no
//!   word for (disconnecting, end) is left out, which is how Android sees
//!   a call end. Set-up of an MO call counts as dialing.
//! - [`CallTable`]: the last list seen, to report `callStateChanged` only
//!   when the list Android would read has changed, and to find the call
//!   `acceptCall` and `rejectCall` mean (Android doesn't pass an index).
//!
//! Privacy: numbers stay [`Sensitive`] and are never formatted here.
//!
//! Sources: AOSP `hardware/interfaces/radio/aidl` (IRadioVoice, Call,
//! Dial, RadioError), libqmi's Voice JSON and enums, 3GPP TS 22.030 and
//! 24.008 (type of number).

use crate::aidl::radio_error;
use qmi::voice::{call_state, direction, presentation, AllCallInfo};
use qmi::Sensitive;

/// `Call.STATE_*`.
pub mod state {
    pub const ACTIVE: i32 = 0;
    pub const HOLDING: i32 = 1;
    pub const DIALING: i32 = 2;
    pub const ALERTING: i32 = 3;
    pub const INCOMING: i32 = 4;
    pub const WAITING: i32 = 5;
}

/// `Call.PRESENTATION_*`.
pub mod pres {
    pub const ALLOWED: i32 = 0;
    pub const RESTRICTED: i32 = 1;
    pub const UNKNOWN: i32 = 2;
}

/// `Dial.CLIR_*`.
pub mod clir {
    pub const DEFAULT: i32 = 0;
    pub const INVOCATION: i32 = 1;
    pub const SUPPRESSION: i32 = 2;
}

/// `EmergencyCallRouting`.
pub mod routing {
    pub const UNKNOWN: i32 = 0;
    pub const EMERGENCY: i32 = 1;
    pub const NORMAL: i32 = 2;
}

/// Numbers that are emergency numbers everywhere (3GPP TS 22.101 section
/// 10.1.1): no CLIR prefix goes in front of them.
const ALWAYS_EMERGENCY: [&str; 2] = ["112", "911"];

/// The longest number accepted: the TS 24.008 called party BCD number
/// holds 40 digits; 64 leaves room for the CLIR prefix and a `+`.
pub const MAX_NUMBER: usize = 64;

/// `android.hardware.radio.voice.Call`, the fields that are set. The rest
/// (`uusInfo`, `audioQuality`, `forwardedNumber`, `name` ...) take the
/// AIDL defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    /// `Call.STATE_*`.
    pub state: i32,
    /// The modem's call id (1 and up): what `hangup` is given.
    pub index: i32,
    /// Type of address, TS 24.008: 145 international, 129 other.
    pub toa: i32,
    pub is_mpty: bool,
    pub is_mt: bool,
    /// `Call.PRESENTATION_*` of the number.
    pub number_presentation: i32,
    pub number: Sensitive<String>,
}

/// The string for Dial Call, or the `RadioError` to answer at once. Only
/// digits, `*`, `#` and a leading `+` are dialed: Android has already
/// stripped separators, and pause/wait characters have no meaning here.
pub fn dial_string(address: &str, clir_mode: i32) -> Result<String, i32> {
    let body_ok = |s: &str| {
        s.chars()
            .all(|c| c.is_ascii_digit() || c == '*' || c == '#')
    };
    let digits = address.strip_prefix('+').unwrap_or(address);
    if digits.is_empty() || !body_ok(digits) || address.len() > MAX_NUMBER - 4 {
        return Err(radio_error::INVALID_ARGUMENTS);
    }
    let prefix = match clir_mode {
        _ if (0..=2).contains(&clir_mode) && ALWAYS_EMERGENCY.contains(&digits) => "",
        clir::DEFAULT => "",
        clir::INVOCATION => "#31#",
        clir::SUPPRESSION => "*31#",
        _ => return Err(radio_error::INVALID_ARGUMENTS),
    };
    Ok(format!("{prefix}{address}"))
}

/// How `emergencyDial` places the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmergencyPlan {
    /// Not at all: a test call (`isTesting`) to an emergency number, or one
    /// short enough to be one. Answered `OPERATION_NOT_ALLOWED`.
    Refuse,
    /// As a normal call (call type voice).
    Normal,
    /// As an emergency call (call type emergency).
    Emergency,
    /// As a normal call, and as an emergency call if the modem refuses
    /// that.
    NormalThenEmergency,
}

impl EmergencyPlan {
    pub fn name(self) -> &'static str {
        match self {
            EmergencyPlan::Refuse => "refuse",
            EmergencyPlan::Normal => "normal",
            EmergencyPlan::Emergency => "emergency",
            EmergencyPlan::NormalThenEmergency => "normal-then-emergency",
        }
    }
}

/// The plan for `emergencyDial` and the bare number to dial (never a CLIR
/// prefix: Android always passes suppression here), or the `RadioError` to
/// answer at once. First match wins:
/// 1. `is_testing`: Android says the number's only source is the test
///    list, so the call must not reach an emergency centre. An emergency
///    call setup carries no number, so it must be a normal call; and since
///    a modem may turn a plain 112 into an emergency call by itself, every
///    number the guard's [`qmi::guard::check_number`] holds for an
///    emergency number (or is up to 6 digits) is refused. The radio VTS
///    dials 911 this way.
/// 2. a number Dial Call can't take: `INVALID_ARGUMENTS`.
/// 3. routing normal, not dialed as a known emergency (`known_intent`) and
///    registered with full service: a normal call first.
/// 4. everything else: an emergency call.
///
/// Sources: AOSP `IRadioVoice.aidl` (emergencyDial),
/// `EmergencyCallRouting.aidl`, `RadioVoiceProxy.java` (isTesting).
pub fn emergency_plan(
    address: &str,
    routing: i32,
    known_intent: bool,
    is_testing: bool,
    registered: bool,
) -> Result<(String, EmergencyPlan), i32> {
    if is_testing && qmi::guard::check_number(address.as_bytes()).is_err() {
        return Ok((String::new(), EmergencyPlan::Refuse));
    }
    let number = dial_string(address, clir::DEFAULT)?;
    let plan = if is_testing {
        EmergencyPlan::Normal
    } else if routing == routing::NORMAL && !known_intent && registered {
        EmergencyPlan::NormalThenEmergency
    } else {
        EmergencyPlan::Emergency
    };
    Ok((number, plan))
}

/// Whether `c` is a DTMF character: 0-9, `*`, `#`, A-D (TS 23.014).
pub fn is_dtmf_digit(c: char) -> bool {
    c.is_ascii_digit() || matches!(c, '*' | '#' | 'A'..='D')
}

/// A call id as `hangup`'s `gsmIndex`.
pub fn call_id(index: i32) -> Result<u8, i32> {
    u8::try_from(index)
        .ok()
        .filter(|&i| i != 0)
        .ok_or(radio_error::INVALID_ARGUMENTS)
}

/// `Call.STATE_*` of a QMI call state, `None` for a call Android no
/// longer lists.
pub fn aidl_state(qmi_state: u8, qmi_direction: u8) -> Option<i32> {
    Some(match qmi_state {
        call_state::ORIGINATION | call_state::CC_IN_PROGRESS => state::DIALING,
        call_state::SETUP if qmi_direction == direction::MO => state::DIALING,
        call_state::ALERTING => state::ALERTING,
        call_state::INCOMING => state::INCOMING,
        call_state::CONVERSATION => state::ACTIVE,
        call_state::HOLD => state::HOLDING,
        call_state::WAITING => state::WAITING,
        // An MT call in SETUP isn't ringing yet; the modem follows with
        // INCOMING.
        _ => return None,
    })
}

/// The calls Android lists, by call id.
pub fn calls(info: &AllCallInfo) -> Vec<Call> {
    let mut out: Vec<Call> = info
        .calls
        .iter()
        .filter_map(|c| {
            let st = aidl_state(c.state, c.direction)?;
            let party = info.party(c.id);
            let number = party.map(|p| p.number.expose().clone()).unwrap_or_default();
            Some(Call {
                state: st,
                index: i32::from(c.id),
                toa: if number.starts_with('+') { 145 } else { 129 },
                is_mpty: c.multipart,
                is_mt: c.direction == direction::MT,
                number_presentation: match party.map(|p| p.presentation) {
                    Some(presentation::ALLOWED) => pres::ALLOWED,
                    Some(presentation::RESTRICTED) => pres::RESTRICTED,
                    _ => pres::UNKNOWN,
                },
                number: Sensitive::new(number),
            })
        })
        .collect();
    out.sort_by_key(|c| c.index);
    out
}

/// The last call list seen.
#[derive(Debug, Default)]
pub struct CallTable {
    calls: Vec<Call>,
}

impl CallTable {
    /// Records `info`; true if the list Android reads changed (the
    /// caller then sends `callStateChanged`).
    pub fn update(&mut self, info: &AllCallInfo) -> bool {
        let new = calls(info);
        let changed = new != self.calls;
        self.calls = new;
        changed
    }

    /// Forgets call `id` (the modem accepted End Call for it), so that it
    /// isn't shown as active if the modem's next list doesn't come; true
    /// if it was listed.
    pub fn remove(&mut self, id: u8) -> bool {
        let n = self.calls.len();
        self.calls.retain(|c| c.index != i32::from(id));
        self.calls.len() != n
    }

    /// Forgets every call (the modem went away); true if there were any.
    pub fn clear(&mut self) -> bool {
        let had = !self.calls.is_empty();
        self.calls.clear();
        had
    }

    pub fn calls(&self) -> &[Call] {
        &self.calls
    }

    /// The call `acceptCall` answers: the ringing one, else a waiting one.
    pub fn to_answer(&self) -> Option<u8> {
        self.find(state::INCOMING)
            .or_else(|| self.find(state::WAITING))
    }

    /// The call `rejectCall` ends: the ringing one only.
    pub fn to_reject(&self) -> Option<u8> {
        self.find(state::INCOMING)
    }

    /// The calls `hangupWaitingOrBackground` ends (AT+CHLD=0, TS 22.030):
    /// the ringing or waiting call if there is one, else every held call.
    pub fn waiting_or_background(&self) -> Vec<u8> {
        match self.to_answer() {
            Some(id) => vec![id],
            None => self.all(&[state::HOLDING]),
        }
    }

    /// The calls `hangupForegroundResumeBackground` ends: the active ones
    /// (several in a conference), and one still being set up.
    pub fn foreground(&self) -> Vec<u8> {
        self.all(&[state::ACTIVE, state::DIALING, state::ALERTING])
    }

    /// The call DTMF goes to: the active one.
    pub fn active(&self) -> Option<u8> {
        self.find(state::ACTIVE)
    }

    fn find(&self, st: i32) -> Option<u8> {
        self.all(&[st]).first().copied()
    }

    fn all(&self, states: &[i32]) -> Vec<u8> {
        self.calls
            .iter()
            .filter(|c| states.contains(&c.state))
            .filter_map(|c| u8::try_from(c.index).ok())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qmi::voice::{mode, Call as QCall, RemoteParty};

    fn q(id: u8, st: u8, dir: u8) -> QCall {
        QCall {
            id,
            state: st,
            call_type: 0,
            direction: dir,
            mode: mode::GSM,
            multipart: false,
            als: 0,
        }
    }

    fn info(calls: Vec<QCall>, parties: &[(u8, u8, &str)]) -> AllCallInfo {
        AllCallInfo {
            calls,
            remote_parties: parties
                .iter()
                .map(|&(id, p, n)| RemoteParty {
                    id,
                    presentation: p,
                    number: Sensitive::new(n.to_string()),
                })
                .collect(),
            party_error: None,
        }
    }

    #[test]
    fn dial_strings() {
        assert_eq!(
            dial_string("0201234567", clir::DEFAULT).unwrap(),
            "0201234567"
        );
        assert_eq!(
            dial_string("+31201234567", clir::DEFAULT).unwrap(),
            "+31201234567"
        );
        // No CLIR prefix in front of 112 or 911 (#295).
        for clir in [clir::DEFAULT, clir::INVOCATION, clir::SUPPRESSION] {
            assert_eq!(dial_string("112", clir).unwrap(), "112");
            assert_eq!(dial_string("+911", clir).unwrap(), "+911");
        }
        assert_eq!(dial_string("1120", clir::INVOCATION).unwrap(), "#31#1120");
        assert_eq!(dial_string("0612", clir::SUPPRESSION).unwrap(), "*31#0612");
        assert_eq!(dial_string("*#06#", clir::DEFAULT).unwrap(), "*#06#");
        for bad in ["", "+", "12 34", "12,3", "1+2", "abc", &"1".repeat(61)] {
            assert_eq!(
                dial_string(bad, clir::DEFAULT),
                Err(radio_error::INVALID_ARGUMENTS),
                "{bad:?}"
            );
        }
        assert_eq!(dial_string("1", 9), Err(radio_error::INVALID_ARGUMENTS));
        assert!(is_dtmf_digit('5') && is_dtmf_digit('#') && is_dtmf_digit('C'));
        assert!(!is_dtmf_digit('E') && !is_dtmf_digit('a') && !is_dtmf_digit(' '));
        assert_eq!(call_id(1), Ok(1));
        assert_eq!(call_id(0), Err(radio_error::INVALID_ARGUMENTS));
        assert_eq!(call_id(256), Err(radio_error::INVALID_ARGUMENTS));
        assert_eq!(call_id(-1), Err(radio_error::INVALID_ARGUMENTS));
    }

    #[test]
    fn emergency_plans() {
        use EmergencyPlan::*;
        let own = "0612345678";
        // Not a test: always a call, emergency unless routed normal with
        // full service and no known intent.
        for n in ["112", "911", "999", "08", own, "+31612345678"] {
            for reg in [false, true] {
                for intent in [false, true] {
                    for rt in [routing::UNKNOWN, routing::EMERGENCY, routing::NORMAL] {
                        let (num, plan) = emergency_plan(n, rt, intent, false, reg).unwrap();
                        assert_eq!(num, n, "bare number, no CLIR prefix");
                        let want = if rt == routing::NORMAL && !intent && reg {
                            NormalThenEmergency
                        } else {
                            Emergency
                        };
                        assert_eq!(plan, want, "{n} {rt} {intent} {reg}");
                    }
                }
            }
        }
        // A test: never an emergency call, and emergency or short numbers
        // not at all, whatever the routing and intent.
        for rt in [routing::UNKNOWN, routing::EMERGENCY, routing::NORMAL] {
            for intent in [false, true] {
                for reg in [false, true] {
                    for n in [
                        "112", "911", "+112", "0112", "999", "08", "123456", "*31#112",
                    ] {
                        assert_eq!(
                            emergency_plan(n, rt, intent, true, reg),
                            Ok((String::new(), Refuse)),
                            "{n}"
                        );
                    }
                    assert_eq!(
                        emergency_plan(own, rt, intent, true, reg),
                        Ok((own.to_string(), Normal))
                    );
                }
            }
        }
        // Not dialable.
        for bad in ["", "12 34", "abc", "1,2"] {
            assert_eq!(
                emergency_plan(bad, routing::EMERGENCY, true, false, true),
                Err(radio_error::INVALID_ARGUMENTS),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn state_mapping() {
        let mo = direction::MO;
        let mt = direction::MT;
        assert_eq!(
            aidl_state(call_state::ORIGINATION, mo),
            Some(state::DIALING)
        );
        assert_eq!(
            aidl_state(call_state::CC_IN_PROGRESS, mo),
            Some(state::DIALING)
        );
        assert_eq!(aidl_state(call_state::SETUP, mo), Some(state::DIALING));
        assert_eq!(aidl_state(call_state::SETUP, mt), None);
        assert_eq!(aidl_state(call_state::ALERTING, mo), Some(state::ALERTING));
        assert_eq!(aidl_state(call_state::INCOMING, mt), Some(state::INCOMING));
        assert_eq!(
            aidl_state(call_state::CONVERSATION, mo),
            Some(state::ACTIVE)
        );
        assert_eq!(aidl_state(call_state::HOLD, mo), Some(state::HOLDING));
        assert_eq!(aidl_state(call_state::WAITING, mt), Some(state::WAITING));
        assert_eq!(aidl_state(call_state::DISCONNECTING, mo), None);
        assert_eq!(aidl_state(call_state::END, mo), None);
    }

    #[test]
    fn call_list_maps() {
        let i = info(
            vec![
                q(2, call_state::HOLD, direction::MO),
                q(1, call_state::CONVERSATION, direction::MT),
                q(3, call_state::END, direction::MO),
            ],
            &[
                (1, presentation::ALLOWED, "+31201234567"),
                (2, presentation::RESTRICTED, "0612"),
            ],
        );
        let c = calls(&i);
        assert_eq!(c.len(), 2);
        assert_eq!(
            (c[0].index, c[0].state, c[0].toa, c[0].is_mt),
            (1, state::ACTIVE, 145, true)
        );
        assert_eq!(c[0].number.expose(), "+31201234567");
        assert_eq!((c[1].index, c[1].state, c[1].toa), (2, state::HOLDING, 129));
        assert_eq!(c[1].number_presentation, pres::RESTRICTED);
        assert!(!format!("{c:?}").contains("0612"));

        // No party reported: empty number, unknown presentation.
        let c = calls(&info(
            vec![q(1, call_state::ORIGINATION, direction::MO)],
            &[],
        ));
        assert_eq!(c[0].number.expose(), "");
        assert_eq!(c[0].number_presentation, pres::UNKNOWN);
    }

    #[test]
    fn table_reports_changes_and_picks_calls() {
        let mut t = CallTable::default();
        let ring = info(
            vec![q(1, call_state::INCOMING, direction::MT)],
            &[(1, 0, "123")],
        );
        assert!(t.update(&ring));
        assert!(!t.update(&ring), "same list: no new callStateChanged");
        assert_eq!((t.to_answer(), t.to_reject()), (Some(1), Some(1)));

        let two = info(
            vec![
                q(1, call_state::CONVERSATION, direction::MT),
                q(2, call_state::WAITING, direction::MT),
            ],
            &[],
        );
        assert!(t.update(&two));
        assert_eq!((t.to_answer(), t.to_reject()), (Some(2), None));
        assert_eq!(t.waiting_or_background(), vec![2]);
        assert_eq!(t.foreground(), vec![1]);

        // The end of the last call: an empty list, once.
        assert!(t.update(&info(vec![q(1, call_state::END, direction::MT)], &[])));
        assert!(t.calls().is_empty());
        assert_eq!(t.to_answer(), None);
        assert!(!t.clear());
        t.update(&ring);
        assert!(!t.remove(2));
        assert!(t.remove(1));
        assert!(t.calls().is_empty());
        t.update(&ring);
        assert!(t.clear());
    }
}
