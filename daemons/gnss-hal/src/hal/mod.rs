// SPDX-License-Identifier: Apache-2.0

//! Binder glue (Android only): `android.hardware.gnss.IGnss/default`,
//! AIDL version 7.
//!
//! `IGnss` calls that change the session go to the engine
//! ([`crate::gnss::Gnss`]) through [`Shared`]; the engine's callbacks
//! come back through a channel to the callback thread, which converts
//! them (`convert.rs`) and calls the registered `IGnssCallback`, holding
//! the framework's wakelock around each report. The extensions the AIDL
//! requires are stubs (`stubs.rs`); the nullable ones fail with
//! UNSUPPORTED_OPERATION (`not_offered`), never a null binder.

#![allow(non_snake_case)]

use crate::gnss::Gnss;
use crate::service::Shared;
use binder::{BinderFeatures, ExceptionCode, Interface, Status, Strong};
use gnss_core::{Callback, Request, CAPABILITIES};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

pub(crate) use android_hardware_gnss::aidl::android::hardware::gnss as g;

mod convert;
mod stubs;

use g::IGnss::{BnGnss, IGnss};
use g::IGnssCallback::IGnssCallback;

/// `gnssSetSystemInfoCb`: what the framework shows as the GNSS hardware.
/// The engine is the modem's; its firmware year isn't known to us, so
/// this is doha's release year (the field is informational).
const YEAR_OF_HW: i32 = 2019;
const SYSTEM_NAME: &str = "qcom-open-daemons gnss-hal-open (QMI LOC, standalone)";

type Cb = Strong<dyn IGnssCallback>;

/// The answer to every `@nullable` `getExtension*` this HAL doesn't
/// implement. The AIDL allows a null return, but the framework's JNI
/// (`frameworks/base/services/core/jni/gnss/Gnss.cpp`, Android 17)
/// only checks the call's status: on success it wraps the returned
/// binder, null or not, and later null checks see a wrapper. PSDS,
/// geofence and measurement corrections get `setCallback` in
/// `GnssNative.init`, batching and navigation messages later, so a null
/// binder made system_server crash at boot (SIGSEGV in
/// `GnssPsdsAidl::setCallback`, doha_android#227). A failed status makes
/// the JNI keep no wrapper, and every later use checks for that.
fn not_offered<T>() -> binder::Result<Option<T>> {
    Err(Status::from(ExceptionCode::UNSUPPORTED_OPERATION))
}

fn check(what: &str, r: binder::Result<()>) {
    if let Err(e) = r {
        warn!("{what}: {e:?}");
    }
}

/// The callback the framework registered.
#[derive(Default)]
struct CallbackSlot(Mutex<Option<Cb>>);

impl CallbackSlot {
    fn get(&self) -> Option<Cb> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn set(&self, cb: Option<Cb>) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = cb;
    }
}

/// The callback thread: delivers the engine's callbacks in order. Reports
/// go out between `gnssAcquireWakelockCb` and `gnssReleaseWakelockCb`, as
/// the AIDL asks, so the framework can pass them on before the device
/// suspends. Without a registered callback they are dropped.
fn deliver(rx: Receiver<Callback>, slot: Arc<CallbackSlot>) {
    for c in rx {
        let Some(cb) = slot.get() else { continue };
        check("gnssAcquireWakelockCb", cb.gnssAcquireWakelockCb());
        // The error strings name the call, never the values passed.
        match &c {
            Callback::Status(v) => check("gnssStatusCb", cb.gnssStatusCb(convert::status(*v))),
            Callback::Location(l) => {
                check("gnssLocationCb", cb.gnssLocationCb(&convert::location(l)))
            }
            Callback::SvStatus(list) => {
                let list: Vec<_> = list.iter().map(convert::sv_info).collect();
                check("gnssSvStatusCb", cb.gnssSvStatusCb(&list));
            }
            Callback::Nmea {
                timestamp_ms,
                sentence,
            } => check(
                "gnssNmeaCb",
                cb.gnssNmeaCb(*timestamp_ms, sentence.expose()),
            ),
        }
        check("gnssReleaseWakelockCb", cb.gnssReleaseWakelockCb());
    }
}

/// `IGnss/default`.
pub struct GnssHal {
    shared: Arc<Shared<Sender<Callback>>>,
    slot: Arc<CallbackSlot>,
}

impl Interface for GnssHal {}

type R = binder::Result<()>;

impl IGnss for GnssHal {
    fn setCallback(&self, cb: &Cb) -> R {
        self.slot.set(Some(cb.clone()));
        check(
            "gnssSetCapabilitiesCb",
            cb.gnssSetCapabilitiesCb(CAPABILITIES),
        );
        let info = g::IGnssCallback::GnssSystemInfo::GnssSystemInfo {
            yearOfHw: YEAR_OF_HW,
            name: SYSTEM_NAME.into(),
        };
        check("gnssSetSystemInfoCb", cb.gnssSetSystemInfoCb(&info));
        info!("callback registered");
        Ok(())
    }

    fn close(&self) -> R {
        self.shared.request(Request::Stop);
        self.slot.set(None);
        info!("closed");
        Ok(())
    }

    fn start(&self) -> R {
        info!("start");
        self.shared.request(Request::Start);
        Ok(())
    }

    fn stop(&self) -> R {
        info!("stop");
        self.shared.request(Request::Stop);
        Ok(())
    }

    fn setPositionMode(&self, o: &g::IGnss::PositionModeOptions::PositionModeOptions) -> R {
        let o = convert::position_mode(o);
        // Mode and interval only: no position here.
        info!(
            "position mode {:?}, interval {} ms",
            o.mode, o.min_interval_ms
        );
        self.shared.request(Request::SetPositionMode(o));
        Ok(())
    }

    fn startSvStatus(&self) -> R {
        self.shared.request(Request::StartSvStatus);
        Ok(())
    }

    fn stopSvStatus(&self) -> R {
        self.shared.request(Request::StopSvStatus);
        Ok(())
    }

    fn startNmea(&self) -> R {
        self.shared.request(Request::StartNmea);
        Ok(())
    }

    fn stopNmea(&self) -> R {
        self.shared.request(Request::StopNmea);
        Ok(())
    }

    // Not implemented yet (no CAPABILITY_ON_DEMAND_TIME, no A-GNSS):
    // accepted and ignored. The injected location is never logged.
    fn injectTime(&self, _: i64, _: i64, _: i32) -> R {
        Ok(())
    }

    fn injectLocation(&self, _: &g::GnssLocation::GnssLocation) -> R {
        Ok(())
    }

    fn injectBestLocation(&self, _: &g::GnssLocation::GnssLocation) -> R {
        Ok(())
    }

    fn deleteAidingData(&self, _: g::IGnss::GnssAidingData::GnssAidingData) -> R {
        Ok(())
    }

    // Nullable extensions: not offered, answered UNSUPPORTED_OPERATION
    // rather than a null binder (see `not_offered`).
    fn getExtensionPsds(&self) -> binder::Result<Option<Strong<dyn g::IGnssPsds::IGnssPsds>>> {
        not_offered()
    }

    fn getExtensionGnssBatching(
        &self,
    ) -> binder::Result<Option<Strong<dyn g::IGnssBatching::IGnssBatching>>> {
        not_offered()
    }

    fn getExtensionGnssGeofence(
        &self,
    ) -> binder::Result<Option<Strong<dyn g::IGnssGeofence::IGnssGeofence>>> {
        not_offered()
    }

    fn getExtensionGnssNavigationMessage(
        &self,
    ) -> binder::Result<
        Option<Strong<dyn g::IGnssNavigationMessageInterface::IGnssNavigationMessageInterface>>,
    > {
        not_offered()
    }

    fn getExtensionMeasurementCorrections(
        &self,
    ) -> binder::Result<
        Option<
            Strong<
                dyn g::measurement_corrections::IMeasurementCorrectionsInterface::IMeasurementCorrectionsInterface,
            >,
        >,
    >{
        not_offered()
    }

    // Required extensions: stubs.
    fn getExtensionGnssConfiguration(
        &self,
    ) -> binder::Result<Strong<dyn g::IGnssConfiguration::IGnssConfiguration>> {
        Ok(stubs::configuration())
    }

    fn getExtensionGnssMeasurement(
        &self,
    ) -> binder::Result<Strong<dyn g::IGnssMeasurementInterface::IGnssMeasurementInterface>> {
        Ok(stubs::measurement())
    }

    fn getExtensionGnssPowerIndication(
        &self,
    ) -> binder::Result<Strong<dyn g::IGnssPowerIndication::IGnssPowerIndication>> {
        Ok(stubs::power_indication())
    }

    fn getExtensionAGnss(&self) -> binder::Result<Strong<dyn g::IAGnss::IAGnss>> {
        Ok(stubs::agnss())
    }

    fn getExtensionAGnssRil(&self) -> binder::Result<Strong<dyn g::IAGnssRil::IAGnssRil>> {
        Ok(stubs::agnss_ril())
    }

    fn getExtensionGnssDebug(&self) -> binder::Result<Strong<dyn g::IGnssDebug::IGnssDebug>> {
        Ok(stubs::debug())
    }

    fn getExtensionGnssVisibilityControl(
        &self,
    ) -> binder::Result<
        Strong<dyn g::visibility_control::IGnssVisibilityControl::IGnssVisibilityControl>,
    > {
        Ok(stubs::visibility_control())
    }

    fn getExtensionGnssAntennaInfo(
        &self,
    ) -> binder::Result<Strong<dyn g::IGnssAntennaInfo::IGnssAntennaInfo>> {
        Ok(stubs::antenna_info())
    }

    fn getExtensionGnssAssistanceInterface(
        &self,
    ) -> binder::Result<
        Strong<dyn g::gnss_assistance::IGnssAssistanceInterface::IGnssAssistanceInterface>,
    > {
        Ok(stubs::assistance())
    }
}

pub fn main() -> ExitCode {
    info!("starting");
    let (tx, rx) = mpsc::channel();
    let shared = match Shared::new(Gnss::new(tx, crate::service::now)) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            error!("eventfd: {e}");
            return ExitCode::FAILURE;
        }
    };
    let slot = Arc::new(CallbackSlot::default());
    {
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("modem".into())
            .spawn(move || shared.run())
            .expect("spawn the modem thread");
    }
    {
        let slot = slot.clone();
        std::thread::Builder::new()
            .name("callbacks".into())
            .spawn(move || deliver(rx, slot))
            .expect("spawn the callback thread");
    }

    let name = format!("{}/default", <g::IGnss::BpGnss as IGnss>::get_descriptor());
    let hal = BnGnss::new_binder(GnssHal { shared, slot }, BinderFeatures::default());
    if let Err(e) = binder::add_service(&name, hal.as_binder()) {
        error!("registering {name}: {e:?}");
        return ExitCode::FAILURE;
    }
    info!("registered {name}");
    binder::ProcessState::start_thread_pool();
    binder::ProcessState::join_thread_pool();
    ExitCode::SUCCESS
}
