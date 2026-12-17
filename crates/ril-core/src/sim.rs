// SPDX-License-Identifier: Apache-2.0

//! QMI UIM card status to `IRadioSim.getIccCardStatus`'s `CardStatus`.
//!
//! QMI values are libqmi's `QmiUimCardState`, `QmiUimPinState`,
//! `QmiUimCardApplicationType`, `QmiUimCardApplicationState` and
//! `QmiUimCardApplicationPersonalizationFeatureStatus` (the enum the Card
//! Status TLV uses for the personalization feature); the EF ICCID coding
//! is ETSI TS 102 221 section 13.2.

use crate::aidl::{app, card, AppStatus, CardStatus, PersoSubstate, PinState, CARD_MAX_APPS};
use qmi::uim::{self, app_state, app_type, card_state, pin_state};
use qmi::Sensitive;

/// `QmiUimCardApplicationPersonalizationState`.
mod perso_state {
    pub const CODE_REQUIRED: u8 = 3;
    pub const PUK_CODE_REQUIRED: u8 = 4;
    pub const PERMANENTLY_BLOCKED: u8 = 5;
}

pub fn pin_state(v: u8) -> PinState {
    match v {
        pin_state::ENABLED_NOT_VERIFIED => PinState::EnabledNotVerified,
        pin_state::ENABLED_VERIFIED => PinState::EnabledVerified,
        pin_state::DISABLED => PinState::Disabled,
        pin_state::BLOCKED => PinState::EnabledBlocked,
        pin_state::PERMANENTLY_BLOCKED => PinState::EnabledPermBlocked,
        _ => PinState::Unknown,
    }
}

fn app_type(v: u8) -> i32 {
    match v {
        app_type::SIM => app::TYPE_SIM,
        app_type::USIM => app::TYPE_USIM,
        app_type::RUIM => app::TYPE_RUIM,
        app_type::CSIM => app::TYPE_CSIM,
        app_type::ISIM => app::TYPE_ISIM,
        _ => app::TYPE_UNKNOWN,
    }
}

/// The lock a personalization feature (`...FeatureStatus` value) names,
/// as (code needed, PUK needed).
fn perso_substates(feature: u8) -> Option<(PersoSubstate, PersoSubstate)> {
    use PersoSubstate::*;
    Some(match feature {
        0 => (SimNetwork, SimNetworkPuk),
        1 => (SimNetworkSubset, SimNetworkSubsetPuk),
        2 => (SimServiceProvider, SimServiceProviderPuk),
        3 => (SimCorporate, SimCorporatePuk),
        4 => (SimSim, SimSimPuk),
        5 => (RuimNetwork1, RuimNetwork1Puk),
        6 => (RuimNetwork2, RuimNetwork2Puk),
        7 => (RuimHrpd, RuimHrpdPuk),
        8 => (RuimServiceProvider, RuimServiceProviderPuk),
        9 => (RuimCorporate, RuimCorporatePuk),
        10 => (RuimRuim, RuimRuimPuk),
        // 11 is "unknown".
        12 => (SimSpn, SimSpnPuk),
        13 => (SimSpEhplmn, SimSpEhplmnPuk),
        14 => (SimIccid, SimIccidPuk),
        15 => (SimImpi, SimImpiPuk),
        16 => (SimNsSp, SimNsSpPuk),
        // 17 (carrier) has no Android counterpart.
        _ => return None,
    })
}

/// One QMI application to an `AppStatus`.
pub fn app_status(a: &uim::Application) -> AppStatus {
    let mut perso_substate = PersoSubstate::Unknown;
    let app_state = match a.state {
        app_state::DETECTED => app::STATE_DETECTED,
        app_state::PIN1_OR_UPIN_REQUIRED => app::STATE_PIN,
        // A blocked PIN1 needs the PUK.
        app_state::PUK1_OR_PUK_REQUIRED | app_state::PIN1_BLOCKED => app::STATE_PUK,
        app_state::CHECK_PERSONALIZATION => {
            let lock = perso_substates(a.personalization_feature);
            match (a.personalization_state, lock) {
                (perso_state::CODE_REQUIRED, Some((code, _))) => {
                    perso_substate = code;
                    app::STATE_SUBSCRIPTION_PERSO
                }
                (
                    perso_state::PUK_CODE_REQUIRED | perso_state::PERMANENTLY_BLOCKED,
                    Some((_, puk)),
                ) => {
                    perso_substate = puk;
                    app::STATE_SUBSCRIPTION_PERSO
                }
                // In progress, ready, or a lock Android can't name:
                // the application is there but not usable yet.
                _ => app::STATE_DETECTED,
            }
        }
        app_state::READY => app::STATE_READY,
        // UNKNOWN, ILLEGAL (the network rejected the subscription) and
        // values added later. ILLEGAL has no AppStatus counterpart.
        _ => app::STATE_UNKNOWN,
    };
    AppStatus {
        app_type: app_type(a.app_type),
        app_state,
        perso_substate,
        aid: hex_upper(&a.aid),
        app_label: String::new(),
        pin1_replaced: a.upin_replaces_pin1,
        pin1: pin_state(a.pin1_state),
        pin2: pin_state(a.pin2_state),
    }
}

/// The card in `slot` (card index in the QMI list, 0 for the first) of a
/// Get Card Status response or Card Status indication. A slot the modem
/// doesn't list is absent. `iccid` is carried over from an earlier read of
/// EF ICCID (QMI card status doesn't include it).
pub fn card_status(
    qmi: &uim::CardStatus,
    slot: u8,
    iccid: Option<Sensitive<String>>,
) -> CardStatus {
    let mut out = CardStatus {
        card_state: card::STATE_ABSENT,
        universal_pin_state: PinState::Unknown,
        gsm_umts_subscription_app_index: -1,
        cdma_subscription_app_index: -1,
        ims_subscription_app_index: -1,
        applications: Vec::new(),
        iccid: None,
        physical_slot_id: slot as i32,
        port_id: 0,
    };
    let Some(c) = qmi.cards.get(slot as usize) else {
        return out;
    };
    out.card_state = match c.state {
        // An empty slot, not a card fault (see `Card::is_empty_slot`).
        _ if c.is_empty_slot() => card::STATE_ABSENT,
        card_state::PRESENT => card::STATE_PRESENT,
        card_state::ERROR => card::STATE_ERROR,
        _ => card::STATE_ABSENT,
    };
    if out.card_state != card::STATE_PRESENT {
        return out;
    }
    out.universal_pin_state = pin_state(c.upin_state);
    out.applications = c
        .applications
        .iter()
        .take(CARD_MAX_APPS)
        .map(app_status)
        .collect();
    let n = out.applications.len();
    // Primary GW (GSM/UMTS) session first; a secondary one only stands in
    // when the primary isn't on this card (dual-SIM modems put the second
    // card's application there).
    out.gsm_umts_subscription_app_index = [qmi.index_gw_primary, qmi.index_gw_secondary]
        .iter()
        .filter_map(|i| i.get())
        .find(|&(card, app)| card == slot && (app as usize) < n)
        .map_or(-1, |(_, app)| app as i32);
    out.ims_subscription_app_index = out
        .applications
        .iter()
        .position(|a| a.app_type == app::TYPE_ISIM)
        .map_or(-1, |i| i as i32);
    out.iccid = iccid;
    out
}

/// The application on card `slot` to activate as the primary GW
/// provisioning session, as `(index, application)`: the first USIM, else
/// the first SIM. `None` when the card isn't present, a GW provisioning
/// session (primary or secondary) is already on this card, or the card
/// has no 3GPP application (or only rejected ones).
///
/// Modems differ in who picks the subscription: some activate it
/// themselves, others (doha's, doha_android#222) report the application
/// `DETECTED`, PIN state unknown and no GW index until the host sends
/// Change Provisioning Session. Without that Android never sees a
/// subscription application and keeps the SIM `NOT_READY`.
pub fn provisioning_target(qmi: &uim::CardStatus, slot: u8) -> Option<(usize, &uim::Application)> {
    let card = qmi.cards.get(slot as usize)?;
    if card.state != card_state::PRESENT {
        return None;
    }
    let on_card = |i: uim::AppIndex| i.get().is_some_and(|(c, _)| c == slot);
    if on_card(qmi.index_gw_primary) || on_card(qmi.index_gw_secondary) {
        return None;
    }
    let usable = |a: &uim::Application| a.state != app_state::ILLEGAL;
    [app_type::USIM, app_type::SIM].iter().find_map(|&t| {
        card.applications
            .iter()
            .enumerate()
            .find(|(_, a)| a.app_type == t && usable(a))
    })
}

/// The ICCID digits from the contents of EF ICCID (0x2FE2): BCD with the
/// two digits of each byte swapped, padded with 0xF. Some operators' cards
/// have hex digits A to E in it; they are kept, as Android does
/// (`IccUtils.bchToString`). `None` if the file holds no digits, or digits
/// after the padding.
pub fn iccid_from_ef(ef: &[u8]) -> Option<Sensitive<String>> {
    let mut s = String::with_capacity(ef.len() * 2);
    let mut padding = false;
    for b in ef {
        for nibble in [b & 0x0f, b >> 4] {
            match nibble {
                0..=9 if !padding => s.push(char::from(b'0' + nibble)),
                0xa..=0xe if !padding => s.push(char::from(b'A' + nibble - 10)),
                0xf => padding = true,
                _ => return None,
            }
        }
    }
    (!s.is_empty()).then(|| Sensitive::new(s))
}

/// The UIM session for the application `aid` on card `slot`: the
/// provisioning session if the application is the primary or secondary
/// GW or 1x one (what the modem uses for service), else a non-provisioning
/// session naming it by AID. `None` if no application on the card has
/// that AID (or `slot` has no non-provisioning session type).
///
/// An empty `aid` is up to the caller: a card session for card-level
/// files ([`card_session`]), the primary application for PIN requests.
pub fn app_session(qmi: &uim::CardStatus, slot: u8, aid: &[u8]) -> Option<uim::Session> {
    let card = qmi.cards.get(slot as usize)?;
    let idx = card.applications.iter().position(|a| a.aid == aid)?;
    app_session_at(qmi, slot, idx)
}

/// [`app_session`] for the application at index `idx` of card `slot`
/// (AIDs needn't be unique: SIM and RUIM applications have none).
pub fn app_session_at(qmi: &uim::CardStatus, slot: u8, idx: usize) -> Option<uim::Session> {
    use uim::session_type::*;
    let app = qmi.cards.get(slot as usize)?.applications.get(idx)?;
    for (index, session) in [
        (qmi.index_gw_primary, PRIMARY_GW_PROVISIONING),
        (qmi.index_1x_primary, PRIMARY_1X_PROVISIONING),
        (qmi.index_gw_secondary, SECONDARY_GW_PROVISIONING),
        (qmi.index_1x_secondary, SECONDARY_1X_PROVISIONING),
    ] {
        if index.get() == Some((slot, idx as u8)) {
            return Some(uim::Session::new(session));
        }
    }
    Some(uim::Session {
        session_type: nonprovisioning(slot)?,
        aid: app.aid.clone(),
    })
}

/// The application a request with `aid` addresses on card `slot`, with
/// its index: the one with that AID, or for an empty AID the primary GW
/// application if it is on this card (a SIM's application has no AID).
pub fn find_app<'a>(
    qmi: &'a uim::CardStatus,
    slot: u8,
    aid: &[u8],
) -> Option<(usize, &'a uim::Application)> {
    let card = qmi.cards.get(slot as usize)?;
    let idx = if aid.is_empty() {
        let (s, i) = qmi.index_gw_primary.get()?;
        (s == slot).then_some(i as usize)?
    } else {
        card.applications.iter().position(|a| a.aid == aid)?
    };
    Some((idx, card.applications.get(idx)?))
}

/// The session for files of the card itself (under the MF, not in an
/// application), e.g. EF ICCID.
pub fn card_session(slot: u8) -> Option<uim::Session> {
    uim::session_type::card(slot).map(uim::Session::new)
}

/// Bytes from hex as Android passes AIDs and paths (either case); `None`
/// for an odd length or a non-hex character.
pub fn parse_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

pub(crate) fn hex_upper(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use qmi::{Message, MessageType};

    /// A USIM application TLV entry: type, state, perso (state, feature),
    /// AID, PIN1 state.
    pub fn app_bytes(ty: u8, state: u8, perso: (u8, u8), aid: &[u8], pin1: u8) -> Vec<u8> {
        let mut v = vec![ty, state, perso.0, perso.1, 0, 0, aid.len() as u8];
        v.extend_from_slice(aid);
        // upin replaces pin1, pin1 state/retries/puk retries, pin2 state/retries/puk retries
        v.extend_from_slice(&[0, pin1, 3, 10, pin_state::ENABLED_NOT_VERIFIED, 3, 10]);
        v
    }

    /// A Card Status message (TLV 0x10) with `gw_primary` and these cards,
    /// each (state, applications).
    pub fn card_status_msg(
        t: MessageType,
        gw_primary: u16,
        cards: &[(u8, Vec<Vec<u8>>)],
    ) -> Message {
        card_status_msg_error(t, gw_primary, cards, 0)
    }

    /// As [`card_status_msg`], with `error` (`QmiUimCardError`) on every card.
    pub fn card_status_msg_error(
        t: MessageType,
        gw_primary: u16,
        cards: &[(u8, Vec<Vec<u8>>)],
        error: u8,
    ) -> Message {
        let mut v = Vec::new();
        v.extend_from_slice(&gw_primary.to_le_bytes());
        v.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        v.push(cards.len() as u8);
        for (state, apps) in cards {
            // state, upin state/retries/puk retries, error
            v.extend_from_slice(&[*state, pin_state::NOT_INITIALIZED, 0, 0, error]);
            v.push(apps.len() as u8);
            for a in apps {
                v.extend_from_slice(a);
            }
        }
        let mut tlvs = vec![0x10];
        tlvs.extend_from_slice(&(v.len() as u16).to_le_bytes());
        tlvs.extend_from_slice(&v);
        Message::new(t, 1, uim::msg::CARD_STATUS, tlvs).unwrap()
    }

    const USIM_AID: &[u8] = &[0xa0, 0, 0, 0, 0x87, 0x10, 0x02];

    fn parse(m: &Message) -> uim::CardStatus {
        uim::CardStatus::parse(m).unwrap()
    }

    #[test]
    fn provisioning_target_picks_usim() {
        let usim = || {
            app_bytes(
                app_type::USIM,
                app_state::DETECTED,
                (0, 0),
                USIM_AID,
                pin_state::NOT_INITIALIZED,
            )
        };
        let sim = app_bytes(app_type::SIM, app_state::DETECTED, (0, 0), &[], 0);
        // Not provisioned: SIM first in the list, the USIM is picked.
        let m = card_status_msg(
            MessageType::Indication,
            0xffff,
            &[(card_state::PRESENT, vec![sim.clone(), usim()])],
        );
        let cs = parse(&m);
        let (i, a) = provisioning_target(&cs, 0).unwrap();
        assert_eq!((i, a.app_type), (1, app_type::USIM));
        assert!(provisioning_target(&cs, 1).is_none());
        // A 2G-only card: the SIM.
        let m = card_status_msg(
            MessageType::Indication,
            0xffff,
            &[(card_state::PRESENT, vec![sim])],
        );
        assert_eq!(provisioning_target(&parse(&m), 0).unwrap().0, 0);
        // Already provisioned, or no card.
        let m = card_status_msg(
            MessageType::Indication,
            0x0000,
            &[(card_state::PRESENT, vec![usim()])],
        );
        assert!(provisioning_target(&parse(&m), 0).is_none());
        let m = card_status_msg(
            MessageType::Indication,
            0xffff,
            &[(card_state::ABSENT, vec![])],
        );
        assert!(provisioning_target(&parse(&m), 0).is_none());
    }

    #[test]
    fn ready_usim_with_isim() {
        let m = card_status_msg(
            MessageType::Indication,
            0x0000,
            &[(
                card_state::PRESENT,
                vec![
                    app_bytes(
                        app_type::USIM,
                        app_state::READY,
                        (2, 0),
                        USIM_AID,
                        pin_state::DISABLED,
                    ),
                    app_bytes(
                        app_type::ISIM,
                        app_state::DETECTED,
                        (0, 0),
                        &[0xa0, 0, 0, 0, 0x87, 0x10, 0x04],
                        0,
                    ),
                ],
            )],
        );
        let c = card_status(&parse(&m), 0, None);
        assert_eq!(c.card_state, card::STATE_PRESENT);
        assert_eq!(c.gsm_umts_subscription_app_index, 0);
        assert_eq!(c.cdma_subscription_app_index, -1);
        assert_eq!(c.ims_subscription_app_index, 1);
        assert_eq!(
            c.applications[0],
            AppStatus {
                app_type: app::TYPE_USIM,
                app_state: app::STATE_READY,
                perso_substate: PersoSubstate::Unknown,
                aid: "A0000000871002".into(),
                app_label: String::new(),
                pin1_replaced: false,
                pin1: PinState::Disabled,
                pin2: PinState::EnabledNotVerified,
            }
        );
        assert_eq!(c.applications[1].app_type, app::TYPE_ISIM);
        assert_eq!(c.applications[1].app_state, app::STATE_DETECTED);
    }

    #[test]
    fn absent_error_and_missing_slot() {
        let m = card_status_msg(
            MessageType::Response,
            0xffff,
            &[(card_state::ABSENT, vec![])],
        );
        let c = card_status(&parse(&m), 0, None);
        assert_eq!(c.card_state, card::STATE_ABSENT);
        assert_eq!(c.gsm_umts_subscription_app_index, -1);
        assert!(c.applications.is_empty());
        // Slot 1 isn't listed: absent.
        assert_eq!(
            card_status(&parse(&m), 1, None).card_state,
            card::STATE_ABSENT
        );
        let m = card_status_msg(
            MessageType::Response,
            0xffff,
            &[(card_state::ERROR, vec![])],
        );
        assert_eq!(
            card_status(&parse(&m), 0, None).card_state,
            card::STATE_ERROR
        );
        // The modem's empty slot: ERROR, "no ATR received", no
        // applications. Absent; any other error stays an error.
        let with_error = |state, error: u8, apps: Vec<Vec<u8>>| {
            card_status_msg_error(MessageType::Response, 0xffff, &[(state, apps)], error)
        };
        use uim::card_error;
        let c = |m: &Message| card_status(&parse(m), 0, None).card_state;
        assert_eq!(
            c(&with_error(
                card_state::ERROR,
                card_error::NO_ATR_RECEIVED,
                vec![]
            )),
            card::STATE_ABSENT
        );
        assert_eq!(
            c(&with_error(
                card_state::ERROR,
                card_error::POSSIBLY_REMOVED,
                vec![]
            )),
            card::STATE_ERROR
        );
        assert_eq!(
            c(&with_error(
                card_state::ERROR,
                card_error::NO_ATR_RECEIVED,
                vec![app_bytes(
                    app_type::USIM,
                    app_state::DETECTED,
                    (0, 0),
                    USIM_AID,
                    0
                )]
            )),
            card::STATE_ERROR
        );
        // No cards at all.
        let m = card_status_msg(MessageType::Response, 0xffff, &[]);
        assert_eq!(
            card_status(&parse(&m), 0, None).card_state,
            card::STATE_ABSENT
        );
    }

    #[test]
    fn pin_puk_and_perso() {
        let one = |state, perso, pin1| {
            let m = card_status_msg(
                MessageType::Indication,
                0x0000,
                &[(
                    card_state::PRESENT,
                    vec![app_bytes(app_type::USIM, state, perso, USIM_AID, pin1)],
                )],
            );
            card_status(&parse(&m), 0, None).applications.remove(0)
        };
        let a = one(
            app_state::PIN1_OR_UPIN_REQUIRED,
            (0, 0),
            pin_state::ENABLED_NOT_VERIFIED,
        );
        assert_eq!(
            (a.app_state, a.pin1),
            (app::STATE_PIN, PinState::EnabledNotVerified)
        );
        let a = one(app_state::PIN1_BLOCKED, (0, 0), pin_state::BLOCKED);
        assert_eq!(
            (a.app_state, a.pin1),
            (app::STATE_PUK, PinState::EnabledBlocked)
        );
        let a = one(
            app_state::PUK1_OR_PUK_REQUIRED,
            (0, 0),
            pin_state::PERMANENTLY_BLOCKED,
        );
        assert_eq!(
            (a.app_state, a.pin1),
            (app::STATE_PUK, PinState::EnabledPermBlocked)
        );
        // Network lock, code required.
        let a = one(
            app_state::CHECK_PERSONALIZATION,
            (perso_state::CODE_REQUIRED, 0),
            0,
        );
        assert_eq!(
            (a.app_state, a.perso_substate),
            (app::STATE_SUBSCRIPTION_PERSO, PersoSubstate::SimNetwork)
        );
        // Service provider lock, PUK required.
        let a = one(
            app_state::CHECK_PERSONALIZATION,
            (perso_state::PUK_CODE_REQUIRED, 2),
            0,
        );
        assert_eq!(a.perso_substate, PersoSubstate::SimServiceProviderPuk);
        // SPN lock (FeatureStatus 12, not Feature 11).
        let a = one(
            app_state::CHECK_PERSONALIZATION,
            (perso_state::CODE_REQUIRED, 12),
            0,
        );
        assert_eq!(a.perso_substate, PersoSubstate::SimSpn);
        // Personalization still running: detected, not locked.
        let a = one(app_state::CHECK_PERSONALIZATION, (1, 0), 0);
        assert_eq!(
            (a.app_state, a.perso_substate),
            (app::STATE_DETECTED, PersoSubstate::Unknown)
        );
        let a = one(app_state::ILLEGAL, (0, 0), 0);
        assert_eq!(a.app_state, app::STATE_UNKNOWN);
    }

    #[test]
    fn second_slot_uses_its_own_index() {
        let usim = || app_bytes(app_type::USIM, app_state::READY, (2, 0), USIM_AID, 0);
        let cards = [
            (card_state::PRESENT, vec![usim()]),
            (card_state::PRESENT, vec![usim(), usim()]),
        ];
        // Primary GW session on card 1, application 1.
        let m = card_status_msg(MessageType::Indication, 0x0101, &cards);
        let s = parse(&m);
        assert_eq!(card_status(&s, 1, None).gsm_umts_subscription_app_index, 1);
        assert_eq!(card_status(&s, 1, None).physical_slot_id, 1);
        // Card 0 has no GW session application.
        assert_eq!(card_status(&s, 0, None).gsm_umts_subscription_app_index, -1);
    }

    #[test]
    fn at_most_eight_apps() {
        let apps = (0..10)
            .map(|_| app_bytes(app_type::USIM, app_state::READY, (2, 0), USIM_AID, 0))
            .collect();
        // Primary at application 9: beyond what's reported, so none.
        let m = card_status_msg(
            MessageType::Indication,
            0x0009,
            &[(card_state::PRESENT, apps)],
        );
        let c = card_status(&parse(&m), 0, None);
        assert_eq!(c.applications.len(), CARD_MAX_APPS);
        assert_eq!(c.gsm_umts_subscription_app_index, -1);
    }

    #[test]
    fn iccid_decoding() {
        // 8931 0000 0000 0000 001 + F padding, nibbles swapped.
        let ef = [0x98, 0x13, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf1];
        let iccid = iccid_from_ef(&ef).unwrap();
        assert_eq!(iccid.expose(), "8931000000000000001");
        assert_eq!(format!("{iccid:?}"), "Sensitive(..)");
        assert_eq!(iccid_from_ef(&[0xff; 10]), None);
        assert_eq!(iccid_from_ef(&[]), None);
        // A digit after the padding, or a non-digit nibble.
        assert_eq!(iccid_from_ef(&[0x98, 0x1f, 0x23]), None);
        assert_eq!(iccid_from_ef(&[0x98, 0xff, 0x2f]), None);
        // Hex digits; cards that differ only there are told apart.
        assert_eq!(iccid_from_ef(&[0x98, 0xea]).unwrap().expose(), "89AE");
        assert_eq!(iccid_from_ef(&[0x98, 0xfb]).unwrap().expose(), "89B");
        let c = card_status(
            &parse(&card_status_msg(
                MessageType::Indication,
                0xffff,
                &[(card_state::PRESENT, vec![])],
            )),
            0,
            Some(iccid),
        );
        assert!(!format!("{c:?}").contains("8931"));
    }

    #[test]
    fn sessions_for_aidless_apps() {
        // RUIM (1x primary) and SIM (GW primary), neither with an AID.
        let mut v = Vec::new();
        v.extend_from_slice(&0x0001u16.to_le_bytes()); // GW primary: app 1
        v.extend_from_slice(&0x0000u16.to_le_bytes()); // 1x primary: app 0
        v.extend_from_slice(&[
            0xff,
            0xff,
            0xff,
            0xff,
            1,
            card_state::PRESENT,
            0,
            0,
            0,
            0,
            2,
        ]);
        v.extend(app_bytes(app_type::RUIM, app_state::READY, (2, 0), &[], 0));
        v.extend(app_bytes(app_type::SIM, app_state::READY, (2, 0), &[], 0));
        let mut tlvs = vec![0x10, v.len() as u8, 0];
        tlvs.extend_from_slice(&v);
        let m = Message::new(MessageType::Response, 1, uim::msg::GET_CARD_STATUS, tlvs).unwrap();
        let s = parse(&m);
        let (idx, app) = find_app(&s, 0, &[]).unwrap();
        assert_eq!((idx, app.app_type), (1, app_type::SIM));
        assert_eq!(
            app_session_at(&s, 0, idx),
            Some(uim::Session::new(
                uim::session_type::PRIMARY_GW_PROVISIONING
            ))
        );
        assert_eq!(
            app_session_at(&s, 0, 0),
            Some(uim::Session::new(
                uim::session_type::PRIMARY_1X_PROVISIONING
            ))
        );
        assert_eq!(find_app(&s, 1, &[]), None);
        assert_eq!(parse_hex("a0Ff"), Some(vec![0xa0, 0xff]));
        assert_eq!(parse_hex("+1"), None);
    }
}
