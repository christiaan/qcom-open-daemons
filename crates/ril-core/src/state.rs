// SPDX-License-Identifier: Apache-2.0

//! The radio state one slot's AIDL service answers from, and the events
//! that change it.

use crate::aidl::{card, CardStatus, OperatorInfo, RadioState, RegStateResult, SignalStrength};
use crate::network::{self, NetworkNames, Registration};
use crate::{modem, sim, text};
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
    /// The result of the EF ICCID read that [`RilState::take_iccid_request`]
    /// asked for, with its token; `None` if the read failed or held no
    /// ICCID, which forgets the one known. A result for a card that has
    /// since left is dropped.
    Iccid(CardToken, Option<Sensitive<String>>),
    /// NAS Get Serving System response or Serving System indication.
    /// Ignored while the radio isn't on (see
    /// [`Notification::RadioStateChanged`]).
    ServingSystem(nas::ServingSystem),
    /// The NAS Get Serving System response to a
    /// [`RilState::take_serving_system_request`]. Unlike an indication it
    /// is complete: nothing is carried over from the last serving system,
    /// so a PLMN it lacks is really gone.
    ServingSystemAnswer(nas::ServingSystem),
    /// NAS Get Signal Info response or Signal Info indication. Ignored
    /// while the radio isn't on.
    SignalInfo(nas::SignalInfo),
    /// NAS Get Operator Name response or Operator Name indication: the
    /// SIM's service provider name, as the modem read it.
    OperatorName(nas::OperatorName),
    /// The NAS Get PLMN Name response to a
    /// [`RilState::take_plmn_name_request`], with the request's
    /// [`PlmnNameRequest::numeric`]; `None` if the request failed or the
    /// response had no TLV 0x10.
    PlmnName(String, Option<nas::PlmnName>),
    /// NAS Network Reject indication: its cause becomes the
    /// `reasonForDenial` of the domains it names until the next
    /// registration. Ignored while the radio isn't on.
    NetworkReject(nas::NetworkReject),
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
            (service::NAS, nas::msg::NETWORK_REJECT) => {
                Some(Event::NetworkReject(nas::NetworkReject::parse(m)?))
            }
            (service::NAS, nas::msg::OPERATOR_NAME) => {
                Some(Event::OperatorName(nas::OperatorName::parse(m)?))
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
    /// `IRadioModemIndication.radioStateChanged`. When the state is `On`,
    /// the service also sends NAS Get Serving System and Get Signal Info
    /// and applies the answers: NAS indications that came before DMS
    /// reported the radio on (QMI services' messages aren't ordered with
    /// each other) were dropped.
    RadioStateChanged(RadioState),
    /// `IRadioSimIndication.simStatusChanged`.
    SimStatusChanged,
    /// `IRadioNetworkIndication.networkStateChanged`.
    NetworkStateChanged,
    /// `IRadioNetworkIndication.currentSignalStrength`.
    CurrentSignalStrength(SignalStrength),
}

/// Whether `ss` names a PLMN (MCC and MNC that make a numeric).
fn has_plmn(ss: &nas::ServingSystem) -> bool {
    ss.plmn
        .as_ref()
        .is_some_and(|p| network::plmn_numeric(p.mcc, p.mnc, ss.mnc_three_digits).is_some())
}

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

/// Names one inserted card, so that an ICCID read for it can't be applied
/// to a card inserted later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardToken(u32);

/// A NAS Get PLMN Name request for the registered PLMN, whose serving
/// system carried no operator name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlmnNameRequest {
    pub mcc: u16,
    pub mnc: u16,
    pub mnc_three_digits: Option<bool>,
    /// MCC and MNC digits, to hand back in [`Event::PlmnName`].
    pub numeric: String,
}

impl PlmnNameRequest {
    /// The request payload (`nas::msg::GET_PLMN_NAME`).
    pub fn payload(&self) -> Vec<u8> {
        nas::plmn_name_request(self.mcc, self.mnc, self.mnc_three_digits)
    }
}

/// One slot's radio state, as `IRadioModem`, `IRadioSim` and
/// `IRadioNetwork` report it. Starts unavailable with an unknown card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RilState {
    config: Config,
    radio: RadioState,
    card: Option<CardStatus>,
    /// Bumped each time a card becomes present or turns out to be another.
    card_gen: u32,
    /// An ICCID read was handed out since the last card status (or
    /// [`RilState::want_iccid`]).
    iccid_requested: bool,
    /// The result of that read, or the read itself, is still to come.
    iccid_pending: bool,
    /// The last ICCID read since the card became present, kept while later
    /// reads fail: the names (`spn`, `plmn_names`) are this card's.
    last_iccid: Option<Sensitive<String>>,
    /// The last serving system, while the radio is on.
    serving_system: Option<nas::ServingSystem>,
    /// The PLMN of `serving_system` was kept from before: an indication
    /// that left it out arrived while registration stayed on the same
    /// home network (e.g. back on LTE after a call on UMTS). Only good
    /// until the Get Serving System answer in `serving_system_wanted`.
    plmn_carried: bool,
    /// A registered serving system arrived without a usable PLMN: ask the
    /// modem ([`RilState::take_serving_system_request`]).
    serving_system_wanted: bool,
    registration: Registration,
    signal: SignalStrength,
    /// The SIM's service provider name (NAS Operator Name).
    spn: Option<String>,
    /// Names from Get PLMN Name, for the PLMN (numeric) they were asked for.
    plmn_names: Option<(String, NetworkNames)>,
    /// The PLMN (numeric) a Get PLMN Name was last handed out for.
    plmn_name_asked: Option<String>,
    /// The last network reject since the last registration.
    reject: Option<nas::NetworkReject>,
}

impl RilState {
    pub fn new(config: Config) -> Self {
        RilState {
            config,
            radio: RadioState::Unavailable,
            card: None,
            card_gen: 0,
            iccid_requested: false,
            iccid_pending: false,
            last_iccid: None,
            serving_system: None,
            plmn_carried: false,
            serving_system_wanted: false,
            registration: Registration::default(),
            signal: SignalStrength::default(),
            spn: None,
            plmn_names: None,
            plmn_name_asked: None,
            reject: None,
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
                let was_present = self.card_present();
                let mut new = sim::card_status(&s, self.config.slot, None);
                if new.card_state == card::STATE_PRESENT {
                    // Read again even if a card was in: the status that
                    // said it left may have been missed.
                    self.iccid_requested = false;
                    self.iccid_pending = true;
                    if was_present {
                        // Most likely the same card: its ICCID holds until
                        // the read says otherwise.
                        new.iccid = self.card.as_ref().and_then(|c| c.iccid.clone());
                    } else {
                        self.card_gen = self.card_gen.wrapping_add(1);
                        self.last_iccid = None;
                        self.forget_card_names();
                    }
                } else {
                    self.iccid_pending = false;
                    self.last_iccid = None;
                    self.forget_card_names();
                }
                self.card = Some(new);
                self.refresh_registration();
            }
            Event::Iccid(token, iccid) => {
                if token == CardToken(self.card_gen) && self.card_present() {
                    self.iccid_pending = false;
                    if let Some(c) = self.card.as_mut() {
                        c.iccid.clone_from(&iccid);
                    }
                    if iccid.is_some() {
                        let last = std::mem::replace(&mut self.last_iccid, iccid);
                        if last.is_some() && last != self.last_iccid {
                            // Swapped without a removal seen, maybe with
                            // failed reads in between.
                            self.card_gen = self.card_gen.wrapping_add(1);
                            self.forget_card_names();
                            self.refresh_registration();
                        }
                    }
                }
            }
            Event::ServingSystem(ss) if self.radio == RadioState::On => {
                // A Serving System indication may leave out optional TLVs
                // that didn't change; fill them from the last one.
                let mut ss = ss;
                // A PLMN that isn't one counts as absent.
                if !has_plmn(&ss) {
                    ss.plmn = None;
                }
                self.plmn_carried = false;
                let prev = self.serving_system.take();
                let mut ss = match &prev {
                    Some(prev) => network::merge_serving_system(prev, ss),
                    None => ss,
                };
                let registered = ss.registration.state == nas::registration_state::REGISTERED;
                if registered {
                    self.reject = None;
                }
                if !registered || has_plmn(&ss) {
                    self.serving_system_wanted = false;
                } else {
                    // Registered without a PLMN (a move to another RAT
                    // can do that): ask the modem. Until it answers,
                    // keep the old PLMN only if the phone is still
                    // registered on the same home network, so that the
                    // name and the country don't blink out.
                    self.serving_system_wanted = true;
                    if let Some(p) = prev.as_ref().filter(|p| {
                        p.registration.state == nas::registration_state::REGISTERED
                            && has_plmn(p)
                            && p.roaming != Some(nas::roaming::ON)
                            && ss.roaming != Some(nas::roaming::ON)
                    }) {
                        ss.plmn.clone_from(&p.plmn);
                        ss.mnc_three_digits = p.mnc_three_digits;
                        self.plmn_carried = true;
                    }
                }
                self.serving_system = Some(ss);
                self.refresh_registration();
            }
            Event::ServingSystemAnswer(ss) if self.radio == RadioState::On => {
                let mut ss = ss;
                if !has_plmn(&ss) {
                    ss.plmn = None;
                }
                self.plmn_carried = false;
                self.serving_system_wanted = false;
                if ss.registration.state == nas::registration_state::REGISTERED {
                    self.reject = None;
                }
                self.serving_system = Some(ss);
                self.refresh_registration();
            }
            Event::SignalInfo(si) if self.radio == RadioState::On => {
                self.signal = network::signal_strength(&si)
            }
            Event::NetworkReject(r) if self.radio == RadioState::On => {
                self.reject = Some(r);
                self.refresh_registration();
            }
            Event::ServingSystem(_)
            | Event::ServingSystemAnswer(_)
            | Event::SignalInfo(_)
            | Event::NetworkReject(_) => {}
            Event::OperatorName(on) => {
                // Only while a card is in: a late answer about a removed
                // card would name the wrong operator.
                // An indication without TLV 0x10 (sent for NITZ names, say)
                // says nothing about the SPN: keep it.
                if let (true, Some(spn)) = (self.card_present(), on.spn) {
                    let name = text::printable(&text::sim_alpha(&spn.name));
                    self.spn = (!name.is_empty()).then_some(name);
                    self.refresh_registration();
                }
            }
            Event::PlmnName(numeric, name) => {
                if self.plmn_name_asked.as_ref() == Some(&numeric) {
                    self.plmn_names = name
                        .as_ref()
                        .and_then(NetworkNames::from_plmn_name)
                        .map(|n| (numeric, n));
                    self.refresh_registration();
                }
            }
            Event::ModemGone => {
                self.set_radio(RadioState::Unavailable);
                self.card = None;
                self.iccid_pending = false;
                self.last_iccid = None;
                self.forget_card_names();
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

    /// What Android sees: radio state, registration, signal.
    fn view(&self) -> (RadioState, &Registration, &SignalStrength) {
        (self.radio, &self.registration, &self.signal)
    }

    /// Recomputes the registration from the last serving system and fills
    /// in operator names it left out: the modem's name for the PLMN (Get
    /// PLMN Name), else on the home network (not roaming) the SIM's
    /// service provider name.
    fn refresh_registration(&mut self) {
        let Some(ss) = self.serving_system.as_ref() else {
            return;
        };
        self.registration = network::registration(ss, self.config.emergency_calls);
        if let Some(r) = &self.reject {
            network::fill_reject_cause(&mut self.registration, r);
        }
        let Some(numeric) = self
            .registration
            .operator
            .as_ref()
            .map(|o| o.operator_numeric.clone())
        else {
            return;
        };
        let roaming = ss.roaming == Some(nas::roaming::ON);
        let names = match (&self.plmn_names, &self.spn) {
            (Some((n, names)), _) if *n == numeric => Some(names.clone()),
            (_, Some(spn)) if !roaming => Some(NetworkNames {
                long: spn.clone(),
                short: spn.clone(),
            }),
            _ => None,
        };
        if let Some(names) = names {
            network::fill_operator_names(&mut self.registration, &names);
        }
        // Still nameless (the serving system's was garbage, no PLMN name
        // yet, roaming without one): the numeric PLMN, as Android would
        // show it. Recomputed on every refresh, so a name that arrives
        // later replaces it.
        let numeric = NetworkNames {
            long: numeric.clone(),
            short: numeric.clone(),
        };
        network::fill_operator_names(&mut self.registration, &numeric);
    }

    /// Drops the names that depend on the card: its SPN, and the modem's
    /// PLMN names (they come from the card's EF OPL/PNN too), so that the
    /// next card's are asked for.
    fn forget_card_names(&mut self) {
        self.spn = None;
        self.plmn_names = None;
        self.plmn_name_asked = None;
        // A PLMN kept from before belongs to the old card's registration.
        if self.plmn_carried {
            if let Some(ss) = self.serving_system.as_mut() {
                ss.plmn = None;
            }
            self.plmn_carried = false;
        }
        self.serving_system_wanted = false;
    }

    fn card_present(&self) -> bool {
        self.card
            .as_ref()
            .is_some_and(|c| c.card_state == card::STATE_PRESENT)
    }

    fn set_radio(&mut self, new: RadioState) {
        // Without the radio on there is no service and no signal, and
        // what NAS said before is stale.
        if new != RadioState::On {
            self.serving_system = None;
            self.plmn_carried = false;
            self.serving_system_wanted = false;
            self.reject = None;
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

    /// Whether the service should read EF ICCID (0x2FE2, transparent, in
    /// the card's master file) now: a card is present and its ICCID hasn't
    /// been asked for since the last card status. Hands out one read per
    /// status, so a failed read isn't retried in a loop; for another one the
    /// service calls [`RilState::want_iccid`]. Pass the bytes through
    /// [`sim::iccid_from_ef`] and apply [`Event::Iccid`] with the returned
    /// token.
    pub fn take_iccid_request(&mut self) -> Option<CardToken> {
        if !self.card_present() || self.iccid_requested {
            return None;
        }
        self.iccid_requested = true;
        Some(CardToken(self.card_gen))
    }

    /// Asks for one more ICCID read of the card that is in, without a card
    /// status: after a failed read, or to check that it is the same card.
    pub fn want_iccid(&mut self) {
        if self.card_present() {
            self.iccid_requested = false;
            self.iccid_pending = true;
        }
    }

    /// The card that is in may be another than [`RilState::card_status`]
    /// says: its ICCID is still to be read, or the result to be applied.
    pub fn iccid_pending(&self) -> bool {
        self.iccid_pending
    }

    /// Names the card that is in; changes when another one is put in or
    /// is recognized by its ICCID. `None` without a card.
    pub fn card_token(&self) -> Option<CardToken> {
        self.card_present().then_some(CardToken(self.card_gen))
    }

    /// Whether the service should send NAS Get Serving System now: a
    /// registered serving system came without a PLMN. Handed out once per
    /// such indication; apply the response as
    /// [`Event::ServingSystemAnswer`].
    pub fn take_serving_system_request(&mut self) -> bool {
        std::mem::take(&mut self.serving_system_wanted) && self.radio == RadioState::On
    }

    /// Whether the service should send NAS Get PLMN Name now: registered
    /// on a PLMN whose serving system gave no operator name, not asked for
    /// this PLMN yet. Hands out each PLMN's request once (a failure isn't
    /// retried until the phone registers elsewhere and comes back); apply
    /// the response as [`Event::PlmnName`].
    pub fn take_plmn_name_request(&mut self) -> Option<PlmnNameRequest> {
        let ss = self.serving_system.as_ref()?;
        let p = ss.plmn.as_ref()?;
        if !text::serving_name(&p.description).is_empty() {
            return None;
        }
        let op = self.registration.operator.as_ref()?;
        if self.plmn_name_asked.as_ref() == Some(&op.operator_numeric) {
            return None;
        }
        self.plmn_name_asked = Some(op.operator_numeric.clone());
        Some(PlmnNameRequest {
            mcc: p.mcc,
            mnc: p.mnc,
            mnc_three_digits: ss.mnc_three_digits,
            numeric: op.operator_numeric.clone(),
        })
    }

    /// The SIM's service provider name, as the modem reported it.
    pub fn service_provider_name(&self) -> Option<&str> {
        self.spn.as_deref()
    }

    /// The last network reject since the last registration.
    pub fn last_reject(&self) -> Option<&nas::NetworkReject> {
        self.reject.as_ref()
    }

    /// `getVoiceRegistrationState`.
    pub fn voice_registration(&self) -> &RegStateResult {
        &self.registration.voice
    }

    /// `getDataRegistrationState`.
    pub fn data_registration(&self) -> &RegStateResult {
        &self.registration.data
    }

    /// `getOperator`; `None` answers with three empty strings.
    pub fn operator(&self) -> Option<&OperatorInfo> {
        self.registration.operator.as_ref()
    }

    /// `getSignalStrength`.
    pub fn signal_strength(&self) -> &SignalStrength {
        &self.signal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aidl::{app, CellIdentity, RadioTechnology, RegState, VALUE_UNAVAILABLE};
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
        // Signal and serving system while off are dropped.
        assert_eq!(s.apply(event(service::NAS, &lte_signal(-95))), vec![]);
        assert_eq!(s.apply(event(service::NAS, &lte_registered())), vec![]);
        assert_eq!(s.operator(), None);

        // SIM detected, then PIN-less ready.
        assert_eq!(
            s.apply(event(service::UIM, &usim(app_state::DETECTED))),
            vec![SimStatusChanged]
        );
        let token = s.take_iccid_request().expect("ICCID read");
        assert_eq!(s.take_iccid_request(), None);
        let iccid = sim::iccid_from_ef(&[0x98, 0x13, 0, 0, 0, 0, 0, 0, 0, 0xf1]);
        assert_eq!(s.apply(Event::Iccid(token, iccid)), vec![SimStatusChanged]);
        assert_eq!(s.take_iccid_request(), None);
        assert_eq!(
            s.apply(event(service::UIM, &usim(app_state::READY))),
            vec![SimStatusChanged]
        );
        let c = s.card_status().unwrap();
        assert_eq!(
            c.applications[c.gsm_umts_subscription_app_index as usize].app_state,
            app::STATE_READY
        );
        // The ICCID survives the card status update, but is read again.
        assert_eq!(c.iccid.as_ref().unwrap().expose(), "8931000000000000001");
        assert_eq!(s.take_iccid_request(), Some(token));
        assert_eq!(s.take_iccid_request(), None);
        // Same status again: nothing to tell.
        assert_eq!(
            s.apply(event(service::UIM, &usim(app_state::READY))),
            vec![]
        );

        // Online; the service then asks NAS for the serving system and
        // signal again.
        assert_eq!(
            s.apply(mode(dms::operating_mode::ONLINE)),
            vec![RadioStateChanged(RadioState::On)]
        );
        assert_eq!(
            s.apply(event(service::NAS, &lte_registered())),
            vec![NetworkStateChanged]
        );
        assert_eq!(s.voice_registration().reg_state, RegState::RegHome);
        assert_eq!(s.data_registration().rat, RadioTechnology::Lte);
        assert_eq!(s.operator().unwrap().alpha_long, "KPN");
        assert_eq!(s.apply(event(service::NAS, &lte_registered())), vec![]);

        assert_eq!(s.signal_strength().lte.rsrp, VALUE_UNAVAILABLE);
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
        assert_eq!(s.take_iccid_request(), None);
        assert_eq!(s.apply(Event::ModemGone), vec![]);
        // NAS data from before the restart isn't shown after it.
        s.apply(event(service::NAS, &lte_registered()));
        assert_eq!(
            s.apply(mode(dms::operating_mode::ONLINE)),
            vec![RadioStateChanged(RadioState::On)]
        );
        assert_eq!(s.operator(), None);
    }

    #[test]
    fn partial_serving_system_indication() {
        let mut s = RilState::new(Config::default());
        s.apply(mode(dms::operating_mode::ONLINE));
        let roaming_on = serving_system_msg(
            true,
            registration_state::REGISTERED,
            attach_state::DETACHED,
            attach_state::ATTACHED,
            &[radio_interface::LTE],
            Some(roaming::ON),
            &[11],
            Some((262, 1, "Telekom")),
            Some(service_status::AVAILABLE),
        );
        s.apply(event(service::NAS, &roaming_on));
        assert_eq!(s.voice_registration().reg_state, RegState::RegRoaming);
        // Only TLV 0x01 (and the TAC the helper always adds): PLMN and
        // roaming stay, so nothing Android sees changed.
        let partial = serving_system_msg(
            true,
            registration_state::REGISTERED,
            attach_state::DETACHED,
            attach_state::ATTACHED,
            &[radio_interface::LTE],
            None,
            &[],
            None,
            None,
        );
        assert_eq!(s.apply(event(service::NAS, &partial)), vec![]);
        assert_eq!(s.voice_registration().reg_state, RegState::RegRoaming);
        assert_eq!(s.data_registration().registered_plmn, "26201");
        assert_eq!(s.operator().unwrap().alpha_long, "Telekom");
        // Lost service: nothing carried over.
        let searching = serving_system_msg(
            true,
            registration_state::SEARCHING,
            0,
            0,
            &[],
            None,
            &[],
            None,
            None,
        );
        s.apply(event(service::NAS, &searching));
        assert_eq!(s.operator(), None);
        assert_eq!(s.data_registration().registered_plmn, "");
    }

    #[test]
    fn card_removed_loses_iccid() {
        let mut s = RilState::new(Config::default());
        s.apply(event(service::UIM, &usim(app_state::READY)));
        let first = s.take_iccid_request().unwrap();
        s.apply(Event::Iccid(first, sim::iccid_from_ef(&[0x98, 0x13])));
        assert!(s.card_status().unwrap().iccid.is_some());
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
            s.apply(Event::Iccid(first, sim::iccid_from_ef(&[0x98, 0x13]))),
            vec![]
        );
        // Another card: a late result for the first one doesn't stick.
        s.apply(event(service::UIM, &usim(app_state::READY)));
        assert_eq!(s.card_status().unwrap().iccid, None);
        let second = s.take_iccid_request().unwrap();
        assert_ne!(first, second);
        assert_eq!(
            s.apply(Event::Iccid(first, sim::iccid_from_ef(&[0x98, 0x13]))),
            vec![]
        );
        // A failed read: no retry loop.
        assert_eq!(s.apply(Event::Iccid(second, None)), vec![]);
        assert_eq!(s.take_iccid_request(), None);
        s.apply(Event::Iccid(second, sim::iccid_from_ef(&[0x98, 0x23])));
        assert_eq!(
            s.card_status().unwrap().iccid.as_ref().unwrap().expose(),
            "8932"
        );
    }

    /// Present to present: the same card in another state, or another card
    /// whose insertion was all that was seen of the swap.
    #[test]
    fn iccid_is_checked_at_every_card_status() {
        let id = |s: &RilState| {
            let c = s.card_status().unwrap();
            c.iccid.as_ref().map(|i| i.expose().clone())
        };
        let mut s = RilState::new(Config::default());
        s.apply(event(service::UIM, &usim(app_state::READY)));
        let first = s.take_iccid_request().unwrap();
        s.apply(Event::Iccid(first, sim::iccid_from_ef(&[0x98, 0x13])));

        // The same card: nothing to tell Android.
        s.apply(event(service::UIM, &usim(app_state::READY)));
        assert_eq!(s.take_iccid_request(), Some(first));
        assert_eq!(
            s.apply(Event::Iccid(first, sim::iccid_from_ef(&[0x98, 0x13]))),
            vec![]
        );
        assert_eq!(id(&s).unwrap(), "8931");

        // Another card; its results have another token from then on.
        s.apply(event(service::UIM, &usim(app_state::READY)));
        let t = s.take_iccid_request().unwrap();
        assert_eq!(
            s.apply(Event::Iccid(t, sim::iccid_from_ef(&[0x98, 0x23]))),
            vec![SimStatusChanged]
        );
        assert_eq!(id(&s).unwrap(), "8932");
        s.apply(Event::Iccid(first, sim::iccid_from_ef(&[0x98, 0x13])));
        assert_eq!(id(&s).unwrap(), "8932");

        // It can't be read any more: not known to be the same card.
        s.apply(event(service::UIM, &usim(app_state::READY)));
        let t = s.take_iccid_request().unwrap();
        assert_eq!(s.apply(Event::Iccid(t, None)), vec![SimStatusChanged]);
        assert_eq!(id(&s), None);

        // A modem restart forgets the card, and its late results.
        s.apply(Event::Iccid(t, sim::iccid_from_ef(&[0x98, 0x23])));
        assert!(id(&s).is_some());
        s.apply(Event::ModemGone);
        assert_eq!(s.card_status(), None);
        s.apply(Event::Iccid(t, sim::iccid_from_ef(&[0x98, 0x23])));
        assert_eq!(s.card_status(), None);
        s.apply(event(service::UIM, &usim(app_state::READY)));
        assert_eq!(id(&s), None);
        assert_ne!(s.take_iccid_request(), Some(t));
    }

    /// Card A, then an unreadable one, then card B, no removal seen: A's
    /// provider name is not B's.
    #[test]
    fn swap_after_failed_reads_forgets_the_names() {
        for (ef, same) in [([0x98, 0x13], true), ([0x98, 0x23], false)] {
            let mut s = RilState::new(Config::default());
            s.apply(event(service::UIM, &usim(app_state::READY)));
            let a = s.take_iccid_request().unwrap();
            s.apply(Event::Iccid(a, sim::iccid_from_ef(&[0x98, 0x13])));
            s.spn = Some("Provider A".into());
            for _ in 0..2 {
                s.apply(event(service::UIM, &usim(app_state::READY)));
                let t = s.take_iccid_request().unwrap();
                s.apply(Event::Iccid(t, None));
                assert_eq!(s.card_status().unwrap().iccid, None);
            }
            s.want_iccid();
            let t = s.take_iccid_request().unwrap();
            s.apply(Event::Iccid(t, sim::iccid_from_ef(&ef)));
            assert_eq!(s.card_token() == Some(a), same);
            assert_eq!(s.service_provider_name().is_some(), same);
        }
    }

    #[test]
    fn iccid_pending_until_the_result() {
        let mut s = RilState::new(Config::default());
        s.want_iccid();
        assert!(!s.iccid_pending(), "no card");
        assert_eq!((s.take_iccid_request(), s.card_token()), (None, None));
        s.apply(event(service::UIM, &usim(app_state::READY)));
        assert!(s.iccid_pending());
        let t = s.take_iccid_request().unwrap();
        assert!(s.iccid_pending(), "being read");
        s.apply(Event::Iccid(t, None));
        assert!(!s.iccid_pending(), "failed: unknown, not pending");
        s.want_iccid();
        assert!(s.iccid_pending());
        s.apply(Event::ModemGone);
        assert!(!s.iccid_pending());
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
            Some((204, 99, "")),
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

    #[test]
    fn network_reject_fills_reason_for_denial() {
        let searching = serving_system_msg(
            true,
            registration_state::SEARCHING,
            0,
            0,
            &[radio_interface::LTE],
            None,
            &[],
            Some((204, 8, "")),
            Some(service_status::LIMITED),
        );
        // LTE, PS, cause 15.
        let reject = ind(
            nas::msg::NETWORK_REJECT,
            &[0x01, 1, 0, 0x08, 0x02, 1, 0, 0x02, 0x03, 1, 0, 0x0f],
        );
        let mut s = RilState::new(Config::default());
        // Radio off: dropped.
        assert_eq!(s.apply(event(service::NAS, &reject)), vec![]);
        s.apply(mode(dms::operating_mode::ONLINE));
        s.apply(event(service::NAS, &lte_registered()));
        s.apply(event(service::NAS, &searching));
        assert_eq!(s.data_registration().reason_for_denial, 0);
        assert_eq!(
            s.apply(event(service::NAS, &reject)),
            vec![NetworkStateChanged]
        );
        assert_eq!(s.last_reject().map(|r| r.cause), Some(15));
        // On LTE the voice state is the PS domain's.
        assert_eq!(s.voice_registration().reason_for_denial, 15);
        assert_eq!(s.data_registration().reason_for_denial, 15);
        // Kept through later not-registered serving systems.
        s.apply(event(service::NAS, &searching));
        assert_eq!(s.data_registration().reason_for_denial, 15);
        // Cleared by a registration.
        s.apply(event(service::NAS, &lte_registered()));
        assert_eq!(s.data_registration().reason_for_denial, 0);
        assert_eq!(s.last_reject(), None);
        s.apply(event(service::NAS, &searching));
        assert_eq!(s.voice_registration().reason_for_denial, 0);

        // A CS reject on GSM doesn't touch the data state.
        let cs = ind(
            nas::msg::NETWORK_REJECT,
            &[0x01, 1, 0, 0x04, 0x02, 1, 0, 0x01, 0x03, 1, 0, 0x0c],
        );
        s.apply(event(service::NAS, &cs));
        assert_eq!(s.voice_registration().reason_for_denial, 12);
        assert_eq!(s.data_registration().reason_for_denial, 0);
    }

    fn lte_on(plmn: (u16, u16, &str), roam: u8) -> Message {
        serving_system_msg(
            true,
            registration_state::REGISTERED,
            attach_state::DETACHED,
            attach_state::ATTACHED,
            &[radio_interface::LTE],
            Some(roam),
            &[],
            Some(plmn),
            Some(service_status::AVAILABLE),
        )
    }

    fn operator_name_ind(spn: &[u8]) -> Message {
        let mut t = vec![0x10, 2 + spn.len() as u8, 0, 0, spn.len() as u8];
        t.extend_from_slice(spn);
        ind(nas::msg::OPERATOR_NAME, &t)
    }

    /// Get PLMN Name response: no SPN, short "Net" and long "Network",
    /// ASCII.
    fn plmn_name() -> nas::PlmnName {
        let mut v = vec![nas::name_encoding::ASCII7, 0, 1, 0, 0, 3];
        v.extend_from_slice(b"Net");
        v.extend_from_slice(&[1, 0, 0, 7]);
        v.extend_from_slice(b"Network");
        let mut tlvs = vec![0x10, v.len() as u8, 0];
        tlvs.extend_from_slice(&v);
        let m = Message::new(MessageType::Response, 1, nas::msg::GET_PLMN_NAME, tlvs).unwrap();
        nas::PlmnName::parse(&m).unwrap().unwrap()
    }

    #[test]
    fn garbage_serving_name_is_replaced() {
        let mut s = RilState::new(Config::default());
        s.apply(mode(dms::operating_mode::ONLINE));
        s.apply(event(service::UIM, &usim(app_state::READY)));
        // The serving system's description isn't text: no garbage to
        // Android, the modem is asked for the PLMN's name instead.
        s.apply(event(
            service::NAS,
            &lte_on((204, 99, "\u{fffd}\u{1}\u{fffd}x"), roaming::OFF),
        ));
        let op = s.operator().unwrap();
        assert_eq!(
            (op.alpha_long.as_str(), op.alpha_short.as_str()),
            ("20499", "20499")
        );
        let req = s.take_plmn_name_request().unwrap();
        s.apply(Event::PlmnName(req.numeric.clone(), Some(plmn_name())));
        let op = s.operator().unwrap();
        assert!(!op.alpha_long.is_empty() && op.alpha_long != "20499");
        assert!(op
            .alpha_long
            .chars()
            .all(|c| !c.is_control() && c != '\u{fffd}'));
    }

    #[test]
    fn operator_names_fill_in() {
        let mut s = RilState::new(Config::default());
        s.apply(mode(dms::operating_mode::ONLINE));
        s.apply(event(service::UIM, &usim(app_state::READY)));
        // A name in the serving system: nothing to ask.
        s.apply(event(service::NAS, &lte_registered()));
        assert_eq!(s.take_plmn_name_request(), None);

        // No name: ask the modem, once.
        assert_eq!(
            s.apply(event(service::NAS, &lte_on((204, 99, ""), roaming::OFF))),
            vec![NetworkStateChanged]
        );
        // The numeric PLMN stands in until the name arrives.
        assert_eq!(s.operator().unwrap().alpha_long, "20499");
        let req = s.take_plmn_name_request().unwrap();
        assert_eq!((req.mcc, req.mnc, req.numeric.as_str()), (204, 99, "20499"));
        assert_eq!(req.payload()[..7], [0x01, 4, 0, 204, 0, 99, 0]);
        assert_eq!(s.take_plmn_name_request(), None);
        // An answer for another PLMN is dropped.
        assert_eq!(
            s.apply(Event::PlmnName("20408".into(), Some(plmn_name()))),
            vec![]
        );
        assert_eq!(
            s.apply(Event::PlmnName(req.numeric.clone(), Some(plmn_name()))),
            vec![NetworkStateChanged]
        );
        let op = s.operator().unwrap();
        assert_eq!(
            (op.alpha_long.as_str(), op.alpha_short.as_str()),
            ("Network", "Net")
        );
        let CellIdentity::Lte(f) = &s.data_registration().cell_identity else {
            panic!("LTE cell");
        };
        assert_eq!(f.operator_names.alpha_long, "Network");
        // The next serving system indication keeps the names.
        assert_eq!(
            s.apply(event(service::NAS, &lte_on((204, 99, ""), roaming::OFF))),
            vec![]
        );

        // Another PLMN without a name, and the modem has none either: the
        // SIM's SPN on the home network, nothing while roaming.
        s.apply(event(service::NAS, &lte_on((204, 4, ""), roaming::OFF)));
        let req = s.take_plmn_name_request().unwrap();
        s.apply(Event::PlmnName(req.numeric, None));
        assert_eq!(s.operator().unwrap().alpha_long, "20404");
        assert_eq!(
            s.apply(event(service::NAS, &operator_name_ind(b"Test SPN\xff\xff"))),
            vec![NetworkStateChanged]
        );
        assert_eq!(s.service_provider_name(), Some("Test SPN"));
        assert_eq!(s.operator().unwrap().alpha_short, "Test SPN");
        s.apply(event(service::NAS, &lte_on((204, 4, ""), roaming::ON)));
        assert_eq!(s.operator().unwrap().alpha_long, "20404");

        // An Operator Name indication without the SPN TLV keeps it.
        assert_eq!(
            s.apply(event(
                service::NAS,
                &ind(nas::msg::OPERATOR_NAME, &[0x13, 1, 0, b'X'])
            )),
            vec![]
        );
        assert_eq!(s.service_provider_name(), Some("Test SPN"));

        // The card leaves: its SPN and the PLMN names go with it (the next
        // card's are asked for); a late Operator Name indication doesn't
        // bring them back.
        s.apply(event(
            service::UIM,
            &card_status_msg(
                MessageType::Indication,
                0xffff,
                &[(card_state::ABSENT, vec![])],
            ),
        ));
        assert_eq!(s.service_provider_name(), None);
        s.apply(event(service::NAS, &operator_name_ind(b"Old")));
        assert_eq!(s.service_provider_name(), None);
        s.apply(event(service::UIM, &usim(app_state::READY)));
        s.apply(event(service::NAS, &lte_on((204, 99, ""), roaming::OFF)));
        assert_eq!(s.operator().unwrap().alpha_long, "20499");
        assert_eq!(s.take_plmn_name_request().unwrap().numeric, "20499");
    }

    fn reg_ind(state: u8, ifs: &[i8], roam: Option<u8>, plmn: Option<(u16, u16, &str)>) -> Message {
        serving_system_msg(
            true,
            state,
            attach_state::ATTACHED,
            attach_state::ATTACHED,
            ifs,
            roam,
            &[],
            plmn,
            Some(service_status::AVAILABLE),
        )
    }

    fn numeric(s: &RilState) -> Option<String> {
        s.operator().map(|o| o.operator_numeric.clone())
    }

    /// After a call on UMTS, the indication for the return to LTE has no
    /// PLMN TLV (log of image p1219c).
    #[test]
    fn cs_fallback_keeps_plmn_until_answer() {
        let reg = registration_state::REGISTERED;
        let mut s = RilState::new(Config::default());
        s.apply(mode(dms::operating_mode::ONLINE));
        s.apply(event(service::NAS, &lte_registered()));
        assert_eq!(numeric(&s).as_deref(), Some("20408"));
        assert!(!s.take_serving_system_request());
        // Call: HSPA, with its PLMN.
        let umts = reg_ind(
            reg,
            &[radio_interface::UMTS],
            Some(roaming::OFF),
            Some((204, 8, "KPN")),
        );
        s.apply(event(service::NAS, &umts));
        assert_eq!(numeric(&s).as_deref(), Some("20408"));
        assert!(!s.take_serving_system_request());
        // Back on LTE, no PLMN TLV: the name stays and the modem is asked.
        let back = reg_ind(reg, &[radio_interface::LTE], None, None);
        s.apply(event(service::NAS, &back));
        assert_eq!(numeric(&s).as_deref(), Some("20408"));
        assert_eq!(s.operator().unwrap().alpha_long, "KPN");
        assert!(s.take_serving_system_request());
        // Asked once, not again.
        assert!(!s.take_serving_system_request());
        // The answer has the PLMN: same registration, nothing to notify.
        let answer = nas::ServingSystem::parse(&serving_system_msg(
            false,
            reg,
            attach_state::DETACHED,
            attach_state::ATTACHED,
            &[radio_interface::LTE],
            Some(roaming::OFF),
            &[11],
            Some((204, 8, "KPN")),
            Some(service_status::AVAILABLE),
        ))
        .unwrap();
        s.apply(Event::ServingSystemAnswer(answer));
        assert_eq!(numeric(&s).as_deref(), Some("20408"));
        assert!(!s.take_serving_system_request());
    }

    #[test]
    fn cs_fallback_answer_without_plmn_clears() {
        let reg = registration_state::REGISTERED;
        let mut s = RilState::new(Config::default());
        s.apply(mode(dms::operating_mode::ONLINE));
        s.apply(event(service::NAS, &lte_registered()));
        let umts = reg_ind(reg, &[radio_interface::UMTS], Some(roaming::OFF), None);
        s.apply(event(service::NAS, &umts));
        assert!(s.take_serving_system_request());
        // The modem has no PLMN either: nothing stale stays.
        let none =
            nas::ServingSystem::parse(&reg_ind(reg, &[radio_interface::UMTS], None, None)).unwrap();
        assert_eq!(
            s.apply(Event::ServingSystemAnswer(none)),
            vec![NetworkStateChanged]
        );
        assert_eq!(numeric(&s), None);
        assert_eq!(s.data_registration().registered_plmn, "");
        assert!(!s.take_serving_system_request());
    }

    #[test]
    fn plmn_not_kept_across_deregistration_or_roaming() {
        let reg = registration_state::REGISTERED;
        let mut s = RilState::new(Config::default());
        s.apply(mode(dms::operating_mode::ONLINE));
        s.apply(event(service::NAS, &lte_registered()));
        // Lost service, then registered again without a PLMN: not
        // the same registration, the old PLMN is gone.
        let lost = reg_ind(registration_state::SEARCHING, &[], None, None);
        s.apply(event(service::NAS, &lost));
        assert_eq!(numeric(&s), None);
        assert!(!s.take_serving_system_request());
        let back = reg_ind(reg, &[radio_interface::LTE], Some(roaming::OFF), None);
        s.apply(event(service::NAS, &back));
        assert_eq!(numeric(&s), None);
        assert!(s.take_serving_system_request());

        // Roaming onto another PLMN: the new one is shown at once.
        s.apply(event(service::NAS, &lte_registered()));
        let de = reg_ind(
            reg,
            &[radio_interface::LTE],
            Some(roaming::ON),
            Some((262, 1, "Telekom")),
        );
        s.apply(event(service::NAS, &de));
        assert_eq!(numeric(&s).as_deref(), Some("26201"));
        assert!(!s.take_serving_system_request());
        // Roaming, then another RAT without a PLMN: not kept (the
        // country could have changed).
        let umts = reg_ind(reg, &[radio_interface::UMTS], Some(roaming::ON), None);
        s.apply(event(service::NAS, &umts));
        assert_eq!(numeric(&s), None);
        assert!(s.take_serving_system_request());
    }

    #[test]
    fn carried_plmn_goes_with_the_sim() {
        let reg = registration_state::REGISTERED;
        let mut s = RilState::new(Config::default());
        s.apply(mode(dms::operating_mode::ONLINE));
        s.apply(event(service::UIM, &usim(app_state::READY)));
        s.apply(event(service::NAS, &lte_registered()));
        let umts = reg_ind(reg, &[radio_interface::UMTS], Some(roaming::OFF), None);
        s.apply(event(service::NAS, &umts));
        assert_eq!(numeric(&s).as_deref(), Some("20408"));
        let absent = card_status_msg(
            MessageType::Indication,
            0xffff,
            &[(card_state::ABSENT, vec![])],
        );
        s.apply(event(service::UIM, &absent));
        assert_eq!(numeric(&s), None);
        assert!(!s.take_serving_system_request());
    }
}
