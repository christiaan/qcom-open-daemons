// SPDX-License-Identifier: Apache-2.0

//! The radio state one slot's AIDL service answers from, and the events
//! that change it.

use crate::aidl::{card, CardStatus, OperatorInfo, RadioState, RegStateResult, SignalStrength};
use crate::network::{self, Registration};
use crate::{modem, sim};
use qmi::{dms, nas, service, uim, DecodeError, Message, MessageType, Sensitive};

/// What changed the state: a QMI indication, a response to one of the
/// start-up queries, or the modem going away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// DMS operating mode ([`dms::operating_mode`]), from Get Operating
    /// Mode or the Event Report indication.
    OperatingMode(u8),
    /// UIM Get Card Status response or Card Status indication.
    CardStatus(uim::CardStatus),
    /// The contents of EF ICCID were read (see [`RilState::iccid_needed`]);
    /// `None` if the read failed or held no ICCID.
    Iccid(Option<Sensitive<String>>),
    /// NAS Get Serving System response or Serving System indication.
    ServingSystem(nas::ServingSystem),
    /// NAS Get Signal Info response or Signal Info indication.
    SignalInfo(nas::SignalInfo),
    /// The modem's QMI services left (QRTR `DEL_SERVER`, a modem restart).
    /// The service reconnects and replays the start-up queries
    /// ([`crate::startup`]) when they come back.
    ModemGone,
}

impl Event {
    /// The event an indication from QMI `service` carries; `Ok(None)` for
    /// messages that aren't indications or that this crate doesn't use.
    pub fn from_indication(service: u32, m: &Message) -> Result<Option<Event>, DecodeError> {
        if m.msg_type() != MessageType::Indication {
            return Ok(None);
        }
        Ok(match (service, m.msg_id()) {
            (service::DMS, dms::msg::EVENT_REPORT) => dms::EventReport::parse(m)?
                .operating_mode
                .map(Event::OperatingMode),
            (service::UIM, uim::msg::CARD_STATUS) => {
                Some(Event::CardStatus(uim::CardStatus::parse(m)?))
            }
            (service::NAS, nas::msg::SERVING_SYSTEM) => {
                Some(Event::ServingSystem(nas::ServingSystem::parse(m)?))
            }
            (service::NAS, nas::msg::SIGNAL_INFO) => {
                Some(Event::SignalInfo(nas::SignalInfo::parse(m)?))
            }
            _ => None,
        })
    }
}

/// The unsolicited calls Android expects after a change, named after the
/// AIDL indication methods. Each carries what the call needs; for the
/// others Android calls back for the state (`getIccCardStatus`,
/// `get{Voice,Data}RegistrationState` and `getOperator`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notification {
    /// `IRadioModemIndication.radioStateChanged`.
    RadioStateChanged(RadioState),
    /// `IRadioSimIndication.simStatusChanged`.
    SimStatusChanged,
    /// `IRadioNetworkIndication.networkStateChanged`.
    NetworkStateChanged,
    /// `IRadioNetworkIndication.currentSignalStrength`.
    CurrentSignalStrength(SignalStrength),
}

static NO_REGISTRATION: std::sync::LazyLock<Registration> =
    std::sync::LazyLock::new(Registration::default);
static NO_SIGNAL: std::sync::LazyLock<SignalStrength> =
    std::sync::LazyLock::new(SignalStrength::default);

/// Per-slot settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Config {
    /// Card index in UIM's card list (0: the first slot).
    pub slot: u8,
    /// Whether the service can place emergency calls (`IRadioVoice`). Until
    /// it can, limited service is never reported as `_EM`, so Android
    /// doesn't offer emergency calls that would fail.
    pub emergency_calls: bool,
}

/// One slot's radio state, as `IRadioModem`, `IRadioSim` and
/// `IRadioNetwork` report it. Starts unavailable with an unknown card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RilState {
    config: Config,
    radio: RadioState,
    card: Option<CardStatus>,
    registration: Registration,
    signal: SignalStrength,
}

impl RilState {
    pub fn new(config: Config) -> Self {
        RilState {
            config,
            radio: RadioState::Unavailable,
            card: None,
            registration: Registration::default(),
            signal: SignalStrength::default(),
        }
    }

    /// Applies `event` and returns the notifications to send, in order
    /// (none if nothing Android sees changed).
    pub fn apply(&mut self, event: Event) -> Vec<Notification> {
        let before = {
            let (radio, reg, sig) = self.view();
            (radio, reg.clone(), sig.clone())
        };
        let card_before = self.card.clone();
        match event {
            Event::OperatingMode(mode) => self.set_radio(modem::radio_state(mode)),
            Event::CardStatus(s) => {
                // The ICCID read earlier still holds while the card stays
                // present; a removed or failed card loses it.
                let iccid = self
                    .card
                    .as_ref()
                    .filter(|c| c.card_state == card::STATE_PRESENT)
                    .and_then(|c| c.iccid.clone());
                let mut new = sim::card_status(&s, self.config.slot, None);
                if new.card_state == card::STATE_PRESENT {
                    new.iccid = iccid;
                }
                self.card = Some(new);
            }
            Event::Iccid(iccid) => {
                if let Some(c) = self
                    .card
                    .as_mut()
                    .filter(|c| c.card_state == card::STATE_PRESENT)
                {
                    c.iccid = iccid;
                }
            }
            // Kept while the radio is off too: indications from different
            // QMI services can arrive out of order, so NAS may report the
            // registration before DMS reports the radio on. Android sees
            // them only while it is on (see `view`).
            Event::ServingSystem(ss) => {
                self.registration = network::registration(&ss, self.config.emergency_calls);
            }
            Event::SignalInfo(si) => self.signal = network::signal_strength(&si),
            Event::ModemGone => {
                self.set_radio(RadioState::Unavailable);
                self.card = None;
            }
        }

        let after = self.view();
        let mut out = Vec::new();
        if after.0 != before.0 {
            out.push(Notification::RadioStateChanged(after.0));
        }
        if *after.1 != before.1 {
            out.push(Notification::NetworkStateChanged);
        }
        if *after.2 != before.2 {
            out.push(Notification::CurrentSignalStrength(after.2.clone()));
        }
        if self.card != card_before {
            out.push(Notification::SimStatusChanged);
        }
        out
    }

    /// What Android sees: no service and no signal unless the radio is on.
    fn view(&self) -> (RadioState, &Registration, &SignalStrength) {
        if self.radio == RadioState::On {
            (self.radio, &self.registration, &self.signal)
        } else {
            (self.radio, &NO_REGISTRATION, &NO_SIGNAL)
        }
    }

    fn set_radio(&mut self, new: RadioState) {
        // Leaving "on" makes what NAS reported stale: forget it, so it
        // isn't shown again when the radio comes back before NAS reports
        // anew.
        if self.radio == RadioState::On && new != RadioState::On {
            self.registration = Registration::default();
            self.signal = SignalStrength::default();
        }
        self.radio = new;
    }

    pub fn config(&self) -> Config {
        self.config
    }

    /// `getRadioState`-style answer, and the state for `radioStateChanged`.
    pub fn radio_state(&self) -> RadioState {
        self.radio
    }

    /// `getIccCardStatus`; `None` until UIM has answered (the service then
    /// replies `RADIO_NOT_AVAILABLE`).
    pub fn card_status(&self) -> Option<&CardStatus> {
        self.card.as_ref()
    }

    /// A card is present but its ICCID hasn't been read: the service should
    /// read EF ICCID (0x2FE2, transparent, in the card's master file) and
    /// pass the result to [`sim::iccid_from_ef`] and [`Event::Iccid`].
    pub fn iccid_needed(&self) -> bool {
        self.card
            .as_ref()
            .is_some_and(|c| c.card_state == card::STATE_PRESENT && c.iccid.is_none())
    }

    /// `getVoiceRegistrationState`.
    pub fn voice_registration(&self) -> &RegStateResult {
        &self.view().1.voice
    }

    /// `getDataRegistrationState`.
    pub fn data_registration(&self) -> &RegStateResult {
        &self.view().1.data
    }

    /// `getOperator`; `None` answers with three empty strings.
    pub fn operator(&self) -> Option<&OperatorInfo> {
        self.view().1.operator.as_ref()
    }

    /// `getSignalStrength`.
    pub fn signal_strength(&self) -> &SignalStrength {
        self.view().2
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aidl::{app, RadioTechnology, RegState, VALUE_UNAVAILABLE};
    use crate::network::tests::serving_system_msg;
    use crate::sim::tests::{app_bytes, card_status_msg};
    use qmi::nas::{attach_state, radio_interface, registration_state, roaming, service_status};
    use qmi::uim::{app_state, app_type, card_state};
    use Notification::*;

    fn ind(id: u16, tlvs: &[u8]) -> Message {
        Message::new(MessageType::Indication, 0, id, tlvs.to_vec()).unwrap()
    }

    fn event(service: u32, m: &Message) -> Event {
        Event::from_indication(service, m)
            .unwrap()
            .expect("an event")
    }

    fn mode(m: u8) -> Event {
        event(service::DMS, &ind(dms::msg::EVENT_REPORT, &[0x14, 1, 0, m]))
    }

    fn lte_registered() -> Message {
        serving_system_msg(
            true,
            registration_state::REGISTERED,
            attach_state::DETACHED,
            attach_state::ATTACHED,
            &[radio_interface::LTE],
            Some(roaming::OFF),
            &[11],
            Some((204, 8, "KPN")),
            Some(service_status::AVAILABLE),
        )
    }

    fn lte_signal(rsrp: i16) -> Message {
        let mut t = vec![0x14, 6, 0, (-70i8) as u8, (-9i8) as u8];
        t.extend_from_slice(&rsrp.to_le_bytes());
        t.extend_from_slice(&100i16.to_le_bytes());
        ind(nas::msg::SIGNAL_INFO, &t)
    }

    fn usim(state: u8) -> Message {
        card_status_msg(
            MessageType::Indication,
            0x0000,
            &[(
                card_state::PRESENT,
                vec![app_bytes(
                    app_type::USIM,
                    state,
                    (2, 0),
                    &[0xa0, 0, 0, 0, 0x87, 0x10, 0x02],
                    0,
                )],
            )],
        )
    }

    #[test]
    fn indications_are_decoded() {
        // DMS Event Report without the operating mode TLV: no event.
        assert_eq!(
            Event::from_indication(service::DMS, &ind(dms::msg::EVENT_REPORT, &[0x15, 1, 0, 1])),
            Ok(None)
        );
        // Right id, wrong service; and a response, not an indication.
        assert_eq!(
            Event::from_indication(service::NAS, &usim(app_state::READY)),
            Ok(None)
        );
        let resp = Message::new(
            MessageType::Response,
            1,
            dms::msg::EVENT_REPORT,
            vec![0x14, 1, 0, 0],
        )
        .unwrap();
        assert_eq!(Event::from_indication(service::DMS, &resp), Ok(None));
        // A malformed indication is an error, not a silent drop.
        assert!(Event::from_indication(
            service::UIM,
            &ind(uim::msg::CARD_STATUS, &[0x10, 1, 0, 0])
        )
        .is_err());
    }

    #[test]
    fn boot_to_in_service() {
        let mut s = RilState::new(Config::default());
        assert_eq!(s.radio_state(), RadioState::Unavailable);
        assert_eq!(s.card_status(), None);

        // Low power at start: Android will ask for radio power.
        assert_eq!(
            s.apply(mode(dms::operating_mode::LOW_POWER)),
            vec![RadioStateChanged(RadioState::Off)]
        );
        // Signal and serving system while off: kept, not shown.
        assert_eq!(s.apply(event(service::NAS, &lte_signal(-95))), vec![]);
        assert_eq!(s.apply(event(service::NAS, &lte_registered())), vec![]);
        assert_eq!(s.operator(), None);

        // SIM detected, then PIN-less ready.
        assert_eq!(
            s.apply(event(service::UIM, &usim(app_state::DETECTED))),
            vec![SimStatusChanged]
        );
        assert!(s.iccid_needed());
        let iccid = sim::iccid_from_ef(&[0x98, 0x13, 0, 0, 0, 0, 0, 0, 0, 0xf1]);
        assert_eq!(s.apply(Event::Iccid(iccid)), vec![SimStatusChanged]);
        assert!(!s.iccid_needed());
        assert_eq!(
            s.apply(event(service::UIM, &usim(app_state::READY))),
            vec![SimStatusChanged]
        );
        let c = s.card_status().unwrap();
        assert_eq!(
            c.applications[c.gsm_umts_subscription_app_index as usize].app_state,
            app::STATE_READY
        );
        // The ICCID survives the card status update.
        assert_eq!(c.iccid.as_ref().unwrap().expose(), "8931000000000000001");
        // Same status again: nothing to tell.
        assert_eq!(
            s.apply(event(service::UIM, &usim(app_state::READY))),
            vec![]
        );

        // DMS reports "online" after NAS reported the registration: it shows
        // up together with the radio state.
        let n = s.apply(mode(dms::operating_mode::ONLINE));
        assert_eq!(
            n[..2],
            [RadioStateChanged(RadioState::On), NetworkStateChanged]
        );
        assert_eq!(n.len(), 3);
        assert_eq!(s.apply(event(service::NAS, &lte_registered())), vec![]);
        assert_eq!(s.voice_registration().reg_state, RegState::RegHome);
        assert_eq!(s.data_registration().rat, RadioTechnology::Lte);
        assert_eq!(s.operator().unwrap().alpha_long, "KPN");
        assert_eq!(s.apply(event(service::NAS, &lte_registered())), vec![]);

        assert_eq!(s.signal_strength().lte.rsrp, 95);
        let n = s.apply(event(service::NAS, &lte_signal(-105)));
        let [CurrentSignalStrength(sig)] = &n[..] else {
            panic!("{n:?}")
        };
        assert_eq!(sig.lte.rsrp, 105);
        assert_eq!(s.apply(event(service::NAS, &lte_signal(-105))), vec![]);

        // Nothing sensitive in the state's Debug output.
        let dbg = format!("{s:?}");
        assert!(!dbg.contains("8931"), "{dbg}");
        assert!(!dbg.contains("4660"), "{dbg}");
    }

    #[test]
    fn radio_off_and_modem_restart() {
        let mut s = RilState::new(Config::default());
        s.apply(event(service::UIM, &usim(app_state::READY)));
        s.apply(mode(dms::operating_mode::ONLINE));
        s.apply(event(service::NAS, &lte_registered()));
        s.apply(event(service::NAS, &lte_signal(-100)));

        // Radio off: no service, no signal, the SIM stays; coming back on
        // doesn't bring the old registration back.
        let n = s.apply(mode(dms::operating_mode::LOW_POWER));
        assert_eq!(
            n,
            vec![
                RadioStateChanged(RadioState::Off),
                NetworkStateChanged,
                CurrentSignalStrength(SignalStrength::default()),
            ]
        );
        assert_eq!(
            s.voice_registration().reg_state,
            RegState::NotRegMtNotSearchingOp
        );
        assert_eq!(s.operator(), None);
        assert_eq!(s.signal_strength().lte.rsrp, VALUE_UNAVAILABLE);
        assert!(s.card_status().is_some());
        assert_eq!(
            s.apply(mode(dms::operating_mode::ONLINE)),
            vec![RadioStateChanged(RadioState::On)]
        );
        assert_eq!(s.operator(), None);
        s.apply(event(service::NAS, &lte_registered()));
        let n = s.apply(Event::ModemGone);
        assert_eq!(
            n,
            vec![
                RadioStateChanged(RadioState::Unavailable),
                NetworkStateChanged,
                SimStatusChanged
            ]
        );
        assert_eq!(s.card_status(), None);
        assert!(!s.iccid_needed());
        assert_eq!(s.apply(Event::ModemGone), vec![]);
    }

    #[test]
    fn card_removed_loses_iccid() {
        let mut s = RilState::new(Config::default());
        s.apply(event(service::UIM, &usim(app_state::READY)));
        s.apply(Event::Iccid(sim::iccid_from_ef(&[0x98, 0x13])));
        let absent = card_status_msg(
            MessageType::Indication,
            0xffff,
            &[(card_state::ABSENT, vec![])],
        );
        assert_eq!(
            s.apply(event(service::UIM, &absent)),
            vec![SimStatusChanged]
        );
        assert_eq!(s.card_status().unwrap().card_state, card::STATE_ABSENT);
        // An ICCID read result for a card that's gone is dropped.
        assert_eq!(
            s.apply(Event::Iccid(sim::iccid_from_ef(&[0x98, 0x13]))),
            vec![]
        );
        s.apply(event(service::UIM, &usim(app_state::READY)));
        assert_eq!(s.card_status().unwrap().iccid, None);
        assert!(s.iccid_needed());
    }

    #[test]
    fn emergency_only_when_configured() {
        let limited = serving_system_msg(
            true,
            registration_state::NOT_REGISTERED,
            0,
            0,
            &[radio_interface::LTE],
            None,
            &[],
            Some((204, 16, "")),
            Some(service_status::LIMITED),
        );
        for (em, want) in [
            (false, RegState::NotRegMtNotSearchingOp),
            (true, RegState::NotRegMtNotSearchingOpEm),
        ] {
            let mut s = RilState::new(Config {
                slot: 0,
                emergency_calls: em,
            });
            s.apply(mode(dms::operating_mode::ONLINE));
            s.apply(event(service::NAS, &limited));
            assert_eq!(s.voice_registration().reg_state, want);
        }
    }
}
