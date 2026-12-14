// SPDX-License-Identifier: Apache-2.0

//! The extensions `IGnss` must return (non-null in the AIDL) that this HAL
//! doesn't implement yet: each accepts its calls and does nothing, and
//! advertises no capability. A-GNSS (`IAGnss`, `IAGnssRil`) and assistance
//! injection are ignored, so every session is standalone.

use super::g;
use binder::{BinderFeatures, Interface, Strong};

use g::gnss_assistance::IGnssAssistanceInterface::{
    BnGnssAssistanceInterface, IGnssAssistanceInterface,
};
use g::visibility_control::IGnssVisibilityControl::{
    BnGnssVisibilityControl, IGnssVisibilityControl,
};
use g::IAGnss::{BnAGnss, IAGnss};
use g::IAGnssRil::{BnAGnssRil, IAGnssRil};
use g::IGnssAntennaInfo::{BnGnssAntennaInfo, IGnssAntennaInfo};
use g::IGnssConfiguration::{BnGnssConfiguration, IGnssConfiguration};
use g::IGnssDebug::{BnGnssDebug, IGnssDebug};
use g::IGnssMeasurementInterface::{BnGnssMeasurementInterface, IGnssMeasurementInterface};
use g::IGnssPowerIndication::{BnGnssPowerIndication, IGnssPowerIndication};

/// Every stub.
pub struct Stub;

impl Interface for Stub {}

fn f() -> BinderFeatures {
    BinderFeatures::default()
}

pub fn configuration() -> Strong<dyn IGnssConfiguration> {
    BnGnssConfiguration::new_binder(Stub, f())
}

pub fn measurement() -> Strong<dyn IGnssMeasurementInterface> {
    BnGnssMeasurementInterface::new_binder(Stub, f())
}

pub fn power_indication() -> Strong<dyn IGnssPowerIndication> {
    BnGnssPowerIndication::new_binder(Stub, f())
}

pub fn agnss() -> Strong<dyn IAGnss> {
    BnAGnss::new_binder(Stub, f())
}

pub fn agnss_ril() -> Strong<dyn IAGnssRil> {
    BnAGnssRil::new_binder(Stub, f())
}

pub fn debug() -> Strong<dyn IGnssDebug> {
    BnGnssDebug::new_binder(Stub, f())
}

pub fn visibility_control() -> Strong<dyn IGnssVisibilityControl> {
    BnGnssVisibilityControl::new_binder(Stub, f())
}

pub fn antenna_info() -> Strong<dyn IGnssAntennaInfo> {
    BnGnssAntennaInfo::new_binder(Stub, f())
}

pub fn assistance() -> Strong<dyn IGnssAssistanceInterface> {
    BnGnssAssistanceInterface::new_binder(Stub, f())
}

type R = binder::Result<()>;

/// SUPL and LPP settings: nothing to configure without A-GNSS. The
/// satellite blocklist would need `CAPABILITY_SATELLITE_BLOCKLIST`.
impl IGnssConfiguration for Stub {
    fn setSuplVersion(&self, _: i32) -> R {
        Ok(())
    }
    fn setSuplMode(&self, _: i32) -> R {
        Ok(())
    }
    fn setLppProfile(&self, _: i32) -> R {
        Ok(())
    }
    fn setGlonassPositioningProtocol(&self, _: i32) -> R {
        Ok(())
    }
    fn setEmergencySuplPdn(&self, _: bool) -> R {
        Ok(())
    }
    fn setEsExtensionSec(&self, _: i32) -> R {
        Ok(())
    }
    fn setBlocklist(&self, _: &[g::BlocklistedSource::BlocklistedSource]) -> R {
        Ok(())
    }
}

/// No raw measurements (no `CAPABILITY_MEASUREMENTS`): the callback is
/// never called.
impl IGnssMeasurementInterface for Stub {
    fn setCallback(
        &self,
        _: &Strong<dyn g::IGnssMeasurementCallback::IGnssMeasurementCallback>,
        _: bool,
        _: bool,
    ) -> R {
        Ok(())
    }
    fn close(&self) -> R {
        Ok(())
    }
    fn setCallbackWithOptions(
        &self,
        _: &Strong<dyn g::IGnssMeasurementCallback::IGnssMeasurementCallback>,
        _: &g::IGnssMeasurementInterface::Options::Options,
    ) -> R {
        Ok(())
    }
}

/// No power statistics: capabilities 0, and each request is answered with
/// an all-zero report (the AIDL asks for one answer per request).
impl IGnssPowerIndication for Stub {
    fn setCallback(
        &self,
        cb: &Strong<dyn g::IGnssPowerIndicationCallback::IGnssPowerIndicationCallback>,
    ) -> R {
        *POWER_CB.lock().unwrap_or_else(|p| p.into_inner()) = Some(cb.clone());
        super::check("setCapabilitiesCb", cb.setCapabilitiesCb(0));
        Ok(())
    }
    fn requestGnssPowerStats(&self) -> R {
        let cb = POWER_CB.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(cb) = cb {
            let now = crate::service::now();
            let stats = g::GnssPowerStats::GnssPowerStats {
                elapsedRealtime: g::ElapsedRealtime::ElapsedRealtime {
                    flags: g::ElapsedRealtime::HAS_TIMESTAMP_NS,
                    timestampNs: now.elapsed_realtime_ns,
                    timeUncertaintyNs: 0.0,
                },
                ..Default::default()
            };
            super::check("gnssPowerStatsCb", cb.gnssPowerStatsCb(&stats));
        }
        Ok(())
    }
}

type PowerCb = Strong<dyn g::IGnssPowerIndicationCallback::IGnssPowerIndicationCallback>;
static POWER_CB: std::sync::Mutex<Option<PowerCb>> = std::sync::Mutex::new(None);

/// No A-GNSS: SUPL servers and data connections are ignored.
impl IAGnss for Stub {
    fn setCallback(&self, _: &Strong<dyn g::IAGnssCallback::IAGnssCallback>) -> R {
        Ok(())
    }
    fn dataConnClosed(&self) -> R {
        Ok(())
    }
    fn dataConnFailed(&self) -> R {
        Ok(())
    }
    fn setServer(&self, _: g::IAGnssCallback::AGnssType::AGnssType, _: &str, _: i32) -> R {
        Ok(())
    }
    fn dataConnOpen(&self, _: i64, _: &str, _: g::IAGnss::ApnIpType::ApnIpType) -> R {
        Ok(())
    }
}

/// No A-GNSS: reference cells, SET ids and network state are ignored
/// (they would only matter for SUPL).
impl IAGnssRil for Stub {
    fn setCallback(&self, _: &Strong<dyn g::IAGnssRilCallback::IAGnssRilCallback>) -> R {
        Ok(())
    }
    fn setRefLocation(&self, _: &g::IAGnssRil::AGnssRefLocation::AGnssRefLocation) -> R {
        Ok(())
    }
    fn setSetId(&self, _: g::IAGnssRil::SetIdType::SetIdType, _: &str) -> R {
        Ok(())
    }
    fn updateNetworkState(&self, _: &g::IAGnssRil::NetworkAttributes::NetworkAttributes) -> R {
        Ok(())
    }
    fn injectNiSuplMessageData(&self, _: &[u8], _: i32) -> R {
        Ok(())
    }
}

/// Empty debug data (no position, no time estimate, no satellites); a
/// bug report gets nothing location-related from this HAL.
impl IGnssDebug for Stub {
    fn getDebugData(&self) -> binder::Result<g::IGnssDebug::DebugData::DebugData> {
        Ok(Default::default())
    }
}

/// No network-initiated (non-framework) location requests exist: the
/// modem gets no SUPL NI, so there is nothing to report or allow.
impl IGnssVisibilityControl for Stub {
    fn enableNfwLocationAccess(&self, _: &[String]) -> R {
        Ok(())
    }
    fn setCallback(
        &self,
        _: &Strong<
            dyn g::visibility_control::IGnssVisibilityControlCallback::IGnssVisibilityControlCallback,
        >,
    ) -> R {
        Ok(())
    }
}

/// No antenna data (no `CAPABILITY_ANTENNA_INFO`).
impl IGnssAntennaInfo for Stub {
    fn setCallback(
        &self,
        _: &Strong<dyn g::IGnssAntennaInfoCallback::IGnssAntennaInfoCallback>,
    ) -> R {
        Ok(())
    }
    fn close(&self) -> R {
        Ok(())
    }
}

/// Assistance data from the framework is ignored (XTRA/PSDS injection is
/// later work, see README).
impl IGnssAssistanceInterface for Stub {
    fn injectGnssAssistance(&self, _: &g::gnss_assistance::GnssAssistance::GnssAssistance) -> R {
        Ok(())
    }
    fn setCallback(
        &self,
        _: &Strong<dyn g::gnss_assistance::IGnssAssistanceCallback::IGnssAssistanceCallback>,
    ) -> R {
        Ok(())
    }
}
