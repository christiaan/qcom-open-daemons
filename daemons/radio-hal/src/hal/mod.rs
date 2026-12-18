// SPDX-License-Identifier: Apache-2.0

//! Binder glue (Android only): the `android.hardware.radio.*` V5 services
//! for slot 1, registered as `<descriptor>/slot1` (`IRadioConfig` as
//! `/default`).
//!
//! `generated.rs` (from `gen/gen_hal.py`) implements every interface
//! method: the stubs answer at once, the rest call the `h_*` methods in
//! `handwritten.rs`, which ask the [`Radio`] behind [`Shared`] and convert
//! its answers (`convert.rs`). Responses are sent after the radio lock is
//! released; indications come from [`Indications`], the radio's
//! [`Callbacks`].

use crate::radio::{error, Callbacks, Radio, SlotStatus};
use crate::service::Shared;
use binder::{BinderFeatures, Strong};
use ril_core::aidl::{RadioState, SignalStrength};
use ril_core::Config;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

pub(crate) use android_hardware_radio::aidl::android::hardware::radio as base;
pub(crate) use android_hardware_radio_config::aidl::android::hardware::radio::config as cfg;
pub(crate) use android_hardware_radio_data::aidl::android::hardware::radio::data;
pub(crate) use android_hardware_radio_messaging::aidl::android::hardware::radio::messaging as msg;
pub(crate) use android_hardware_radio_modem::aidl::android::hardware::radio::modem as mdm;
pub(crate) use android_hardware_radio_network::aidl::android::hardware::radio::network as net;
pub(crate) use android_hardware_radio_sim::aidl::android::hardware::radio::sim;
pub(crate) use android_hardware_radio_voice::aidl::android::hardware::radio::voice;

mod convert;
#[rustfmt::skip]
mod generated;
mod handwritten;

use base::RadioIndicationType::RadioIndicationType;

type Slot = Shared<Arc<Indications>>;

/// The `RadioResponseInfo` of a solicited answer.
pub(crate) fn info(serial: i32, e: i32) -> base::RadioResponseInfo::RadioResponseInfo {
    base::RadioResponseInfo::RadioResponseInfo {
        r#type: base::RadioResponseType::RadioResponseType::SOLICITED,
        r#serial: serial,
        r#error: base::RadioError::RadioError(e),
    }
}

fn get<T: Clone>(m: &Mutex<Option<T>>) -> Option<T> {
    m.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

fn set<T>(m: &Mutex<Option<T>>, v: T) {
    *m.lock().unwrap_or_else(|p| p.into_inner()) = Some(v);
}

fn check(what: &str, r: binder::Result<()>) {
    if let Err(e) = r {
        warn!("{what}: {e:?}");
    }
}

/// The indication callbacks Android registered (`setResponseFunctions`).
#[derive(Default)]
pub struct Indications {
    config: Mutex<Option<Strong<dyn cfg::IRadioConfigIndication::IRadioConfigIndication>>>,
    modem: Mutex<Option<Strong<dyn mdm::IRadioModemIndication::IRadioModemIndication>>>,
    sim: Mutex<Option<Strong<dyn sim::IRadioSimIndication::IRadioSimIndication>>>,
    network: Mutex<Option<Strong<dyn net::IRadioNetworkIndication::IRadioNetworkIndication>>>,
    messaging: Mutex<Option<Strong<dyn msg::IRadioMessagingIndication::IRadioMessagingIndication>>>,
    voice: Mutex<Option<Strong<dyn voice::IRadioVoiceIndication::IRadioVoiceIndication>>>,
    data: Mutex<Option<Strong<dyn data::IRadioDataIndication::IRadioDataIndication>>>,
}

const UNSOLICITED: RadioIndicationType = RadioIndicationType::UNSOLICITED;

impl Callbacks for Indications {
    fn radio_state_changed(&self, state: RadioState) {
        if let Some(i) = get(&self.modem) {
            check(
                "radioStateChanged",
                i.r#radioStateChanged(UNSOLICITED, convert::radio_state(state)),
            );
        }
    }

    fn sim_status_changed(&self, slot: &SlotStatus) {
        if let Some(i) = get(&self.sim) {
            check("simStatusChanged", i.r#simStatusChanged(UNSOLICITED));
        }
        if let Some(i) = get(&self.config) {
            check(
                "simSlotsStatusChanged",
                i.r#simSlotsStatusChanged(UNSOLICITED, &[convert::slot_status(slot)]),
            );
        }
    }

    fn network_state_changed(&self) {
        if let Some(i) = get(&self.network) {
            check("networkStateChanged", i.r#networkStateChanged(UNSOLICITED));
        }
    }

    fn current_signal_strength(&self, s: &SignalStrength) {
        if let Some(i) = get(&self.network) {
            check(
                "currentSignalStrength",
                i.r#currentSignalStrength(UNSOLICITED, &convert::signal_strength(s)),
            );
        }
    }

    // Each MT message is acked by Android (acknowledgeLastIncomingGsmSms):
    // UNSOLICITED_ACK_EXP would add a wakelock handshake the HAL doesn't
    // keep, so plain UNSOLICITED, as above.
    fn new_sms(&self, pdu: &[u8]) -> bool {
        let Some(i) = get(&self.messaging) else {
            return false;
        };
        i.r#newSms(UNSOLICITED, pdu)
            .map_err(|e| warn!("newSms: {e:?}"))
            .is_ok()
    }

    fn new_sms_status_report(&self, pdu: &[u8]) -> bool {
        let Some(i) = get(&self.messaging) else {
            return false;
        };
        i.r#newSmsStatusReport(UNSOLICITED, pdu)
            .map_err(|e| warn!("newSmsStatusReport: {e:?}"))
            .is_ok()
    }

    fn new_sms_on_sim(&self, record: i32) {
        if let Some(i) = get(&self.messaging) {
            check("newSmsOnSim", i.r#newSmsOnSim(UNSOLICITED, record));
        }
    }

    fn call_state_changed(&self) {
        if let Some(i) = get(&self.voice) {
            check("callStateChanged", i.r#callStateChanged(UNSOLICITED));
        }
    }

    // V5 deprecates this for IRadioDataResponse.dataCallListUpdated, whose
    // list must mark a call inactive before dropping it. Telephony still
    // takes the legacy indication, where a call missing from the list is
    // a PDN the network ended, which is what this list means.
    #[allow(deprecated)]
    fn data_call_list_changed(&self, calls: &[ril_core::data::DataCallResult]) {
        if let Some(i) = get(&self.data) {
            let list: Vec<_> = calls.iter().map(convert::data_call_result).collect();
            check(
                "dataCallListChanged",
                i.r#dataCallListChanged(UNSOLICITED, &list),
            );
        }
    }
}

macro_rules! service {
    ($(#[$doc:meta])* $name:ident, $resp:ty) => {
        $(#[$doc])*
        pub struct $name {
            // Kept for a service that uses neither.
            #[allow(dead_code)]
            slot: Arc<Slot>,
            #[allow(dead_code)]
            ind: Arc<Indications>,
            resp: Mutex<Option<Strong<$resp>>>,
        }

        impl $name {
            fn new(slot: &Arc<Slot>, ind: &Arc<Indications>) -> Self {
                $name {
                    slot: slot.clone(),
                    ind: ind.clone(),
                    resp: Mutex::new(None),
                }
            }

            /// Sends a response through the registered response callback
            /// (logged and dropped if there is none yet).
            fn respond(
                &self,
                f: impl FnOnce(&Strong<$resp>) -> binder::Result<()>,
            ) -> binder::Result<()> {
                match get(&self.resp) {
                    Some(r) => check(concat!(stringify!($name), " response"), f(&r)),
                    None => warn!("{}: response before setResponseFunctions", stringify!($name)),
                }
                Ok(())
            }
        }
    };
}

service!(
    /// `IRadioConfig/default`.
    RadioConfig,
    dyn cfg::IRadioConfigResponse::IRadioConfigResponse
);
service!(
    /// `IRadioModem/slot1`.
    RadioModem,
    dyn mdm::IRadioModemResponse::IRadioModemResponse
);
service!(
    /// `IRadioSim/slot1`.
    RadioSim,
    dyn sim::IRadioSimResponse::IRadioSimResponse
);
service!(
    /// `IRadioNetwork/slot1`.
    RadioNetwork,
    dyn net::IRadioNetworkResponse::IRadioNetworkResponse
);
service!(
    /// `IRadioData/slot1`: data calls over WDS and rmnet
    /// (`crate::data`). `setupDataCall` fails while mobile data isn't
    /// allowed (`crate::data::Data::gate`).
    RadioData,
    dyn data::IRadioDataResponse::IRadioDataResponse
);
service!(
    /// `IRadioMessaging/slot1`: GSM SMS over WMS; CDMA and IMS SMS
    /// unsupported.
    RadioMessaging,
    dyn msg::IRadioMessagingResponse::IRadioMessagingResponse
);
service!(
    /// `IRadioVoice/slot1`: CS calls over QMI Voice (dial, emergency
    /// dial, answer, reject, hang up, DTMF, call list); no conference,
    /// hold or supplementary services.
    RadioVoice,
    dyn voice::IRadioVoiceResponse::IRadioVoiceResponse
);

fn register(name: String, binder: binder::SpIBinder) -> bool {
    match binder::add_service(&name, binder) {
        Ok(()) => {
            info!("registered {name}");
            true
        }
        Err(e) => {
            error!("registering {name}: {e:?}");
            false
        }
    }
}

/// A system property's value, `""` if unset.
fn property(name: &str) -> String {
    use core::ffi::{c_char, c_int};
    extern "C" {
        // bionic <sys/system_properties.h>.
        fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
    }
    const PROP_VALUE_MAX: usize = 92;
    let Ok(name) = std::ffi::CString::new(name) else {
        return String::new();
    };
    let mut buf = [0 as c_char; PROP_VALUE_MAX];
    // SAFETY: `name` is NUL-terminated; `buf` holds PROP_VALUE_MAX bytes,
    // the most bionic writes (value and NUL).
    let n = unsafe { __system_property_get(name.as_ptr(), buf.as_mut_ptr()) };
    let n = usize::try_from(n).unwrap_or(0).min(PROP_VALUE_MAX - 1);
    let bytes: Vec<u8> = buf[..n].iter().map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn main() -> ExitCode {
    info!("starting");
    // Phone tests check for this line before they dial anything (#295).
    if qmi::guard::ACTIVE {
        info!("emergency call guard ON: this build can't call emergency numbers");
    } else {
        warn!("emergency call guard OFF: this build can call emergency numbers");
    }
    let ind = Arc::new(Indications::default());
    // Limited service is reported as emergency only (`_EM`): Android then
    // offers the emergency dialer (#222). emergencyDial places the call as
    // an emergency call (#295), except with the guard on (test builds),
    // where it is refused and nothing is sent.
    let config = Config {
        emergency_calls: true,
        ..Config::default()
    };
    let mut radio = Radio::new(config, ind.clone());
    // Data-centric unless the property says otherwise (#222): without
    // IMS voice a voice-centric modem gives up LTE.
    radio.set_usage_at_attach(crate::radio::usage_at_attach(&property(
        "persist.vendor.radio.open.usage",
    )));
    radio.set_data_platform(Box::new(crate::service::SysData::default()));
    let slot = match Shared::new(radio) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            error!("eventfd: {e}");
            return ExitCode::FAILURE;
        }
    };
    {
        let slot = slot.clone();
        std::thread::Builder::new()
            .name("modem".into())
            .spawn(move || slot.run())
            .expect("spawn the modem thread");
    }

    let f = BinderFeatures::default;
    let s1 = |d: &str| format!("{d}/slot1");
    let mut ok = true;
    ok &= register(
        format!(
            "{}/default",
            <cfg::IRadioConfig::BpRadioConfig as cfg::IRadioConfig::IRadioConfig>::get_descriptor()
        ),
        cfg::IRadioConfig::BnRadioConfig::new_binder(RadioConfig::new(&slot, &ind), f())
            .as_binder(),
    );
    ok &= register(
        s1(<mdm::IRadioModem::BpRadioModem as mdm::IRadioModem::IRadioModem>::get_descriptor()),
        mdm::IRadioModem::BnRadioModem::new_binder(RadioModem::new(&slot, &ind), f()).as_binder(),
    );
    ok &= register(
        s1(<sim::IRadioSim::BpRadioSim as sim::IRadioSim::IRadioSim>::get_descriptor()),
        sim::IRadioSim::BnRadioSim::new_binder(RadioSim::new(&slot, &ind), f()).as_binder(),
    );
    ok &= register(
        s1(<net::IRadioNetwork::BpRadioNetwork as net::IRadioNetwork::IRadioNetwork>::get_descriptor()),
        net::IRadioNetwork::BnRadioNetwork::new_binder(RadioNetwork::new(&slot, &ind), f())
            .as_binder(),
    );
    ok &= register(
        s1(<data::IRadioData::BpRadioData as data::IRadioData::IRadioData>::get_descriptor()),
        data::IRadioData::BnRadioData::new_binder(RadioData::new(&slot, &ind), f()).as_binder(),
    );
    ok &= register(
        s1(<msg::IRadioMessaging::BpRadioMessaging as msg::IRadioMessaging::IRadioMessaging>::get_descriptor()),
        msg::IRadioMessaging::BnRadioMessaging::new_binder(RadioMessaging::new(&slot, &ind), f())
            .as_binder(),
    );
    ok &= register(
        s1(<voice::IRadioVoice::BpRadioVoice as voice::IRadioVoice::IRadioVoice>::get_descriptor()),
        voice::IRadioVoice::BnRadioVoice::new_binder(RadioVoice::new(&slot, &ind), f()).as_binder(),
    );
    if !ok {
        return ExitCode::FAILURE;
    }
    binder::ProcessState::start_thread_pool();
    binder::ProcessState::join_thread_pool();
    ExitCode::SUCCESS
}
