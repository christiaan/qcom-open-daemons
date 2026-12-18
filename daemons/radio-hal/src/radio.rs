// SPDX-License-Identifier: Apache-2.0

//! One slot's radio: the QMI DMS, NAS, UIM, WMS and Voice clients, the
//! [`ril_core::RilState`] model fed from them, and the requests of
//! `IRadioModem`, `IRadioSim`, `IRadioNetwork`, `IRadioMessaging`,
//! `IRadioVoice`, `IRadioData` (calls in [`crate::data`]) and
//! `IRadioConfig` that reach the modem, answered with `ril_core::aidl` mirror types and
//! `RadioError` values.
//!
//! No binder here: the AIDL glue (`hal`, Android only) converts what these
//! methods return into the generated types, and implements [`Callbacks`]
//! for the unsolicited indications. Everything in this module runs on the
//! host against a mock transport.

use crate::data::{
    self as dat, Call, Closed, Data, DataPlatform, DataSetup, MuxGuard, SetupOutcome, Teardown,
};
use qmi::uim;
use qmi::{dms, nas, voice, wms, Message, Sensitive, Transport};
use ril_core::aidl::{
    app, card, CardStatus, IccIo, IccIoResult, PinState, RadioState, RadioTechnology,
    SignalStrength, SimApdu,
};
use ril_core::data::{self as rdata, cause, DataCallResult, DataProfile};
use ril_core::pin::{self, Action, PinResult, Which};
use ril_core::sms::{self, GsmBroadcastConfig, MtKind, SendResult};
use ril_core::voice::{self as calls, CallTable};
use ril_core::{channel, files, iccio, modem, sim, startup};
use ril_core::{Config, Event, Notification, RilState};
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long one QMI request may take.
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// How long WMS Raw Send may take: the modem answers after the network's
/// RP-ACK or RP-ERROR (TS 24.011's TR1M runs 35 to 45 s). The wait is on a
/// WMS client of its own ([`Clients::wms_tx`]) and the radio's lock is not
/// held meanwhile ([`Radio::begin_send_sms`]).
pub const SMS_SEND_TIMEOUT: Duration = Duration::from_secs(45);

/// `RadioError` values this crate answers with that `ril_core::aidl`
/// doesn't list (AIDL `android.hardware.radio.RadioError`).
pub mod error {
    pub use ril_core::aidl::radio_error::*;
    pub const MODEM_ERR: i32 = 40;
    pub const INVALID_CALL_ID: i32 = 47;
    pub const OPERATION_NOT_ALLOWED: i32 = 54;
}

/// The modem's QMI services one slot uses.
pub struct Clients<T: Transport> {
    pub dms: dms::Dms<T>,
    pub nas: nas::Nas<T>,
    pub uim: uim::Uim<T>,
    pub wms: wms::Wms<T>,
    /// A second WMS client (own QRTR port, no indications registered)
    /// that only does Raw Send, so that a send waiting up to
    /// [`SMS_SEND_TIMEOUT`] for the network needn't hold the radio's lock
    /// or the main WMS client (doha_android#228). Taken by
    /// [`Radio::attach`]; sends are refused without one.
    pub wms_tx: Option<wms::Wms<T>>,
    /// Voice (calls). Optional so that a modem that doesn't publish it
    /// still registers and gets SMS; calls then fail `RADIO_NOT_AVAILABLE`.
    pub voice: Option<voice::Voice<T>>,
}

/// Which client a readable socket belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Svc {
    Dms,
    Nas,
    Uim,
    Wms,
    Voice,
}

impl Svc {
    pub const ALL: [Svc; 5] = [Svc::Dms, Svc::Nas, Svc::Uim, Svc::Wms, Svc::Voice];

    fn number(self) -> u32 {
        match self {
            Svc::Dms => qmi::service::DMS,
            Svc::Nas => qmi::service::NAS,
            Svc::Uim => qmi::service::UIM,
            Svc::Wms => qmi::service::WMS,
            Svc::Voice => qmi::service::VOICE,
        }
    }
}

impl<T: Transport> Clients<T> {
    /// The service's client; `None` for Voice on a modem without it.
    pub fn client(&mut self, s: Svc) -> Option<&mut qmi::Client<T>> {
        Some(match s {
            Svc::Dms => self.dms.client(),
            Svc::Nas => self.nas.client(),
            Svc::Uim => self.uim.client(),
            Svc::Wms => self.wms.client(),
            Svc::Voice => self.voice.as_mut()?.client(),
        })
    }
}

/// `IRadioConfig`'s view of the slot (`SimSlotStatus`, one port).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotStatus {
    /// `CardStatus.STATE_*`.
    pub card_state: i32,
    /// "" until read.
    pub iccid: Sensitive<String>,
}

/// The IMEI and its software version, for `getImei`. Never log the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imei {
    pub imei: Sensitive<String>,
    /// Two digits, "" if the modem gave none.
    pub svn: Sensitive<String>,
}

/// One entry of `setSignalStrengthReportingCriteria`
/// (`SignalThresholdInfo`), the fields this service uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThresholdInfo {
    /// `SIGNAL_MEASUREMENT_TYPE_*`.
    pub measurement: i32,
    /// `AccessNetwork`.
    pub ran: i32,
    pub thresholds: Vec<i32>,
    pub enabled: bool,
}

/// `SignalThresholdInfo.SIGNAL_MEASUREMENT_TYPE_*` and `AccessNetwork`
/// values used by [`thresholds_from`].
pub mod signal {
    pub const RSSI: i32 = 1;
    pub const RSRP: i32 = 3;
    pub const RSRQ: i32 = 4;
    pub const GERAN: i32 = 1;
    pub const EUTRAN: i32 = 3;
}

/// The NAS Config Signal Info thresholds for Android's criteria: GERAN
/// RSSI, EUTRAN RSRP and EUTRAN RSRQ (dBm and dB, as QMI takes them);
/// other measurements have no QMI threshold here and are left out. With
/// nothing usable (all disabled, say), ril-core's defaults, so that bars
/// keep updating.
pub fn thresholds_from(infos: &[ThresholdInfo]) -> nas::SignalThresholds {
    let mut t = nas::SignalThresholds::default();
    for i in infos.iter().filter(|i| i.enabled) {
        match (i.ran, i.measurement) {
            (signal::GERAN, signal::RSSI) => t
                .rssi
                .extend(i.thresholds.iter().map(|&v| v.clamp(-128, 127) as i8)),
            (signal::EUTRAN, signal::RSRP) => t
                .rsrp
                .extend(i.thresholds.iter().map(|&v| v.clamp(-32768, 32767) as i16)),
            (signal::EUTRAN, signal::RSRQ) => t
                .rsrq
                .extend(i.thresholds.iter().map(|&v| v.clamp(-128, 127) as i8)),
            _ => {}
        }
    }
    for v in [&mut t.rssi, &mut t.rsrq] {
        v.sort_unstable();
        v.dedup();
    }
    t.rsrp.sort_unstable();
    t.rsrp.dedup();
    if t == nas::SignalThresholds::default() {
        return startup::signal_thresholds();
    }
    t
}

/// The unsolicited calls to Android. Implemented by the binder glue (each
/// is a oneway indication); called with the [`Radio`] borrowed, so an
/// implementation must not call back into it.
pub trait Callbacks {
    /// `IRadioModemIndication.radioStateChanged`.
    fn radio_state_changed(&self, state: RadioState);
    /// `IRadioSimIndication.simStatusChanged` and
    /// `IRadioConfigIndication.simSlotsStatusChanged` with `slot`.
    fn sim_status_changed(&self, slot: &SlotStatus);
    /// `IRadioNetworkIndication.networkStateChanged`.
    fn network_state_changed(&self);
    /// `IRadioNetworkIndication.currentSignalStrength`.
    fn current_signal_strength(&self, s: &SignalStrength);
    /// `IRadioMessagingIndication.newSms` (SMSC address first). False if
    /// Android hasn't registered its messaging callbacks yet (the HAL then
    /// refuses the message so that the network retries).
    fn new_sms(&self, pdu: &[u8]) -> bool;
    /// `IRadioMessagingIndication.newSmsStatusReport`; false as for
    /// [`Callbacks::new_sms`].
    fn new_sms_status_report(&self, pdu: &[u8]) -> bool;
    /// `IRadioMessagingIndication.newSmsOnSim`.
    fn new_sms_on_sim(&self, record: i32);
    /// `IRadioVoiceIndication.callStateChanged`: the list
    /// [`Radio::current_calls`] answers has changed.
    fn call_state_changed(&self);
    /// `IRadioDataIndication.dataCallListChanged`: every active call.
    fn data_call_list_changed(&self, calls: &[DataCallResult]);
}

impl<C: Callbacks + ?Sized> Callbacks for std::sync::Arc<C> {
    fn radio_state_changed(&self, state: RadioState) {
        (**self).radio_state_changed(state)
    }
    fn sim_status_changed(&self, slot: &SlotStatus) {
        (**self).sim_status_changed(slot)
    }
    fn network_state_changed(&self) {
        (**self).network_state_changed()
    }
    fn current_signal_strength(&self, s: &SignalStrength) {
        (**self).current_signal_strength(s)
    }
    fn new_sms(&self, pdu: &[u8]) -> bool {
        (**self).new_sms(pdu)
    }
    fn new_sms_status_report(&self, pdu: &[u8]) -> bool {
        (**self).new_sms_status_report(pdu)
    }
    fn new_sms_on_sim(&self, record: i32) {
        (**self).new_sms_on_sim(record)
    }
    fn call_state_changed(&self) {
        (**self).call_state_changed()
    }
    fn data_call_list_changed(&self, calls: &[DataCallResult]) {
        (**self).data_call_list_changed(calls)
    }
}

/// How MT SMS reach the HAL (WMS Set Routes at attach).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmsRoute {
    /// Not set (detached, or Set Routes failed both ways).
    Unknown,
    /// Passed through; the HAL acks on Android's
    /// `acknowledgeLastIncomingGsmSms` ([`sms::routes`]).
    Transfer,
    /// Stored in NV; the HAL reads, forwards and deletes them
    /// ([`sms::fallback_routes`]).
    StoreNv,
}

/// An MT message passed to Android that the modem waits for an ack of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingAck {
    transaction_id: u32,
    sms_on_ims: Option<bool>,
}

/// "id:state ..." of a call list, for the log (no numbers).
fn describe_calls(i: &voice::AllCallInfo) -> String {
    if i.calls.is_empty() {
        return "none".into();
    }
    i.calls
        .iter()
        .map(|c| format!("{}:{}", c.id, voice::call_state::name(c.state)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether the modem's refusal of Get All Call Info means there is no call.
fn means_no_calls(e: &qmi::Error) -> bool {
    matches!(e, qmi::Error::Qmi(r)
        if matches!(r.error, qmi::error_code::OUT_OF_CALL | qmi::error_code::NO_ENTRY))
}

/// Maps a failed QMI exchange to the `RadioError` to answer.
pub fn radio_error_of(e: &qmi::Error) -> i32 {
    match e {
        qmi::Error::ServiceGone | qmi::Error::Io(_) => error::RADIO_NOT_AVAILABLE,
        qmi::Error::Qmi(_) => error::MODEM_ERR,
        // The emergency call guard. Android shows a call that ended; it
        // doesn't try again or another way (GsmCdmaCallTracker only polls
        // the call list after a dial, whatever the error).
        qmi::Error::Blocked(_) => error::OPERATION_NOT_ALLOWED,
        qmi::Error::Timeout | qmi::Error::Encode(_) | qmi::Error::Decode(_) => error::INTERNAL_ERR,
    }
}

/// What [`run_emergency_plan`] needs from the modem.
pub trait EmergencyDialer {
    /// Dial Call with the plan's number and this call type; the call id.
    fn dial(&mut self, call_type: Option<u8>) -> Result<u8, qmi::Error>;
    /// Reads the call list again: whether it holds an outgoing call.
    fn outgoing_call(&mut self) -> bool;
}

/// Whether the modem refused a Dial Call for its format (the call type TLV
/// it may not know), not for the call: then the dial is tried once more
/// without the type, and the modem's own emergency number recognition
/// (3GPP TS 22.101 section 10) decides.
fn refused_format(e: &qmi::Error) -> bool {
    matches!(e, qmi::Error::Qmi(r) if matches!(r.error,
        qmi::error_code::MALFORMED_MSG
            | qmi::error_code::INVALID_ARGUMENT
            | qmi::error_code::NOT_SUPPORTED))
}

/// Places the `emergencyDial` call by `plan` (doha_android#295); the
/// `RadioError` to answer and what happened, for the log (no number).
///
/// - Never more than one fallback, and never a blind second dial: after a
///   timeout the call may exist, so the call list decides.
/// - The guard's refusal ([`qmi::Error::Blocked`]) ends it: nothing was
///   sent and no other way is tried.
pub fn run_emergency_plan(
    plan: calls::EmergencyPlan,
    d: &mut impl EmergencyDialer,
) -> (i32, &'static str) {
    use calls::EmergencyPlan::*;
    fn once(d: &mut impl EmergencyDialer, t: Option<u8>) -> Result<(), qmi::Error> {
        match d.dial(t) {
            Ok(_) => Ok(()),
            Err(qmi::Error::Timeout) if d.outgoing_call() => Ok(()),
            Err(e) => Err(e),
        }
    }
    let emergency = |d: &mut _| match once(d, Some(voice::call_type::EMERGENCY)) {
        Ok(()) => (error::NONE, "emergency call"),
        Err(e) if refused_format(&e) => match once(d, None) {
            Ok(()) => (error::NONE, "type refused, plain call"),
            Err(e) => (radio_error_of(&e), "type refused, plain call failed"),
        },
        Err(e) => (radio_error_of(&e), "emergency call failed"),
    };
    match plan {
        Refuse => (
            error::OPERATION_NOT_ALLOWED,
            "test call to an emergency number refused",
        ),
        Normal => match once(d, None) {
            Ok(()) => (error::NONE, "normal call"),
            Err(e) => (radio_error_of(&e), "normal call failed"),
        },
        Emergency => emergency(d),
        NormalThenEmergency => match once(d, None) {
            Ok(()) => (error::NONE, "normal call"),
            Err(qmi::Error::Qmi(_)) => match emergency(d) {
                (error::NONE, _) => (error::NONE, "normal call refused, emergency call"),
                failed => failed,
            },
            Err(e) => (radio_error_of(&e), "normal call failed"),
        },
    }
}

/// [`EmergencyDialer`] on the radio's Voice client.
struct RadioDialer<'a, T: Transport, C: Callbacks> {
    radio: &'a mut Radio<T, C>,
    number: &'a str,
}

impl<T: Transport, C: Callbacks> EmergencyDialer for RadioDialer<'_, T, C> {
    fn dial(&mut self, call_type: Option<u8>) -> Result<u8, qmi::Error> {
        let r = match self.radio.voice() {
            Ok(v) => v.dial_as(self.number, call_type, TIMEOUT),
            Err(_) => Err(qmi::Error::ServiceGone),
        };
        self.radio.drain();
        if let Ok(id) = r {
            info!("dialing, call {id}");
        }
        r
    }

    fn outgoing_call(&mut self) -> bool {
        self.radio.refresh_calls().is_ok() && self.radio.calls.calls().iter().any(|c| !c.is_mt)
    }
}

/// The wait between Get Operating Mode polls while the mode is transient.
const MODE_POLL: Duration = Duration::from_secs(1);

/// How often the card events are asked for once [`modem::retry_delay`]'s
/// retries have failed. Counted on a clock that stands still in suspend, so it
/// doesn't wake the phone.
const CARD_EVENTS_SLOW_RETRY: Duration = Duration::from_secs(600);

/// The usage setting to set at attach from the value of the property
/// `persist.vendor.radio.open.usage` (`""` when unset): `data` (the
/// default) or `voice`; `modem` leaves the modem's own setting.
///
/// Data-centric is the default because this HAL has no IMS voice: a
/// voice-centric UE that gets no voice on LTE disables E-UTRA (3GPP TS
/// 24.301 section 4.3, TS 23.221 section 7.2a), which is how LTE
/// registration was lost after ~16 s on doha_android#222.
pub fn usage_at_attach(property: &str) -> Option<u32> {
    match property.trim() {
        "voice" => Some(nas::usage::VOICE_CENTRIC),
        "modem" => None,
        "" | "data" => Some(nas::usage::DATA_CENTRIC),
        other => {
            warn!("persist.vendor.radio.open.usage={other:?} unknown; using data");
            Some(nas::usage::DATA_CENTRIC)
        }
    }
}

/// Logs a Get System Selection Preference answer: what decides which
/// radio technologies the modem uses (#222). No user data in it.
fn log_selection(when: &str, p: &nas::SystemSelectionPreference) {
    info!(
        "selection preference {when}: modes {}, disabled {}, usage {}, voice domain {}, \
         service domain {}, network selection {}",
        p.mode_preference.map_or("?".into(), nas::rat_mode::names),
        p.disabled_modes.map_or("?".into(), nas::rat_mode::names),
        p.usage.map_or("?", nas::usage::name),
        p.voice_domain.map_or("?", nas::voice_domain::name),
        p.service_domain.map_or("?".into(), |v| v.to_string()),
        p.network_selection
            .map_or("?", |v| if v == 0 { "automatic" } else { "manual" }),
    );
}

/// UIM Register Events for card status changes; whether the modem confirmed
/// them. It may answer with the mask it accepted, which can be smaller; an
/// answer without one is a yes.
fn register_card_events<T: Transport>(uim: &mut uim::Uim<T>) -> bool {
    match uim.register_events(startup::UIM_EVENTS, TIMEOUT) {
        Ok(m) if m.is_none_or(|m| m & startup::UIM_EVENTS == startup::UIM_EVENTS) => true,
        Ok(m) => {
            warn!("UIM Register Events: the modem accepted only {m:#x?}");
            false
        }
        Err(e) => {
            warn!("UIM Register Events: {e}");
            false
        }
    }
}

/// A pending retry of a request.
#[derive(Debug, Clone, Copy)]
struct Retry {
    /// 0 for the first retry.
    attempt: u32,
    at: Instant,
}

/// Logs a Get Operating Mode answer with its offline reason and hardware
/// restriction: what #222's first run lacked to tell offline from factory
/// test.
fn log_mode(when: &str, m: &dms::OperatingMode) {
    info!(
        "operating mode {when}: {} ({}), offline reason {}, hardware restricted {}",
        dms::operating_mode::name(m.mode),
        m.mode,
        m.offline_reason
            .map(modem::offline_reason_names)
            .unwrap_or_else(|| "-".into()),
        m.hardware_restricted
            .map(|b| b.to_string())
            .unwrap_or_else(|| "-".into()),
    );
}

const SEND_NONE: SendResult = SendResult {
    message_ref: 0,
    error_code: -1,
};

/// A `sendSms` between [`Radio::begin_send_sms`] and
/// [`Radio::finish_send_sms`]: owns what the wait for the network needs,
/// so that it runs without the radio's lock. Sends take the send client's
/// mutex one at a time, in the order they get it.
pub struct SmsSend<T: Transport> {
    tx: Arc<Mutex<wms::Wms<T>>>,
    pdu: Vec<u8>,
}

/// The modem's answer to a send, for [`Radio::finish_send_sms`].
pub struct SmsSendOutcome {
    len: usize,
    result: Result<wms::RawSendResponse, qmi::Error>,
}

impl<T: Transport> SmsSend<T> {
    /// Step 2: WMS Raw Send, waiting up to [`SMS_SEND_TIMEOUT`]. Call it
    /// without holding the radio's lock.
    pub fn run(mut self) -> SmsSendOutcome {
        let req = wms::RawSend {
            format: wms::format::GSM_WCDMA_POINT_TO_POINT,
            pdu: &self.pdu,
            link_timer: None,
            sms_on_ims: None,
        };
        let len = self.pdu.len();
        let result = self
            .tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .raw_send(&req, SMS_SEND_TIMEOUT);
        qmi::wipe(&mut self.pdu);
        SmsSendOutcome { len, result }
    }
}

/// One slot. Not thread-safe by itself: the service keeps it behind a
/// mutex, and every method runs to completion (blocking QMI requests of
/// at most [`TIMEOUT`] each).
pub struct Radio<T: Transport, C: Callbacks> {
    state: RilState,
    /// The last UIM card status, for planning SIM file and PIN requests.
    card: Option<uim::CardStatus>,
    clients: Option<Clients<T>>,
    /// `clients.wms_tx`, shared with a send in flight; its mutex keeps
    /// sends one at a time, in order.
    sms_tx: Option<Arc<Mutex<wms::Wms<T>>>>,
    baseband: Option<String>,
    /// The last DMS operating mode seen (Get Operating Mode or Event
    /// Report), `None` while detached.
    mode: Option<u8>,
    /// A `setRadioPower(true)` that the modem answered with
    /// `DEVICE_NOT_READY`, to try again (ril-core's `modem::retry_delay`).
    power_retry: Option<Retry>,
    /// When to ask Get Operating Mode again: while the modem reports a
    /// transient mode (shutting down, resetting) or none is known. The
    /// modem sends no indication when it leaves shutting-down on its own
    /// at boot (doha_android#222), and Android asks for nothing while the
    /// radio is UNAVAILABLE, so the HAL has to look.
    mode_poll: Option<Instant>,
    /// The modem confirmed that it sends card status indications, and the
    /// status was read after that. Until then a SIM swap may go unnoticed,
    /// and mobile data stays off.
    card_events: bool,
    /// When to ask for them again.
    card_events_retry: Option<Retry>,
    /// When to read the ICCID of a card again that is in but couldn't be
    /// identified.
    iccid_retry: Option<Retry>,
    /// Failed ICCID reads since the last card status.
    iccid_failures: u32,
    /// The subscription application was ready at the last card status.
    sub_ready: bool,
    /// Change Provisioning Session was sent for the card now present
    /// (once per insertion; cleared when the card or the modem goes).
    provision_sent: bool,
    thresholds: nas::SignalThresholds,
    sms_route: SmsRoute,
    /// The last MT message given to Android with an ack outstanding.
    pending_ack: Option<PendingAck>,
    /// The last `setGsmBroadcastConfig`/`Activation`, for
    /// `getGsmBroadcastConfig` when the modem doesn't answer it.
    broadcast: (bool, Vec<wms::BroadcastChannel>),
    /// The usage setting to set at each attach ([`usage_at_attach`]).
    usage_at_attach: Option<u32>,
    /// The last system selection preference and LTE system info logged,
    /// to log only changes.
    selection: Option<nas::SystemSelectionPreference>,
    lte_info: Option<nas::LteSystemInfo>,
    /// The last call list the modem gave.
    calls: CallTable,
    /// The modem sends All Call Status (Indication Register succeeded), so
    /// that `calls` follows it without asking.
    call_indications: bool,
    data: Data<T>,
    cb: C,
}

impl<T: Transport, C: Callbacks> Radio<T, C> {
    pub fn new(config: Config, cb: C) -> Self {
        Radio {
            state: RilState::new(config),
            card: None,
            clients: None,
            sms_tx: None,
            baseband: None,
            mode: None,
            power_retry: None,
            mode_poll: None,
            card_events: false,
            card_events_retry: None,
            iccid_retry: None,
            iccid_failures: 0,
            sub_ready: false,
            provision_sent: false,
            thresholds: startup::signal_thresholds(),
            sms_route: SmsRoute::Unknown,
            pending_ack: None,
            broadcast: (false, Vec::new()),
            usage_at_attach: None,
            selection: None,
            lte_info: None,
            calls: CallTable::default(),
            call_indications: false,
            data: Data::default(),
            cb,
        }
    }

    /// The usage setting [`Radio::attach`] sets (until the modem
    /// restarts); `None` leaves the modem's.
    pub fn set_usage_at_attach(&mut self, usage: Option<u32>) {
        self.usage_at_attach = usage;
    }

    /// Lets `setupDataCall` start calls through `p` (still subject to
    /// the gate, [`dat::Data::gate`]). Without a platform every setup is refused.
    pub fn set_data_platform(&mut self, p: Box<dyn DataPlatform<T>>) {
        self.data.platform = Some(Arc::new(Mutex::new(p)));
    }

    /// The model the getters answer from.
    pub fn state(&self) -> &RilState {
        &self.state
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn callbacks(&self) -> &C {
        &self.cb
    }

    /// Runs `f` on the clients, if attached (the service loop polls their
    /// sockets).
    pub fn with_clients<R>(&mut self, f: impl FnOnce(&mut Clients<T>) -> R) -> Option<R> {
        self.clients.as_mut().map(f)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_attached(&self) -> bool {
        self.clients.is_some()
    }

    /// Takes the clients of a modem whose services just appeared, and
    /// sends the start-up requests (ril-core's `startup`): indications on,
    /// then the operating mode, card status and SIM service provider name.
    /// The serving system and signal are asked for when the radio turns
    /// on. A failing step is logged and the next one tried.
    pub fn attach(&mut self, mut clients: Clients<T>) {
        self.sms_tx = clients.wms_tx.take().map(|w| Arc::new(Mutex::new(w)));
        self.clients = Some(clients);
        let c = self.clients.as_mut().expect("just set");
        let warn = |what: &str, r: Result<(), qmi::Error>| {
            if let Err(e) = r {
                warn!("{what}: {e}");
            }
        };
        warn(
            "DMS Set Event Report",
            c.dms.set_event_report(true, TIMEOUT),
        );
        let registered = register_card_events(&mut c.uim);
        warn(
            "NAS Register Indications",
            c.nas
                .register_indications(&startup::nas_indications(), TIMEOUT),
        );
        warn(
            "NAS Config Signal Info",
            c.nas.config_signal_info(&self.thresholds, TIMEOUT),
        );
        if let Some(u) = self.usage_at_attach {
            match c.nas.set_usage(u, TIMEOUT) {
                Ok(()) => info!("usage setting {} until power cycle", nas::usage::name(u)),
                Err(e) => warn!("NAS Set System Selection Preference (usage {u}): {e}"),
            }
        }

        match c.dms.revision(TIMEOUT) {
            Ok(r) => {
                info!("modem firmware {r}");
                self.baseband = Some(r);
            }
            Err(e) => warn!("DMS Get Revision: {e}"),
        }
        let mut events = Vec::new();
        match c.dms.operating_mode(TIMEOUT) {
            Ok(m) => {
                log_mode("at attach", &m);
                events.push(Event::OperatingMode(m.mode));
            }
            Err(e) => {
                warn!("DMS Get Operating Mode: {e}");
                self.mode_poll = Some(Instant::now() + MODE_POLL);
            }
        }
        let c = self.clients.as_mut().expect("just set");
        self.card_events = false;
        match c.uim.card_status(TIMEOUT) {
            Ok(s) => {
                events.push(Event::CardStatus(s));
                self.card_events = registered;
            }
            Err(e) => warn!("UIM Get Card Status: {e}"),
        }
        self.card_events_retry = None;
        if !self.card_events {
            self.schedule_card_events_retry(0, Instant::now());
        }
        for e in events {
            self.apply(e);
        }
        self.setup_wms();
        self.setup_voice();
        self.selection = None;
        self.lte_info = None;
        self.log_nas_diagnostics("at attach");
        self.drain();
    }

    /// WMS: new-MT-message indications on, and the routes (ril-core's
    /// `sms::routes`, else `sms::fallback_routes`).
    fn setup_wms(&mut self) {
        let Some(c) = self.clients.as_mut() else {
            return;
        };
        if let Err(e) = c.wms.set_event_report(true, TIMEOUT) {
            warn!("WMS Set Event Report: {e}");
        }
        self.sms_route = match c.wms.set_routes(&sms::routes(), true, TIMEOUT) {
            Ok(()) => SmsRoute::Transfer,
            Err(e) => {
                warn!("WMS Set Routes (transfer): {e}; storing MT SMS in NV instead");
                match c.wms.set_routes(&sms::fallback_routes(), false, TIMEOUT) {
                    Ok(()) => SmsRoute::StoreNv,
                    Err(e) => {
                        warn!("WMS Set Routes (NV): {e}; MT SMS follow the modem's routes");
                        SmsRoute::Unknown
                    }
                }
            }
        };
        info!("MT SMS route: {:?}", self.sms_route);
    }

    /// Adds the Voice service of an attached modem that published it after
    /// [`Radio::attach`].
    pub fn attach_voice(&mut self, v: voice::Voice<T>) {
        let Some(c) = self.clients.as_mut() else {
            return;
        };
        info!("the modem's Voice service appeared");
        c.voice = Some(v);
        self.setup_voice();
        self.drain();
    }

    /// Voice: call status indications on, and the call list read once (a
    /// call may already be up after a HAL restart).
    fn setup_voice(&mut self) {
        let Some(v) = self.clients.as_mut().and_then(|c| c.voice.as_mut()) else {
            warn!("the modem has no Voice service (yet): no calls");
            return;
        };
        let r = v.register_indications(true, TIMEOUT);
        self.call_indications = r.is_ok();
        if let Err(e) = r {
            warn!("Voice Indication Register: {e}");
        }
        let _ = self.refresh_calls(); // logged
    }

    /// The MT SMS route set at attach.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn sms_route(&self) -> SmsRoute {
        self.sms_route
    }

    /// The modem's services went away (QRTR `DEL_SERVER`, a modem
    /// restart): drops the clients; Android sees the radio unavailable.
    pub fn detach(&mut self) {
        self.clients = None;
        self.sms_tx = None;
        self.power_retry = None;
        self.mode_poll = None;
        self.card_events = false;
        self.card_events_retry = None;
        self.sms_route = SmsRoute::Unknown;
        self.pending_ack = None;
        self.call_indications = false;
        self.drop_data_calls();
        self.apply(Event::ModemGone);
        // Calls don't survive the modem; Android re-reads the list.
        if self.calls.clear() {
            self.cb.call_state_changed();
        }
    }

    /// Whether a client saw its service leave; the service loop then
    /// calls [`Radio::detach`] and reconnects.
    pub fn is_gone(&mut self) -> bool {
        match self.clients.as_mut() {
            None => false,
            Some(c) => Svc::ALL
                .iter()
                .any(|&s| c.client(s).is_some_and(|c| c.is_gone())),
        }
    }

    /// Reads what arrived on `svc`'s socket without waiting, and applies
    /// the indications queued on every client.
    pub fn process(&mut self, svc: Svc) {
        if let Some(c) = self.clients.as_mut() {
            // A response for nobody (late, after a timeout) is dropped by
            // the client; ServiceGone is seen through is_gone().
            if let Some(cl) = c.client(svc) {
                let _ = cl.process(Some(Duration::ZERO));
            }
        }
        self.drain();
    }

    /// Applies every indication the clients have queued (during a
    /// request's wait or [`Radio::process`]).
    fn drain(&mut self) {
        loop {
            let mut msgs: Vec<(Svc, Message)> = Vec::new();
            if let Some(c) = self.clients.as_mut() {
                for s in Svc::ALL {
                    let Some(cl) = c.client(s) else { continue };
                    while let Ok(Some(m)) = cl.next_indication(Some(Duration::ZERO)) {
                        msgs.push((s, m));
                    }
                }
            }
            if msgs.is_empty() {
                return;
            }
            for (s, m) in msgs {
                if s == Svc::Wms {
                    self.on_wms(&m);
                    continue;
                }
                if s == Svc::Voice {
                    self.on_voice(&m);
                    continue;
                }
                match Event::from_indication(s.number(), &m) {
                    Ok(Some(e)) => {
                        let card = matches!(e, Event::CardStatus(_));
                        self.apply(e);
                        if card {
                            self.card_indicated();
                        }
                    }
                    Ok(None) => {}
                    Err(e) => warn!("{s:?} indication {:#06x}: {e}", m.msg_id()),
                }
            }
        }
    }

    /// A card is in.
    fn card_seen(&self) -> bool {
        self.state
            .card_status()
            .is_some_and(|c| c.card_state == card::STATE_PRESENT)
    }

    /// The subscription (GW) application is ready.
    fn subscription_ready(&self) -> bool {
        let Some(cs) = self.state.card_status() else {
            return false;
        };
        usize::try_from(cs.gsm_umts_subscription_app_index)
            .ok()
            .and_then(|i| cs.applications.get(i))
            .is_some_and(|a| a.app_state == app::STATE_READY)
    }

    /// Applies `first` and what follows from it: notifications to Android,
    /// NAS queries after the radio turns on, the SIM's provider name once
    /// the subscription is ready, the EF ICCID read and Get PLMN Name.
    fn apply(&mut self, first: Event) {
        let mut queue = VecDeque::from([first]);
        while let Some(ev) = queue.pop_front() {
            let card_status = matches!(ev, Event::CardStatus(_));
            match &ev {
                Event::CardStatus(cs) => {
                    // The raw QMI card, before ril-core maps it (an error
                    // state collapses to STATE_ERROR and drops the code).
                    // State, error code and application count only: no
                    // AID, ICCID or IMSI (doha_android#251).
                    let slot = self.state.config().slot as usize;
                    if let Some(c) = cs.cards.get(slot) {
                        info!(
                            "UIM card status: slot {slot} {} (error {}), {} application(s)",
                            uim::card_state::name(c.state),
                            c.error,
                            c.applications.len()
                        );
                    } else {
                        info!("UIM card status: slot {slot} not listed");
                    }
                    self.card = Some(cs.clone());
                }
                Event::ModemGone => {
                    self.card = None;
                    self.mode = None;
                    self.provision_sent = false;
                }
                Event::NetworkReject(r) => {
                    info!(
                        "network reject: rat {} domain {} cause {} ({}){}",
                        nas::radio_interface::name(r.radio_interface),
                        nas::service_domain::name(r.domain),
                        r.cause,
                        nas::reject_cause::name(r.cause),
                        r.plmn
                            .map(|(mcc, mnc, three)| if three {
                                format!(", plmn {mcc:03}{mnc:03}")
                            } else {
                                format!(", plmn {mcc:03}{mnc:02}")
                            })
                            .unwrap_or_default()
                    );
                }
                Event::OperatingMode(m) => {
                    if self.mode != Some(*m) {
                        info!("operating mode {} ({m})", dms::operating_mode::name(*m));
                    }
                    self.mode = Some(*m);
                    self.mode_poll = modem::is_transient(*m).then(|| Instant::now() + MODE_POLL);
                    if *m == dms::operating_mode::ONLINE {
                        self.power_retry = None;
                    }
                }
                _ => {}
            }
            let modem_gone = matches!(ev, Event::ModemGone);
            let iccid_result = matches!(ev, Event::Iccid(..));
            let sim = (self.state.card_token(), self.sim_id());
            let notes = self.state.apply(ev);
            let now = (self.state.card_token(), self.sim_id());
            // Before the read: a setup running without the radio's lock
            // must not start the network with a SIM that may be another.
            let unchecked = self.state.iccid_pending();
            if unchecked {
                self.data.sim_unchecked.store(true, Ordering::SeqCst);
            }
            if card_status || modem_gone {
                self.iccid_retry = None;
                self.iccid_failures = 0;
            }
            if iccid_result && !unchecked {
                self.after_iccid_read();
            }
            if now != sim || modem_gone {
                // Permission for mobile data is for the SIM that was in.
                self.data.close_gate(None);
                self.data.forget_choice();
                self.data.sim_changed();
                if sim.0.is_some() && now.0.is_some() && sim.0 != now.0 {
                    info!("another SIM without a removal seen");
                    // Ask for this one's provider name, below.
                    self.sub_ready = false;
                }
            }
            if !unchecked {
                // After closing the gate, see `DataSetup::gate_still_open`.
                self.data.sim_unchecked.store(false, Ordering::SeqCst);
            }
            for n in notes {
                self.dispatch(&n);
                match n {
                    Notification::RadioStateChanged(RadioState::On) => {
                        queue.extend(self.query_nas());
                    }
                    Notification::NetworkStateChanged => {
                        self.log_nas_diagnostics("after registration change");
                    }
                    Notification::SimStatusChanged => {
                        let ready = self.subscription_ready();
                        if ready && !self.sub_ready {
                            queue.extend(self.query_operator_name());
                        }
                        if ready != self.sub_ready {
                            // Android loads the SIM after this, and then
                            // reports the mobile data switch by itself.
                            self.data.forget_choice();
                        }
                        self.sub_ready = ready;
                    }
                    _ => {}
                }
            }
            if card_status {
                self.provision();
            }
            if let Some(t) = self.state.take_iccid_request() {
                let iccid = self.read_iccid();
                queue.push_back(Event::Iccid(t, iccid));
            }
            if self.state.take_serving_system_request() {
                // Registered without a PLMN: the answer says whether it
                // is still the same network (the old PLMN was kept only
                // until now).
                match self.clients.as_mut().map(|c| c.nas.serving_system(TIMEOUT)) {
                    Some(Ok(s)) => queue.push_back(Event::ServingSystemAnswer(s)),
                    Some(Err(e)) => warn!("NAS Get Serving System: {e}"),
                    None => {}
                }
            }
            if let Some(r) = self.state.take_plmn_name_request() {
                let names = self.clients.as_mut().and_then(|c| {
                    c.nas
                        .plmn_name(r.mcc, r.mnc, r.mnc_three_digits, TIMEOUT)
                        .map_err(|e| warn!("NAS Get PLMN Name: {e}"))
                        .ok()
                        .flatten()
                });
                queue.push_back(Event::PlmnName(r.numeric, names));
            }
        }
    }

    /// Activates the primary GW provisioning session on the card's USIM
    /// (or SIM) if the modem hasn't (ril-core's
    /// `sim::provisioning_target`). The card status indications that
    /// follow bring the application's real state (PIN, READY).
    fn provision(&mut self) {
        let slot = self.state.config().slot;
        let Some(card) = self.card.as_ref() else {
            return;
        };
        let present = card
            .cards
            .get(slot as usize)
            .is_some_and(|c| c.state == uim::card_state::PRESENT);
        if !present {
            self.provision_sent = false;
            return;
        }
        if self.provision_sent {
            return;
        }
        let Some((idx, app)) = sim::provisioning_target(card, slot) else {
            return;
        };
        let (ty, state, aid) = (app.app_type, app.state, app.aid.clone());
        let Some(c) = self.clients.as_mut() else {
            return;
        };
        self.provision_sent = true;
        info!(
            "activating {} application {idx} ({}) as the primary GW session",
            uim::app_type::name(ty),
            uim::app_state::name(state)
        );
        if let Err(e) = c.uim.change_provisioning_session(
            uim::session_type::PRIMARY_GW_PROVISIONING,
            true,
            channel::qmi_slot(slot),
            &aid,
            TIMEOUT,
        ) {
            warn!("UIM Change Provisioning Session: {e}");
        }
    }

    fn dispatch(&self, n: &Notification) {
        match n {
            Notification::RadioStateChanged(s) => {
                info!("radio state {s:?}");
                self.cb.radio_state_changed(*s);
            }
            Notification::SimStatusChanged => {
                if let Some(cs) = self.state.card_status() {
                    // Types, states and PIN states only: no AID, no ICCID.
                    let apps: Vec<String> = cs
                        .applications
                        .iter()
                        .map(|a| {
                            format!(
                                "type {} state {} pin1 {:?}",
                                a.app_type, a.app_state, a.pin1
                            )
                        })
                        .collect();
                    info!(
                        "card state {}, {} application(s), gsm index {}, upin {:?}: [{}]",
                        cs.card_state,
                        cs.applications.len(),
                        cs.gsm_umts_subscription_app_index,
                        cs.universal_pin_state,
                        apps.join("; ")
                    );
                }
                self.cb.sim_status_changed(&self.slot_status_or_absent());
            }
            Notification::NetworkStateChanged => {
                let v = self.state.voice_registration();
                let d = self.state.data_registration();
                info!(
                    "registration voice {:?}/{:?}, data {:?}/{:?}",
                    v.reg_state, v.rat, d.reg_state, d.rat
                );
                self.cb.network_state_changed();
            }
            Notification::CurrentSignalStrength(s) => self.cb.current_signal_strength(s),
        }
    }

    /// Asks for the system selection preference and the LTE system info
    /// and logs each that changed since it was last logged: the mode and
    /// usage settings, disabled modes, and the reject the modem keeps for
    /// the LTE cell (#222). Indications that arrive meanwhile stay queued
    /// for the caller's drain.
    fn log_nas_diagnostics(&mut self, when: &str) {
        let Some(c) = self.clients.as_mut() else {
            return;
        };
        match c.nas.system_selection_preference(TIMEOUT) {
            Ok(p) if self.selection != Some(p) => {
                log_selection(when, &p);
                self.selection = Some(p);
            }
            Ok(_) => {}
            Err(e) => warn!("NAS Get System Selection Preference: {e}"),
        }
        match c.nas.lte_system_info(TIMEOUT) {
            Ok(i) if self.lte_info != Some(i) => {
                let st = |v: Option<(u8, u8)>| {
                    v.map_or("?".into(), |(s, t)| {
                        format!(
                            "{} (true {})",
                            nas::service_status::name(s),
                            nas::service_status::name(t)
                        )
                    })
                };
                let b = |v: Option<bool>| v.map_or("?", |v| if v { "yes" } else { "no" });
                info!(
                    "LTE system info {when}: service {}, reject {}, LTE voice {}, IMS voice {}",
                    st(i.service_status),
                    i.reject.map_or("none".into(), |(d, c)| format!(
                        "domain {} cause {c} ({})",
                        nas::service_domain::name(d),
                        nas::reject_cause::name(c)
                    )),
                    b(i.lte_voice),
                    b(i.ims_voice),
                );
                self.lte_info = Some(i);
            }
            Ok(_) => {}
            Err(e) => warn!("NAS Get System Info: {e}"),
        }
    }

    fn query_nas(&mut self) -> Vec<Event> {
        let Some(c) = self.clients.as_mut() else {
            return Vec::new();
        };
        let mut v = Vec::new();
        match c.nas.serving_system(TIMEOUT) {
            Ok(s) => v.push(Event::ServingSystem(s)),
            Err(e) => warn!("NAS Get Serving System: {e}"),
        }
        match c.nas.signal_info(TIMEOUT) {
            Ok(s) => v.push(Event::SignalInfo(s)),
            Err(e) => warn!("NAS Get Signal Info: {e}"),
        }
        v
    }

    fn query_operator_name(&mut self) -> Option<Event> {
        let c = self.clients.as_mut()?;
        match c.nas.operator_name(TIMEOUT) {
            Ok(n) => Some(Event::OperatorName(n)),
            Err(e) => {
                warn!("NAS Get Operator Name: {e}");
                None
            }
        }
    }

    fn read_iccid(&mut self) -> Option<Sensitive<String>> {
        let slot = self.state.config().slot;
        let session = sim::card_session(slot)?;
        let c = self.clients.as_mut()?;
        let mut read = || {
            c.uim
                .read_transparent(&session, &files::ef_iccid(), 0, 10, TIMEOUT)
                .and_then(|r| r.into_data())
        };
        // A failure leaves the SIM unknown, and mobile data off, until the
        // next retry: try twice if the modem answers.
        let r = match read() {
            Err(qmi::Error::Qmi(_)) => read(),
            r => r,
        };
        match r {
            Ok(d) => {
                let iccid = sim::iccid_from_ef(d.expose());
                if iccid.is_none() {
                    warn!("EF ICCID holds no ICCID ({} bytes)", d.expose().len());
                }
                iccid
            }
            Err(e) => {
                warn!("EF ICCID read: {e}");
                None
            }
        }
    }

    /// Reads the ICCID of the card that is in again, and applies what it
    /// says: the same card, another one, or not known.
    fn check_iccid(&mut self) {
        self.state.want_iccid();
        if let Some(t) = self.state.take_iccid_request() {
            self.data.sim_unchecked.store(true, Ordering::SeqCst);
            let iccid = self.read_iccid();
            self.apply(Event::Iccid(t, iccid));
        }
        // A card status that came meanwhile.
        self.drain();
    }

    /// An ICCID read is done: plans another if the card that is in is
    /// still unknown, at growing intervals and a limited number of times
    /// (ril-core's `modem::retry_delay`), counted from the last card status
    /// or successful read.
    fn after_iccid_read(&mut self) {
        self.iccid_retry = None;
        if !self.card_seen() || self.sim_id().is_some() {
            self.iccid_failures = 0;
            return;
        }
        let attempt = self.iccid_failures;
        self.iccid_failures = attempt.saturating_add(1);
        match modem::retry_delay(attempt) {
            Some(d) => {
                self.iccid_retry = Some(Retry {
                    attempt,
                    at: Instant::now() + d,
                })
            }
            // Later ones are setupDataCall's.
            None if attempt == modem::POWER_RETRIES => warn!(
                "the SIM can't be identified after {attempt} retries: next at its card status or a setupDataCall"
            ),
            None => {}
        }
    }

    /// Plans the next try for card events: soon, and after
    /// [`modem::retry_delay`]'s retries every [`CARD_EVENTS_SLOW_RETRY`].
    fn schedule_card_events_retry(&mut self, attempt: u32, from: Instant) {
        if attempt == modem::POWER_RETRIES {
            warn!(
                "no card events after {attempt} retries: no mobile data; asking every {} minutes, and at a card status",
                CARD_EVENTS_SLOW_RETRY.as_secs() / 60
            );
        }
        self.card_events_retry = Some(Retry {
            attempt,
            at: from + modem::retry_delay(attempt).unwrap_or(CARD_EVENTS_SLOW_RETRY),
        });
    }

    /// A card status indication came. If the card events were only asked for
    /// slowly, the quick retries start over: the modem may confirm them now.
    /// Not at once, so that a modem which answers each request with an
    /// indication isn't asked in a loop.
    fn card_indicated(&mut self) {
        if self
            .card_events_retry
            .is_some_and(|r| r.attempt >= modem::POWER_RETRIES)
        {
            self.schedule_card_events_retry(0, Instant::now());
        }
    }

    /// Whether what the gate lacks of the card may come within seconds.
    fn card_retry_soon(&self) -> bool {
        self.iccid_retry.is_some()
            || self
                .card_events_retry
                .is_some_and(|r| r.attempt < modem::POWER_RETRIES)
    }

    /// When [`Radio::retry_card`] is due next, if at all.
    pub fn card_retry_due(&self) -> Option<Instant> {
        let due = [self.card_events_retry, self.iccid_retry];
        due.into_iter().flatten().map(|r| r.at).min()
    }

    /// Asks again for what mobile data needs to know of the card, if due
    /// at `now`: the card events (and the status, as some may have been
    /// missed), and the ICCID of a card that couldn't be identified.
    pub fn retry_card(&mut self, now: Instant) {
        if let Some(r) = self.card_events_retry.filter(|r| r.at <= now) {
            self.card_events_retry = None;
            let Some(c) = self.clients.as_mut() else {
                return;
            };
            info!("UIM Register Events: retry {}", r.attempt + 1);
            let status = register_card_events(&mut c.uim)
                .then(|| c.uim.card_status(TIMEOUT))
                .and_then(|s| s.map_err(|e| warn!("UIM Get Card Status: {e}")).ok());
            match status {
                Some(s) => {
                    self.apply(Event::CardStatus(s));
                    self.card_events = true;
                    self.data.gate_logged = None;
                }
                // From now, not `now`: the requests may have taken longer
                // than the wait.
                None => {
                    self.schedule_card_events_retry(r.attempt.saturating_add(1), Instant::now())
                }
            }
            self.drain();
        }
        if let Some(r) = self.iccid_retry.filter(|r| r.at <= now) {
            self.iccid_retry = None;
            if self.clients.is_some() {
                info!("EF ICCID read: retry {}", r.attempt + 1);
                self.check_iccid();
            }
        }
    }

    fn clients(&mut self) -> Result<&mut Clients<T>, i32> {
        self.clients.as_mut().ok_or(error::RADIO_NOT_AVAILABLE)
    }

    // ----- IRadioModem -----

    /// `getBasebandVersion`: the modem firmware revision.
    pub fn baseband_version(&mut self) -> Result<String, i32> {
        if let Some(b) = &self.baseband {
            return Ok(b.clone());
        }
        let r = self.clients()?.dms.revision(TIMEOUT);
        self.drain();
        let r = r.map_err(|e| radio_error_of(&e))?;
        self.baseband = Some(r.clone());
        Ok(r)
    }

    /// `getImei`.
    pub fn imei(&mut self) -> Result<Imei, i32> {
        let r = self.clients()?.dms.ids(TIMEOUT);
        self.drain();
        let ids = r.map_err(|e| radio_error_of(&e))?;
        let imei = ids.imei.ok_or(error::MODEM_ERR)?;
        Ok(Imei {
            imei,
            svn: ids.imei_sv.unwrap_or_default(),
        })
    }

    /// `setRadioPower`: DMS Set Operating Mode, after reading the current
    /// mode: nothing is sent when the modem is already there (radio off
    /// is satisfied by offline and factory test too, which can't go to
    /// low power). A failure is judged by ril-core's
    /// `modem::after_set_failure`: `DEVICE_NOT_READY` answers the error now
    /// and tries again later ([`Radio::retry_power`]).
    pub fn set_radio_power(&mut self, on: bool) -> i32 {
        self.power_retry = None;
        if self.clients.is_none() {
            return error::RADIO_NOT_AVAILABLE;
        }
        if let Some(m) = self.read_mode() {
            if modem::power_satisfied(on, m) {
                self.drain();
                return error::NONE;
            }
        }
        let (e, outcome) = self.set_mode(modem::operating_mode_for_power(on));
        if outcome == modem::PowerOutcome::RetryLater {
            self.schedule_power_retry(0, Instant::now());
        }
        e
    }

    /// When the pending power retry is due, if any; the service loop
    /// waits at most until then.
    pub fn power_retry_due(&self) -> Option<Instant> {
        self.power_retry.map(|r| r.at)
    }

    /// Sends the pending Set Operating Mode online again if it is due at
    /// `now`. The result reaches Android as `radioStateChanged`.
    pub fn retry_power(&mut self, now: Instant) {
        let Some(r) = self.power_retry else { return };
        if r.at > now {
            return;
        }
        self.power_retry = None;
        if self.clients.is_none() {
            return;
        }
        info!("DMS Set Operating Mode online: retry {}", r.attempt + 1);
        let (_, outcome) = self.set_mode(dms::operating_mode::ONLINE);
        if outcome == modem::PowerOutcome::RetryLater {
            self.schedule_power_retry(r.attempt + 1, now);
        }
    }

    /// When Get Operating Mode is due again, if the mode is transient.
    pub fn mode_poll_due(&self) -> Option<Instant> {
        self.clients.as_ref().and(self.mode_poll)
    }

    /// Asks for the operating mode if the poll is due at `now`. The
    /// answer goes through the same path as an indication, so a change of
    /// the derived radio state reaches Android as `radioStateChanged`. A
    /// transient answer or a failed request is asked again in a second;
    /// a stable mode ends the polling.
    pub fn poll_mode(&mut self, now: Instant) {
        let Some(at) = self.mode_poll else { return };
        if at > now || self.clients.is_none() {
            return;
        }
        self.mode_poll = None;
        match self.read_mode() {
            Some(m) if !modem::is_transient(m) => {}
            _ => self.mode_poll = Some(now + MODE_POLL),
        }
    }

    fn schedule_power_retry(&mut self, attempt: u32, from: Instant) {
        match modem::retry_delay(attempt) {
            Some(d) => {
                self.power_retry = Some(Retry {
                    attempt,
                    at: from + d,
                })
            }
            None => warn!(
                "DMS Set Operating Mode online: modem still not ready after {attempt} retries"
            ),
        }
    }

    /// Get Operating Mode; applies and returns the mode (`None`, logged,
    /// if the request failed).
    fn read_mode(&mut self) -> Option<u8> {
        let r = self.clients.as_mut()?.dms.operating_mode(TIMEOUT);
        match r {
            Ok(m) => {
                self.apply(Event::OperatingMode(m.mode));
                Some(m.mode)
            }
            Err(e) => {
                warn!("DMS Get Operating Mode: {e}");
                None
            }
        }
    }

    /// One Set Operating Mode to `target` (through low power first if
    /// the modem asks for it), the mode read back and applied.
    fn set_mode(&mut self, target: u8) -> (i32, modem::PowerOutcome) {
        use modem::PowerOutcome;
        let mut via_low_power = false;
        loop {
            let Some(c) = self.clients.as_mut() else {
                return (error::RADIO_NOT_AVAILABLE, PowerOutcome::Failed);
            };
            let r = c.dms.set_operating_mode(target, TIMEOUT);
            let now = c.dms.operating_mode(TIMEOUT);
            let now = match now {
                Ok(m) => {
                    if r.is_err() {
                        log_mode("after a failed Set Operating Mode", &m);
                    }
                    self.apply(Event::OperatingMode(m.mode));
                    Some(m.mode)
                }
                Err(_) => None,
            };
            self.drain();
            let e = match r {
                Ok(()) => return (error::NONE, PowerOutcome::Done),
                Err(e) => e,
            };
            let outcome = match &e {
                qmi::Error::Qmi(res) => modem::after_set_failure(target, res.error, now),
                _ => PowerOutcome::Failed,
            };
            match outcome {
                PowerOutcome::Done => return (error::NONE, outcome),
                PowerOutcome::ViaLowPower if !via_low_power => {
                    via_low_power = true;
                    info!("DMS Set Operating Mode {target}: {e}; through low power");
                    let r = self.clients.as_mut().map(|c| {
                        c.dms
                            .set_operating_mode(dms::operating_mode::LOW_POWER, TIMEOUT)
                    });
                    if let Some(Err(e)) = r {
                        warn!("DMS Set Operating Mode 1: {e}");
                    }
                }
                PowerOutcome::ViaLowPower | PowerOutcome::Failed => {
                    warn!("DMS Set Operating Mode {target}: {e}");
                    return (radio_error_of(&e), PowerOutcome::Failed);
                }
                PowerOutcome::RetryLater => {
                    warn!("DMS Set Operating Mode {target}: {e} (modem not ready, will retry)");
                    return (radio_error_of(&e), outcome);
                }
            }
        }
    }

    // ----- IRadioSim -----

    /// `getIccCardStatus`.
    pub fn card_status(&self) -> Result<CardStatus, i32> {
        self.state
            .card_status()
            .cloned()
            .ok_or(error::RADIO_NOT_AVAILABLE)
    }

    fn qmi_card(&self) -> Result<&uim::CardStatus, i32> {
        self.card.as_ref().ok_or(error::RADIO_NOT_AVAILABLE)
    }

    /// Sends a UIM request and returns the raw response (also a QMI
    /// failure: the caller maps it, with the card's status words).
    fn uim_request(&mut self, id: u16, payload: &[u8]) -> Result<Message, i32> {
        let r = self.clients()?.uim.client().request(id, payload, TIMEOUT);
        self.drain();
        r.map_err(|e| radio_error_of(&e))
    }

    /// Sends a planned file request and returns the raw response.
    fn file_request(&mut self, req: &iccio::FileRequest) -> Result<Message, i32> {
        let (id, payload) = req.payload().map_err(|_| error::INVALID_ARGUMENTS)?;
        self.uim_request(id, &payload)
    }

    /// `iccIoForApp` (reads only; see ril-core's `iccio`).
    pub fn icc_io(&mut self, io: &IccIo) -> (i32, IccIoResult) {
        let slot = self.state.config().slot;
        let plan = self.qmi_card().and_then(|card| iccio::plan(io, card, slot));
        let req = match plan {
            Ok(r) => r,
            Err(e) => return (e, IccIoResult::default()),
        };
        match self.file_request(&req) {
            Ok(m) => iccio::result(req.op, &m),
            Err(e) => (e, IccIoResult::default()),
        }
    }

    /// `getImsiForApp`.
    pub fn imsi(&mut self, aid: &str) -> Result<Sensitive<String>, i32> {
        let slot = self.state.config().slot;
        let req = iccio::imsi_request(self.qmi_card()?, slot, aid)?;
        let m = self.file_request(&req)?;
        iccio::imsi_result(&m)
    }

    /// The PIN requests: `supplyIccPin[2]ForApp`, `supplyIccPuk[2]ForApp`,
    /// `changeIccPin[2]ForApp`.
    pub fn pin(&mut self, aid: &str, which: Which, action: Action<'_>) -> PinResult {
        let fail = |error| PinResult {
            error,
            remaining_retries: -1,
        };
        let slot = self.state.config().slot;
        let req = match self
            .qmi_card()
            .and_then(|card| pin::plan(card, slot, aid, which, action))
        {
            Ok(r) => r,
            Err(e) => return fail(e),
        };
        let mut payload = match req.payload() {
            Ok(p) => p.into_inner(),
            Err(_) => return fail(error::INVALID_ARGUMENTS),
        };
        let r = match self.clients() {
            Ok(c) => c.uim.client().request(req.msg_id(), &payload, TIMEOUT),
            Err(e) => {
                qmi::wipe(&mut payload);
                return fail(e);
            }
        };
        qmi::wipe(&mut payload);
        self.drain();
        match r {
            Ok(m) => pin::result(&req, &m),
            Err(e) => fail(radio_error_of(&e)),
        }
    }

    /// `setFacilityLockForApp`: only "SC" (turn the SIM PIN check on or
    /// off, UIM Set PIN Protection); call barring and FDN aren't
    /// supported. `remaining_retries` is the PIN attempts left.
    pub fn set_facility_lock(
        &mut self,
        facility: &str,
        enable: bool,
        password: &str,
        aid: &str,
    ) -> PinResult {
        if !facility.eq_ignore_ascii_case("SC") {
            return PinResult {
                error: error::REQUEST_NOT_SUPPORTED,
                remaining_retries: -1,
            };
        }
        self.pin(
            aid,
            Which::Pin1,
            Action::Protect {
                enable,
                pin: password,
            },
        )
    }

    /// No card, no channel: `INVALID_SIM_STATE` (`RADIO_NOT_AVAILABLE`
    /// before UIM answered).
    fn card_present(&self) -> Result<(), i32> {
        let slot = self.state.config().slot as usize;
        let c = self.qmi_card()?;
        match c.cards.get(slot) {
            Some(c) if c.state == uim::card_state::PRESENT => Ok(()),
            _ => Err(error::INVALID_SIM_STATE),
        }
    }

    /// `iccOpenLogicalChannel`: `(channel, selectResponse)`.
    pub fn open_channel(&mut self, aid: &str, p2: i32) -> Result<(i32, Vec<u8>), i32> {
        self.card_present()?;
        let req = channel::open_request(self.state.config().slot, aid, p2)?;
        let m = self.uim_request(uim::msg::OPEN_LOGICAL_CHANNEL, &req)?;
        let r = channel::open_result(&m);
        match &r {
            Ok((ch, _)) => info!("logical channel {ch} open"),
            Err(e) => info!("open logical channel: error {e}"),
        }
        r
    }

    /// `iccCloseLogicalChannel[WithSessionInfo]`.
    pub fn close_channel(&mut self, ch: i32) -> i32 {
        let req = match channel::close_request(self.state.config().slot, ch) {
            Ok(r) => r,
            Err(e) => return e,
        };
        match self.uim_request(uim::msg::LOGICAL_CHANNEL, &req) {
            Ok(m) => channel::close_result(&m),
            Err(e) => e,
        }
    }

    /// `iccTransmitApduLogicalChannel` (`logical`) and
    /// `iccTransmitApduBasicChannel`. A `61 xx` answer (more data
    /// waiting) is followed by GET RESPONSE until the card is done, as a
    /// terminal does (ISO/IEC 7816-4 section 5.3.4), so Android gets the
    /// whole response.
    pub fn transmit_apdu(&mut self, apdu: &SimApdu, logical: bool) -> (i32, IccIoResult) {
        const MAX_GET_RESPONSE: usize = 16;
        if let Err(e) = self.card_present() {
            return (e, IccIoResult::default());
        }
        let slot = self.state.config().slot;
        let ch = if logical {
            apdu.session_id.clamp(0, 19) as u8
        } else {
            0
        };
        let mut data: Vec<u8> = Vec::new();
        let mut cmd = apdu.clone();
        for _ in 0..=MAX_GET_RESPONSE {
            let res = channel::apdu_request(slot, &cmd, logical)
                .and_then(|p| self.uim_request(uim::msg::SEND_APDU, p.expose()))
                .and_then(|m| channel::apdu_response(&m));
            let (part, sw1, sw2) = match res {
                Ok(r) => r,
                Err(e) => {
                    qmi::wipe(&mut data);
                    return (e, IccIoResult::default());
                }
            };
            data.extend_from_slice(part.expose());
            if sw1 != 0x61 {
                let r = channel::icc_io_result(&data, sw1, sw2);
                qmi::wipe(&mut data);
                return (error::NONE, r);
            }
            cmd = channel::get_response(ch, sw2);
        }
        qmi::wipe(&mut data);
        (error::SIM_ERR, IccIoResult::default())
    }

    /// `getFacilityLockForApp`: only "SC" (the SIM PIN lock), answered
    /// from the card status: 1 when the application's PIN1 (or the
    /// universal PIN replacing it) is enabled, 0 when disabled. Other
    /// facilities (call barring, FDN) aren't supported yet.
    pub fn facility_lock(&self, facility: &str, aid: &str) -> Result<i32, i32> {
        if !facility.eq_ignore_ascii_case("SC") {
            return Err(error::REQUEST_NOT_SUPPORTED);
        }
        let cs = self.card_status()?;
        if cs.card_state != card::STATE_PRESENT {
            return Err(error::INVALID_SIM_STATE);
        }
        let app = if aid.is_empty() {
            usize::try_from(cs.gsm_umts_subscription_app_index)
                .ok()
                .and_then(|i| cs.applications.get(i))
        } else {
            cs.applications
                .iter()
                .find(|a| a.aid.eq_ignore_ascii_case(aid))
        }
        .ok_or(error::INVALID_ARGUMENTS)?;
        let pin = if app.pin1_replaced {
            cs.universal_pin_state
        } else {
            app.pin1
        };
        match pin {
            PinState::Unknown => Err(error::INVALID_SIM_STATE),
            PinState::Disabled => Ok(0),
            _ => Ok(1),
        }
    }

    // ----- IRadioConfig -----

    fn slot_status_or_absent(&self) -> SlotStatus {
        self.slot_status().unwrap_or(SlotStatus {
            card_state: card::STATE_ABSENT,
            iccid: Sensitive::new(String::new()),
        })
    }

    /// `getSimSlotsStatus` for this slot; `RADIO_NOT_AVAILABLE` until UIM
    /// has answered.
    pub fn slot_status(&self) -> Result<SlotStatus, i32> {
        let cs = self.state.card_status().ok_or(error::RADIO_NOT_AVAILABLE)?;
        Ok(SlotStatus {
            card_state: cs.card_state,
            iccid: Sensitive::new(
                cs.iccid
                    .as_ref()
                    .map(|i| i.expose().clone())
                    .unwrap_or_default(),
            ),
        })
    }

    // ----- IRadioNetwork -----

    /// `getVoiceRadioTechnology`: the voice registration's RAT, else the
    /// data registration's.
    pub fn voice_radio_technology(&self) -> RadioTechnology {
        let v = self.state.voice_registration();
        if v.reg_state.is_registered() {
            return v.rat;
        }
        let d = self.state.data_registration();
        if d.reg_state.is_registered() {
            return d.rat;
        }
        RadioTechnology::Unknown
    }

    /// `setSignalStrengthReportingCriteria`: NAS Config Signal Info with
    /// [`thresholds_from`]. Kept and sent again after a modem restart.
    pub fn set_signal_criteria(&mut self, infos: &[ThresholdInfo]) -> i32 {
        self.thresholds = thresholds_from(infos);
        let th = self.thresholds.clone();
        let c = match self.clients() {
            Ok(c) => c,
            Err(e) => return e,
        };
        let r = c.nas.config_signal_info(&th, TIMEOUT);
        self.drain();
        match r {
            Ok(()) => error::NONE,
            Err(e) => {
                warn!("NAS Config Signal Info: {e}");
                radio_error_of(&e)
            }
        }
    }

    /// `getUsageSetting`: the usage preference from NAS Get System
    /// Selection Preference, as AIDL `UsageSetting` (the same values).
    /// A modem that reports none or unknown answers `INTERNAL_ERR`, which
    /// Android takes as a passing failure (not `REQUEST_NOT_SUPPORTED`).
    pub fn usage_setting(&mut self) -> Result<i32, i32> {
        let c = self.clients()?;
        let r = c.nas.system_selection_preference(TIMEOUT);
        self.drain();
        match r {
            Ok(p) => match p.usage {
                Some(u @ (nas::usage::VOICE_CENTRIC | nas::usage::DATA_CENTRIC)) => Ok(u as i32),
                u => {
                    warn!("NAS Get System Selection Preference: usage {u:?}");
                    Err(error::INTERNAL_ERR)
                }
            },
            Err(e) => {
                warn!("NAS Get System Selection Preference: {e}");
                Err(radio_error_of(&e))
            }
        }
    }

    /// `setUsageSetting`: NAS Set System Selection Preference with the
    /// usage preference only, until the modem restarts (`nas::usage_request`:
    /// no NV write). AIDL `UsageSetting` values are QMI's.
    pub fn set_usage_setting(&mut self, usage: i32) -> i32 {
        let u = match usage {
            1 => nas::usage::VOICE_CENTRIC,
            2 => nas::usage::DATA_CENTRIC,
            _ => return error::INVALID_ARGUMENTS,
        };
        let c = match self.clients() {
            Ok(c) => c,
            Err(e) => return e,
        };
        let r = c.nas.set_usage(u, TIMEOUT);
        self.drain();
        match r {
            Ok(()) => {
                info!(
                    "usage setting {} until power cycle (Android)",
                    nas::usage::name(u)
                );
                error::NONE
            }
            Err(e) => {
                warn!("NAS Set System Selection Preference (usage {u}): {e}");
                radio_error_of(&e)
            }
        }
    }

    // ----- IRadioVoice -----

    fn voice(&mut self) -> Result<&mut voice::Voice<T>, i32> {
        self.clients()?
            .voice
            .as_mut()
            .ok_or(error::RADIO_NOT_AVAILABLE)
    }

    /// An All Call Status indication: `callStateChanged` if the list
    /// Android reads changed. Logs states and ids only, never numbers.
    fn on_voice(&mut self, m: &Message) {
        if !voice::is_call_status(m) {
            return;
        }
        match voice::AllCallInfo::parse_indication(m) {
            Ok(i) => {
                info!("call status: {}", describe_calls(&i));
                self.update_calls(&i);
            }
            Err(e) => warn!("Voice All Call Status: {e}"),
        }
    }

    /// Records the modem's list; `callStateChanged` if it changed. The
    /// callback is a oneway indication sent with the radio's lock held, as
    /// all of [`Callbacks`]: it doesn't wait for Android, whose answer
    /// (`getCurrentCalls`) is a new request that takes the lock after us.
    fn update_calls(&mut self, i: &voice::AllCallInfo) {
        if let Some(e) = &i.party_error {
            warn!("Voice call list: remote parties left out: {e}");
        }
        if self.calls.update(i) {
            self.cb.call_state_changed();
        }
    }

    /// `dial`: Dial Call. Success means the modem started the call; its
    /// progress follows as `callStateChanged`. Emergency calls aren't
    /// supported yet.
    pub fn dial(&mut self, address: &str, clir: i32) -> i32 {
        let number = match calls::dial_string(address, clir) {
            Ok(n) => n,
            Err(e) => return e,
        };
        let r = self.voice().map(|v| v.dial(&number, TIMEOUT));
        self.drain();
        match r {
            Ok(Ok(id)) => {
                info!("dialing, call {id}");
                error::NONE
            }
            Ok(Err(e)) => {
                warn!("Voice Dial Call: {e}");
                radio_error_of(&e)
            }
            Err(e) => e,
        }
    }

    /// `emergencyDial` (doha_android#295): plan from
    /// [`calls::emergency_plan`], executed by [`run_emergency_plan`].
    /// `categories` and `urns` are ignored (AIDL allows that; URNs are IMS
    /// only): a call without a category is a general emergency call. The
    /// number is never logged. With the guard on (test builds) every
    /// emergency call ends in `OPERATION_NOT_ALLOWED` and nothing is sent.
    pub fn emergency_dial(
        &mut self,
        address: &str,
        routing: i32,
        known_intent: bool,
        is_testing: bool,
        categories: i32,
    ) -> i32 {
        let registered = matches!(
            self.state.voice_registration().reg_state,
            ril_core::aidl::RegState::RegHome | ril_core::aidl::RegState::RegRoaming
        );
        let (number, plan) =
            match calls::emergency_plan(address, routing, known_intent, is_testing, registered) {
                Ok(p) => p,
                Err(e) => {
                    warn!("emergency dial: number not dialable");
                    return e;
                }
            };
        let mut d = RadioDialer {
            radio: self,
            number: &number,
        };
        let (e, what) = run_emergency_plan(plan, &mut d);
        let msg = format!(
            "emergency dial: plan {}, routing {routing}, intent {known_intent}, \
             testing {is_testing}, categories {categories:#x}, registered {registered}: \
             {what}, error {e}",
            plan.name()
        );
        if e == error::NONE {
            info!("{msg}");
        } else {
            warn!("{msg}");
        }
        e
    }

    /// `acceptCall`: answers the ringing call (or else the waiting one).
    pub fn accept_call(&mut self) -> i32 {
        let _ = self.refresh_calls(); // else the last list
        let Some(id) = self.calls.to_answer() else {
            return error::INVALID_STATE;
        };
        self.voice_request("Answer Call", |v| v.answer(id, TIMEOUT))
    }

    /// `rejectCall`: ends the ringing call.
    pub fn reject_call(&mut self) -> i32 {
        let _ = self.refresh_calls(); // else the last list
        let Some(id) = self.calls.to_reject() else {
            return error::INVALID_STATE;
        };
        self.end_call(id)
    }

    /// `hangup`: ends the call with the modem's id (`gsmIndex`).
    pub fn hangup(&mut self, index: i32) -> i32 {
        match calls::call_id(index) {
            Ok(id) => self.end_call(id),
            Err(e) => e,
        }
    }

    /// `hangupWaitingOrBackground`: ends the ringing or waiting call, else
    /// the held ones. This, not `rejectCall`, is how Telecom's reject of a
    /// ringing call arrives (`TelephonyConnection.reject`,
    /// `GsmCdmaCallTracker.hangup(GsmCdmaCall)`).
    pub fn hangup_waiting_or_background(&mut self) -> i32 {
        let _ = self.refresh_calls(); // else the last list
        self.end_calls(self.calls.waiting_or_background())
    }

    /// `hangupForegroundResumeBackground`: ends the active call (what
    /// Android sends when the radio is turned off during a call). A held
    /// call isn't resumed: hold isn't supported.
    pub fn hangup_foreground(&mut self) -> i32 {
        let _ = self.refresh_calls(); // else the last list
        self.end_calls(self.calls.foreground())
    }

    /// Ends each call; the first error, `INVALID_STATE` without any.
    fn end_calls(&mut self, ids: Vec<u8>) -> i32 {
        if ids.is_empty() {
            return error::INVALID_STATE;
        }
        let mut first = error::NONE;
        for id in ids {
            let e = self.end_call(id);
            if first == error::NONE {
                first = e;
            }
        }
        first
    }

    /// End Call; the call leaves the list once the modem accepted it.
    fn end_call(&mut self, id: u8) -> i32 {
        let e = self.voice_request("End Call", |v| v.end(id, TIMEOUT));
        if e == error::NONE && self.calls.remove(id) {
            self.cb.call_state_changed();
        }
        e
    }

    /// One Voice request, then the indications that arrived during it
    /// (the service loop only sees a socket with something left to read).
    fn voice_request(
        &mut self,
        what: &str,
        f: impl FnOnce(&mut voice::Voice<T>) -> Result<(), qmi::Error>,
    ) -> i32 {
        let r = self.voice().map(f);
        self.drain();
        match r {
            Ok(Ok(())) => error::NONE,
            Ok(Err(e)) => {
                warn!("Voice {what}: {e}");
                radio_error_of(&e)
            }
            Err(e) => e,
        }
    }

    /// Reads the call list from the modem into the table
    /// (`callStateChanged` if it changed). A refusal that means "no call"
    /// is an empty list; any other failure leaves the last list.
    fn refresh_calls(&mut self) -> Result<(), qmi::Error> {
        let Ok(v) = self.voice() else {
            return Err(qmi::Error::ServiceGone);
        };
        let r = v.all_call_info(TIMEOUT);
        // Before the answer is applied: what is queued is older than it.
        self.drain();
        let i = match r {
            Ok(i) => i,
            Err(e) if means_no_calls(&e) => voice::AllCallInfo::default(),
            Err(e) => {
                warn!("Voice Get All Call Info: {e}");
                return Err(e);
            }
        };
        self.update_calls(&i);
        Ok(())
    }

    /// `getCurrentCalls`: the modem's list. If the modem answers but
    /// refuses, the list its All Call Status indications keep (less the
    /// calls ended since) stands in. Without those, or without an answer,
    /// the last list may hold a call that is over, so the error is
    /// returned and Android asks again.
    pub fn current_calls(&mut self) -> (i32, Vec<calls::Call>) {
        if let Err(e) = self.refresh_calls() {
            let tracked = matches!(e, qmi::Error::Qmi(_))
                && (self.call_indications || self.calls.calls().is_empty());
            if !tracked {
                return (radio_error_of(&e), Vec::new());
            }
        }
        (error::NONE, self.calls.calls().to_vec())
    }

    /// The call DTMF goes to: the active one.
    fn dtmf_call(&self) -> Result<u8, i32> {
        self.calls.active().ok_or(error::INVALID_STATE)
    }

    /// `sendDtmf` (one character) and `startDtmf`: Start Continuous DTMF.
    pub fn start_dtmf(&mut self, s: &str) -> i32 {
        let mut chars = s.chars();
        let (Some(d), None) = (chars.next(), chars.next()) else {
            return error::INVALID_ARGUMENTS;
        };
        if !calls::is_dtmf_digit(d) {
            return error::INVALID_ARGUMENTS;
        }
        let _ = self.refresh_calls(); // else the last list
        match self.dtmf_call() {
            Ok(id) => self.voice_request("Start Continuous DTMF", |v| v.start_dtmf(id, d, TIMEOUT)),
            Err(e) => e,
        }
    }

    /// `stopDtmf`.
    pub fn stop_dtmf(&mut self) -> i32 {
        match self.dtmf_call() {
            Ok(id) => self.voice_request("Stop Continuous DTMF", |v| v.stop_dtmf(id, TIMEOUT)),
            Err(e) => e,
        }
    }

    /// `sendBurstDtmf`: Burst DTMF. The on/off durations aren't passed:
    /// the modem uses its own.
    pub fn burst_dtmf(&mut self, digits: &str) -> i32 {
        if digits.is_empty() || !digits.chars().all(calls::is_dtmf_digit) {
            return error::INVALID_ARGUMENTS;
        }
        let _ = self.refresh_calls(); // else the last list
        match self.dtmf_call() {
            Ok(id) => self.voice_request("Burst DTMF", |v| v.burst_dtmf(id, digits, TIMEOUT)),
            Err(e) => e,
        }
    }

    // ----- IRadioMessaging -----

    /// A WMS indication: an MT message passed through (forwarded, ack
    /// held for Android) or stored (NV: read, forwarded, deleted; SIM:
    /// `newSmsOnSim`). Logs kinds, lengths and indices only.
    fn on_wms(&mut self, m: &Message) {
        if m.msg_type() != qmi::MessageType::Indication || m.msg_id() != wms::msg::EVENT_REPORT {
            return;
        }
        let ev = match wms::EventReport::parse(m) {
            Ok(e) => e,
            Err(e) => {
                warn!("WMS Event Report: {e}");
                return;
            }
        };
        if let Some(t) = ev.transferred {
            self.on_transferred(&t, ev.smsc_address.as_ref(), ev.sms_on_ims);
        }
        if let Some(st) = ev.stored {
            self.on_stored(st);
        }
    }

    /// Hands a 3GPP MT PDU to Android; false if Android didn't take it.
    fn forward_mt(&self, pdu: &[u8]) -> bool {
        match sms::mt_kind(pdu) {
            Some(MtKind::Deliver) => {
                info!("MT SMS: {} bytes", pdu.len());
                self.cb.new_sms(pdu)
            }
            Some(MtKind::StatusReport) => {
                info!("MT SMS status report: {} bytes", pdu.len());
                self.cb.new_sms_status_report(pdu)
            }
            None => {
                warn!(
                    "MT SMS of {} bytes: not a DELIVER or STATUS-REPORT",
                    pdu.len()
                );
                false
            }
        }
    }

    fn on_transferred(
        &mut self,
        t: &wms::TransferredMessage,
        smsc: Option<&Sensitive<String>>,
        sms_on_ims: Option<bool>,
    ) {
        let wants_ack = t.ack_indicator == wms::ack_indicator::SEND;
        let delivered = if t.format == wms::format::GSM_WCDMA_POINT_TO_POINT {
            // The TPDU alone; the SMSC address is in a TLV of its own.
            let smsc = smsc.map(|s| s.expose().as_str());
            self.forward_mt(sms::mt_pdu(smsc, t.pdu.expose()).expose())
        } else {
            // Broadcast, MWI or CDMA: nothing Android takes here; acked
            // so that the network doesn't send it again.
            info!(
                "MT message format {} ({} bytes) not forwarded",
                t.format,
                t.pdu.expose().len()
            );
            if wants_ack {
                self.send_ack(t.transaction_id, sms_on_ims, None);
            }
            return;
        };
        if !wants_ack {
            return;
        }
        let ack = PendingAck {
            transaction_id: t.transaction_id,
            sms_on_ims,
        };
        if delivered {
            if let Some(old) = self.pending_ack.replace(ack) {
                warn!(
                    "MT SMS: transaction {} replaced before Android acked it",
                    old.transaction_id
                );
            }
        } else {
            // Not taken (no messaging callback yet, or not a PDU Android
            // reads): refuse it; the SMSC tries again later.
            self.send_ack(t.transaction_id, sms_on_ims, sms::ack_failure(false, 0xff));
        }
    }

    fn on_stored(&mut self, st: wms::StoredMessage) {
        match st.storage {
            wms::storage::UIM => {
                // EF SMS records count from 1; WMS indices from 0
                // (unverified on doha).
                info!("MT SMS stored on the SIM, index {}", st.index);
                self.cb.new_sms_on_sim(st.index as i32 + 1);
            }
            wms::storage::NV => {
                let Some(c) = self.clients.as_mut() else {
                    return;
                };
                let mode = Some(wms::mode::GSM_WCDMA);
                match c.wms.raw_read(st.storage, st.index, mode, TIMEOUT) {
                    Ok(r) if r.format == wms::format::GSM_WCDMA_POINT_TO_POINT => {
                        if !self.forward_mt(r.pdu.expose()) {
                            // Kept in NV for a later read (not retried
                            // yet: logged).
                            warn!("MT SMS NV index {} not taken by Android; kept", st.index);
                            return;
                        }
                    }
                    Ok(r) => info!("stored MT message format {} not forwarded", r.format),
                    Err(e) => {
                        warn!("WMS Raw Read NV index {}: {e}", st.index);
                        return;
                    }
                }
                if let Some(c) = self.clients.as_mut() {
                    if let Err(e) = c.wms.delete(st.storage, st.index, mode, TIMEOUT) {
                        warn!("WMS Delete NV index {}: {e}", st.index);
                    }
                }
            }
            s => info!("MT SMS stored in storage {s}, index {}: ignored", st.index),
        }
    }

    fn send_ack(
        &mut self,
        transaction_id: u32,
        sms_on_ims: Option<bool>,
        failure: Option<(u8, u8)>,
    ) -> i32 {
        let ack = wms::SendAck {
            transaction_id,
            protocol: wms::protocol::WCDMA,
            success: failure.is_none(),
            gsm_failure: failure,
            sms_on_ims,
        };
        let r = match self.clients() {
            Ok(c) => c.wms.send_ack(&ack, TIMEOUT),
            Err(e) => return e,
        };
        match r {
            Ok(()) => error::NONE,
            Err(e) => {
                warn!("WMS Send Ack (transaction {transaction_id}): {e}");
                radio_error_of(&e)
            }
        }
    }

    /// `sendSms` and `sendSmsExpectMore`, in one go: for callers that
    /// don't mind waiting with the radio at hand (the tests). The service
    /// uses the three steps itself, so that the wait is outside its lock.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn send_sms(&mut self, smsc_pdu_hex: &str, pdu_hex: &str) -> (i32, SendResult) {
        match self.begin_send_sms(smsc_pdu_hex, pdu_hex) {
            Ok(p) => {
                let out = p.run();
                self.finish_send_sms(out)
            }
            Err(r) => r,
        }
    }

    /// Step 1 of `sendSms` (under the radio's lock, quick): checks the
    /// modem and SIM and encodes the WMS Raw Send of the SMSC field and
    /// the TPDU (ril-core's `sms::send_payload`). The refusal is the
    /// answer to give.
    pub fn begin_send_sms(
        &mut self,
        smsc_pdu_hex: &str,
        pdu_hex: &str,
    ) -> Result<SmsSend<T>, (i32, SendResult)> {
        if let Err(e) = self
            .clients()
            .map(|_| ())
            .and_then(|()| self.card_present())
        {
            info!("SMS send refused: error {e}");
            return Err((e, SEND_NONE));
        }
        let pdu = match sms::send_payload(smsc_pdu_hex, pdu_hex) {
            Ok(p) => p.into_inner(),
            Err(e) => {
                info!("SMS send refused: malformed PDU");
                return Err((e, SEND_NONE));
            }
        };
        let Some(tx) = self.sms_tx.clone() else {
            return Err((error::RADIO_NOT_AVAILABLE, SEND_NONE));
        };
        Ok(SmsSend { tx, pdu })
    }

    /// Step 3 of `sendSms` (under the lock again): applies what the
    /// modem's answer to [`SmsSend::run`] means.
    pub fn finish_send_sms(&mut self, out: SmsSendOutcome) -> (i32, SendResult) {
        let SmsSendOutcome { len, result } = out;
        self.drain();
        let r = match result {
            Ok(r) => r,
            Err(e) => {
                warn!("WMS Raw Send ({len} bytes): {e}");
                let code = match e {
                    // The message may have left: no retry, no duplicate.
                    qmi::Error::Timeout => sms::error::GENERIC_FAILURE,
                    e => radio_error_of(&e),
                };
                return (code, SEND_NONE);
            }
        };
        let (e, res) = sms::send_result(&r);
        if e == error::NONE {
            info!("SMS sent: {len} bytes, message ref {}", res.message_ref);
        } else {
            info!(
                "SMS send failed: QMI error {}, cause {}, failure type {:?} -> error {e}",
                r.result.error, res.error_code, r.delivery_failure_type
            );
        }
        (e, res)
    }

    /// `acknowledgeLastIncomingGsmSms`: WMS Send Ack for the message
    /// Android was given, if the modem waits for one; otherwise nothing
    /// to do (stored route, or the modem acked by itself).
    pub fn ack_gsm_sms(&mut self, success: bool, cause: i32) -> i32 {
        let Some(p) = self.pending_ack.take() else {
            return error::NONE;
        };
        let failure = sms::ack_failure(success, cause);
        if !success {
            info!("MT SMS refused by Android, cause {cause:#x}");
        }
        self.send_ack(p.transaction_id, p.sms_on_ims, failure)
    }

    /// `getSmscAddress`.
    pub fn smsc_address(&mut self) -> Result<Sensitive<String>, i32> {
        let r = self.clients()?.wms.smsc_address(TIMEOUT);
        self.drain();
        match r {
            Ok(a) => Ok(sms::smsc_to_android(&a)),
            Err(e) => {
                warn!("WMS Get SMSC Address: {e}");
                Err(radio_error_of(&e))
            }
        }
    }

    /// `setSmscAddress`.
    pub fn set_smsc_address(&mut self, smsc: &str) -> i32 {
        let (digits, ty) = match sms::smsc_from_android(smsc) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let r = match self.clients() {
            Ok(c) => c.wms.set_smsc_address(digits.expose(), Some(ty), TIMEOUT),
            Err(e) => return e,
        };
        self.drain();
        match r {
            Ok(()) => error::NONE,
            Err(e) => {
                warn!("WMS Set SMSC Address: {e}");
                radio_error_of(&e)
            }
        }
    }

    /// `setGsmBroadcastConfig`: WMS Set Broadcast Config. Cell broadcast
    /// is optional: a modem failure is logged and answered NONE, so that
    /// Android doesn't retry it forever.
    pub fn set_gsm_broadcast_config(&mut self, cfg: &[GsmBroadcastConfig]) -> i32 {
        let ch = sms::broadcast_channels(cfg);
        self.broadcast.1 = ch.clone();
        if let Ok(c) = self.clients() {
            if let Err(e) = c
                .wms
                .set_broadcast_config(wms::mode::GSM_WCDMA, &ch, TIMEOUT)
            {
                warn!(
                    "WMS Set Broadcast Config ({} ranges): {e}; ignored",
                    ch.len()
                );
            }
        }
        self.drain();
        error::NONE
    }

    /// `setGsmBroadcastActivation`, as [`Radio::set_gsm_broadcast_config`].
    pub fn set_gsm_broadcast_activation(&mut self, activate: bool) -> i32 {
        self.broadcast.0 = activate;
        if let Ok(c) = self.clients() {
            if let Err(e) = c
                .wms
                .set_broadcast_activation(wms::mode::GSM_WCDMA, activate, TIMEOUT)
            {
                warn!("WMS Set Broadcast Activation {activate}: {e}; ignored");
            }
        }
        self.drain();
        error::NONE
    }

    /// `getGsmBroadcastConfig`: the modem's, else the last one set.
    pub fn gsm_broadcast_config(&mut self) -> Vec<GsmBroadcastConfig> {
        let r = self
            .clients()
            .ok()
            .map(|c| c.wms.broadcast_config(wms::mode::GSM_WCDMA, TIMEOUT));
        self.drain();
        match r {
            Some(Ok(c)) => sms::broadcast_configs(&c.channels),
            Some(Err(e)) => {
                warn!("WMS Get Broadcast Config: {e}");
                sms::broadcast_configs(&self.broadcast.1)
            }
            None => sms::broadcast_configs(&self.broadcast.1),
        }
    }
}

// ----- IRadioData -----

/// Reads what arrived on the call's WDS sockets, without waiting, and
/// drops each leg the network disconnected or whose client went away.
/// The last such leg's `DataCallFailCause`; `None` if all are still up.
fn drop_lost_legs<T: Transport>(call: &mut Call<T>) -> Option<i32> {
    let cid = call.cid();
    let mut lost = None;
    call.legs.retain_mut(|leg| {
        let c = leg.wds.client();
        while matches!(c.process(Some(Duration::ZERO)), Ok(true)) {}
        let mut gone = c.is_gone().then_some(cause::ERROR_UNSPECIFIED);
        while let Ok(Some(m)) = c.next_indication(Some(Duration::ZERO)) {
            if m.msg_id() != qmi::wds::msg::PACKET_SERVICE_STATUS {
                continue;
            }
            match qmi::wds::PacketServiceStatus::parse(&m) {
                Ok(s) if s.status == qmi::wds::connection_status::DISCONNECTED => {
                    let why = rdata::fail_cause(&s.end);
                    info!(
                        "data call {cid} IPv{}: disconnected, {:?} -> cause {why:#x}",
                        leg.family, s.end
                    );
                    gone = Some(why);
                }
                Ok(s) => info!("data call {cid} IPv{}: status {}", leg.family, s.status),
                Err(e) => warn!("data call {cid}: Packet Service Status: {e}"),
            }
        }
        lost = gone.or(lost);
        gone.is_none()
    });
    lost
}

impl<T: Transport, C: Callbacks> Radio<T, C> {
    /// [`dat::sim_id`] of the SIM that is in, once its ICCID is known.
    fn sim_id(&self) -> Option<String> {
        let cs = self.state.card_status()?;
        let iccid = cs.iccid.as_ref()?.expose();
        (cs.card_state == card::STATE_PRESENT && !iccid.is_empty()).then(|| dat::sim_id(iccid))
    }

    /// Whether mobile data is allowed now, see [`dat::Data::gate`].
    fn data_gate(&self) -> Result<(), Closed> {
        self.data.gate(self.sim_id().as_deref())?;
        if self.card_events {
            Ok(())
        } else {
            Err(Closed::NoCardEvents)
        }
    }

    /// The answer to a setup the gate refuses; logged once per reason.
    fn gate_refusal(&mut self, why: Closed) -> DataCallResult {
        if self.data.gate_logged != Some(why) {
            warn!("setupDataCall refused: {why}");
            self.data.gate_logged = Some(why);
        }
        if why == Closed::OtherSim {
            // Ask for a person's approval, see [`dat::APPROVE_PROP`].
            let sim = self.sim_id();
            self.data.set_needed(sim.as_deref());
        }
        let mut r = dat::gate_failure(why);
        let sim = matches!(why, Closed::NoSim | Closed::NoCardEvents);
        if sim && self.card_seen() && !self.card_retry_soon() {
            // No reason to ask every few seconds for good.
            r.suggested_retry_ms = -1;
        }
        r
    }

    /// Android's phone process (re)started: it reports the mobile data
    /// switch by itself then, see [`dat::Choice`].
    pub fn data_client_connected(&mut self) {
        self.data.forget_choice();
    }

    /// `setUserDataEnabled`: the state of the mobile data switch. Android
    /// repeats it by itself; [`dat::Choice`] says when it is someone
    /// allowing data for the SIM that is in.
    pub fn set_user_data_enabled(&mut self, on: bool) -> i32 {
        let was = self.data.user_enabled.replace(on);
        self.data.switch_seen(on, was);
        if was != Some(on) {
            info!("mobile data switch: {}", if on { "on" } else { "off" });
        }
        if !on && was == Some(true) {
            // Android ends its own calls; the check takes what it leaves.
            self.data.close_gate(Some(Instant::now() + dat::GATE_POLL));
        }
        let sim = self.sim_id();
        self.data.switch_report(on, sim.clone());
        self.data.try_approval(sim.as_deref());
        error::NONE
    }

    /// `setupDataCall` step 1, under the radio's lock: the safety gate,
    /// the plan and a mux id. `Err` is the answer to give at once:
    /// (`RadioError`, result).
    pub fn begin_setup_data_call(
        &mut self,
        profile: &DataProfile,
    ) -> Result<DataSetup<T>, Box<(i32, DataCallResult)>> {
        let refuse = |e: i32, c: i32| Err(Box::new((e, DataCallResult::failure(c))));
        let Some(platform) = self.data.platform.clone() else {
            return refuse(error::REQUEST_NOT_SUPPORTED, cause::ERROR_UNSPECIFIED);
        };
        if self.clients.is_none() {
            return refuse(error::RADIO_NOT_AVAILABLE, cause::ERROR_UNSPECIFIED);
        }
        let sim = self.sim_id();
        self.data.try_approval(sim.as_deref());
        if let Err(why) = self.data_gate() {
            // Only the ICCID is missing and nothing will read it: the read
            // below does, or a SIM allowed before stays refused until its
            // next card status.
            let read = why == Closed::NoSim && self.card_seen() && !self.card_retry_soon();
            if !read {
                return Err(Box::new((error::NONE, self.gate_refusal(why))));
            }
        }
        // The last moment before it can cost money: is it still that SIM?
        self.check_iccid();
        if self.clients.is_none() {
            return refuse(error::RADIO_NOT_AVAILABLE, cause::ERROR_UNSPECIFIED);
        }
        if let Err(why) = self.data_gate() {
            return Err(Box::new((error::NONE, self.gate_refusal(why))));
        }
        self.data.gate_logged = None;
        let roaming =
            self.state.data_registration().reg_state == ril_core::aidl::RegState::RegRoaming;
        let plan = match rdata::plan(profile, roaming) {
            Ok(p) => p,
            Err(c) => return refuse(error::NONE, c),
        };
        let Some(mux) = self.data.free_mux() else {
            return refuse(error::NONE, cause::MAX_ACTIVE_PDP_CONTEXT_REACHED);
        };
        let config = self.data.config().expect("platform set");
        info!(
            "setupDataCall: APN {:?}, families {:?}, mux {mux}, endpoint {:?} on {}",
            profile.apn, plan.families, config.ep, config.dev
        );
        let guard = MuxGuard::new(&self.data.reserved, mux);
        Ok(DataSetup {
            platform,
            config,
            mux,
            plan,
            profile: profile.clone(),
            need_port: !self.data.port_open,
            need_format: !self.data.format_set,
            generation: self.data.generation,
            gate_epoch: self.data.epoch(),
            epoch_now: self.data.gate_epoch.clone(),
            sim_unchecked: self.data.sim_unchecked.clone(),
            guard,
        })
    }

    /// `setupDataCall` step 3, under the radio's lock: keeps the call, or
    /// gives the failure. A setup that spanned a modem restart or a
    /// closing of the gate is undone (the latter by the caller, with
    /// [`Radio::take_ending`]).
    pub fn finish_setup_data_call(&mut self, out: SetupOutcome<T>) -> (i32, DataCallResult) {
        // Kept even if the call failed: once per modem start is enough.
        if out.generation == self.data.generation {
            self.data.port_open |= out.port_done;
            self.data.format_set |= out.format_done;
        }
        let (legs, mtu) = match out.legs {
            Ok(l) => l,
            Err(c) => {
                // Closed while it ran: the same answer as before a setup.
                let r = match self.data_gate() {
                    Err(why) if c == cause::DATA_SETTINGS_DISABLED => self.gate_refusal(why),
                    _ => DataCallResult::failure(c),
                };
                return (error::NONE, r);
            }
        };
        let mut call = Call {
            mux: out.mux,
            ifname: dat::ifname(out.mux),
            mtu,
            profile: out.profile,
            legs,
            result: DataCallResult::default(),
        };
        if out.generation != self.data.generation {
            warn!("data call on {} outlived the modem; ending it", call.ifname);
            self.data.teardown(out.platform, call, false).run();
            return (
                error::RADIO_NOT_AVAILABLE,
                DataCallResult::failure(cause::ERROR_UNSPECIFIED),
            );
        }
        let gate = self.data_gate();
        if out.gate_epoch != self.data.epoch() || gate.is_err() {
            warn!(
                "mobile data was closed during the setup of {}; ending it",
                call.ifname
            );
            let t = self.data.teardown(out.platform, call, true);
            self.data.ending.push(t);
            let r = match gate {
                Err(why) => self.gate_refusal(why),
                // Open again: Android may retry by its own rules.
                Ok(()) => DataCallResult::failure(cause::DATA_SETTINGS_DISABLED),
            };
            return (error::NONE, r);
        }
        // A disconnect that came during the setup: no call to hand out if
        // it took every family, else what is left of it.
        let before = call.addresses();
        if let Some(c) = drop_lost_legs(&mut call) {
            if call.legs.is_empty() {
                self.data.teardown(out.platform, call, false).run();
                return (error::NONE, DataCallResult::failure(c));
            }
            call.remove_lost_addresses(&out.platform, &before);
        }
        call.update_result();
        let r = call.result.clone();
        info!(
            "data call {} up on {}: {} address(es), protocol {}",
            r.cid,
            r.ifname,
            r.addresses.len(),
            r.protocol
        );
        debug!("data call {}: {r:?}", r.cid);
        self.data.calls.push(call);
        (error::NONE, r)
    }

    /// `setupDataCall` in one go (tests; the service splits it so the
    /// wait for the network runs without the lock).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn setup_data_call(&mut self, profile: &DataProfile) -> (i32, DataCallResult) {
        match self.begin_setup_data_call(profile) {
            Ok(s) => {
                let out = s.run();
                let r = self.finish_setup_data_call(out);
                for t in self.take_ending() {
                    t.run();
                }
                r
            }
            Err(r) => *r,
        }
    }

    /// When the service loop must call [`Radio::check_data_gate`] next
    /// (`now` if at once): while a call is up. `None`: no need.
    pub fn data_gate_due(&self, now: Instant) -> Option<Instant> {
        (!self.data.calls.is_empty()).then(|| self.data.gate_next.unwrap_or(now))
    }

    /// If due at `now`: looks at the gate, and takes every call down if it
    /// is closed. Android is told at once; the caller runs the teardowns
    /// of [`Radio::take_ending`] without the radio's lock.
    pub fn check_data_gate(&mut self, now: Instant) {
        if self.data_gate_due(now).is_none_or(|at| at > now) {
            return;
        }
        self.data.gate_next = Some(now + dat::GATE_POLL);
        let Err(why) = self.data_gate() else {
            return;
        };
        let platform = self.data.platform.clone().expect("calls need a platform");
        warn!(
            "mobile data closed with {} call(s) up, ending them: {why}",
            self.data.calls.len()
        );
        for call in std::mem::take(&mut self.data.calls) {
            let t = self.data.teardown(platform.clone(), call, true);
            self.data.ending.push(t);
        }
        self.cb.data_call_list_changed(&[]);
    }

    /// The calls to end now: run each [`Teardown`] without the lock.
    pub fn take_ending(&mut self) -> Vec<Teardown<T>> {
        std::mem::take(&mut self.data.ending)
    }

    /// Changes whenever the service loop has to look again at what it
    /// waits for: the data sockets, or the time of the gate check or of
    /// [`Radio::retry_card`].
    pub fn data_watch(&self) -> (usize, u64, Option<Instant>) {
        (
            self.data.calls.iter().map(|c| c.legs.len()).sum(),
            self.data.epoch(),
            self.card_retry_due(),
        )
    }

    /// `deactivateDataCall` step 1: takes the call out of the list; run
    /// the [`Teardown`] without the lock, then
    /// [`Radio::finish_deactivate_data_call`]. The mux id stays reserved
    /// until then, or the teardown could delete a new call's link.
    pub fn begin_deactivate_data_call(&mut self, cid: i32) -> Result<Teardown<T>, i32> {
        let Some(i) = self.data.calls.iter().position(|c| c.cid() == cid) else {
            return Err(error::INVALID_CALL_ID);
        };
        let platform = self.data.platform.clone().expect("calls need a platform");
        info!("deactivateDataCall {cid}");
        let call = self.data.calls.remove(i);
        Ok(self.data.teardown(platform, call, true))
    }

    /// `deactivateDataCall` step 3: tells Android the calls that are left.
    /// The AIDL contract asks for it ("an unsolDataCallListChanged() must
    /// be sent when data connection is deactivated"), and Android's
    /// `DataNetwork` stays in its disconnecting state, the network listed
    /// as connected, until the call is missing from the list.
    pub fn finish_deactivate_data_call(&mut self) {
        self.cb.data_call_list_changed(&self.data_call_list());
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn deactivate_data_call(&mut self, cid: i32) -> i32 {
        match self.begin_deactivate_data_call(cid) {
            Ok(t) => {
                t.run();
                self.finish_deactivate_data_call();
                error::NONE
            }
            Err(e) => e,
        }
    }

    /// `getDataCallList`.
    pub fn data_call_list(&self) -> Vec<DataCallResult> {
        self.data.calls.iter().map(|c| c.result.clone()).collect()
    }

    /// Runs `f` on each data call's WDS clients (the service loop polls
    /// their sockets for Packet Service Status).
    pub fn data_clients<R>(&mut self, mut f: impl FnMut(&mut qmi::Client<T>) -> R) -> Vec<R> {
        self.data
            .calls
            .iter_mut()
            .flat_map(|c| c.legs.iter_mut())
            .map(|l| f(l.wds.client()))
            .collect()
    }

    /// Reads the data calls' WDS sockets without waiting: a leg the
    /// network disconnected (or whose client went away) is dropped, a
    /// call with none left is ended, and Android gets the new list.
    pub fn process_data(&mut self) {
        let mut changed = false;
        let mut i = 0;
        while i < self.data.calls.len() {
            let call = &mut self.data.calls[i];
            let before = call.addresses();
            if drop_lost_legs(call).is_none() {
                i += 1;
                continue;
            }
            changed = true;
            if call.legs.is_empty() {
                let call = self.data.calls.remove(i);
                if let Some(p) = self.data.platform.clone() {
                    self.data.teardown(p, call, false).run();
                }
            } else {
                if let Some(p) = &self.data.platform {
                    call.remove_lost_addresses(p, &before);
                }
                call.update_result();
                i += 1;
            }
        }
        if changed {
            self.cb.data_call_list_changed(&self.data_call_list());
        }
    }

    /// The modem left: its calls are gone with it. Deletes their links
    /// and tells Android; the data port is opened and the data format set
    /// again next time.
    fn drop_data_calls(&mut self) {
        self.data.port_open = false;
        self.data.format_set = false;
        self.data.generation += 1;
        let calls: Vec<Call<T>> = self.data.calls.drain(..).collect();
        if calls.is_empty() {
            return;
        }
        if let Some(p) = self.data.platform.clone() {
            for call in calls {
                self.data.teardown(p.clone(), call, false).run();
            }
        }
        self.cb.data_call_list_changed(&[]);
    }

    /// `setDataProfile`: kept; calls use the profile `setupDataCall`
    /// passes.
    pub fn set_data_profiles(&mut self, profiles: Vec<DataProfile>) -> i32 {
        info!("setDataProfile: {} profile(s)", profiles.len());
        self.data.profiles = profiles;
        error::NONE
    }

    /// `setInitialAttachApn`: kept only. Writing it to the modem (WDS
    /// Modify Profile on the LTE attach profile) would change the modem's
    /// stored profiles for good; the modem attaches with its own default
    /// profile meanwhile. Revisit with a trace of which profile doha's
    /// modem attaches with (doha_android#229).
    pub fn set_initial_attach_apn(&mut self, p: Option<DataProfile>) -> i32 {
        info!(
            "setInitialAttachApn: {:?} (kept, not written to the modem)",
            p.as_ref().map(|p| p.apn.as_str())
        );
        self.data.attach_apn = p;
        error::NONE
    }

    /// `setDataAllowed`: recorded; the gate decides whether calls
    /// start.
    pub fn set_data_allowed(&mut self, allow: bool) -> i32 {
        self.data.allowed = allow;
        error::NONE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use qmi::error_code;
    use qmi::uim::{app_state, pin_state};
    use ril_core::aidl::RegState;

    #[test]
    fn no_sim_radio_on_start_up() {
        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        assert!(r.is_attached());
        assert_eq!(r.state().radio_state(), RadioState::On);
        assert_eq!(r.card_status().unwrap().card_state, card::STATE_ABSENT);
        assert_eq!(r.baseband_version().unwrap(), "MPSS.TEST.1");
        let log = r.callbacks().log();
        assert!(log.contains(&Cb::Radio(RadioState::On)));
        assert!(log.contains(&Cb::Sim(card::STATE_ABSENT)));
        // The radio came on, so NAS was asked for the serving system.
        assert!(m.nas.sent_ids().contains(&nas::msg::SERVING_SYSTEM));
        assert!(m.nas.sent_ids().contains(&nas::msg::GET_SIGNAL_INFO));
        // Start-up registered for indications on all three services.
        assert!(m.dms.sent_ids().contains(&dms::msg::EVENT_REPORT));
        assert!(m.uim.sent_ids().contains(&uim::msg::REGISTER_EVENTS));
        assert!(m.nas.sent_ids().contains(&nas::msg::REGISTER_INDICATIONS));
        assert!(m.nas.sent_ids().contains(&nas::msg::CONFIG_SIGNAL_INFO));
        // No SIM: no ICCID read, no operator name.
        assert!(!m.uim.sent_ids().contains(&uim::msg::READ_TRANSPARENT));
        assert!(!m.nas.sent_ids().contains(&nas::msg::GET_OPERATOR_NAME));
        assert_eq!(r.slot_status().unwrap().card_state, card::STATE_ABSENT);
        assert_eq!(r.facility_lock("SC", ""), Err(error::INVALID_SIM_STATE));
    }

    #[test]
    fn radio_off_queries_no_nas() {
        let m = Modem::new();
        m.dms
            .reply(dms::msg::GET_OPERATING_MODE, ok(&[0x01, 1, 0, 1]));
        m.uim
            .reply(uim::msg::GET_CARD_STATUS, ok(&card_status_tlv(None)));
        let r = m.radio();
        assert_eq!(r.state().radio_state(), RadioState::Off);
        assert!(!m.nas.sent_ids().contains(&nas::msg::SERVING_SYSTEM));
    }

    #[test]
    fn ready_sim_reads_iccid_and_spn() {
        let m = Modem::new();
        m.dms
            .reply(dms::msg::GET_OPERATING_MODE, ok(&[0x01, 1, 0, 0]));
        m.uim.reply(
            uim::msg::GET_CARD_STATUS,
            ok(&card_status_tlv(Some(USIM_READY))),
        );
        // EF ICCID 8931 4400 0000 0000 0001 (test digits, nibbles swapped).
        let mut f = vec![0x10, 2, 0, 0x90, 0x00, 0x11, 12, 0, 10, 0];
        f.extend_from_slice(&[0x98, 0x13, 0x44, 0, 0, 0, 0, 0, 0, 0x10]);
        m.uim.reply(uim::msg::READ_TRANSPARENT, ok(&f));
        m.nas.reply(nas::msg::SERVING_SYSTEM, ok(&lte_home_tlvs()));
        let r = m.radio();
        assert!(m.uim.sent_ids().contains(&uim::msg::READ_TRANSPARENT));
        // The subscription is ready: the modem's SPN was asked for.
        assert!(m.nas.sent_ids().contains(&nas::msg::GET_OPERATOR_NAME));
        let cs = r.card_status().unwrap();
        assert_eq!(cs.card_state, card::STATE_PRESENT);
        assert_eq!(cs.iccid.as_ref().unwrap().expose(), "89314400000000000001");
        assert_eq!(
            r.slot_status().unwrap().iccid.expose(),
            "89314400000000000001"
        );
        // Neither the ICCID nor anything else sensitive in Debug output.
        assert!(!format!("{:?}", r.slot_status()).contains("8931"));
        assert_eq!(r.facility_lock("SC", ""), Ok(0));
        assert_eq!(r.facility_lock("FD", ""), Err(error::REQUEST_NOT_SUPPORTED));
        assert_eq!(r.state().voice_registration().reg_state, RegState::RegHome);
        assert_eq!(r.voice_radio_technology(), RadioTechnology::Lte);
        let op = r.state().operator().unwrap();
        assert_eq!(op.operator_numeric, "20404");
        assert_eq!(op.alpha_long, "TestNet");
        let log = r.callbacks().log();
        assert!(log.contains(&Cb::Network));
    }

    #[test]
    fn indications_update_state_and_notify() {
        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        r.callbacks().clear();
        // Radio goes to low power: DMS Event Report, operating mode 1.
        m.dms.indicate(dms::msg::EVENT_REPORT, &[0x14, 1, 0, 1]);
        r.process(Svc::Dms);
        assert_eq!(r.state().radio_state(), RadioState::Off);
        // Radio off: no service either.
        assert_eq!(
            r.callbacks().log(),
            vec![Cb::Radio(RadioState::Off), Cb::Network]
        );
        // A card is inserted.
        r.callbacks().clear();
        m.uim
            .indicate(uim::msg::CARD_STATUS, &card_status_tlv(Some(USIM_PIN)));
        r.process(Svc::Uim);
        assert_eq!(r.card_status().unwrap().card_state, card::STATE_PRESENT);
        assert!(r.callbacks().log().contains(&Cb::Sim(card::STATE_PRESENT)));
        // PIN enabled: the lock reads as on.
        assert_eq!(r.facility_lock("SC", ""), Ok(1));
        // PIN state isn't ready: no operator name asked yet.
        assert!(!m.nas.sent_ids().contains(&nas::msg::GET_OPERATOR_NAME));
    }

    #[test]
    fn modem_gone_and_back() {
        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        m.nas.gone();
        r.process(Svc::Nas);
        assert!(r.is_gone());
        r.callbacks().clear();
        r.detach();
        assert!(!r.is_attached());
        assert_eq!(r.state().radio_state(), RadioState::Unavailable);
        assert_eq!(r.card_status(), Err(error::RADIO_NOT_AVAILABLE));
        assert!(r
            .callbacks()
            .log()
            .contains(&Cb::Radio(RadioState::Unavailable)));
        // Requests while detached.
        assert_eq!(r.set_radio_power(true), error::RADIO_NOT_AVAILABLE);
        assert_eq!(r.imei().unwrap_err(), error::RADIO_NOT_AVAILABLE);
        // The cached firmware version still answers.
        assert_eq!(r.baseband_version().unwrap(), "MPSS.TEST.1");
        // Back.
        let m2 = Modem::new();
        m2.no_sim_online();
        r.attach(m2.clients());
        assert_eq!(r.state().radio_state(), RadioState::On);
    }

    /// #222: attached while the modem reports shutting-down; Android got
    /// UNAVAILABLE and asks for nothing. The modem then leaves that mode
    /// without an indication: the poll finds out.
    #[test]
    fn leaving_shutting_down_is_polled() {
        use dms::operating_mode::*;
        let m = Modem::new();
        m.no_sim_online();
        m.dms.reply(
            dms::msg::GET_OPERATING_MODE,
            ok(&[0x01, 1, 0, SHUTTING_DOWN]),
        );
        let mut r = m.radio();
        assert_eq!(r.state().radio_state(), RadioState::Unavailable);
        assert!(r.mode_poll_due().is_some());
        r.callbacks().clear();
        let later = Instant::now() + Duration::from_secs(2);
        // Not due yet: nothing is asked.
        let before = m.dms.sent_ids().len();
        r.poll_mode(Instant::now());
        assert_eq!(m.dms.sent_ids().len(), before);
        // Still shutting down: asked again, no notification.
        r.poll_mode(later);
        assert!(r.callbacks().log().is_empty());
        assert!(r.mode_poll_due().is_some());
        // Offline then low power (as the doha modem does): off.
        m.dms
            .reply(dms::msg::GET_OPERATING_MODE, ok(&[0x01, 1, 0, LOW_POWER]));
        r.poll_mode(later + Duration::from_secs(2));
        assert_eq!(r.state().radio_state(), RadioState::Off);
        assert_eq!(r.callbacks().log(), vec![Cb::Radio(RadioState::Off)]);
        // Stable: polling stops.
        assert!(r.mode_poll_due().is_none());
        // Android then sends setRadioPower(true): online.
        m.dms.reply(SET, ok(&[]));
        m.dms.reply_once(GET, mode_tlvs(LOW_POWER, None));
        m.dms.reply(GET, mode_tlvs(ONLINE, None));
        assert_eq!(r.set_radio_power(true), error::NONE);
        assert_eq!(m.dms.payloads(SET), vec![vec![0x01, 1, 0, ONLINE]]);
        assert_eq!(r.state().radio_state(), RadioState::On);
    }

    /// The indication also ends the polling.
    #[test]
    fn indication_ends_mode_poll() {
        use dms::operating_mode::*;
        let m = Modem::new();
        m.no_sim_online();
        m.dms.reply(
            dms::msg::GET_OPERATING_MODE,
            ok(&[0x01, 1, 0, SHUTTING_DOWN]),
        );
        let mut r = m.radio();
        r.callbacks().clear();
        m.dms
            .indicate(dms::msg::EVENT_REPORT, &[0x14, 1, 0, LOW_POWER]);
        r.process(Svc::Dms);
        assert_eq!(r.state().radio_state(), RadioState::Off);
        assert!(r.mode_poll_due().is_none());
        assert_eq!(r.callbacks().log(), vec![Cb::Radio(RadioState::Off)]);
    }

    /// Get Operating Mode response TLVs: `mode`, and offline reason
    /// `reason` if given.
    fn mode_tlvs(mode: u8, reason: Option<u16>) -> Vec<u8> {
        let mut v = vec![0x01, 1, 0, mode];
        if let Some(r) = reason {
            v.extend_from_slice(&[0x10, 2, 0]);
            v.extend_from_slice(&r.to_le_bytes());
        }
        ok(&v)
    }

    const SET: u16 = dms::msg::SET_OPERATING_MODE;
    const GET: u16 = dms::msg::GET_OPERATING_MODE;

    fn set_modes(m: &Modem) -> Vec<u8> {
        m.dms.payloads(SET).iter().map(|p| p[3]).collect()
    }

    #[test]
    fn set_radio_power() {
        use dms::operating_mode::*;
        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        // Online: read, then low power asked for and read back.
        m.dms.reply_once(GET, mode_tlvs(ONLINE, None));
        m.dms.reply(SET, ok(&[]));
        m.dms.reply(GET, mode_tlvs(LOW_POWER, None));
        assert_eq!(r.set_radio_power(false), error::NONE);
        assert_eq!(r.state().radio_state(), RadioState::Off);
        assert_eq!(m.dms.payloads(SET), vec![vec![0x01, 1, 0, LOW_POWER]]);
        // Already in low power: nothing sent.
        assert_eq!(r.set_radio_power(false), error::NONE);
        assert_eq!(set_modes(&m), vec![LOW_POWER]);
        // "No effect" is success.
        m.dms.reply_once(SET, fail(error_code::NO_EFFECT, &[]));
        assert_eq!(r.set_radio_power(true), error::NONE);
        // Another failure is answered, with no retry.
        m.dms.reply_once(SET, fail(error_code::INTERNAL, &[]));
        assert_eq!(r.set_radio_power(true), error::MODEM_ERR);
        assert_eq!(r.power_retry_due(), None);
    }

    /// #222's first run: the modem answers DMS but isn't online or in low
    /// power. Android must see the radio off (so it asks for the baseband
    /// version), and its `setRadioPower(false)` after `rilConnected` must
    /// succeed without a Set Operating Mode that would fail with
    /// INVALID_TRANSITION (60).
    #[test]
    fn offline_modem_is_off() {
        use dms::operating_mode::*;
        for mode in [OFFLINE, FACTORY_TEST] {
            let m = Modem::new();
            m.dms.reply(GET, mode_tlvs(mode, Some(0x0002)));
            m.uim
                .reply(uim::msg::GET_CARD_STATUS, ok(&card_status_tlv(None)));
            let mut r = m.radio();
            assert_eq!(r.state().radio_state(), RadioState::Off);
            assert!(r.callbacks().log().contains(&Cb::Radio(RadioState::Off)));
            assert_eq!(r.baseband_version().unwrap(), "MPSS.TEST.1");
            assert_eq!(r.set_radio_power(false), error::NONE);
            assert!(m.dms.payloads(SET).is_empty());
            // Online can't work from there (a reset is needed): one
            // try, the error answered, no retry.
            m.dms.reply(SET, fail(error_code::DEVICE_NOT_READY, &[]));
            assert_eq!(r.set_radio_power(true), error::MODEM_ERR);
            assert_eq!(set_modes(&m), vec![ONLINE]);
            assert_eq!(r.power_retry_due(), None);
            assert_eq!(r.state().radio_state(), RadioState::Off);
        }
    }

    #[test]
    fn low_power_refused_from_offline_is_success() {
        use dms::operating_mode::*;
        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        // Read online, Set low power refused, read back offline.
        m.dms.reply_once(GET, mode_tlvs(ONLINE, None));
        m.dms.reply(SET, fail(error_code::INVALID_TRANSITION, &[]));
        m.dms.reply(GET, mode_tlvs(OFFLINE, None));
        assert_eq!(r.set_radio_power(false), error::NONE);
        assert_eq!(r.state().radio_state(), RadioState::Off);
    }

    /// Set Operating Mode online answered DEVICE_NOT_READY (52): the error
    /// now, then retries until the modem goes online.
    #[test]
    fn online_retried_while_not_ready() {
        use dms::operating_mode::*;
        let m = Modem::new();
        m.dms.reply(GET, mode_tlvs(LOW_POWER, None));
        m.uim
            .reply(uim::msg::GET_CARD_STATUS, ok(&card_status_tlv(None)));
        m.nas
            .reply(nas::msg::SERVING_SYSTEM, ok(&[0x01, 5, 0, 2, 2, 2, 2, 0]));
        let mut r = m.radio();
        assert_eq!(r.state().radio_state(), RadioState::Off);
        m.dms.reply(SET, fail(error_code::DEVICE_NOT_READY, &[]));
        assert_eq!(r.set_radio_power(true), error::MODEM_ERR);
        let due = r.power_retry_due().expect("retry scheduled");
        // Not due yet: nothing sent.
        r.retry_power(due - Duration::from_millis(1));
        assert_eq!(set_modes(&m), vec![ONLINE]);
        // Still not ready: the next retry waits longer.
        r.retry_power(due);
        assert_eq!(set_modes(&m), vec![ONLINE, ONLINE]);
        let due2 = r.power_retry_due().expect("second retry");
        assert_eq!(due2, due + Duration::from_secs(2));
        // Ready.
        m.dms.reply(SET, ok(&[]));
        m.dms.reply(GET, mode_tlvs(ONLINE, None));
        r.callbacks().clear();
        r.retry_power(due2);
        assert_eq!(r.state().radio_state(), RadioState::On);
        assert!(r.callbacks().log().contains(&Cb::Radio(RadioState::On)));
        assert_eq!(r.power_retry_due(), None);
        assert!(m.nas.sent_ids().contains(&nas::msg::SERVING_SYSTEM));
    }

    #[test]
    fn online_retries_end() {
        use dms::operating_mode::*;
        let m = Modem::new();
        m.dms.reply(GET, mode_tlvs(LOW_POWER, None));
        m.uim
            .reply(uim::msg::GET_CARD_STATUS, ok(&card_status_tlv(None)));
        let mut r = m.radio();
        m.dms.reply(SET, fail(error_code::DEVICE_NOT_READY, &[]));
        r.set_radio_power(true);
        while let Some(due) = r.power_retry_due() {
            r.retry_power(due);
        }
        // The first try and ten retries.
        assert_eq!(set_modes(&m).len(), 1 + modem::POWER_RETRIES as usize);
        // Radio off from Android cancels a pending retry.
        m.dms
            .reply_once(SET, fail(error_code::DEVICE_NOT_READY, &[]));
        r.set_radio_power(true);
        assert!(r.power_retry_due().is_some());
        r.set_radio_power(false);
        assert_eq!(r.power_retry_due(), None);
        // So does the modem leaving.
        m.dms
            .reply_once(SET, fail(error_code::DEVICE_NOT_READY, &[]));
        r.set_radio_power(true);
        r.detach();
        assert_eq!(r.power_retry_due(), None);
    }

    #[test]
    fn persistent_low_power_goes_online_through_low_power() {
        use dms::operating_mode::*;
        let m = Modem::new();
        m.dms.reply(GET, mode_tlvs(PERSISTENT_LOW_POWER, None));
        m.uim
            .reply(uim::msg::GET_CARD_STATUS, ok(&card_status_tlv(None)));
        m.nas
            .reply(nas::msg::SERVING_SYSTEM, ok(&[0x01, 5, 0, 2, 2, 2, 2, 0]));
        let mut r = m.radio();
        assert_eq!(r.state().radio_state(), RadioState::Off);
        m.dms
            .reply_once(SET, fail(error_code::INVALID_TRANSITION, &[]));
        m.dms.reply(SET, ok(&[]));
        // Read before, read back after the refusal, then online.
        m.dms.reply_once(GET, mode_tlvs(PERSISTENT_LOW_POWER, None));
        m.dms.reply_once(GET, mode_tlvs(PERSISTENT_LOW_POWER, None));
        m.dms.reply(GET, mode_tlvs(ONLINE, None));
        assert_eq!(r.set_radio_power(true), error::NONE);
        assert_eq!(set_modes(&m), vec![ONLINE, LOW_POWER, ONLINE]);
        assert_eq!(r.state().radio_state(), RadioState::On);
    }

    #[test]
    fn imei_is_sensitive() {
        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        // A made-up 15-digit value, and SVN.
        let mut t = vec![0x11, 15, 0];
        t.extend_from_slice(b"001010123456789");
        t.extend_from_slice(&[0x13, 2, 0, b'0', b'1']);
        m.dms.reply(dms::msg::GET_IDS, ok(&t));
        let i = r.imei().unwrap();
        assert_eq!(i.imei.expose(), "001010123456789");
        assert_eq!(i.svn.expose(), "01");
        assert!(!format!("{i:?}").contains("0123456789"));
        // No IMEI TLV: an error, not an empty IMEI.
        m.dms.reply(dms::msg::GET_IDS, ok(&[]));
        assert_eq!(r.imei().unwrap_err(), error::MODEM_ERR);
    }

    #[test]
    fn sim_requests_without_card() {
        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        let io = IccIo {
            command: 0xB0,
            file_id: 0x2FE2,
            path: "3F00".into(),
            p3: 10,
            ..Default::default()
        };
        // The card session exists even without a card; the modem answers
        // the read with a failure.
        m.uim
            .reply(uim::msg::READ_TRANSPARENT, fail(error_code::INTERNAL, &[]));
        let (e, _) = r.icc_io(&io);
        assert_ne!(e, error::NONE);
        assert!(r.imsi("").is_err());
        let p = r.pin("", Which::Pin1, Action::Supply("1234"));
        assert_ne!(p.error, error::NONE);
    }

    #[test]
    fn icc_io_and_imsi_with_card() {
        let m = Modem::new();
        m.dms
            .reply(dms::msg::GET_OPERATING_MODE, ok(&[0x01, 1, 0, 1]));
        m.uim.reply(
            uim::msg::GET_CARD_STATUS,
            ok(&card_status_tlv(Some(USIM_READY))),
        );
        m.uim.reply(
            uim::msg::READ_TRANSPARENT,
            fail(error_code::SIM_FILE_NOT_FOUND, &[]),
        );
        let mut r = m.radio();
        // EF AD read through iccIoForApp, READ BINARY 4 bytes.
        let mut f = vec![0x10, 2, 0, 0x90, 0x00, 0x11, 6, 0, 4, 0];
        f.extend_from_slice(&[0x00, 0x00, 0x00, 0x02]);
        m.uim.reply(uim::msg::READ_TRANSPARENT, ok(&f));
        let io = IccIo {
            command: 0xB0,
            file_id: 0x6FAD,
            path: "3F007FFF".into(),
            p3: 4,
            aid: hex(USIM_AID),
            ..Default::default()
        };
        let (e, res) = r.icc_io(&io);
        assert_eq!(e, error::NONE);
        assert_eq!((res.sw1, res.sw2), (0x90, 0x00));
        assert_eq!(res.sim_response.expose(), "00000002");
        // IMSI 204 04 123456789 (made up), EF IMSI coding.
        let mut f = vec![0x10, 2, 0, 0x90, 0x00, 0x11, 11, 0, 9, 0];
        f.extend_from_slice(&[0x08, 0x29, 0x40, 0x40, 0x21, 0x43, 0x65, 0x87, 0x09]);
        m.uim.reply(uim::msg::READ_TRANSPARENT, ok(&f));
        let imsi = r.imsi(&hex(USIM_AID)).unwrap();
        assert_eq!(imsi.expose(), "204041234567890");
    }

    #[test]
    fn unprovisioned_usim_is_activated() {
        let m = Modem::new();
        m.dms
            .reply(dms::msg::GET_OPERATING_MODE, ok(&[0x01, 1, 0, 1]));
        // doha's modem (doha_android#222): USIM detected, no GW session.
        let detected = (app_state::DETECTED, pin_state::NOT_INITIALIZED);
        m.uim.reply(
            uim::msg::GET_CARD_STATUS,
            ok(&card_status_tlv_gw(Some(detected), 0xffff)),
        );
        m.uim.reply(uim::msg::CHANGE_PROVISIONING_SESSION, ok(&[]));
        let mut r = m.radio();
        // Session change: primary GW, activate; application: slot 1, AID.
        let mut want = vec![0x01, 2, 0, 0, 1, 0x10, 2 + USIM_AID.len() as u8, 0, 1];
        want.push(USIM_AID.len() as u8);
        want.extend_from_slice(USIM_AID);
        assert_eq!(
            m.uim.payloads(uim::msg::CHANGE_PROVISIONING_SESSION),
            vec![want]
        );
        let cs = r.card_status().unwrap();
        assert_eq!(cs.gsm_umts_subscription_app_index, -1);
        // The modem activates it: PIN needed, then ready.
        m.uim.indicate(
            uim::msg::CARD_STATUS,
            &card_status_tlv_gw(Some(USIM_PIN), 0x0000),
        );
        r.process(Svc::Uim);
        let cs = r.card_status().unwrap();
        assert_eq!(cs.gsm_umts_subscription_app_index, 0);
        assert_eq!(cs.applications[0].app_state, app::STATE_PIN);
        assert_eq!(cs.applications[0].pin1, PinState::EnabledNotVerified);
        m.uim.indicate(
            uim::msg::CARD_STATUS,
            &card_status_tlv_gw(Some(USIM_READY), 0x0000),
        );
        r.process(Svc::Uim);
        assert_eq!(
            r.card_status().unwrap().applications[0].app_state,
            app::STATE_READY
        );
        // Sent once per insertion; again after the card comes back.
        m.uim.indicate(
            uim::msg::CARD_STATUS,
            &card_status_tlv_gw(Some(detected), 0xffff),
        );
        r.process(Svc::Uim);
        assert_eq!(
            m.uim.payloads(uim::msg::CHANGE_PROVISIONING_SESSION).len(),
            1
        );
        m.uim
            .indicate(uim::msg::CARD_STATUS, &card_status_tlv(None));
        r.process(Svc::Uim);
        m.uim.indicate(
            uim::msg::CARD_STATUS,
            &card_status_tlv_gw(Some(detected), 0xffff),
        );
        r.process(Svc::Uim);
        assert_eq!(
            m.uim.payloads(uim::msg::CHANGE_PROVISIONING_SESSION).len(),
            2
        );
    }

    #[test]
    fn provisioned_usim_is_left_alone() {
        let m = Modem::new();
        m.dms
            .reply(dms::msg::GET_OPERATING_MODE, ok(&[0x01, 1, 0, 1]));
        m.uim.reply(
            uim::msg::GET_CARD_STATUS,
            ok(&card_status_tlv(Some(USIM_READY))),
        );
        let _r = m.radio();
        assert!(m
            .uim
            .payloads(uim::msg::CHANGE_PROVISIONING_SESSION)
            .is_empty());
    }

    #[test]
    fn sim_pin_lock_on_off() {
        let m = Modem::new();
        m.dms
            .reply(dms::msg::GET_OPERATING_MODE, ok(&[0x01, 1, 0, 1]));
        m.uim.reply(
            uim::msg::GET_CARD_STATUS,
            ok(&card_status_tlv(Some(USIM_READY))),
        );
        let mut r = m.radio();
        m.uim.reply(uim::msg::SET_PIN_PROTECTION, ok(&[]));
        let p = r.set_facility_lock("SC", true, "1234", "");
        assert_eq!(p.error, error::NONE);
        let (_, payload) = m.uim.last(uim::msg::SET_PIN_PROTECTION);
        assert_eq!(
            &payload[5..],
            &[0x02, 7, 0, 1, 1, 4, b'1', b'2', b'3', b'4']
        );
        m.uim.reply(
            uim::msg::SET_PIN_PROTECTION,
            fail(error_code::INCORRECT_PIN, &[0x10, 2, 0, 1, 10]),
        );
        let p = r.set_facility_lock("SC", false, "0000", "");
        assert_eq!(
            (p.error, p.remaining_retries),
            (error::PASSWORD_INCORRECT, 1)
        );
        let p = r.set_facility_lock("AO", true, "0000", "");
        assert_eq!(p.error, error::REQUEST_NOT_SUPPORTED);
    }

    #[test]
    fn logical_channel_and_apdus() {
        let m = Modem::new();
        m.dms
            .reply(dms::msg::GET_OPERATING_MODE, ok(&[0x01, 1, 0, 1]));
        m.uim.reply(
            uim::msg::GET_CARD_STATUS,
            ok(&card_status_tlv(Some(USIM_READY))),
        );
        let mut r = m.radio();
        // ARA-M isn't on the card.
        m.uim.reply(
            uim::msg::OPEN_LOGICAL_CHANNEL,
            fail(error_code::INTERNAL, &[0x11, 2, 0, 0x6a, 0x82]),
        );
        assert_eq!(
            r.open_channel("A00000015141434C00", 0),
            Err(error::NO_SUCH_ELEMENT)
        );
        m.uim.reply(
            uim::msg::OPEN_LOGICAL_CHANNEL,
            ok(&[0x10, 1, 0, 1, 0x11, 2, 0, 0x90, 0x00, 0x12, 1, 0, 0]),
        );
        assert_eq!(
            r.open_channel("A000000063504B43532D3135", 4),
            Ok((1, vec![0x90, 0x00]))
        );
        // READ BINARY answered 61 04, then GET RESPONSE brings the rest.
        m.uim
            .reply_once(uim::msg::SEND_APDU, ok(&[0x10, 4, 0, 2, 0, 0x61, 0x04]));
        m.uim.reply_once(
            uim::msg::SEND_APDU,
            ok(&[0x10, 8, 0, 6, 0, 0x30, 0x02, 0x04, 0x00, 0x90, 0x00]),
        );
        let apdu = SimApdu {
            session_id: 1,
            cla: 0x00,
            instruction: 0xb0,
            p1: 0,
            p2: 0,
            p3: 0,
            data: Sensitive::new(String::new()),
        };
        let (e, res) = r.transmit_apdu(&apdu, true);
        assert_eq!(e, error::NONE);
        assert_eq!((res.sw1, res.sw2), (0x90, 0x00));
        assert_eq!(res.sim_response.expose(), "30020400");
        let sent = m.uim.payloads(uim::msg::SEND_APDU);
        // APDU TLV: length, then CLA with channel 1.
        assert_eq!(&sent[0][4..12], &[0x02, 7, 0, 5, 0, 0x01, 0xb0, 0x00]);
        assert_eq!(&sent[1][9..14], &[0x01, 0xc0, 0x00, 0x00, 0x04]);
        m.uim.reply(uim::msg::LOGICAL_CHANNEL, ok(&[]));
        assert_eq!(r.close_channel(1), error::NONE);
        assert_eq!(
            m.uim.last(uim::msg::LOGICAL_CHANNEL).1,
            vec![0x01, 1, 0, 1, 0x11, 1, 0, 1]
        );
        assert_eq!(r.close_channel(0), error::INVALID_ARGUMENTS);
    }

    #[test]
    fn pin_request_maps() {
        let m = Modem::new();
        m.dms
            .reply(dms::msg::GET_OPERATING_MODE, ok(&[0x01, 1, 0, 1]));
        m.uim.reply(
            uim::msg::GET_CARD_STATUS,
            ok(&card_status_tlv(Some(USIM_PIN))),
        );
        let mut r = m.radio();
        // Wrong PIN, 2 attempts left (TLV 0x10: verify left, unblock left).
        m.uim.reply(
            uim::msg::VERIFY_PIN,
            fail(error_code::INCORRECT_PIN, &[0x10, 2, 0, 2, 10]),
        );
        let p = r.pin(&hex(USIM_AID), Which::Pin1, Action::Supply("0000"));
        assert_eq!(p.error, error::PASSWORD_INCORRECT);
        assert_eq!(p.remaining_retries, 2);
        // Bad format: refused without a request.
        let n = m.uim.sent_ids().len();
        let p = r.pin(&hex(USIM_AID), Which::Pin1, Action::Supply("12"));
        assert_eq!(p.error, error::INVALID_ARGUMENTS);
        assert_eq!(m.uim.sent_ids().len(), n);
    }

    #[test]
    fn signal_criteria() {
        let infos = [
            ThresholdInfo {
                measurement: signal::RSRP,
                ran: signal::EUTRAN,
                thresholds: vec![-98, -128, -118, -108, -108],
                enabled: true,
            },
            ThresholdInfo {
                measurement: signal::RSSI,
                ran: signal::GERAN,
                thresholds: vec![-200, -103],
                enabled: true,
            },
            ThresholdInfo {
                measurement: signal::RSRQ,
                ran: signal::EUTRAN,
                thresholds: vec![-10],
                enabled: false,
            },
            ThresholdInfo {
                measurement: 2,
                ran: 2,
                thresholds: vec![-100],
                enabled: true,
            },
        ];
        let t = thresholds_from(&infos);
        assert_eq!(t.rsrp, vec![-128, -118, -108, -98]);
        assert_eq!(t.rssi, vec![-128, -103]);
        assert!(t.rsrq.is_empty());
        assert_eq!(thresholds_from(&[]), startup::signal_thresholds());

        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        assert_eq!(r.set_signal_criteria(&infos), error::NONE);
        let (_, p) = m.nas.last(nas::msg::CONFIG_SIGNAL_INFO);
        assert_eq!(p, t.encode().unwrap());
    }

    #[test]
    fn errors_map() {
        assert_eq!(
            radio_error_of(&qmi::Error::ServiceGone),
            error::RADIO_NOT_AVAILABLE
        );
        assert_eq!(radio_error_of(&qmi::Error::Timeout), error::INTERNAL_ERR);
        assert_eq!(
            radio_error_of(&qmi::Error::Qmi(qmi::ResponseResult::failure(3))),
            error::MODEM_ERR
        );
    }

    // ----- SMS -----

    /// A made-up SMS-DELIVER: no SMSC, TP-MTI 0, then filler.
    const MT_PDU: [u8; 6] = [0x00, 0x04, 0x0b, 0x91, 0x13, 0x00];
    /// A made-up SMS-STATUS-REPORT (TP-MTI 2).
    const SR_PDU: [u8; 4] = [0x00, 0x06, 0x2a, 0x00];

    /// Event Report TLV 0x11 (transfer route) with `pdu`, and TLV 0x16.
    fn transferred(ack: u8, txn: u32, format: u8, pdu: &[u8]) -> Vec<u8> {
        let mut v = vec![0x11];
        v.extend_from_slice(&((8 + pdu.len()) as u16).to_le_bytes());
        v.push(ack);
        v.extend_from_slice(&txn.to_le_bytes());
        v.push(format);
        v.extend_from_slice(&(pdu.len() as u16).to_le_bytes());
        v.extend_from_slice(pdu);
        v.extend_from_slice(&[0x16, 1, 0, 0]);
        v
    }

    fn ready_sim_modem() -> Modem {
        let m = Modem::new();
        m.no_sim_online();
        m.uim.reply(
            uim::msg::GET_CARD_STATUS,
            ok(&card_status_tlv(Some(USIM_READY))),
        );
        m
    }

    #[test]
    fn wms_set_up_at_attach() {
        let m = Modem::new();
        m.no_sim_online();
        let r = m.radio();
        assert_eq!(
            m.wms.payloads(wms::msg::EVENT_REPORT),
            vec![vec![0x10, 1, 0, 1]]
        );
        assert_eq!(
            m.wms.payloads(wms::msg::SET_ROUTES),
            vec![wms::set_routes_request(&sms::routes(), true)]
        );
        assert_eq!(r.sms_route(), SmsRoute::Transfer);

        // The modem refuses the transfer routes: NV storage instead.
        let m = Modem::new();
        m.no_sim_online();
        m.wms.reply_once(
            wms::msg::SET_ROUTES,
            fail(error_code::INVALID_ARGUMENT, &[]),
        );
        let mut r = m.radio();
        assert_eq!(r.sms_route(), SmsRoute::StoreNv);
        assert_eq!(
            m.wms.payloads(wms::msg::SET_ROUTES)[1],
            wms::set_routes_request(&sms::fallback_routes(), false)
        );
        r.detach();
        assert_eq!(r.sms_route(), SmsRoute::Unknown);
    }

    #[test]
    fn send_sms_encodes_and_maps() {
        let m = ready_sim_modem();
        m.wms.reply(wms::msg::RAW_SEND, ok(&[0x01, 2, 0, 7, 0]));
        let mut r = m.radio();
        let (e, res) = r.send_sms("", "0100");
        assert_eq!(e, error::NONE);
        assert_eq!(res.message_ref, 7);
        // Format 6, PDU of 3 bytes: the default-SMSC byte, then the TPDU.
        assert_eq!(
            m.wms.last(wms::msg::RAW_SEND).1,
            vec![0x01, 6, 0, 6, 3, 0, 0x00, 0x01, 0x00]
        );

        // Unassigned number: RP cause 1, permanent.
        m.wms.reply_once(
            wms::msg::RAW_SEND,
            fail(54, &[0x12, 3, 0, 1, 0, 0, 0x13, 1, 0, 1]),
        );
        let (e, res) = r.send_sms("", "0100");
        assert_eq!((e, res.error_code), (sms::error::GENERIC_FAILURE, 1));
        // Temporary: Android retries.
        m.wms.reply_once(
            wms::msg::RAW_SEND,
            fail(54, &[0x12, 3, 0, 41, 0, 0, 0x13, 1, 0, 0]),
        );
        assert_eq!(r.send_sms("", "0100").0, sms::error::SMS_SEND_FAIL_RETRY);
        assert_eq!(r.send_sms("07", "01").0, sms::error::INVALID_SMS_FORMAT);
        assert_eq!(m.wms.payloads(wms::msg::RAW_SEND).len(), 3);
    }

    #[test]
    fn send_sms_does_not_hold_the_radio() {
        use std::cell::RefCell;
        use std::rc::Rc;
        let m = ready_sim_modem();
        m.wms.reply(wms::msg::RAW_SEND, ok(&[0x01, 2, 0, 9, 0]));
        m.wms.hold(wms::msg::RAW_SEND);
        m.dms.reply(dms::msg::GET_IDS, ok(&[]));
        // The service's mutex, as a RefCell: a second borrow while the
        // send waits for the network would panic.
        let radio = Rc::new(RefCell::new(m.radio()));
        let during = Rc::new(RefCell::new(None));
        {
            let (radio, during, wms) = (radio.clone(), during.clone(), m.wms.clone());
            m.wms.on_idle(move || {
                // Pending: another request goes through, then the
                // network answers.
                *during.borrow_mut() = Some(radio.borrow_mut().imei().is_ok());
                wms.release();
            });
        }
        let p = radio.borrow_mut().begin_send_sms("", "0100").ok().unwrap();
        let out = p.run();
        assert!(during.borrow().is_some(), "no request ran during the send");
        assert!(m.dms.sent_ids().contains(&dms::msg::GET_IDS));
        let (e, res) = radio.borrow_mut().finish_send_sms(out);
        assert_eq!((e, res.message_ref), (error::NONE, 9));
    }

    #[test]
    fn send_sms_without_sim_or_modem() {
        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        assert_eq!(r.send_sms("", "0100").0, error::INVALID_SIM_STATE);
        assert!(m.wms.payloads(wms::msg::RAW_SEND).is_empty());
        r.detach();
        assert_eq!(r.send_sms("", "0100").0, error::RADIO_NOT_AVAILABLE);
    }

    #[test]
    fn mt_sms_forwarded_and_acked() {
        let m = ready_sim_modem();
        m.wms.reply(wms::msg::SEND_ACK, ok(&[]));
        let mut r = m.radio();
        r.callbacks().clear();
        m.wms.indicate(
            wms::msg::EVENT_REPORT,
            &transferred(wms::ack_indicator::SEND, 9, 6, &MT_PDU[1..]),
        );
        r.process(Svc::Wms);
        assert_eq!(r.callbacks().log(), vec![Cb::NewSms(MT_PDU.to_vec())]);
        // Nothing acked until Android says so.
        assert!(m.wms.payloads(wms::msg::SEND_ACK).is_empty());
        assert_eq!(r.ack_gsm_sms(true, 0), error::NONE);
        assert_eq!(
            m.wms.payloads(wms::msg::SEND_ACK),
            vec![vec![0x01, 6, 0, 9, 0, 0, 0, 1, 1, 0x12, 1, 0, 0]]
        );
        // A second ack has nothing to ack.
        assert_eq!(r.ack_gsm_sms(true, 0), error::NONE);
        assert_eq!(m.wms.payloads(wms::msg::SEND_ACK).len(), 1);

        // With the SMSC's number in TLV 0x15: in front of the TPDU.
        r.callbacks().clear();
        let mut ind = transferred(wms::ack_indicator::SEND, 11, 6, &MT_PDU[1..]);
        ind.extend_from_slice(&[0x15, 4, 0, b'+', b'3', b'1', b'6']);
        m.wms.indicate(wms::msg::EVENT_REPORT, &ind);
        r.process(Svc::Wms);
        let mut want = vec![0x03, 0x91, 0x13, 0xf6];
        want.extend_from_slice(&MT_PDU[1..]);
        assert_eq!(r.callbacks().log(), vec![Cb::NewSms(want)]);
        assert_eq!(r.ack_gsm_sms(true, 0), error::NONE);

        // A status report, refused by Android for lack of memory.
        r.callbacks().clear();
        m.wms.indicate(
            wms::msg::EVENT_REPORT,
            &transferred(wms::ack_indicator::SEND, 10, 6, &SR_PDU[1..]),
        );
        r.process(Svc::Wms);
        assert_eq!(r.callbacks().log(), vec![Cb::StatusReport(SR_PDU.to_vec())]);
        assert_eq!(r.ack_gsm_sms(false, sms::ACK_MEMORY_EXCEEDED), error::NONE);
        assert_eq!(
            m.wms.last(wms::msg::SEND_ACK).1,
            vec![0x01, 6, 0, 10, 0, 0, 0, 1, 0, 0x11, 2, 0, 0x16, 0xd3, 0x12, 1, 0, 0]
        );
    }

    #[test]
    fn mt_sms_refused_without_callbacks() {
        let m = ready_sim_modem();
        m.wms.reply(wms::msg::SEND_ACK, ok(&[]));
        let mut r = m.radio();
        r.callbacks().no_sms.set(true);
        m.wms.indicate(
            wms::msg::EVENT_REPORT,
            &transferred(wms::ack_indicator::SEND, 3, 6, &MT_PDU[1..]),
        );
        r.process(Svc::Wms);
        // Nacked at once (RP 111, TP 0xFF): the SMSC retries later.
        assert_eq!(
            m.wms.last(wms::msg::SEND_ACK).1,
            vec![0x01, 6, 0, 3, 0, 0, 0, 1, 0, 0x11, 2, 0, 0x6f, 0xff, 0x12, 1, 0, 0]
        );
        assert_eq!(r.ack_gsm_sms(true, 0), error::NONE);
        assert_eq!(m.wms.payloads(wms::msg::SEND_ACK).len(), 1);

        // A broadcast-format message is acked and not forwarded.
        r.callbacks().no_sms.set(false);
        r.callbacks().clear();
        m.wms.indicate(
            wms::msg::EVENT_REPORT,
            &transferred(wms::ack_indicator::SEND, 4, wms::format::MWI, &MT_PDU[1..]),
        );
        r.process(Svc::Wms);
        assert!(r.callbacks().log().is_empty());
        assert_eq!(
            m.wms.last(wms::msg::SEND_ACK).1[..9],
            [0x01, 6, 0, 4, 0, 0, 0, 1, 1]
        );
    }

    #[test]
    fn stored_mt_sms_read_and_deleted() {
        let m = ready_sim_modem();
        let mut read = vec![0x01, (4 + MT_PDU.len()) as u8, 0, wms::tag::MT_NOT_READ, 6];
        read.extend_from_slice(&(MT_PDU.len() as u16).to_le_bytes());
        read.extend_from_slice(&MT_PDU);
        m.wms.reply(wms::msg::RAW_READ, ok(&read));
        m.wms.reply(wms::msg::DELETE, ok(&[]));
        let mut r = m.radio();
        r.callbacks().clear();
        m.wms.indicate(
            wms::msg::EVENT_REPORT,
            &[0x10, 5, 0, wms::storage::NV, 3, 0, 0, 0],
        );
        r.process(Svc::Wms);
        assert_eq!(r.callbacks().log(), vec![Cb::NewSms(MT_PDU.to_vec())]);
        assert_eq!(
            m.wms.last(wms::msg::DELETE).1,
            wms::delete_request(wms::storage::NV, Some(3), None, Some(wms::mode::GSM_WCDMA))
        );
        // Stored on the SIM: Android reads the record itself.
        r.callbacks().clear();
        m.wms.indicate(
            wms::msg::EVENT_REPORT,
            &[0x10, 5, 0, wms::storage::UIM, 0, 0, 0, 0],
        );
        r.process(Svc::Wms);
        assert_eq!(r.callbacks().log(), vec![Cb::SmsOnSim(1)]);
        assert_eq!(m.wms.payloads(wms::msg::DELETE).len(), 1);
    }

    #[test]
    fn smsc_and_broadcast() {
        let m = ready_sim_modem();
        let mut t = vec![0x01, 15, 0];
        t.extend_from_slice(b"145");
        t.push(11);
        t.extend_from_slice(b"31600000000");
        m.wms.reply(wms::msg::GET_SMSC_ADDRESS, ok(&t));
        m.wms.reply(wms::msg::SET_SMSC_ADDRESS, ok(&[]));
        let mut r = m.radio();
        assert_eq!(r.smsc_address().unwrap().expose(), "+31600000000");
        assert_eq!(r.set_smsc_address("+31600000001"), error::NONE);
        assert_eq!(
            m.wms.last(wms::msg::SET_SMSC_ADDRESS).1,
            wms::set_smsc_address_request("+31600000001", Some("145"))
        );
        assert_eq!(r.set_smsc_address("abc"), sms::error::INVALID_SMSC_ADDRESS);

        // The modem refuses broadcast config (mock: NOT_SUPPORTED):
        // accepted anyway, and read back from what was set.
        let cfg = [GsmBroadcastConfig {
            from_service_id: 4370,
            to_service_id: 4383,
            from_code_scheme: 0,
            to_code_scheme: 255,
            selected: true,
        }];
        assert_eq!(r.set_gsm_broadcast_config(&cfg), error::NONE);
        assert_eq!(r.set_gsm_broadcast_activation(true), error::NONE);
        assert!(m.wms.sent_ids().contains(&wms::msg::SET_BROADCAST_CONFIG));
        assert_eq!(r.gsm_broadcast_config(), cfg);
    }

    /// Get System Selection Preference TLVs: GSM/UMTS/LTE, `usage`, CS
    /// preferred, `disabled` modes.
    fn selection_tlvs(usage: u32, disabled: u16) -> Vec<u8> {
        let mut v = vec![0x11, 2, 0, 0x1c, 0x00, 0x20, 4, 0, 2, 0, 0, 0];
        v.extend_from_slice(&[0x1f, 4, 0]);
        v.extend_from_slice(&usage.to_le_bytes());
        v.extend_from_slice(&[0x22, 2, 0]);
        v.extend_from_slice(&disabled.to_le_bytes());
        v
    }

    #[test]
    fn network_reject_logged_and_reported() {
        let m = Modem::new();
        m.dms
            .reply(dms::msg::GET_OPERATING_MODE, ok(&[0x01, 1, 0, 0]));
        m.uim
            .reply(uim::msg::GET_CARD_STATUS, ok(&card_status_tlv(None)));
        m.nas.reply(nas::msg::SERVING_SYSTEM, ok(&lte_home_tlvs()));
        m.nas.reply(
            nas::msg::GET_SYSTEM_SELECTION_PREFERENCE,
            ok(&selection_tlvs(nas::usage::VOICE_CENTRIC, 0)),
        );
        let mut r = m.radio();
        assert_eq!(r.state().data_registration().reg_state, RegState::RegHome);
        let log = crate::log::take_captured();
        assert!(
            log.iter().any(|l| l.contains(
                "selection preference at attach: modes gsm|umts|lte, disabled none, \
                 usage voice-centric, voice domain cs-preferred"
            )),
            "{log:#?}"
        );
        // No usage setting asked for: none sent.
        assert!(m
            .nas
            .payloads(nas::msg::SET_SYSTEM_SELECTION_PREFERENCE)
            .is_empty());

        // The modem disables LTE and the network rejects: LTE, PS,
        // cause 15, PLMN 204/08; then limited service, searching.
        m.nas.reply(
            nas::msg::GET_SYSTEM_SELECTION_PREFERENCE,
            ok(&selection_tlvs(
                nas::usage::VOICE_CENTRIC,
                nas::rat_mode::LTE,
            )),
        );
        m.nas.indicate(
            nas::msg::NETWORK_REJECT,
            &[
                0x01, 1, 0, 0x08, 0x02, 1, 0, 0x02, 0x03, 1, 0, 0x0f, //
                0x10, 5, 0, 0xcc, 0, 0x08, 0, 0,
            ],
        );
        m.nas.indicate(
            nas::msg::SERVING_SYSTEM,
            &[0x01, 6, 0, 2, 2, 2, 2, 1, 8, 0x22, 5, 0, 1, 2, 0, 0, 0],
        );
        r.callbacks().clear();
        // One datagram per readable socket, as the service loop polls.
        r.process(Svc::Nas);
        r.process(Svc::Nas);
        let v = r.state().voice_registration();
        let d = r.state().data_registration();
        assert_eq!(d.reg_state, RegState::NotRegMtSearchingOp);
        assert_eq!((v.reason_for_denial, d.reason_for_denial), (15, 15));
        assert!(r.callbacks().log().contains(&Cb::Network));
        let log = crate::log::take_captured();
        assert!(
            log.iter().any(|l| l
                == "Info: network reject: rat lte domain ps cause 15 \
                    (no suitable cells in tracking/location area), plmn 20408"),
            "{log:#?}"
        );
        assert!(
            log.iter().any(|l| l.contains(
                "selection preference after registration change: modes gsm|umts|lte, \
                 disabled lte"
            )),
            "{log:#?}"
        );
        // Unchanged since: not logged again.
        m.nas.indicate(
            nas::msg::SERVING_SYSTEM,
            &[0x01, 6, 0, 2, 2, 2, 2, 1, 8, 0x22, 5, 0, 1, 1, 0, 0, 0],
        );
        r.process(Svc::Nas);
        let log = crate::log::take_captured();
        assert!(
            !log.iter().any(|l| l.contains("selection preference")),
            "{log:#?}"
        );
        // No IMSI, IMEI or cell location in any of it.
        assert!(!log.iter().any(|l| l.contains("4660")));
    }

    #[test]
    fn usage_setting_at_attach() {
        assert_eq!(usage_at_attach(""), Some(nas::usage::DATA_CENTRIC));
        assert_eq!(usage_at_attach("data"), Some(nas::usage::DATA_CENTRIC));
        assert_eq!(usage_at_attach("voice"), Some(nas::usage::VOICE_CENTRIC));
        assert_eq!(usage_at_attach("modem"), None);
        assert_eq!(usage_at_attach("bogus"), Some(nas::usage::DATA_CENTRIC));

        let m = Modem::new();
        m.no_sim_online();
        m.nas
            .reply(nas::msg::SET_SYSTEM_SELECTION_PREFERENCE, ok(&[]));
        let mut r = Radio::new(Config::default(), Recorder::default());
        r.set_usage_at_attach(usage_at_attach(""));
        r.attach(m.clients());
        // Data-centric, change duration power cycle (TLV 0x17 = 0: no NV
        // write), nothing else.
        assert_eq!(
            m.nas.payloads(nas::msg::SET_SYSTEM_SELECTION_PREFERENCE),
            vec![vec![0x17, 1, 0, 0x00, 0x21, 4, 0, 2, 0, 0, 0]]
        );
        // Sent again after a modem restart.
        r.detach();
        r.attach(m.clients());
        assert_eq!(
            m.nas
                .payloads(nas::msg::SET_SYSTEM_SELECTION_PREFERENCE)
                .len(),
            2
        );
        // A modem that refuses it: logged, start-up goes on.
        let m = Modem::new();
        m.no_sim_online();
        let mut r = Radio::new(Config::default(), Recorder::default());
        r.set_usage_at_attach(Some(nas::usage::DATA_CENTRIC));
        r.attach(m.clients());
        assert_eq!(r.state().radio_state(), RadioState::On);
    }

    #[test]
    fn get_and_set_usage_setting() {
        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        // Not answered: NOT_SUPPORTED from the modem.
        assert_eq!(r.usage_setting(), Err(error::MODEM_ERR));
        m.nas.reply(
            nas::msg::GET_SYSTEM_SELECTION_PREFERENCE,
            ok(&selection_tlvs(nas::usage::DATA_CENTRIC, 0)),
        );
        assert_eq!(r.usage_setting(), Ok(2));
        m.nas.reply(
            nas::msg::GET_SYSTEM_SELECTION_PREFERENCE,
            ok(&selection_tlvs(nas::usage::VOICE_CENTRIC, 0)),
        );
        assert_eq!(r.usage_setting(), Ok(1));
        m.nas.reply(
            nas::msg::GET_SYSTEM_SELECTION_PREFERENCE,
            ok(&selection_tlvs(nas::usage::UNKNOWN, 0)),
        );
        assert_eq!(r.usage_setting(), Err(error::INTERNAL_ERR));
        m.nas
            .reply(nas::msg::GET_SYSTEM_SELECTION_PREFERENCE, ok(&[]));
        assert_eq!(r.usage_setting(), Err(error::INTERNAL_ERR));

        assert_eq!(r.set_usage_setting(0), error::INVALID_ARGUMENTS);
        assert_eq!(r.set_usage_setting(1), error::MODEM_ERR);
        m.nas
            .reply(nas::msg::SET_SYSTEM_SELECTION_PREFERENCE, ok(&[]));
        assert_eq!(r.set_usage_setting(2), error::NONE);
        assert_eq!(
            m.nas.payloads(nas::msg::SET_SYSTEM_SELECTION_PREFERENCE),
            vec![
                nas::usage_request(nas::usage::VOICE_CENTRIC),
                vec![0x17, 1, 0, 0x00, 0x21, 4, 0, 2, 0, 0, 0],
            ]
        );
        r.detach();
        assert_eq!(r.usage_setting(), Err(error::RADIO_NOT_AVAILABLE));
        assert_eq!(r.set_usage_setting(2), error::RADIO_NOT_AVAILABLE);
    }

    // ----- calls -----

    /// Call list TLVs (response numbering): `(id, state, direction,
    /// number)` per call.
    fn call_list(calls: &[(u8, u8, u8, &str)]) -> Vec<u8> {
        let mut c = vec![0x10, 0, 0, calls.len() as u8];
        for &(id, st, dir, _) in calls {
            c.extend_from_slice(&[id, st, 0, dir, voice::mode::GSM, 0, 0]);
        }
        let n = c.len() - 3;
        c[1] = n as u8;
        let mut p = vec![0x11, 0, 0, calls.len() as u8];
        for &(id, _, _, num) in calls {
            p.extend_from_slice(&[id, 0, num.len() as u8]);
            p.extend_from_slice(num.as_bytes());
        }
        let n = p.len() - 3;
        p[1] = n as u8;
        c.extend(p);
        c
    }

    /// The same list as an All Call Status indication (TLVs 0x01, 0x10).
    fn call_ind(calls: &[(u8, u8, u8, &str)]) -> Vec<u8> {
        let mut t = call_list(calls);
        t[0] = 0x01;
        let first = 3 + t[1] as usize;
        t[first] = 0x10;
        t
    }

    use voice::call_state as cs;
    const MO: u8 = voice::direction::MO;
    const MT: u8 = voice::direction::MT;

    #[test]
    fn voice_set_up_at_attach() {
        let m = Modem::new();
        m.no_sim_online();
        let _r = m.radio();
        assert_eq!(
            m.voice.payloads(voice::msg::INDICATION_REGISTER),
            vec![voice::indication_register_request(true, None)]
        );
        assert_eq!(m.voice.payloads(voice::msg::GET_ALL_CALL_INFO).len(), 1);

        // No Voice service: still attached, calls refused.
        let mut c = m.clients();
        c.voice = None;
        let mut r = Radio::new(Config::default(), Recorder::default());
        r.attach(c);
        assert!(r.is_attached());
        assert_eq!(r.dial("112", 0), error::RADIO_NOT_AVAILABLE);
        assert_eq!(r.current_calls().0, error::RADIO_NOT_AVAILABLE);
        assert!(!r.is_gone());

        // It appears later, with a call already ringing.
        m.voice.reply(
            voice::msg::GET_ALL_CALL_INFO,
            ok(&call_list(&[(1, cs::INCOMING, MT, "123")])),
        );
        r.callbacks().clear();
        r.attach_voice(m.clients().voice.unwrap());
        assert_eq!(r.callbacks().log(), vec![Cb::CallState]);
        assert_eq!(m.voice.payloads(voice::msg::INDICATION_REGISTER).len(), 2);
        assert_eq!(r.current_calls().1.len(), 1);
        // Too late: the modem left.
        r.detach();
        r.attach_voice(m.clients().voice.unwrap());
        assert_eq!(r.current_calls().0, error::RADIO_NOT_AVAILABLE);
    }

    /// The emergency call guard (`qmi::guard`): Android gets an error, the
    /// modem nothing, and the radio stays as it was.
    #[test]
    fn emergency_numbers_never_reach_the_modem() {
        if !qmi::guard::ACTIVE {
            return;
        }
        let m = Modem::new();
        m.no_sim_online();
        m.voice.reply(voice::msg::DIAL_CALL, ok(&[0x10, 1, 0, 1]));
        let mut r = m.radio();
        r.callbacks().clear();
        for n in ["112", "911", "08", "+112", "+31112", "0112", "1233"] {
            for clir in 0..=2 {
                assert_eq!(r.dial(n, clir), error::OPERATION_NOT_ALLOWED, "{n} {clir}");
            }
        }
        assert!(m.voice.payloads(voice::msg::DIAL_CALL).is_empty());
        assert!(r.callbacks().log().is_empty());
        assert!(!r.is_gone());
        // An ordinary number still goes out.
        assert_eq!(r.dial("0201234567", 2), error::NONE);
        assert_eq!(
            m.voice.payloads(voice::msg::DIAL_CALL),
            vec![voice::dial_request("*31#0201234567", None).unwrap()]
        );
    }

    /// A scripted [`EmergencyDialer`]: answers in order, records the call
    /// types dialed.
    struct FakeDialer {
        answers: VecDeque<Result<u8, qmi::Error>>,
        outgoing: bool,
        dialed: Vec<Option<u8>>,
        list_read: usize,
    }

    impl FakeDialer {
        fn new(answers: Vec<Result<u8, qmi::Error>>, outgoing: bool) -> Self {
            FakeDialer {
                answers: answers.into(),
                outgoing,
                dialed: Vec::new(),
                list_read: 0,
            }
        }
    }

    impl EmergencyDialer for FakeDialer {
        fn dial(&mut self, t: Option<u8>) -> Result<u8, qmi::Error> {
            self.dialed.push(t);
            self.answers.pop_front().expect("no unexpected dial")
        }
        fn outgoing_call(&mut self) -> bool {
            self.list_read += 1;
            self.outgoing
        }
    }

    fn qmi_err(code: u16) -> qmi::Error {
        qmi::Error::Qmi(qmi::ResponseResult {
            result: 1,
            error: code,
        })
    }

    /// `run_emergency_plan` (#295): one fallback at most, never a blind
    /// second dial, the guard ends it.
    #[test]
    fn emergency_plan_runs() {
        use calls::EmergencyPlan::*;
        const EM: Option<u8> = Some(voice::call_type::EMERGENCY);
        let run = |plan, answers, outgoing| {
            let mut d = FakeDialer::new(answers, outgoing);
            let (e, _) = run_emergency_plan(plan, &mut d);
            (e, d.dialed, d.list_read)
        };
        // Refuse: nothing dialed.
        assert_eq!(
            run(Refuse, vec![], false),
            (error::OPERATION_NOT_ALLOWED, vec![], 0)
        );
        // Normal: type absent, never the emergency type, no fallback.
        assert_eq!(
            run(Normal, vec![Ok(1)], false),
            (error::NONE, vec![None], 0)
        );
        assert_eq!(
            run(Normal, vec![Err(qmi_err(error_code::NOT_SUPPORTED))], false),
            (error::MODEM_ERR, vec![None], 0)
        );
        // Emergency: type 9.
        assert_eq!(
            run(Emergency, vec![Ok(1)], false),
            (error::NONE, vec![EM], 0)
        );
        // The type refused for its format: once more without it.
        for code in [
            error_code::MALFORMED_MSG,
            error_code::INVALID_ARGUMENT,
            error_code::NOT_SUPPORTED,
        ] {
            assert_eq!(
                run(Emergency, vec![Err(qmi_err(code)), Ok(1)], false),
                (error::NONE, vec![EM, None], 0)
            );
            assert_eq!(
                run(
                    Emergency,
                    vec![Err(qmi_err(code)), Err(qmi_err(code))],
                    false
                ),
                (error::MODEM_ERR, vec![EM, None], 0)
            );
        }
        // Refused for another reason: no second dial.
        assert_eq!(
            run(Emergency, vec![Err(qmi_err(error_code::INTERNAL))], false),
            (error::MODEM_ERR, vec![EM], 0)
        );
        // Timeout: the call list decides, no second dial.
        assert_eq!(
            run(Emergency, vec![Err(qmi::Error::Timeout)], true),
            (error::NONE, vec![EM], 1)
        );
        assert_eq!(
            run(Emergency, vec![Err(qmi::Error::Timeout)], false),
            (error::INTERNAL_ERR, vec![EM], 1)
        );
        // The guard: nothing was sent, nothing else is tried.
        let blocked = || Err(qmi::Error::Blocked(qmi::guard::Blocked::CallType));
        assert_eq!(
            run(Emergency, vec![blocked()], false),
            (error::OPERATION_NOT_ALLOWED, vec![EM], 0)
        );
        assert_eq!(
            run(NormalThenEmergency, vec![blocked()], false),
            (error::OPERATION_NOT_ALLOWED, vec![None], 0)
        );
        // Normal first; the emergency call only after a modem refusal.
        assert_eq!(
            run(NormalThenEmergency, vec![Ok(1)], false),
            (error::NONE, vec![None], 0)
        );
        assert_eq!(
            run(
                NormalThenEmergency,
                vec![Err(qmi_err(error_code::INTERNAL)), Ok(2)],
                false
            ),
            (error::NONE, vec![None, EM], 0)
        );
        assert_eq!(
            run(NormalThenEmergency, vec![Err(qmi::Error::Timeout)], true),
            (error::NONE, vec![None], 1)
        );
        assert_eq!(
            run(
                NormalThenEmergency,
                vec![Err(qmi::Error::ServiceGone)],
                false
            ),
            (error::RADIO_NOT_AVAILABLE, vec![None], 0)
        );
    }

    /// `emergencyDial` on the simulated modem with the guard on (every
    /// host test build): no emergency call and no emergency number reach
    /// the modem; a test call (`isTesting`) to an ordinary number goes out
    /// as a normal call, byte for byte.
    #[test]
    fn emergency_dial_with_the_guard() {
        if !qmi::guard::ACTIVE {
            return;
        }
        let m = Modem::new();
        m.no_sim_online();
        m.voice.reply(voice::msg::DIAL_CALL, ok(&[0x10, 1, 0, 1]));
        let mut r = m.radio();
        r.callbacks().clear();
        for n in ["112", "911", "0201234567"] {
            for rt in [
                calls::routing::UNKNOWN,
                calls::routing::EMERGENCY,
                calls::routing::NORMAL,
            ] {
                for intent in [false, true] {
                    assert_eq!(
                        r.emergency_dial(n, rt, intent, false, 0),
                        error::OPERATION_NOT_ALLOWED,
                        "{n} {rt} {intent}"
                    );
                    assert_eq!(
                        r.emergency_dial("911", rt, intent, true, 0),
                        error::OPERATION_NOT_ALLOWED
                    );
                }
            }
        }
        assert!(m.voice.payloads(voice::msg::DIAL_CALL).is_empty());
        assert!(r.callbacks().log().is_empty());
        assert_eq!(
            r.emergency_dial("12 3", 1, true, false, 0),
            error::INVALID_ARGUMENTS
        );
        // Android's emergency number test mode with an ordinary number.
        assert_eq!(
            r.emergency_dial("0201234567", 0, true, true, 0),
            error::NONE
        );
        assert_eq!(
            m.voice.payloads(voice::msg::DIAL_CALL),
            vec![voice::dial_request("0201234567", None).unwrap()]
        );
    }

    #[test]
    fn dial_and_progress() {
        let m = Modem::new();
        m.no_sim_online();
        m.voice.reply(voice::msg::DIAL_CALL, ok(&[0x10, 1, 0, 1]));
        let mut r = m.radio();
        assert_eq!(r.dial("0201234567", 0), error::NONE);
        assert_eq!(
            m.voice.payloads(voice::msg::DIAL_CALL),
            vec![voice::dial_request("0201234567", None).unwrap()]
        );
        // A bad number never reaches the modem.
        assert_eq!(r.dial("12 3", 0), error::INVALID_ARGUMENTS);
        assert_eq!(m.voice.payloads(voice::msg::DIAL_CALL).len(), 1);

        r.callbacks().clear();
        m.voice.indicate(
            voice::msg::ALL_CALL_STATUS,
            &call_ind(&[(1, cs::ORIGINATION, MO, "0201234567")]),
        );
        r.process(Svc::Voice);
        assert_eq!(r.callbacks().log(), vec![Cb::CallState]);
        // The same list again: nothing new for Android.
        m.voice.indicate(
            voice::msg::ALL_CALL_STATUS,
            &call_ind(&[(1, cs::ORIGINATION, MO, "0201234567")]),
        );
        r.process(Svc::Voice);
        assert_eq!(r.callbacks().log(), vec![Cb::CallState]);
        m.voice.indicate(
            voice::msg::ALL_CALL_STATUS,
            &call_ind(&[(1, cs::ALERTING, MO, "0201234567")]),
        );
        m.voice.indicate(
            voice::msg::ALL_CALL_STATUS,
            &call_ind(&[(1, cs::CONVERSATION, MO, "0201234567")]),
        );
        r.process(Svc::Voice);
        r.process(Svc::Voice);
        assert_eq!(r.callbacks().log().len(), 3);

        // getCurrentCalls asks the modem.
        m.voice.reply(
            voice::msg::GET_ALL_CALL_INFO,
            ok(&call_list(&[(1, cs::CONVERSATION, MO, "0201234567")])),
        );
        let (e, calls) = r.current_calls();
        assert_eq!(e, error::NONE);
        assert_eq!((calls.len(), calls[0].state, calls[0].index), (1, 0, 1));
        assert_eq!(calls[0].number.expose(), "0201234567");

        // The far end hangs up: the call leaves the list.
        r.callbacks().clear();
        m.voice.indicate(
            voice::msg::ALL_CALL_STATUS,
            &call_ind(&[(1, cs::END, MO, "0201234567")]),
        );
        r.process(Svc::Voice);
        assert_eq!(r.callbacks().log(), vec![Cb::CallState]);
    }

    #[test]
    fn answer_reject_and_hangup() {
        let m = Modem::new();
        m.no_sim_online();
        m.voice.reply(voice::msg::ANSWER_CALL, ok(&[0x10, 1, 0, 2]));
        m.voice.reply(voice::msg::END_CALL, ok(&[0x10, 1, 0, 2]));
        let mut r = m.radio();

        // Nothing ringing.
        assert_eq!(r.accept_call(), error::INVALID_STATE);
        assert_eq!(r.reject_call(), error::INVALID_STATE);
        assert!(m.voice.payloads(voice::msg::ANSWER_CALL).is_empty());

        // The modem lists a ringing call 2: acceptCall answers it.
        m.voice.reply(
            voice::msg::GET_ALL_CALL_INFO,
            ok(&call_list(&[(2, cs::INCOMING, MT, "0612345678")])),
        );
        assert_eq!(r.accept_call(), error::NONE);
        assert_eq!(
            m.voice.payloads(voice::msg::ANSWER_CALL),
            vec![voice::call_id_request(2)]
        );
        assert_eq!(r.reject_call(), error::NONE);
        assert_eq!(
            m.voice.payloads(voice::msg::END_CALL),
            vec![voice::call_id_request(2)]
        );

        // hangup takes the index as is.
        assert_eq!(r.hangup(2), error::NONE);
        assert_eq!(r.hangup(0), error::INVALID_ARGUMENTS);
        assert_eq!(m.voice.payloads(voice::msg::END_CALL).len(), 2);

        // The modem refuses.
        m.voice.reply(
            voice::msg::END_CALL,
            fail(error_code::INVALID_ARGUMENT, &[]),
        );
        assert_eq!(r.hangup(5), error::MODEM_ERR);
        r.detach();
        assert_eq!(r.hangup(2), error::RADIO_NOT_AVAILABLE);
    }

    #[test]
    fn call_list_survives_a_modem_that_refuses_it() {
        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        m.voice.indicate(
            voice::msg::ALL_CALL_STATUS,
            &call_ind(&[(1, cs::CONVERSATION, MO, "123")]),
        );
        r.process(Svc::Voice);
        m.voice.reply(
            voice::msg::GET_ALL_CALL_INFO,
            fail(error_code::NOT_SUPPORTED, &[]),
        );
        let (e, calls) = r.current_calls();
        assert_eq!((e, calls.len()), (error::NONE, 1));
        // Calls end with the modem.
        r.callbacks().clear();
        r.detach();
        assert_eq!(r.callbacks().log().last(), Some(&Cb::CallState));
        assert_eq!(r.current_calls().0, error::RADIO_NOT_AVAILABLE);
    }

    /// Indications that arrive while a Voice request waits are applied with
    /// it, not left queued until the socket is readable again.
    #[test]
    fn indications_during_voice_requests_are_delivered() {
        let m = Modem::new();
        m.no_sim_online();
        m.voice.reply(voice::msg::DIAL_CALL, ok(&[0x10, 1, 0, 1]));
        m.voice.reply(voice::msg::END_CALL, ok(&[0x10, 1, 0, 1]));
        m.voice
            .reply(voice::msg::START_CONT_DTMF, ok(&[0x10, 1, 0, 1]));
        let mut r = m.radio();
        let status = |st: u8| {
            m.voice.indicate(
                voice::msg::ALL_CALL_STATUS,
                &call_ind(&[(1, st, MO, "0201234567")]),
            )
        };
        let list = |st: u8| {
            m.voice.reply(
                voice::msg::GET_ALL_CALL_INFO,
                ok(&call_list(&[(1, st, MO, "0201234567")])),
            )
        };

        // Dial: the first status comes before the response.
        r.callbacks().clear();
        status(cs::ORIGINATION);
        assert_eq!(r.dial("0201234567", 0), error::NONE);
        assert_eq!(r.callbacks().log(), vec![Cb::CallState]);

        // The list read by getCurrentCalls is newer than the indication
        // queued before it, and its change is reported too.
        r.callbacks().clear();
        status(cs::ALERTING);
        list(cs::CONVERSATION);
        let (e, calls) = r.current_calls();
        assert_eq!((e, calls[0].state), (error::NONE, 0));
        assert_eq!(r.callbacks().log(), vec![Cb::CallState; 2]);
        // No change, no callback.
        r.callbacks().clear();
        r.current_calls();
        assert!(r.callbacks().log().is_empty());

        // The far end hangs up during End Call: reported once.
        status(cs::END);
        assert_eq!(r.hangup(1), error::NONE);
        assert_eq!(r.callbacks().log(), vec![Cb::CallState]);
        r.process(Svc::Voice);
        assert_eq!(r.callbacks().log(), vec![Cb::CallState]);
    }

    #[test]
    fn hangup_waiting_foreground_and_held() {
        let m = Modem::new();
        m.no_sim_online();
        m.voice.reply(voice::msg::END_CALL, ok(&[0x10, 1, 0, 1]));
        let mut r = m.radio();
        let mut sent = 0;
        // The ids End Call was sent for since the last look.
        let mut ended = || {
            let p = m.voice.payloads(voice::msg::END_CALL);
            let new: Vec<u8> = p[sent..].iter().map(|p| *p.last().unwrap()).collect();
            sent = p.len();
            new
        };
        let list = |calls: &[(u8, u8, u8, &str)]| {
            m.voice
                .reply(voice::msg::GET_ALL_CALL_INFO, ok(&call_list(calls)))
        };

        assert_eq!(r.hangup_waiting_or_background(), error::INVALID_STATE);
        assert_eq!(r.hangup_foreground(), error::INVALID_STATE);
        assert!(ended().is_empty());

        // A ringing call rejected from the incoming call screen.
        list(&[(3, cs::INCOMING, MT, "0612345678")]);
        assert_eq!(r.hangup_waiting_or_background(), error::NONE);
        assert_eq!(ended(), vec![3]);

        // A waiting call goes first; active and held calls stay.
        list(&[
            (1, cs::HOLD, MO, "1"),
            (2, cs::CONVERSATION, MO, "2"),
            (4, cs::WAITING, MT, "4"),
        ]);
        assert_eq!(r.hangup_waiting_or_background(), error::NONE);
        assert_eq!(ended(), vec![4]);
        assert_eq!(r.hangup_foreground(), error::NONE);
        assert_eq!(ended(), vec![2]);

        // Only a held call.
        list(&[(1, cs::HOLD, MO, "1")]);
        assert_eq!(r.hangup_foreground(), error::INVALID_STATE);
        assert_eq!(r.hangup_waiting_or_background(), error::NONE);
        assert_eq!(ended(), vec![1]);

        // An active call alone isn't background.
        list(&[(1, cs::CONVERSATION, MO, "1")]);
        assert_eq!(r.hangup_waiting_or_background(), error::INVALID_STATE);
        // The modem's refusal comes through.
        m.voice
            .reply(voice::msg::END_CALL, fail(error_code::INTERNAL, &[]));
        assert_eq!(r.hangup_foreground(), error::MODEM_ERR);
    }

    #[test]
    fn failed_call_list_shows_no_stale_call() {
        let m = Modem::new();
        m.no_sim_online();
        m.voice.reply(voice::msg::END_CALL, ok(&[0x10, 1, 0, 1]));
        let mut r = m.radio();
        let up = call_list(&[(1, cs::CONVERSATION, MO, "123")]);
        let up_ind = call_ind(&[(1, cs::CONVERSATION, MO, "123")]);
        let list = |t: Vec<u8>| m.voice.reply(voice::msg::GET_ALL_CALL_INFO, t);

        // The modem refuses the list because there is no call (any more).
        for code in [error_code::OUT_OF_CALL, error_code::NO_ENTRY] {
            list(ok(&up));
            assert_eq!(r.current_calls().1.len(), 1);
            list(fail(code, &[]));
            r.callbacks().clear();
            assert_eq!(r.current_calls(), (error::NONE, vec![]));
            assert_eq!(r.callbacks().log(), vec![Cb::CallState]);
        }

        // Another refusal: an ended call isn't in the stand-in list, after
        // End Call...
        list(ok(&up));
        r.current_calls();
        list(fail(error_code::INTERNAL, &[]));
        assert_eq!(r.current_calls().1.len(), 1);
        r.callbacks().clear();
        assert_eq!(r.hangup(1), error::NONE);
        assert_eq!(r.callbacks().log(), vec![Cb::CallState]);
        assert_eq!(r.current_calls(), (error::NONE, vec![]));
        // ... or an END indication, even one that came with the refusal.
        m.voice.indicate(voice::msg::ALL_CALL_STATUS, &up_ind);
        r.process(Svc::Voice);
        assert_eq!(r.current_calls().1.len(), 1);
        m.voice.indicate(
            voice::msg::ALL_CALL_STATUS,
            &call_ind(&[(1, cs::END, MO, "123")]),
        );
        assert_eq!(r.current_calls(), (error::NONE, vec![]));

        // No answer at all: the error, so that Android asks again.
        m.voice.indicate(voice::msg::ALL_CALL_STATUS, &up_ind);
        r.process(Svc::Voice);
        m.voice.hold(voice::msg::GET_ALL_CALL_INFO);
        assert_eq!(r.current_calls(), (error::INTERNAL_ERR, vec![]));
        m.voice.release();

        // No indications: a refusal can't be covered by the last list.
        let m = Modem::new();
        m.no_sim_online();
        m.voice.reply(
            voice::msg::INDICATION_REGISTER,
            fail(error_code::NOT_SUPPORTED, &[]),
        );
        m.voice.reply(voice::msg::GET_ALL_CALL_INFO, ok(&up));
        let mut r = m.radio();
        m.voice.reply(
            voice::msg::GET_ALL_CALL_INFO,
            fail(error_code::INTERNAL, &[]),
        );
        assert_eq!(r.current_calls(), (error::MODEM_ERR, vec![]));
    }

    #[test]
    fn bad_remote_party_still_rings() {
        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        r.callbacks().clear();
        let mut t = vec![0x01, 8, 0, 1, 1, cs::INCOMING, 0, MT, 2, 0, 0];
        t.extend_from_slice(&[0x10, 4, 0, 1, 1, 0, 9]);
        m.voice.indicate(voice::msg::ALL_CALL_STATUS, &t);
        r.process(Svc::Voice);
        assert_eq!(r.callbacks().log(), vec![Cb::CallState]);
        m.voice.reply(voice::msg::ANSWER_CALL, ok(&[0x10, 1, 0, 1]));
        m.voice.reply(
            voice::msg::GET_ALL_CALL_INFO,
            fail(error_code::INTERNAL, &[]),
        );
        assert_eq!(r.accept_call(), error::NONE);
    }

    #[test]
    fn dtmf_goes_to_the_active_call() {
        let m = Modem::new();
        m.no_sim_online();
        for id in [
            voice::msg::START_CONT_DTMF,
            voice::msg::STOP_CONT_DTMF,
            voice::msg::BURST_DTMF,
        ] {
            m.voice.reply(id, ok(&[0x10, 1, 0, 1]));
        }
        let mut r = m.radio();
        assert_eq!(r.start_dtmf("5"), error::INVALID_STATE);
        m.voice.reply(
            voice::msg::GET_ALL_CALL_INFO,
            ok(&call_list(&[(1, cs::CONVERSATION, MO, "123")])),
        );
        assert_eq!(r.start_dtmf("5"), error::NONE);
        assert_eq!(r.stop_dtmf(), error::NONE);
        assert_eq!(r.burst_dtmf("1#"), error::NONE);
        assert_eq!(r.start_dtmf("55"), error::INVALID_ARGUMENTS);
        assert_eq!(r.burst_dtmf("x"), error::INVALID_ARGUMENTS);
        assert_eq!(
            m.voice.payloads(voice::msg::START_CONT_DTMF),
            vec![voice::start_dtmf_request(1, '5')]
        );
        assert_eq!(
            m.voice.payloads(voice::msg::BURST_DTMF),
            vec![voice::burst_dtmf_request(1, "1#").unwrap()]
        );
    }
}

#[cfg(test)]
mod data_tests {
    use super::*;
    use crate::data::{DataSetup, DEFAULT_EP, GATE_POLL, GATE_PROP, PROVISIONED_PROP, SIM_PROP};
    use crate::testutil::*;
    use qmi::error_code;
    use qmi::wds::{self, ip_family, StartNetwork};
    use ril_core::data::protocol;
    use std::rc::Rc;

    /// Get Current Settings with an IPv4 and an IPv6 address (RFC 5737
    /// and 3849 documentation addresses).
    fn settings() -> Vec<u8> {
        let mut v = Vec::new();
        let a4 = |v: &mut Vec<u8>, t: u8, a: [u8; 4]| {
            v.extend_from_slice(&[t, 4, 0]);
            v.extend_from_slice(&u32::from_be_bytes(a).to_le_bytes());
        };
        a4(&mut v, 0x15, [192, 0, 2, 53]);
        a4(&mut v, 0x1e, [192, 0, 2, 10]);
        a4(&mut v, 0x20, [192, 0, 2, 9]);
        a4(&mut v, 0x21, [255, 255, 255, 252]);
        let a6 = "2001:db8::10"
            .parse::<std::net::Ipv6Addr>()
            .unwrap()
            .octets();
        v.extend_from_slice(&[0x25, 17, 0]);
        v.extend_from_slice(&a6);
        v.push(64);
        v.extend_from_slice(&[0x29, 4, 0, 0xdc, 0x05, 0, 0]);
        v
    }

    const V4: &str = "192.0.2.10/30";
    const V6: &str = "2001:db8::10/64";

    /// The link of `mux` as [`settings`] has it, with these addresses.
    fn created(parent: &str, mux: u8, addresses: &[&str]) -> LinkOp {
        LinkOp::Create {
            name: crate::data::ifname(mux),
            parent: parent.into(),
            mux,
            mtu: Some(1500),
            addresses: addresses.iter().map(|a| a.to_string()).collect(),
        }
    }

    fn profile(proto: i32) -> DataProfile {
        DataProfile {
            profile_id: 0,
            apn: "internet".into(),
            protocol: proto,
            roaming_protocol: proto,
            ..Default::default()
        }
    }

    /// EF ICCID of two made-up SIMs, 8931 4400 0000 0000 0001 and ...02.
    const SIM_A: [u8; 10] = [0x98, 0x13, 0x44, 0, 0, 0, 0, 0, 0, 0x10];
    const SIM_B: [u8; 10] = [0x98, 0x13, 0x44, 0, 0, 0, 0, 0, 0, 0x20];

    /// The modem answers the next EF ICCID read with `ef`.
    fn set_iccid(m: &Modem, ef: &[u8]) {
        let mut c = vec![0x11, ef.len() as u8 + 2, 0, ef.len() as u8, 0];
        c.extend_from_slice(ef);
        m.uim.reply(uim::msg::READ_TRANSPARENT, ok(&c));
    }

    /// The card status changes to `app` (`None`: removed).
    fn card(m: &Modem, r: &mut Radio<MockT, Recorder>, app: Option<AppSpec>) {
        m.uim.indicate(uim::msg::CARD_STATUS, &card_status_tlv(app));
        r.process(Svc::Uim);
    }

    /// Android reports the mobile data switch.
    fn reports(r: &mut Radio<MockT, Recorder>, on: &[bool]) {
        for &on in on {
            r.set_user_data_enabled(on);
        }
    }

    /// Someone turns the mobile data switch off and on; it was on.
    fn switch_on(r: &mut Radio<MockT, Recorder>) {
        reports(r, &[true, false, true]);
    }

    /// A ready-SIM radio with the data platform and the image's property;
    /// the mobile data switch turned on if `open`, else off.
    fn setup(open: bool) -> (Modem, Rc<DataSim>, Radio<MockT, Recorder>) {
        let m = Modem::new();
        m.no_sim_online();
        m.uim.reply(
            uim::msg::GET_CARD_STATUS,
            ok(&card_status_tlv(Some(USIM_READY))),
        );
        set_iccid(&m, &SIM_A);
        let d = DataSim::new(settings());
        d.set_prop(GATE_PROP, "1");
        let mut r = m.radio();
        r.set_data_platform(d.platform());
        r.set_user_data_enabled(false);
        if open {
            switch_on(&mut r);
            // As if that was a while ago: the next check is due at once.
            r.data.gate_next = None;
        }
        (m, d, r)
    }

    /// The service loop's gate check at `now`, with its teardowns.
    fn check_gate(r: &mut Radio<MockT, Recorder>, now: Instant) {
        r.check_data_gate(now);
        for t in r.take_ending() {
            t.run();
        }
    }

    /// Sets up a call; whether the gate refused it. Never a `RadioError`:
    /// Android would mark the APN as permanently failed.
    fn set_up_is_refused(r: &mut Radio<MockT, Recorder>) -> bool {
        let (e, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(e, error::NONE);
        res.cause == cause::DATA_SETTINGS_DISABLED
    }

    /// After a wipe: the property is 1, the switch off.
    #[test]
    fn switch_decides() {
        let (_m, d, mut r) = setup(false);
        assert!(set_up_is_refused(&mut r));
        r.set_user_data_enabled(false);
        assert!(set_up_is_refused(&mut r));
        // Off to on can be Android's doing, see below.
        r.set_user_data_enabled(true);
        assert!(set_up_is_refused(&mut r));
        r.set_user_data_enabled(false);
        assert!(set_up_is_refused(&mut r));
        assert!(d.wds.borrow().is_empty());
        r.set_user_data_enabled(true);
        assert!(!set_up_is_refused(&mut r));
        r.set_user_data_enabled(false);
        assert!(set_up_is_refused(&mut r));
        // Chosen for this SIM already: once is enough from now on.
        r.set_user_data_enabled(true);
        assert!(!set_up_is_refused(&mut r));
    }

    /// A radio with SIM B in, which nobody allowed; SIM A is.
    fn other_sim() -> (Modem, Rc<DataSim>, Radio<MockT, Recorder>) {
        let (m, d, mut r) = setup(true);
        card(&m, &mut r, None);
        set_iccid(&m, &SIM_B);
        card(&m, &mut r, Some(USIM_READY));
        (m, d, r)
    }

    /// What Android sends by itself with another SIM in, per place in
    /// `DataSettingsManager` (frameworks/opt/telephony).
    #[test]
    fn android_alone_never_allows_a_sim() {
        for seq in [
            // Boot and phone process start: initialized, service bound,
            // SIM_LOADED; one setting for all SIMs.
            &[true, true, true][..],
            // The same, with the default or the old SIM's setting until the
            // subscription is known.
            &[false, false, true],
            &[false, true, true],
            &[true, true, false],
            // SIM insert or swap: SIM_LOADED.
            &[true],
            &[false, true],
            // The setup wizard ends with the setting left on: provisioning
            // data off, then the setting.
            &[false, false, false, true],
        ] {
            let (_m, d, mut r) = other_sim();
            reports(&mut r, seq);
            assert!(set_up_is_refused(&mut r), "{seq:?}");
            // The switch was off before the swap.
            let (_m, _d, mut r) = other_sim();
            r.set_user_data_enabled(false);
            r.data_client_connected();
            reports(&mut r, seq);
            assert!(set_up_is_refused(&mut r), "off, {seq:?}");
            assert!(d.wds.borrow().is_empty());
        }
    }

    /// Reports from before an event that makes Android report by itself
    /// don't count after it, wherever it falls in a toggle.
    #[test]
    fn a_choice_does_not_span_a_sim_load_or_restart() {
        type Step = fn(&Modem, &mut Radio<MockT, Recorder>);
        let steps: [(&str, Step); 6] = [
            ("SIM out and in", |m, r| {
                card(m, r, None);
                card(m, r, Some(USIM_READY));
            }),
            ("SIM loaded: PIN entered", |m, r| {
                card(m, r, Some(USIM_PIN));
                card(m, r, Some(USIM_READY));
            }),
            ("swapped, no removal seen", |m, r| {
                set_iccid(m, &SIM_A);
                card(m, r, Some(USIM_READY));
                set_iccid(m, &SIM_B);
                card(m, r, Some(USIM_READY));
            }),
            ("phone process restart", |_, r| r.data_client_connected()),
            ("modem restart", |m, r| {
                r.detach();
                r.attach(m.clients());
            }),
            ("ICCID unreadable for a while", |m, r| {
                m.uim.reply(uim::msg::READ_TRANSPARENT, fail(3, &[]));
                card(m, r, Some(USIM_READY));
                set_iccid(m, &SIM_B);
                card(m, r, Some(USIM_READY));
            }),
        ];
        for (name, step) in steps {
            for (before, after) in [
                (&[true, false][..], &[true][..]),
                (&[true], &[false, true]),
                (&[], &[false, true]),
            ] {
                let (m, _d, mut r) = other_sim();
                reports(&mut r, before);
                step(&m, &mut r);
                reports(&mut r, after);
                assert!(
                    set_up_is_refused(&mut r),
                    "{name}: {before:?} then {after:?}"
                );
                // Someone toggles once more.
                reports(&mut r, &[false, true]);
                assert!(!set_up_is_refused(&mut r), "{name}");
            }
        }
    }

    /// The SIM is identified late: what came before doesn't count.
    #[test]
    fn toggles_before_the_sim_is_known_do_not_count() {
        let (m, _d, mut r) = setup(true);
        card(&m, &mut r, None);
        m.uim.reply(uim::msg::READ_TRANSPARENT, fail(3, &[]));
        card(&m, &mut r, Some(USIM_READY));
        switch_on(&mut r);
        assert_eq!(r.data_gate(), Err(Closed::NoSim));
        set_iccid(&m, &SIM_B);
        card(&m, &mut r, Some(USIM_READY));
        assert_eq!(r.data_gate(), Err(Closed::OtherSim));
        reports(&mut r, &[false, true]);
        assert_eq!(r.data_gate(), Err(Closed::OtherSim));
    }

    /// The modem's status for the removal was missed: the new SIM is
    /// recognized by its ICCID, and the calls of the old one end.
    #[test]
    fn swap_without_a_removal_seen_closes_the_gate() {
        let (m, _d, mut r) = setup(true);
        r.setup_data_call(&profile(protocol::IP));
        let epoch = r.data.epoch();
        set_iccid(&m, &SIM_B);
        card(&m, &mut r, Some(USIM_READY));
        assert_ne!(r.data.epoch(), epoch);
        assert_eq!(r.data_gate(), Err(Closed::OtherSim));
        check_gate(&mut r, Instant::now());
        assert!(r.data_call_list().is_empty());
    }

    /// [`setup`] with the switch turned on, but the modem answering UIM
    /// Register Events with `answer` (`None`: not at all).
    fn without_card_events(
        answer: Option<Vec<u8>>,
    ) -> (Modem, Rc<DataSim>, Radio<MockT, Recorder>) {
        let (m, d, mut r) = setup(true);
        match answer {
            Some(a) => m.uim.reply(uim::msg::REGISTER_EVENTS, a),
            None => m.uim.hold(uim::msg::REGISTER_EVENTS),
        }
        r.detach();
        r.attach(m.clients());
        (m, d, r)
    }

    /// No data before the modem confirmed that it reports card events: a
    /// swap would go unnoticed.
    #[test]
    fn no_card_events_no_data() {
        for answer in [
            Some(fail(3, &[])),
            None,
            // Accepted, but only other events.
            Some(ok(&[0x10, 4, 0, 4, 0, 0, 0])),
        ] {
            let (m, d, mut r) = without_card_events(answer);
            assert_eq!(r.data_gate(), Err(Closed::NoCardEvents));
            let (_, res) = r.setup_data_call(&profile(protocol::IP));
            assert_eq!(
                (res.cause, res.suggested_retry_ms),
                (cause::DATA_SETTINGS_DISABLED, 10_000)
            );
            assert!(d.wds.borrow().is_empty());

            // The modem comes round, with the SIM swapped meanwhile.
            m.uim.release();
            m.uim
                .reply(uim::msg::REGISTER_EVENTS, ok(&[0x10, 4, 0, 1, 0, 0, 0]));
            let due = r.card_retry_due().unwrap();
            let n = m.uim.payloads(uim::msg::REGISTER_EVENTS).len();
            r.retry_card(due - Duration::from_millis(1));
            assert_eq!(m.uim.payloads(uim::msg::REGISTER_EVENTS).len(), n);
            set_iccid(&m, &SIM_B);
            r.retry_card(due);
            assert_eq!(r.card_retry_due(), None);
            assert_eq!(r.data_gate(), Err(Closed::OtherSim));
            set_iccid(&m, &SIM_A);
            card(&m, &mut r, Some(USIM_READY));
            assert!(!set_up_is_refused(&mut r));
        }
    }

    #[test]
    fn card_events_confirmed_but_no_status_is_retried() {
        let (m, _d, mut r) = setup(true);
        r.detach();
        m.uim.reply_once(uim::msg::GET_CARD_STATUS, fail(3, &[]));
        r.attach(m.clients());
        assert!(set_up_is_refused(&mut r));
        r.retry_card(r.card_retry_due().unwrap());
        assert!(!set_up_is_refused(&mut r));
    }

    /// Runs the card retries until none is planned soon; how many ran.
    fn run_card_retries(r: &mut Radio<MockT, Recorder>) -> u32 {
        let mut n = 0;
        while r.card_retry_soon() {
            let at = r.card_retry_due().unwrap();
            n += 1;
            assert!(n < 100, "endless");
            r.retry_card(at);
        }
        n
    }

    #[test]
    fn card_events_are_asked_for_slowly_in_the_end() {
        let (m, _d, mut r) = without_card_events(Some(fail(3, &[])));
        assert_eq!(run_card_retries(&mut r), modem::POWER_RETRIES);
        let (_, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(
            (res.cause, res.suggested_retry_ms),
            (cause::DATA_SETTINGS_DISABLED, -1)
        );
        // Slowly, again and again.
        for _ in 0..3 {
            let due = r.card_retry_due().unwrap();
            assert!(due > Instant::now() + CARD_EVENTS_SLOW_RETRY - Duration::from_secs(60));
            r.retry_card(due);
        }
        // A late yes opens the gate.
        m.uim.reply(uim::msg::REGISTER_EVENTS, ok(&[]));
        r.retry_card(r.card_retry_due().unwrap());
        assert_eq!(r.card_retry_due(), None);
        assert!(!set_up_is_refused(&mut r));
        // A modem restart starts over.
        r.detach();
        assert_eq!(r.card_retry_due(), None);
    }

    /// A card status indication ends the slow retries: asked again within
    /// seconds, but a burst of them doesn't put it off.
    #[test]
    fn card_status_asks_for_card_events_again() {
        let (m, _d, mut r) = without_card_events(Some(fail(3, &[])));
        run_card_retries(&mut r);
        let n = m.uim.payloads(uim::msg::REGISTER_EVENTS).len();
        card(&m, &mut r, Some(USIM_READY));
        let due = r.card_retry_due().unwrap();
        assert!(due <= Instant::now() + Duration::from_secs(1));
        card(&m, &mut r, Some(USIM_READY));
        assert_eq!(r.card_retry_due(), Some(due));
        assert_eq!(m.uim.payloads(uim::msg::REGISTER_EVENTS).len(), n);
        m.uim.reply(uim::msg::REGISTER_EVENTS, ok(&[]));
        r.retry_card(due);
        assert!(!set_up_is_refused(&mut r));
    }

    /// The wait counts from the end of the request: one that takes longer
    /// (a timeout) isn't followed by the next at once.
    #[test]
    fn card_events_retry_waits_after_a_slow_request() {
        let (_m, _d, mut r) = without_card_events(None);
        let before = Instant::now() - TIMEOUT;
        r.card_events_retry = Some(Retry {
            attempt: 0,
            at: before,
        });
        r.retry_card(before);
        let due = r.card_retry_due().unwrap();
        assert!(due > Instant::now() + Duration::from_secs(1));
    }

    /// A swap nothing was reported of at all is seen at the next setup.
    #[test]
    fn setup_reads_the_iccid_first() {
        let (m, d, mut r) = setup(true);
        set_iccid(&m, &SIM_B);
        assert_eq!(r.data_gate(), Ok(()), "not noticed yet");
        assert!(set_up_is_refused(&mut r));
        assert_eq!(r.data.gate_logged, Some(Closed::OtherSim));
        assert!(d.wds.borrow().is_empty());
        // Refused by what is known already: no read.
        let n = m.uim.payloads(uim::msg::READ_TRANSPARENT).len();
        assert!(set_up_is_refused(&mut r));
        assert_eq!(m.uim.payloads(uim::msg::READ_TRANSPARENT).len(), n);
    }

    /// An approved SIM whose ICCID read fails once (a timeout, or twice an
    /// error) is back by itself, without a card status or the switch.
    #[test]
    fn failed_iccid_read_is_retried() {
        for timeout in [false, true] {
            let (m, _d, mut r) = setup(true);
            let watch = r.data_watch();
            if timeout {
                m.uim.hold(uim::msg::READ_TRANSPARENT);
            } else {
                m.uim.reply(uim::msg::READ_TRANSPARENT, fail(3, &[]));
            }
            let (_, res) = r.setup_data_call(&profile(protocol::IP));
            assert_eq!(
                (res.cause, res.suggested_retry_ms),
                (cause::DATA_SETTINGS_DISABLED, 10_000)
            );
            assert_eq!(r.data_gate(), Err(Closed::NoSim));
            assert_ne!(r.data_watch(), watch, "the service loop must wake");
            m.uim.release();
            set_iccid(&m, &SIM_A);
            r.retry_card(r.card_retry_due().unwrap());
            assert_eq!(r.card_retry_due(), None);
            assert!(!set_up_is_refused(&mut r));
        }
    }

    #[test]
    fn iccid_retries_end_and_start_over_with_the_card() {
        let (m, _d, mut r) = setup(true);
        m.uim.reply(uim::msg::READ_TRANSPARENT, fail(3, &[]));
        card(&m, &mut r, Some(USIM_READY));
        assert_eq!(run_card_retries(&mut r), modem::POWER_RETRIES);
        // Android asking again reads once (twice, as the modem answers an
        // error), and doesn't start them again.
        for _ in 0..2 {
            let n = m.uim.payloads(uim::msg::READ_TRANSPARENT).len();
            let (_, res) = r.setup_data_call(&profile(protocol::IP));
            assert_eq!(res.suggested_retry_ms, -1);
            assert_eq!(m.uim.payloads(uim::msg::READ_TRANSPARENT).len(), n + 2);
            assert_eq!(r.card_retry_due(), None);
        }
        // Not with the switch off.
        let n = m.uim.payloads(uim::msg::READ_TRANSPARENT).len();
        r.set_user_data_enabled(false);
        assert!(set_up_is_refused(&mut r));
        assert_eq!(m.uim.payloads(uim::msg::READ_TRANSPARENT).len(), n);
        // The next status does; no card, nothing to read.
        card(&m, &mut r, Some(USIM_READY));
        assert!(r.card_retry_due().is_some());
        card(&m, &mut r, None);
        assert_eq!(r.card_retry_due(), None);
    }

    /// After the last retry, a setup finds the allowed SIM again with one
    /// read; another SIM stays refused.
    #[test]
    fn setup_reads_the_iccid_after_the_last_retry() {
        for (ef, refused) in [(&SIM_A, false), (&SIM_B, true)] {
            let (m, _d, mut r) = setup(true);
            m.uim.reply(uim::msg::READ_TRANSPARENT, fail(3, &[]));
            card(&m, &mut r, Some(USIM_READY));
            run_card_retries(&mut r);
            set_iccid(&m, ef);
            let n = m.uim.payloads(uim::msg::READ_TRANSPARENT).len();
            assert_eq!(set_up_is_refused(&mut r), refused);
            assert_eq!(m.uim.payloads(uim::msg::READ_TRANSPARENT).len(), n + 1);
        }
    }

    /// The SIM found by a retry is another one: still refused.
    #[test]
    fn iccid_retry_finding_another_sim_stays_closed() {
        let (m, _d, mut r) = setup(true);
        m.uim.reply(uim::msg::READ_TRANSPARENT, fail(3, &[]));
        card(&m, &mut r, Some(USIM_READY));
        set_iccid(&m, &SIM_B);
        let names = m.nas.payloads(nas::msg::GET_OPERATOR_NAME).len();
        r.retry_card(r.card_retry_due().unwrap());
        assert_eq!(r.data_gate(), Err(Closed::OtherSim));
        assert_eq!(
            m.nas.payloads(nas::msg::GET_OPERATOR_NAME).len(),
            names + 1,
            "the new SIM's provider name is asked for"
        );
    }

    /// A setup on its way while a card status is being looked into: the
    /// network isn't started, whatever the ICCID turns out to be.
    #[test]
    fn iccid_check_under_way_stops_a_setup() {
        let (m, d, mut r) = setup(true);
        let s = r
            .begin_setup_data_call(&profile(protocol::IP))
            .ok()
            .unwrap();
        assert!(!s.sim_unchecked.load(Ordering::SeqCst));
        // The setup runs while the read waits for its answer.
        let out = Rc::new(std::cell::RefCell::new(None));
        let o = out.clone();
        m.uim.hold(uim::msg::READ_TRANSPARENT);
        m.uim
            .indicate(uim::msg::CARD_STATUS, &card_status_tlv(Some(USIM_READY)));
        let u = m.uim.clone();
        m.uim.on_idle(move || {
            *o.borrow_mut() = Some(s.run());
            u.release();
        });
        r.process(Svc::Uim);
        let out = out.borrow_mut().take().expect("ran during the read");
        assert!(!d.wds_svc(0).sent_ids().contains(&wds::msg::START_NETWORK));
        let (_, res) = r.finish_setup_data_call(out);
        assert_eq!(res.cause, cause::DATA_SETTINGS_DISABLED);
        // The same SIM after all.
        assert!(!r.data.sim_unchecked.load(Ordering::SeqCst));
        assert!(!set_up_is_refused(&mut r));
    }

    /// Before setup is finished one `svc data enable` gives on, off, on:
    /// the setting, the provisioning value at SIM_LOADED, and the setting
    /// when setup ends.
    #[test]
    fn reports_before_setup_is_finished_do_not_count() {
        let (_m, d, mut r) = other_sim();
        for (before, after) in [
            (&[true, false][..], &[true][..]),
            (&[true, false, true], &[true]),
            (&[true], &[false, true]),
        ] {
            d.props.lock().unwrap().remove(PROVISIONED_PROP);
            reports(&mut r, before);
            d.set_prop(PROVISIONED_PROP, "1");
            reports(&mut r, after);
            assert!(set_up_is_refused(&mut r), "{before:?} then {after:?}");
        }
        reports(&mut r, &[false, true]);
        assert!(!set_up_is_refused(&mut r));
    }

    /// One failed ICCID read is repeated at once and changes nothing.
    #[test]
    fn iccid_read_is_tried_twice() {
        let (m, _d, mut r) = setup(true);
        m.uim.reply_once(uim::msg::READ_TRANSPARENT, fail(3, &[]));
        card(&m, &mut r, Some(USIM_PIN));
        assert_eq!(r.data_gate(), Ok(()));
    }

    /// Off in Android: no new call at once; what Android leaves up (an
    /// unmetered APN) ends after the time it gets.
    #[test]
    fn switch_off_ends_calls_android_leaves() {
        let (_m, _d, mut r) = setup(true);
        r.setup_data_call(&profile(protocol::IP));
        let before = r.data_watch();
        r.set_user_data_enabled(false);
        assert_ne!(r.data_watch(), before, "the service loop must wake");
        let now = Instant::now();
        check_gate(&mut r, now);
        assert_eq!(r.data_call_list().len(), 1);
        check_gate(&mut r, now + GATE_POLL);
        assert!(r.data_call_list().is_empty());
    }

    /// What Android is told per reason, and that only a refusal the switch
    /// can't end names a time.
    #[test]
    fn refusals_name_cause_and_retry_time() {
        let (m, d, mut r) = setup(true);
        let refusal = |r: &mut Radio<MockT, Recorder>| {
            let (e, res) = r.setup_data_call(&profile(protocol::IP));
            assert_eq!((e, res.cause), (error::NONE, cause::DATA_SETTINGS_DISABLED));
            (r.data.gate_logged.unwrap(), res.suggested_retry_ms)
        };
        d.set_prop(GATE_PROP, "0");
        assert_eq!(refusal(&mut r), (Closed::Property, 10_000));
        d.set_prop(GATE_PROP, "1");
        r.set_user_data_enabled(false);
        assert_eq!(refusal(&mut r), (Closed::SwitchOff, -1));
        r.set_user_data_enabled(true);
        card(&m, &mut r, None);
        assert_eq!(refusal(&mut r), (Closed::NoSim, 10_000));
        set_iccid(&m, &SIM_B);
        card(&m, &mut r, Some(USIM_READY));
        assert_eq!(refusal(&mut r), (Closed::OtherSim, -1));
        // A new service: Android hasn't called it yet.
        let mut r = m.radio();
        r.set_data_platform(d.platform());
        assert_eq!(refusal(&mut r), (Closed::NotTold, 10_000));
        assert!(d.wds.borrow().is_empty());
    }

    /// A reboot or a crash of this service: Android reports the switch as
    /// on without anyone touching it. Good for the same SIM only.
    #[test]
    fn restart_keeps_the_permission_for_the_same_sim() {
        let (m, d, _) = setup(true);
        let restart = || {
            let mut r = m.radio();
            r.set_data_platform(d.platform());
            r.set_user_data_enabled(true);
            r
        };
        assert!(!set_up_is_refused(&mut restart()));
        set_iccid(&m, &SIM_B);
        let mut r = restart();
        assert!(set_up_is_refused(&mut r));
        // Repeated by Android at SIM_LOADED: still nobody's choice.
        r.set_user_data_enabled(true);
        assert!(set_up_is_refused(&mut r));
        switch_on(&mut r);
        assert!(!set_up_is_refused(&mut r));
        // The choice moved to SIM B.
        set_iccid(&m, &SIM_A);
        assert!(set_up_is_refused(&mut restart()));
        // Never chosen on this /data (an update with the switch on).
        d.props.lock().unwrap().remove(SIM_PROP);
        assert!(set_up_is_refused(&mut restart()));
    }

    fn approval_ids() -> (String, String) {
        (
            crate::data::sim_id("89314400000000000001"),
            crate::data::sim_id("89314400000000000002"),
        )
    }

    /// A person's approval for the SIM that is in allows it with the
    /// switch just on, no off and on.
    #[test]
    fn approval_allows_the_new_sim() {
        use crate::data::{APPROVE_PROP, NEEDED_PROP};
        let (_a, b) = approval_ids();
        let (_m, d, mut r) = other_sim();
        assert!(set_up_is_refused(&mut r));
        // The refusal says which SIM waits for an approval.
        assert_eq!(d.props.lock().unwrap()[NEEDED_PROP], b);
        d.set_prop(APPROVE_PROP, &b);
        assert!(!set_up_is_refused(&mut r));
        let p = d.props.lock().unwrap();
        assert_eq!(p[SIM_PROP], b);
        assert_eq!(p[APPROVE_PROP], "");
        assert_eq!(p[NEEDED_PROP], "");
    }

    /// The approval alone never opens the gate: not for another SIM, not
    /// with the switch off, not before setup is finished, not empty, not
    /// after the SIM changed.
    #[test]
    fn approval_that_does_not_count() {
        use crate::data::APPROVE_PROP;
        let (a, b) = approval_ids();
        // For the SIM that was in before.
        let (_m, d, mut r) = other_sim();
        d.set_prop(APPROVE_PROP, &a);
        assert!(set_up_is_refused(&mut r));
        // Garbage and empty.
        d.set_prop(APPROVE_PROP, "ffffffff");
        assert!(set_up_is_refused(&mut r));
        d.set_prop(APPROVE_PROP, "");
        assert!(set_up_is_refused(&mut r));
        // Switch off: still refused, and the approval is void.
        let (_m, d, mut r) = other_sim();
        r.set_user_data_enabled(false);
        d.set_prop(APPROVE_PROP, &b);
        r.set_user_data_enabled(false);
        assert!(set_up_is_refused(&mut r));
        assert_eq!(d.props.lock().unwrap()[APPROVE_PROP], "");
        // Setup not finished.
        let (_m, d, mut r) = other_sim();
        d.props.lock().unwrap().remove(PROVISIONED_PROP);
        d.set_prop(APPROVE_PROP, &b);
        assert!(set_up_is_refused(&mut r));
        // Data property off.
        let (_m, d, mut r) = other_sim();
        d.set_prop(GATE_PROP, "0");
        d.set_prop(APPROVE_PROP, &b);
        assert!(set_up_is_refused(&mut r));
        // Not before a SIM is identified.
        let (m, d, mut r) = other_sim();
        card(&m, &mut r, None);
        d.set_prop(APPROVE_PROP, &b);
        assert!(set_up_is_refused(&mut r));
    }

    /// An approval written while the switch is off (or setup unfinished)
    /// doesn't count when the switch is turned on later.
    #[test]
    fn approval_written_while_off_is_void() {
        use crate::data::APPROVE_PROP;
        let (_a, b) = approval_ids();
        let (_m, d, mut r) = other_sim();
        r.set_user_data_enabled(false);
        d.set_prop(APPROVE_PROP, &b);
        r.set_user_data_enabled(true);
        assert!(set_up_is_refused(&mut r));
        assert_eq!(d.props.lock().unwrap()[APPROVE_PROP], "");
        // Written while on and then the switch goes off: void too.
        d.set_prop(APPROVE_PROP, &b);
        reports(&mut r, &[false]);
        assert_eq!(d.props.lock().unwrap()[APPROVE_PROP], "");
        // Written before setup was finished: gone when it is seen.
        let (_m, d, mut r) = other_sim();
        d.props.lock().unwrap().remove(PROVISIONED_PROP);
        d.set_prop(APPROVE_PROP, &b);
        assert!(set_up_is_refused(&mut r));
        assert_eq!(d.props.lock().unwrap()[APPROVE_PROP], "");
        d.set_prop(PROVISIONED_PROP, "1");
        assert!(set_up_is_refused(&mut r));
    }

    /// The writer procedure: the switch on first (refused, the need is
    /// published), then the approval, then a retry with no toggling.
    #[test]
    fn approval_writer_procedure() {
        use crate::data::{APPROVE_PROP, NEEDED_PROP};
        let (_a, b) = approval_ids();
        let (_m, d, mut r) = other_sim();
        r.set_user_data_enabled(false);
        reports(&mut r, &[true]);
        assert!(set_up_is_refused(&mut r));
        let need = d.props.lock().unwrap()[NEEDED_PROP].clone();
        assert_eq!(need, b);
        d.set_prop(APPROVE_PROP, &need);
        // Android repeating the report, or its retry, takes it.
        r.set_user_data_enabled(true);
        assert!(!set_up_is_refused(&mut r));
        assert_eq!(d.props.lock().unwrap()[SIM_PROP], b);
    }

    /// If the approval can't be cleared it doesn't count, and no approval
    /// survives a SIM swap meanwhile.
    #[test]
    fn approval_refused_when_it_cannot_be_cleared() {
        use crate::data::APPROVE_PROP;
        let (_a, b) = approval_ids();
        let fail = format!("__fail_set:{APPROVE_PROP}");
        let (m, d, mut r) = other_sim();
        d.set_prop(&fail, "1");
        d.set_prop(APPROVE_PROP, &b);
        assert!(set_up_is_refused(&mut r));
        assert_ne!(d.props.lock().unwrap().get(SIM_PROP), Some(&b));
        // The SIM changes while clearing fails: the old approval stays in
        // the property, but back on B it must not count once clearing works.
        card(&m, &mut r, None);
        set_iccid(&m, &SIM_A);
        card(&m, &mut r, Some(USIM_READY));
        card(&m, &mut r, None);
        set_iccid(&m, &SIM_B);
        card(&m, &mut r, Some(USIM_READY));
        assert_eq!(d.props.lock().unwrap()[APPROVE_PROP], b);
        assert!(set_up_is_refused(&mut r));
        d.props.lock().unwrap().remove(&fail);
        assert!(set_up_is_refused(&mut r));
        assert_eq!(d.props.lock().unwrap()[APPROVE_PROP], "");
    }

    /// An approval given for SIM B is gone when the SIM changes: A and
    /// then B again need a new one.
    #[test]
    fn approval_does_not_outlive_the_sim() {
        use crate::data::APPROVE_PROP;
        let (a, b) = approval_ids();
        let (m, d, mut r) = other_sim();
        d.set_prop(APPROVE_PROP, &b);
        card(&m, &mut r, None);
        assert_eq!(d.props.lock().unwrap()[APPROVE_PROP], "");
        set_iccid(&m, &SIM_A);
        card(&m, &mut r, Some(USIM_READY));
        set_iccid(&m, &SIM_B);
        card(&m, &mut r, None);
        card(&m, &mut r, Some(USIM_READY));
        let _ = a;
        assert!(set_up_is_refused(&mut r));
    }

    /// Used once: after the data property is forced to 0 and back,
    /// or the SIM allowed meanwhile moved on, an old approval is gone.
    #[test]
    fn approval_is_used_up() {
        use crate::data::APPROVE_PROP;
        let (_a, b) = approval_ids();
        let (m, d, mut r) = other_sim();
        d.set_prop(APPROVE_PROP, &b);
        assert!(!set_up_is_refused(&mut r));
        // SIM A back: not allowed by that approval.
        card(&m, &mut r, None);
        set_iccid(&m, &SIM_A);
        card(&m, &mut r, Some(USIM_READY));
        // A was allowed before B took over the permission: refused.
        reports(&mut r, &[true]);
        assert!(set_up_is_refused(&mut r));
    }

    #[test]
    fn stored_sim_is_not_the_iccid() {
        let (_m, d, _r) = setup(true);
        let id = d.props.lock().unwrap()[SIM_PROP].clone();
        assert_eq!(id, crate::data::sim_id("89314400000000000001"));
        assert_eq!(id.len(), 8);
        assert_ne!(id, crate::data::sim_id("89314400000000000002"));
    }

    #[test]
    fn clearing_the_gate_ends_calls() {
        let (_m, d, mut r) = setup(true);
        let t0 = Instant::now();
        assert!(r.data_gate_due(t0).is_none(), "no polling without a call");
        r.setup_data_call(&profile(protocol::IPV4V6));
        assert_eq!(r.data_gate_due(t0), Some(t0));
        r.callbacks().clear();
        check_gate(&mut r, t0);
        assert_eq!(r.data_call_list().len(), 1);
        assert_eq!(r.data_gate_due(t0), Some(t0 + crate::data::GATE_POLL));

        d.set_prop(GATE_PROP, "0");
        // Not due yet, then due.
        check_gate(&mut r, t0 + Duration::from_millis(1));
        assert_eq!(r.data_call_list().len(), 1);
        check_gate(&mut r, t0 + crate::data::GATE_POLL);
        assert!(r.data_call_list().is_empty());
        assert_eq!(r.callbacks().log(), vec![Cb::DataCalls(vec![])]);
        for n in 0..2 {
            assert_eq!(
                d.wds_svc(n).last(wds::msg::STOP_NETWORK).1,
                wds::stop_network_request(0x100 + n as u32)
            );
        }
        assert_eq!(
            d.link_ops().last(),
            Some(&LinkOp::Delete("rmnet_data0".into()))
        );
        assert!(r.data_gate_due(t0).is_none());
        assert!(set_up_is_refused(&mut r));
        d.set_prop(GATE_PROP, "1");
        assert!(!set_up_is_refused(&mut r));
    }

    /// The switch stays on in Android (one setting for all SIMs), but was
    /// turned on for the first SIM.
    #[test]
    fn sim_change_closes_the_gate() {
        let (m, d, mut r) = setup(true);
        r.setup_data_call(&profile(protocol::IP));
        let now = Instant::now();
        // The same card reporting again changes nothing.
        card(&m, &mut r, Some(USIM_PIN));
        check_gate(&mut r, now);
        assert_eq!(r.data_call_list().len(), 1);

        // Removed: the call ends at the next check, due at once.
        card(&m, &mut r, None);
        assert_eq!(r.data_gate_due(now), Some(now));
        check_gate(&mut r, now);
        assert!(r.data_call_list().is_empty());
        assert!(d.wds_svc(0).sent_ids().contains(&wds::msg::STOP_NETWORK));

        // The other SIM: closed until the switch is turned on again.
        set_iccid(&m, &SIM_B);
        card(&m, &mut r, Some(USIM_READY));
        r.set_user_data_enabled(true);
        assert!(set_up_is_refused(&mut r));
        assert_eq!(d.wds.borrow().len(), 1);
        switch_on(&mut r);
        assert!(!set_up_is_refused(&mut r));

        // Turned on while no card is in: not permission for the next one.
        card(&m, &mut r, None);
        switch_on(&mut r);
        set_iccid(&m, &SIM_A);
        card(&m, &mut r, Some(USIM_READY));
        assert!(set_up_is_refused(&mut r));
    }

    /// The same SIM taken out and put back needs no new choice.
    #[test]
    fn same_sim_back_is_open() {
        let (m, _d, mut r) = setup(true);
        card(&m, &mut r, None);
        assert!(set_up_is_refused(&mut r));
        card(&m, &mut r, Some(USIM_READY));
        assert!(!set_up_is_refused(&mut r));
    }

    #[test]
    fn gate_closed_during_setup_undoes_it() {
        let (m, d, mut r) = setup(true);
        for swap in [false, true] {
            let s = r
                .begin_setup_data_call(&profile(protocol::IP))
                .ok()
                .unwrap();
            let out = s.run();
            if swap {
                // Even if the card is back and the gate open again.
                for app in [None, Some(USIM_READY)] {
                    card(&m, &mut r, app);
                }
            } else {
                d.set_prop(GATE_PROP, "0");
            }
            let (e, res) = r.finish_setup_data_call(out);
            assert_eq!((e, res.cause), (error::NONE, cause::DATA_SETTINGS_DISABLED));
            assert!(r.data_call_list().is_empty());
            let ending = r.take_ending();
            assert_eq!(ending.len(), 1);
            ending.into_iter().for_each(|t| t.run());
            let w = d.wds.borrow().last().cloned().unwrap();
            assert!(w.sent_ids().contains(&wds::msg::STOP_NETWORK));
            assert_eq!(
                d.link_ops().last(),
                Some(&LinkOp::Delete("rmnet_data0".into()))
            );
            d.set_prop(GATE_PROP, "1");
        }
    }

    #[test]
    fn property_not_1_refuses() {
        // No platform at all.
        let m = Modem::new();
        m.no_sim_online();
        let mut r = m.radio();
        let (e, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(
            (e, res.cause),
            (error::REQUEST_NOT_SUPPORTED, cause::ERROR_UNSPECIFIED)
        );

        // Switch on, but the property unset (or unreadable, which looks the
        // same) or not "1": nothing reaches the modem or the kernel.
        let (_m, d, mut r) = setup(true);
        for v in [None, Some(""), Some("0"), Some("true")] {
            d.props.lock().unwrap().remove(GATE_PROP);
            if let Some(v) = v {
                d.set_prop(GATE_PROP, v);
            }
            let (e, res) = r.setup_data_call(&profile(protocol::IPV4V6));
            assert_eq!(e, error::NONE);
            assert_eq!(res.cause, cause::DATA_SETTINGS_DISABLED);
            assert_eq!(res.ifname, "");
        }
        assert!(d.wds.borrow().is_empty());
        assert!(d.dpm_svc().sent_ids().is_empty());
        assert!(d.wda_svc().sent_ids().is_empty());
        assert!(d.link_ops().is_empty());
        assert!(r.data_call_list().is_empty());
    }

    #[test]
    fn setup_v4v6_sequence_and_result() {
        let (_m, d, mut r) = setup(true);
        let (e, res) = r.setup_data_call(&profile(protocol::IPV4V6));
        assert_eq!(e, error::NONE);
        assert_eq!(res.cause, cause::NONE);
        assert_eq!((res.cid, res.ifname.as_str()), (1, "rmnet_data0"));
        assert_eq!(res.protocol, protocol::IPV4V6);
        assert_eq!(res.addresses, vec!["192.0.2.10/30", "2001:db8::10/64"]);
        assert_eq!(res.gateways, vec!["192.0.2.9"]);
        assert_eq!(res.dnses, vec!["192.0.2.53"]);
        // The modem says 1500, the link takes 1492.
        assert_eq!((res.mtu_v4, res.mtu_v6), (1492, 1492));

        // DPM Open Port once, before WDA: EMBEDDED, 1, RX 1, TX 9.
        let dpm = d.dpm_svc();
        assert_eq!(
            *d.setup_order.borrow(),
            vec![qmi::service::DPM, qmi::service::WDA]
        );
        assert_eq!(dpm.sent_ids(), vec![qmi::dpm::msg::OPEN_PORT]);
        assert_eq!(
            dpm.last(qmi::dpm::msg::OPEN_PORT).1,
            vec![0x11, 17, 0, 1, 4, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 9, 0, 0, 0]
        );
        // WDA once: raw IP, QMAPv4 both ways, the default endpoint.
        let wda = d.wda_svc();
        assert_eq!(wda.sent_ids(), vec![qmi::wda::msg::SET_DATA_FORMAT]);
        assert_eq!(
            wda.last(qmi::wda::msg::SET_DATA_FORMAT).1,
            qmi::wda::DataFormat {
                link_layer: qmi::wda::link_layer::RAW_IP,
                ul_aggregation: qmi::wda::aggregation::QMAPV4,
                dl_aggregation: qmi::wda::aggregation::QMAPV4,
                dl_max_datagrams: 10,
                dl_max_size: 8192,
                endpoint: DEFAULT_EP,
            }
            .encode()
        );
        // One WDS client per family, each bound to mux 1.
        assert_eq!(d.wds.borrow().len(), 2);
        for (n, fam) in [(0, ip_family::IPV4), (1, ip_family::IPV6)] {
            let w = d.wds_svc(n);
            assert_eq!(
                w.sent_ids(),
                vec![
                    wds::msg::BIND_MUX_DATA_PORT,
                    wds::msg::SET_IP_FAMILY,
                    wds::msg::START_NETWORK,
                    wds::msg::GET_CURRENT_SETTINGS
                ]
            );
            assert_eq!(
                w.last(wds::msg::BIND_MUX_DATA_PORT).1,
                wds::bind_mux_data_port_request(DEFAULT_EP, 1, wds::client_type::TETHERED)
            );
            assert_eq!(w.last(wds::msg::SET_IP_FAMILY).1, vec![1, 1, 0, fam]);
            assert_eq!(
                w.last(wds::msg::START_NETWORK).1,
                StartNetwork {
                    apn: "internet",
                    ip_family: Some(fam),
                    ..Default::default()
                }
                .encode()
                .unwrap()
            );
        }
        // The link carries both addresses and the modem's MTU.
        assert_eq!(d.link_ops(), vec![created("rmnet_ipa0", 1, &[V4, V6])]);
        assert_eq!(r.data_call_list(), vec![res]);

        // A second call: next mux, no second data format.
        let (e, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(
            (e, res.cid, res.ifname.as_str()),
            (error::NONE, 2, "rmnet_data1")
        );
        assert_eq!(res.protocol, protocol::IP);
        assert_eq!(dpm.sent_ids().len(), 1);
        assert_eq!(wda.sent_ids().len(), 1);
        assert_eq!(
            d.wds_svc(2).last(wds::msg::BIND_MUX_DATA_PORT).1,
            wds::bind_mux_data_port_request(DEFAULT_EP, 2, wds::client_type::TETHERED)
        );
        assert_eq!(r.data_call_list().len(), 2);
    }

    #[test]
    fn deactivate_stops_and_deletes() {
        let (_m, d, mut r) = setup(true);
        r.setup_data_call(&profile(protocol::IPV4V6));
        r.callbacks().clear();
        assert_eq!(r.deactivate_data_call(1), error::NONE);
        assert_eq!(r.callbacks().log(), vec![Cb::DataCalls(vec![])]);
        // Handles 0x100 and 0x101 (one per client).
        assert_eq!(
            d.wds_svc(0).last(wds::msg::STOP_NETWORK).1,
            wds::stop_network_request(0x100)
        );
        assert_eq!(
            d.wds_svc(1).last(wds::msg::STOP_NETWORK).1,
            wds::stop_network_request(0x101)
        );
        assert_eq!(d.link_ops()[1], LinkOp::Delete("rmnet_data0".into()));
        assert!(r.data_call_list().is_empty());
        // No such call: nothing changed, nothing to tell.
        assert_eq!(r.deactivate_data_call(1), error::INVALID_CALL_ID);
        assert_eq!(r.callbacks().log().len(), 1);
        // The mux is free again.
        let (_, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(res.ifname, "rmnet_data0");
    }

    #[test]
    fn deactivate_tells_android_after_the_teardown() {
        let (_m, d, mut r) = setup(true);
        r.setup_data_call(&profile(protocol::IP));
        r.setup_data_call(&profile(protocol::IP));
        r.callbacks().clear();
        let t = r.begin_deactivate_data_call(1).ok().unwrap();
        assert!(r.callbacks().log().is_empty());
        // A call set up meanwhile doesn't take the mux being torn down.
        let (_, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(res.ifname, "rmnet_data2");
        t.run();
        assert_eq!(
            d.link_ops().last(),
            Some(&LinkOp::Delete("rmnet_data0".into()))
        );
        r.finish_deactivate_data_call();
        assert_eq!(r.callbacks().log(), vec![Cb::DataCalls(vec![2, 3])]);
        // Free again.
        let (_, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(res.ifname, "rmnet_data0");
    }

    #[test]
    fn start_refused_maps_cause() {
        let (_m, d, mut r) = setup(true);
        // CALL_FAILED, generic 1013, verbose 3GPP 27 (missing or unknown APN).
        d.next_wds.borrow_mut().push_back(vec![(
            wds::msg::START_NETWORK,
            fail(
                wds::CALL_FAILED,
                &[0x10, 2, 0, 0xf5, 0x03, 0x11, 4, 0, 6, 0, 27, 0],
            ),
        )]);
        let (e, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!((e, res.cause), (error::NONE, cause::MISSING_UNKNOWN_APN));
        assert_eq!(res.suggested_retry_ms, -1);
        assert!(d.link_ops().is_empty());
        assert!(r.data_call_list().is_empty());
        assert_eq!(
            d.wds_svc(0).sent_ids().last(),
            Some(&wds::msg::START_NETWORK)
        );

        // IPv4v6 with IPv6 refused: the IPv4 call stands alone.
        d.next_wds.borrow_mut().push_back(vec![]);
        d.next_wds.borrow_mut().push_back(vec![(
            wds::msg::START_NETWORK,
            fail(wds::CALL_FAILED, &[0x10, 2, 0, 0xf5, 0x03]),
        )]);
        let (e, res) = r.setup_data_call(&profile(protocol::IPV4V6));
        assert_eq!(
            (e, res.cause, res.protocol),
            (error::NONE, cause::NONE, protocol::IP)
        );
        assert_eq!(res.ifname, "rmnet_data0");
        assert_eq!(res.addresses, vec!["192.0.2.10/30"]);

        // PPP isn't asked of the modem at all.
        let n = d.wds.borrow().len();
        let (e, res) = r.setup_data_call(&profile(protocol::PPP));
        assert_eq!((e, res.cause), (error::NONE, cause::PDP_PPP_NOT_SUPPORTED));
        assert_eq!(d.wds.borrow().len(), n);
    }

    #[test]
    fn link_failure_stops_the_call() {
        let (_m, d, mut r) = setup(true);
        *d.link_fail.lock().unwrap() = true;
        let (e, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!((e, res.cause), (error::NONE, cause::ERROR_UNSPECIFIED));
        assert_eq!(
            d.wds_svc(0).last(wds::msg::STOP_NETWORK).1,
            wds::stop_network_request(0x100)
        );
        assert!(r.data_call_list().is_empty());
    }

    #[test]
    fn network_disconnect_removes_the_call() {
        let (_m, d, mut r) = setup(true);
        r.setup_data_call(&profile(protocol::IPV4V6));
        r.setup_data_call(&profile(protocol::IP));
        r.callbacks().clear();
        // The network ends call 1's IPv6 leg: call 1 stays, IPv4 only.
        d.wds_svc(1).indicate(
            wds::msg::PACKET_SERVICE_STATUS,
            &[0x01, 2, 0, 1, 0, 0x10, 2, 0, 0xeb, 0x03],
        );
        r.process_data();
        assert_eq!(r.callbacks().log(), vec![Cb::DataCalls(vec![1, 2])]);
        assert_eq!(r.data_call_list()[0].protocol, protocol::IP);
        // Its address leaves the link.
        assert_eq!(
            d.link_ops().last(),
            Some(&LinkOp::RemoveAddress("rmnet_data0".into(), V6.into()))
        );
        // Then the IPv4 leg: call 1 is gone, its link deleted.
        d.wds_svc(0)
            .indicate(wds::msg::PACKET_SERVICE_STATUS, &[0x01, 2, 0, 1, 0]);
        r.process_data();
        assert_eq!(r.callbacks().log()[1], Cb::DataCalls(vec![2]));
        assert_eq!(
            d.link_ops().last(),
            Some(&LinkOp::Delete("rmnet_data0".into()))
        );
        // Other statuses change nothing.
        d.wds_svc(2)
            .indicate(wds::msg::PACKET_SERVICE_STATUS, &[0x01, 2, 0, 2, 0]);
        r.process_data();
        assert_eq!(r.callbacks().log().len(), 2);
    }

    /// Packet Service Status: disconnected, call end reason 1009.
    const DISCONNECTED: &[u8] = &[0x01, 2, 0, 1, 0, 0x10, 2, 0, 0xf1, 0x03];

    #[test]
    fn disconnect_during_setup_is_a_failure() {
        let (_m, d, mut r) = setup(true);
        r.callbacks().clear();
        let s = r
            .begin_setup_data_call(&profile(protocol::IP))
            .ok()
            .unwrap();
        let out = s.run();
        d.wds_svc(0)
            .indicate(wds::msg::PACKET_SERVICE_STATUS, DISCONNECTED);
        let (e, res) = r.finish_setup_data_call(out);
        assert_eq!((e, res.cause), (error::NONE, cause::NETWORK_FAILURE));
        assert_eq!((res.cid, res.ifname.as_str()), (0, ""));
        assert!(r.data_call_list().is_empty());
        assert_eq!(
            d.link_ops().last(),
            Some(&LinkOp::Delete("rmnet_data0".into()))
        );
        // Android never had the call: the answer is enough.
        assert!(r.callbacks().log().is_empty());

        // One family of two lost: a success with the other.
        let s = r
            .begin_setup_data_call(&profile(protocol::IPV4V6))
            .ok()
            .unwrap();
        let out = s.run();
        d.wds_svc(2)
            .indicate(wds::msg::PACKET_SERVICE_STATUS, DISCONNECTED);
        let (e, res) = r.finish_setup_data_call(out);
        assert_eq!((e, res.cause), (error::NONE, cause::NONE));
        assert_eq!(res.protocol, protocol::IP);
        assert_eq!(res.addresses, vec!["192.0.2.10/30"]);
        assert_eq!(r.data_call_list(), vec![res]);
        assert_eq!(
            d.link_ops().last(),
            Some(&LinkOp::RemoveAddress("rmnet_data0".into(), V6.into()))
        );
    }

    #[test]
    fn modem_restart_drops_calls() {
        let (m, d, mut r) = setup(true);
        r.setup_data_call(&profile(protocol::IP));
        r.callbacks().clear();
        r.detach();
        assert!(r.callbacks().log().contains(&Cb::DataCalls(vec![])));
        assert_eq!(
            d.link_ops().last(),
            Some(&LinkOp::Delete("rmnet_data0".into()))
        );
        assert!(r.data_call_list().is_empty());
        // Not attached: refused.
        let (e, _) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(e, error::RADIO_NOT_AVAILABLE);
        // Back with the same SIM: open without a new choice.
        r.attach(m.clients());
        // The data port is opened and the data format set again.
        let (e, _) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(e, error::NONE);
        assert_eq!(d.dpm_svc().sent_ids().len(), 2);
        assert_eq!(d.wda_svc().sent_ids().len(), 2);
    }

    #[test]
    fn dpm_refusal_leaves_it_to_wda() {
        let (_m, d, mut r) = setup(true);
        // Refused, WDA refuses too: no call, and both are asked again.
        d.dpm_svc()
            .reply(qmi::dpm::msg::OPEN_PORT, fail(error_code::NO_EFFECT, &[]));
        d.wda_svc()
            .reply(qmi::wda::msg::SET_DATA_FORMAT, fail(70, &[]));
        let (e, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!((e, res.cause), (error::NONE, cause::ERROR_UNSPECIFIED));
        assert!(d.wds.borrow().is_empty());
        // Refused, but WDA takes the format (the port was open already).
        d.wda_svc().reply(qmi::wda::msg::SET_DATA_FORMAT, ok(&[]));
        let (_, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(res.cause, cause::NONE);
        assert_eq!(d.dpm_svc().sent_ids().len(), 2);
        // Done for this modem start.
        r.setup_data_call(&profile(protocol::IP));
        assert_eq!(d.dpm_svc().sent_ids().len(), 2);
        assert_eq!(d.wda_svc().sent_ids().len(), 2);
    }

    #[test]
    fn another_data_format_is_a_failure() {
        let (_m, d, mut r) = setup(true);
        // The modem answers plain QMAP (5) downlink.
        d.wda_svc().reply(
            qmi::wda::msg::SET_DATA_FORMAT,
            ok(&[0x12, 4, 0, 8, 0, 0, 0, 0x13, 4, 0, 5, 0, 0, 0]),
        );
        let (e, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!((e, res.cause), (error::NONE, cause::ERROR_UNSPECIFIED));
        assert!(d.wds.borrow().is_empty());
        assert!(d.link_ops().is_empty());
    }

    /// A refused call doesn't make the next one open the port again.
    #[test]
    fn data_path_set_up_once_despite_a_failed_call() {
        let (_m, d, mut r) = setup(true);
        d.next_wds
            .borrow_mut()
            .push_back(vec![(wds::msg::START_NETWORK, fail(wds::CALL_FAILED, &[]))]);
        let (_, res) = r.setup_data_call(&profile(protocol::IP));
        assert_ne!(res.cause, cause::NONE);
        let (_, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(res.cause, cause::NONE);
        assert_eq!(d.dpm_svc().sent_ids().len(), 1);
        assert_eq!(d.wda_svc().sent_ids().len(), 1);
    }

    #[test]
    fn setup_spanning_a_restart_is_undone() {
        let (m, d, mut r) = setup(true);
        let s: DataSetup<MockT> = r
            .begin_setup_data_call(&profile(protocol::IP))
            .ok()
            .unwrap();
        let out = s.run();
        r.detach();
        r.attach(m.clients());
        let (e, _) = r.finish_setup_data_call(out);
        assert_eq!(e, error::RADIO_NOT_AVAILABLE);
        assert!(r.data_call_list().is_empty());
        assert_eq!(
            d.link_ops(),
            vec![
                created("rmnet_ipa0", 1, &[V4]),
                LinkOp::Delete("rmnet_data0".into())
            ]
        );
    }

    #[test]
    fn endpoint_and_device_properties() {
        let (_m, d, mut r) = setup(true);
        d.set_prop(crate::data::EP_PROP, "4,2");
        d.set_prop(crate::data::DEV_PROP, "rmnet_ipa1");
        r.setup_data_call(&profile(protocol::IP));
        let ep = wds::Endpoint {
            ep_type: 4,
            iface: 2,
        };
        assert_eq!(
            d.wds_svc(0).last(wds::msg::BIND_MUX_DATA_PORT).1,
            wds::bind_mux_data_port_request(ep, 1, wds::client_type::TETHERED)
        );
        assert_eq!(d.link_ops(), vec![created("rmnet_ipa1", 1, &[V4])]);
    }

    /// Whether Start Network went to any WDS client.
    fn start_network_sent(d: &DataSim) -> bool {
        d.wds
            .borrow()
            .iter()
            .any(|w| w.sent_ids().contains(&wds::msg::START_NETWORK))
    }

    /// Mobile data switched off while DPM and WDA run: the network isn't
    /// started, and the mux id is free again.
    #[test]
    fn gate_closed_during_wda_sends_no_start_network() {
        let (_m, d, mut r) = setup(true);
        let props = d.props.clone();
        *d.wda_hook.borrow_mut() = Some(Box::new(move || {
            props.lock().unwrap().insert(GATE_PROP.into(), "0".into());
        }));
        let (e, res) = r.setup_data_call(&profile(protocol::IPV4V6));
        assert_eq!((e, res.cause), (error::NONE, cause::DATA_SETTINGS_DISABLED));
        assert!(!start_network_sent(&d));
        assert!(d.link_ops().is_empty());
        assert!(r.data_call_list().is_empty());
        assert!(r.take_ending().is_empty());
        *d.wda_hook.borrow_mut() = None;
        d.set_prop(GATE_PROP, "1");
        let (_, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(
            (res.cause, res.ifname.as_str()),
            (cause::NONE, "rmnet_data0")
        );
    }

    /// The switch turned off and on again during the setup: open, but not
    /// for this setup.
    #[test]
    fn gate_epoch_change_stops_a_setup_before_start_network() {
        let (_m, d, mut r) = setup(true);
        let s = r
            .begin_setup_data_call(&profile(protocol::IP))
            .ok()
            .unwrap();
        switch_on(&mut r);
        let out = s.run();
        assert!(!start_network_sent(&d));
        let (_, res) = r.finish_setup_data_call(out);
        assert_eq!(res.cause, cause::DATA_SETTINGS_DISABLED);
    }

    /// Gate 0 then 1 at once: the call taken down keeps its mux id until
    /// its teardown has run, so a new call can't get the id and have its
    /// link deleted by the old teardown.
    #[test]
    fn gate_toggled_quickly_does_not_reuse_the_mux_before_the_teardown() {
        let (_m, d, mut r) = setup(true);
        r.setup_data_call(&profile(protocol::IP));
        let t0 = Instant::now();
        d.set_prop(GATE_PROP, "0");
        r.check_data_gate(t0);
        d.set_prop(GATE_PROP, "1");
        assert!(r.data_call_list().is_empty());
        // Teardown not run yet.
        let (_, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(res.ifname, "rmnet_data1");
        for t in r.take_ending() {
            t.run();
        }
        assert_eq!(
            d.link_ops().last(),
            Some(&LinkOp::Delete("rmnet_data0".into()))
        );
        let (_, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(res.ifname, "rmnet_data0");
    }

    /// A setup undone because the gate closed meanwhile keeps its mux id
    /// until the teardown ran, and a teardown that is dropped (a panic, an
    /// early return) gives it back.
    #[test]
    fn mux_stays_reserved_for_every_teardown_and_is_released_by_the_guard() {
        let (_m, d, mut r) = setup(true);
        let s = r
            .begin_setup_data_call(&profile(protocol::IP))
            .ok()
            .unwrap();
        let out = s.run();
        d.set_prop(GATE_PROP, "0");
        let (_, res) = r.finish_setup_data_call(out);
        assert_eq!(res.cause, cause::DATA_SETTINGS_DISABLED);
        d.set_prop(GATE_PROP, "1");
        assert_eq!(r.data.free_mux(), Some(2));
        let ending = r.take_ending();
        assert_eq!(r.data.free_mux(), Some(2));
        drop(ending);
        assert_eq!(r.data.free_mux(), Some(1));
        // Run: free after it, and while it runs the id is reserved.
        let (_, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(res.ifname, "rmnet_data0");
        let t = r.begin_deactivate_data_call(1).ok().unwrap();
        assert_eq!(r.data.free_mux(), Some(2));
        t.run();
        assert_eq!(r.data.free_mux(), Some(1));
    }

    #[test]
    fn missing_dpm_service_goes_on_to_wda() {
        let (_m, d, mut r) = setup(true);
        d.dpm_absent.set(true);
        let (e, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!((e, res.cause), (error::NONE, cause::NONE));
        assert!(d.dpm_svc().sent_ids().is_empty());
        assert_eq!(d.wda_svc().sent_ids().len(), 1);
    }

    /// A DPM service that is there but doesn't answer: no call, and the
    /// next call asks again (its request could still complete later, so
    /// WDA isn't tried behind it).
    #[test]
    fn dpm_timeout_fails_the_call() {
        let (_m, d, mut r) = setup(true);
        d.dpm_svc().hold(qmi::dpm::msg::OPEN_PORT);
        let (e, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!((e, res.cause), (error::NONE, cause::ERROR_UNSPECIFIED));
        assert!(d.wda_svc().sent_ids().is_empty());
        assert!(d.wds.borrow().is_empty());
        d.dpm_svc().release();
        let (_, res) = r.setup_data_call(&profile(protocol::IP));
        assert_eq!(res.cause, cause::NONE);
    }

    #[test]
    fn ipv6_link_failure_keeps_the_ipv4_leg() {
        for mtu_case in [false, true] {
            let (_m, d, mut r) = setup(true);
            if mtu_case {
                // The link gets MTU 1192: IPv6 can't be on it.
                *d.parent_mtu.lock().unwrap() = 1200;
            } else {
                *d.link_fail_v6.lock().unwrap() = true;
            }
            let (e, res) = r.setup_data_call(&profile(protocol::IPV4V6));
            assert_eq!((e, res.cause), (error::NONE, cause::NONE));
            assert_eq!(res.protocol, protocol::IP);
            assert_eq!(res.addresses, vec![V4]);
            // The IPv6 network is stopped; IPv4's is not.
            assert_eq!(
                d.wds_svc(1).last(wds::msg::STOP_NETWORK).1,
                wds::stop_network_request(0x101)
            );
            assert!(!d.wds_svc(0).sent_ids().contains(&wds::msg::STOP_NETWORK));
            assert_eq!(r.data_call_list(), vec![res]);
            let ops = d.link_ops();
            if mtu_case {
                assert_eq!(
                    ops.last(),
                    Some(&LinkOp::RemoveAddress("rmnet_data0".into(), V6.into()))
                );
            } else {
                assert_eq!(ops, vec![created("rmnet_ipa0", 1, &[V4])]);
            }
        }
    }

    #[test]
    fn ipv6_only_with_an_unusable_link_fails() {
        for mtu_case in [false, true] {
            let (_m, d, mut r) = setup(true);
            if mtu_case {
                *d.parent_mtu.lock().unwrap() = 1200;
            } else {
                *d.link_fail_v6.lock().unwrap() = true;
            }
            let (e, res) = r.setup_data_call(&profile(protocol::IPV6));
            assert_eq!((e, res.cause), (error::NONE, cause::ERROR_UNSPECIFIED));
            assert!(r.data_call_list().is_empty());
            assert_eq!(
                d.wds_svc(0).last(wds::msg::STOP_NETWORK).1,
                wds::stop_network_request(0x100)
            );
            if mtu_case {
                assert_eq!(
                    d.link_ops().last(),
                    Some(&LinkOp::Delete("rmnet_data0".into()))
                );
            }
        }
    }

    #[test]
    fn credentials_and_profiles() {
        let (_m, d, mut r) = setup(true);
        let mut p = profile(protocol::IP);
        p.auth_type = ril_core::data::auth_type::PAP_CHAP;
        p.user = qmi::Sensitive::new("user".into());
        p.password = qmi::Sensitive::new("secret".into());
        r.setup_data_call(&p);
        assert_eq!(
            d.wds_svc(0).last(wds::msg::START_NETWORK).1,
            StartNetwork {
                apn: "internet",
                auth: Some(3),
                username: "user",
                password: "secret",
                ip_family: Some(ip_family::IPV4),
            }
            .encode()
            .unwrap()
        );
        assert_eq!(r.set_data_profiles(vec![p.clone()]), error::NONE);
        assert_eq!(r.set_initial_attach_apn(Some(p)), error::NONE);
        assert_eq!(r.set_data_allowed(false), error::NONE);
        // Nothing was written to the modem's profiles.
        assert!(!d.wds_svc(0).sent_ids().contains(&0x0028));
    }
}
