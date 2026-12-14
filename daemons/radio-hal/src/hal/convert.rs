// SPDX-License-Identifier: Apache-2.0

//! ril-core's `aidl` mirror types to the generated binder types, field by
//! field. What the mirrors leave out gets the AIDL's unknown values
//! (`VALUE_UNAVAILABLE`, empty strings and lists, `noinit`), as ril-core's
//! README says.

// The CDMA and EVDO fields are deprecated but still in the parcelables.
#![allow(deprecated)]

use super::{base, cfg, data, mdm, msg, net, sim, voice};
use crate::radio::SlotStatus;
use ril_core::aidl as m;
use ril_core::aidl::VALUE_UNAVAILABLE as U;
use ril_core::data as d;
use ril_core::sms;
use ril_core::voice as calls;

pub fn radio_state(s: m::RadioState) -> mdm::RadioState::RadioState {
    mdm::RadioState::RadioState(s as i32)
}

pub fn radio_technology(t: m::RadioTechnology) -> base::RadioTechnology::RadioTechnology {
    base::RadioTechnology::RadioTechnology(t as i32)
}

pub fn slot_status(s: &SlotStatus) -> cfg::SimSlotStatus::SimSlotStatus {
    cfg::SimSlotStatus::SimSlotStatus {
        r#cardState: s.card_state,
        r#portInfo: vec![cfg::SimPortInfo::SimPortInfo {
            r#iccId: s.iccid.expose().clone(),
            r#logicalSlotId: 0,
            r#portActive: true,
        }],
        ..Default::default()
    }
}

fn pin_state(p: m::PinState) -> sim::PinState::PinState {
    sim::PinState::PinState(p as i32)
}

pub fn card_status(c: &m::CardStatus) -> sim::CardStatus::CardStatus {
    sim::CardStatus::CardStatus {
        r#cardState: c.card_state,
        r#universalPinState: pin_state(c.universal_pin_state),
        r#gsmUmtsSubscriptionAppIndex: c.gsm_umts_subscription_app_index,
        r#cdmaSubscriptionAppIndex: c.cdma_subscription_app_index,
        r#imsSubscriptionAppIndex: c.ims_subscription_app_index,
        r#applications: c
            .applications
            .iter()
            .map(|a| sim::AppStatus::AppStatus {
                r#appType: a.app_type,
                r#appState: a.app_state,
                r#persoSubstate: sim::PersoSubstate::PersoSubstate(a.perso_substate as i32),
                r#aidPtr: a.aid.clone(),
                r#appLabelPtr: a.app_label.clone(),
                r#pin1Replaced: a.pin1_replaced,
                r#pin1: pin_state(a.pin1),
                r#pin2: pin_state(a.pin2),
            })
            .collect(),
        r#iccid: c
            .iccid
            .as_ref()
            .map(|i| i.expose().clone())
            .unwrap_or_default(),
        r#slotMap: cfg::SlotPortMapping::SlotPortMapping {
            r#physicalSlotId: c.physical_slot_id,
            r#portId: c.port_id,
        },
        ..Default::default()
    }
}

pub fn icc_io(io: &sim::IccIo::IccIo) -> m::IccIo {
    m::IccIo {
        command: io.r#command,
        file_id: io.r#fileId,
        path: io.r#path.clone(),
        p1: io.r#p1,
        p2: io.r#p2,
        p3: io.r#p3,
        aid: io.r#aid.clone(),
    }
}

pub fn sim_apdu(a: &sim::SimApdu::SimApdu) -> m::SimApdu {
    m::SimApdu {
        session_id: a.r#sessionId,
        cla: a.r#cla,
        instruction: a.r#instruction,
        p1: a.r#p1,
        p2: a.r#p2,
        p3: a.r#p3,
        data: qmi::Sensitive::new(a.r#data.clone()),
    }
}

pub fn icc_io_result(r: &m::IccIoResult) -> sim::IccIoResult::IccIoResult {
    sim::IccIoResult::IccIoResult {
        r#sw1: r.sw1,
        r#sw2: r.sw2,
        r#simResponse: r.sim_response.expose().clone(),
    }
}

pub fn operator_info(o: &m::OperatorInfo) -> net::OperatorInfo::OperatorInfo {
    net::OperatorInfo::OperatorInfo {
        r#alphaLong: o.alpha_long.clone(),
        r#alphaShort: o.alpha_short.clone(),
        r#operatorNumeric: o.operator_numeric.clone(),
        r#status: o.status,
    }
}

fn cell_identity(c: &m::CellIdentity) -> net::CellIdentity::CellIdentity {
    use net::CellIdentity::CellIdentity as C;
    let area = |f: &m::CellIdentityFields| *f.area.expose();
    let cell = |f: &m::CellIdentityFields| *f.cell.expose();
    match c {
        m::CellIdentity::None => C::Noinit(false),
        m::CellIdentity::Gsm(f) => C::Gsm(net::CellIdentityGsm::CellIdentityGsm {
            r#mcc: f.mcc.clone(),
            r#mnc: f.mnc.clone(),
            r#lac: area(f),
            r#cid: cell(f) as i32,
            r#arfcn: U,
            r#bsic: u8::MAX as i8,
            r#operatorNames: operator_info(&f.operator_names),
            ..Default::default()
        }),
        m::CellIdentity::Wcdma(f) => C::Wcdma(net::CellIdentityWcdma::CellIdentityWcdma {
            r#mcc: f.mcc.clone(),
            r#mnc: f.mnc.clone(),
            r#lac: area(f),
            r#cid: cell(f) as i32,
            r#psc: U,
            r#uarfcn: U,
            r#operatorNames: operator_info(&f.operator_names),
            ..Default::default()
        }),
        m::CellIdentity::TdScdma(f) => C::Tdscdma(net::CellIdentityTdscdma::CellIdentityTdscdma {
            r#mcc: f.mcc.clone(),
            r#mnc: f.mnc.clone(),
            r#lac: area(f),
            r#cid: cell(f) as i32,
            r#cpid: U,
            r#uarfcn: U,
            r#operatorNames: operator_info(&f.operator_names),
            ..Default::default()
        }),
        m::CellIdentity::Lte(f) => C::Lte(net::CellIdentityLte::CellIdentityLte {
            r#mcc: f.mcc.clone(),
            r#mnc: f.mnc.clone(),
            r#ci: cell(f) as i32,
            r#pci: U,
            r#tac: area(f),
            r#earfcn: U,
            r#operatorNames: operator_info(&f.operator_names),
            r#bandwidth: U,
            ..Default::default()
        }),
        m::CellIdentity::Nr(f) => C::Nr(net::CellIdentityNr::CellIdentityNr {
            r#mcc: f.mcc.clone(),
            r#mnc: f.mnc.clone(),
            r#nci: cell(f),
            r#pci: U,
            r#tac: area(f),
            r#nrarfcn: U,
            r#operatorNames: operator_info(&f.operator_names),
            ..Default::default()
        }),
    }
}

pub fn reg_state(r: &m::RegStateResult) -> net::RegStateResult::RegStateResult {
    net::RegStateResult::RegStateResult {
        r#regState: net::RegState::RegState(r.reg_state as i32),
        r#rat: radio_technology(r.rat),
        r#reasonForDenial: net::RegistrationFailCause::RegistrationFailCause(r.reason_for_denial),
        r#cellIdentity: cell_identity(&r.cell_identity),
        r#registeredPlmn: r.registered_plmn.clone(),
        r#accessTechnologySpecificInfo:
            net::AccessTechnologySpecificInfo::AccessTechnologySpecificInfo::Noinit(false),
    }
}

pub fn signal_strength(s: &m::SignalStrength) -> net::SignalStrength::SignalStrength {
    net::SignalStrength::SignalStrength {
        r#gsm: net::GsmSignalStrength::GsmSignalStrength {
            r#signalStrength: s.gsm.signal_strength,
            r#bitErrorRate: s.gsm.bit_error_rate,
            r#timingAdvance: s.gsm.timing_advance,
        },
        r#cdma: net::CdmaSignalStrength::CdmaSignalStrength {
            r#dbm: U,
            r#ecio: U,
        },
        r#evdo: net::EvdoSignalStrength::EvdoSignalStrength {
            r#dbm: U,
            r#ecio: U,
            r#signalNoiseRatio: U,
        },
        r#lte: net::LteSignalStrength::LteSignalStrength {
            r#signalStrength: s.lte.signal_strength,
            r#rsrp: s.lte.rsrp,
            r#rsrq: s.lte.rsrq,
            r#rssnr: s.lte.rssnr,
            r#cqi: s.lte.cqi,
            r#timingAdvance: s.lte.timing_advance,
            r#cqiTableIndex: s.lte.cqi_table_index,
        },
        r#tdscdma: net::TdscdmaSignalStrength::TdscdmaSignalStrength {
            r#signalStrength: s.tdscdma.signal_strength,
            r#bitErrorRate: s.tdscdma.bit_error_rate,
            r#rscp: s.tdscdma.rscp,
        },
        r#wcdma: net::WcdmaSignalStrength::WcdmaSignalStrength {
            r#signalStrength: s.wcdma.signal_strength,
            r#bitErrorRate: s.wcdma.bit_error_rate,
            r#rscp: s.wcdma.rscp,
            r#ecno: s.wcdma.ecno,
        },
        r#nr: net::NrSignalStrength::NrSignalStrength {
            r#ssRsrp: s.nr.ss_rsrp,
            r#ssRsrq: s.nr.ss_rsrq,
            r#ssSinr: s.nr.ss_sinr,
            r#csiRsrp: s.nr.csi_rsrp,
            r#csiRsrq: s.nr.csi_rsrq,
            r#csiSinr: s.nr.csi_sinr,
            r#csiCqiTableIndex: s.nr.csi_cqi_table_index,
            r#csiCqiReport: s.nr.csi_cqi_report.clone(),
            r#timingAdvance: s.nr.timing_advance,
        },
    }
}

pub fn threshold_info(
    i: &net::SignalThresholdInfo::SignalThresholdInfo,
) -> crate::radio::ThresholdInfo {
    crate::radio::ThresholdInfo {
        measurement: i.r#signalMeasurement,
        ran: i.r#ran.0,
        thresholds: i.r#thresholds.clone(),
        enabled: i.r#isEnabled,
    }
}

pub fn gsm_broadcast_from(
    c: &msg::GsmBroadcastSmsConfigInfo::GsmBroadcastSmsConfigInfo,
) -> sms::GsmBroadcastConfig {
    sms::GsmBroadcastConfig {
        from_service_id: c.r#fromServiceId,
        to_service_id: c.r#toServiceId,
        from_code_scheme: c.r#fromCodeScheme,
        to_code_scheme: c.r#toCodeScheme,
        selected: c.r#selected,
    }
}

pub fn gsm_broadcast(
    c: &sms::GsmBroadcastConfig,
) -> msg::GsmBroadcastSmsConfigInfo::GsmBroadcastSmsConfigInfo {
    msg::GsmBroadcastSmsConfigInfo::GsmBroadcastSmsConfigInfo {
        r#fromServiceId: c.from_service_id,
        r#toServiceId: c.to_service_id,
        r#fromCodeScheme: c.from_code_scheme,
        r#toCodeScheme: c.to_code_scheme,
        r#selected: c.selected,
    }
}

pub fn send_sms_result(r: &sms::SendResult) -> msg::SendSmsResult::SendSmsResult {
    msg::SendSmsResult::SendSmsResult {
        r#messageRef: r.message_ref,
        r#ackPDU: String::new(),
        r#errorCode: r.error_code,
    }
}

pub fn call(c: &calls::Call) -> voice::Call::Call {
    voice::Call::Call {
        r#state: c.state,
        r#index: c.index,
        r#toa: c.toa,
        r#isMpty: c.is_mpty,
        r#isMT: c.is_mt,
        r#isVoice: true,
        r#number: c.number.expose().clone(),
        r#numberPresentation: c.number_presentation,
        ..Default::default()
    }
}

/// `DataProfileInfo` -> ril-core's profile (the fields a call uses).
pub fn data_profile(p: &data::DataProfileInfo::DataProfileInfo) -> d::DataProfile {
    d::DataProfile {
        profile_id: p.r#profileId,
        apn: p.r#apn.clone(),
        protocol: p.r#protocol.0,
        roaming_protocol: p.r#roamingProtocol.0,
        auth_type: p.r#authType.0,
        user: qmi::Sensitive::new(p.r#user.clone()),
        password: qmi::Sensitive::new(p.r#password.clone()),
        mtu_v4: p.r#mtuV4,
        mtu_v6: p.r#mtuV6,
    }
}

pub fn data_call_result(r: &d::DataCallResult) -> data::SetupDataCallResult::SetupDataCallResult {
    data::SetupDataCallResult::SetupDataCallResult {
        r#cause: data::DataCallFailCause::DataCallFailCause(r.cause),
        r#suggestedRetryTime: r.suggested_retry_ms,
        r#cid: r.cid,
        r#active: r.active,
        r#type: data::PdpProtocolType::PdpProtocolType(r.protocol),
        r#ifname: r.ifname.clone(),
        r#addresses: r
            .addresses
            .iter()
            .map(|a| data::LinkAddress::LinkAddress {
                r#address: a.clone(),
                r#addressProperties: 0,
                r#deprecationTime: i64::MAX,
                r#expirationTime: i64::MAX,
            })
            .collect(),
        r#dnses: r.dnses.clone(),
        r#gateways: r.gateways.clone(),
        r#pcscf: r.pcscf.clone(),
        r#mtuV4: r.mtu_v4,
        r#mtuV6: r.mtu_v6,
        ..Default::default()
    }
}
