// SPDX-License-Identifier: Apache-2.0

//! QMI NAS serving system and signal info to `IRadioNetwork`'s
//! registration state, operator and signal strength.
//!
//! QMI values are libqmi's `QmiNasRegistrationState`, `QmiNasAttachState`,
//! `QmiNasRadioInterface`, `QmiNasDataCapability` and
//! `QmiNasServiceStatus`; units of the Signal Info TLVs from libqmi's
//! `qmicli` (WCDMA Ec/Io in -0.5 dB steps, SNR in 0.1 dB). Android's
//! ranges are those in the AIDL files; ASU and the Ec/No index are TS
//! 27.007 sections 8.5 and 8.69.

use crate::aidl::{
    CellIdentity, CellIdentityFields, GsmSignalStrength, LteSignalStrength, NrSignalStrength,
    OperatorInfo, RadioTechnology, RegState, RegStateResult, SignalStrength, WcdmaSignalStrength,
    VALUE_UNAVAILABLE, VALUE_UNAVAILABLE_LONG,
};
use qmi::nas::{
    attach_state, radio_interface, registration_state, roaming, service_status, ServingSystem,
    SignalInfo,
};
use qmi::Sensitive;

/// `QmiNasDataCapability`.
mod data_capability {
    pub const GPRS: u8 = 0x01;
    pub const EDGE: u8 = 0x02;
    pub const HSDPA: u8 = 0x03;
    pub const HSUPA: u8 = 0x04;
    pub const HSDPA_PLUS: u8 = 0x0c;
    pub const DC_HSDPA_PLUS: u8 = 0x0d;
}

/// What a serving system maps to: the answers to
/// `getVoiceRegistrationState`, `getDataRegistrationState` and
/// `getOperator`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Registration {
    pub voice: RegStateResult,
    pub data: RegStateResult,
    /// `None` when not registered: `getOperator` then answers with empty
    /// strings.
    pub operator: Option<OperatorInfo>,
}

/// The radio technology in use, from the serving system's radio
/// interfaces (the newest one, if several are listed) refined with the
/// data capabilities (GPRS/EDGE on GSM, HSPA flavours on UMTS).
pub fn radio_technology(ss: &ServingSystem) -> RadioTechnology {
    let ifs = &ss.registration.radio_interfaces;
    let caps: &[u8] = ss.data_capabilities.as_deref().unwrap_or(&[]);
    let has = |c| caps.contains(&c);
    let rank = |i: i8| match i {
        radio_interface::NR5G => 4,
        radio_interface::LTE => 3,
        radio_interface::UMTS | radio_interface::TD_SCDMA => 2,
        radio_interface::GSM => 1,
        _ => 0,
    };
    let Some(&best) = ifs
        .iter()
        .filter(|&&i| rank(i) > 0)
        .max_by_key(|&&i| rank(i))
    else {
        return RadioTechnology::Unknown;
    };
    use data_capability::*;
    match best {
        radio_interface::NR5G => RadioTechnology::Nr,
        radio_interface::LTE => RadioTechnology::Lte,
        radio_interface::TD_SCDMA => RadioTechnology::TdScdma,
        radio_interface::UMTS => {
            if has(DC_HSDPA_PLUS) || has(HSDPA_PLUS) {
                RadioTechnology::Hspap
            } else if has(HSDPA) && has(HSUPA) {
                RadioTechnology::Hspa
            } else if has(HSDPA) {
                RadioTechnology::Hsdpa
            } else if has(HSUPA) {
                RadioTechnology::Hsupa
            } else {
                RadioTechnology::Umts
            }
        }
        _ => {
            if has(EDGE) {
                RadioTechnology::Edge
            } else if has(GPRS) {
                RadioTechnology::Gprs
            } else {
                RadioTechnology::Gsm
            }
        }
    }
}

/// MCC and MNC as `operatorNumeric`/`registeredPlmn`: 3 digits each for
/// the MCC, 2 or 3 for the MNC. `three_digit_mnc` is the serving system's
/// PCS-digit flag; without it, MNCs from 100 up have 3 digits. `None` for
/// values that aren't a PLMN (MCC above 999, MNC above 999).
pub fn plmn_numeric(mcc: u16, mnc: u16, three_digit_mnc: Option<bool>) -> Option<(String, String)> {
    if mcc > 999 || mnc > 999 {
        return None;
    }
    let mnc = if three_digit_mnc.unwrap_or(mnc >= 100) {
        format!("{mnc:03}")
    } else if mnc < 100 {
        format!("{mnc:02}")
    } else {
        // The flag says 2 digits but the value has 3: trust the value.
        format!("{mnc:03}")
    };
    Some((format!("{mcc:03}"), mnc))
}

/// `new` with the optional TLVs it leaves out taken from `prev`, when both
/// describe the same registration (TLV 0x01's state and radio
/// interfaces; attach states may differ): a Serving System indication may carry only what changed.
/// (Not checked on doha's modem yet; harmless if its indications are
/// complete.) Anything else, e.g. a move to another RAT, is taken as it
/// is.
pub fn merge_serving_system(prev: &ServingSystem, mut new: ServingSystem) -> ServingSystem {
    let (p, n) = (&prev.registration, &new.registration);
    if p.state != n.state || p.radio_interfaces != n.radio_interfaces {
        return new;
    }
    fn fill<T: Clone>(field: &mut Option<T>, prev: &Option<T>) {
        if field.is_none() {
            field.clone_from(prev);
        }
    }
    fill(&mut new.roaming, &prev.roaming);
    fill(&mut new.data_capabilities, &prev.data_capabilities);
    fill(&mut new.plmn, &prev.plmn);
    fill(&mut new.detailed_status, &prev.detailed_status);
    fill(&mut new.lac, &prev.lac);
    fill(&mut new.cell_id, &prev.cell_id);
    fill(&mut new.lte_tac, &prev.lte_tac);
    fill(&mut new.mnc_three_digits, &prev.mnc_three_digits);
    new
}

/// Maps a Get Serving System response or Serving System indication.
///
/// `emergency_calls`: whether the service can place emergency calls. When
/// true, "camped with limited service" becomes the `_EM` variant of the
/// voice registration state, which makes Android offer emergency calls;
/// when false (no voice support yet) it never does.
pub fn registration(ss: &ServingSystem, emergency_calls: bool) -> Registration {
    let r = &ss.registration;
    let mut rat = radio_technology(ss);
    let mut base = match r.state {
        registration_state::REGISTERED => {
            if ss.roaming == Some(roaming::ON) {
                RegState::RegRoaming
            } else {
                RegState::RegHome
            }
        }
        registration_state::NOT_REGISTERED => RegState::NotRegMtNotSearchingOp,
        registration_state::SEARCHING => RegState::NotRegMtSearchingOp,
        registration_state::DENIED => RegState::RegDenied,
        _ => RegState::Unknown,
    };
    // The AIDL forbids a registered state with an unknown RAT.
    if base.is_registered() && rat == RadioTechnology::Unknown {
        base = RegState::Unknown;
    }
    if !base.is_registered() && !camped(ss) {
        rat = RadioTechnology::Unknown;
    }
    // Detached domains aren't registered. On LTE and NR (no circuit
    // switching) the voice state reports the PS domain, as the AIDL says.
    let ps_only = matches!(rat, RadioTechnology::Lte | RadioTechnology::Nr);
    let detached = |a| base.is_registered() && a == attach_state::DETACHED;
    let voice_attach = if ps_only { r.ps_attach } else { r.cs_attach };
    let mut voice_state = if detached(voice_attach) {
        RegState::NotRegMtNotSearchingOp
    } else {
        base
    };
    let data_state = if detached(r.ps_attach) {
        RegState::NotRegMtNotSearchingOp
    } else {
        base
    };
    if emergency_calls && camped(ss) {
        voice_state = match voice_state {
            RegState::NotRegMtNotSearchingOp => RegState::NotRegMtNotSearchingOpEm,
            RegState::NotRegMtSearchingOp => RegState::NotRegMtSearchingOpEm,
            RegState::RegDenied => RegState::RegDeniedEm,
            RegState::Unknown => RegState::UnknownEm,
            s => s,
        };
    }

    let plmn = ss
        .plmn
        .as_ref()
        .and_then(|p| Some((p, plmn_numeric(p.mcc, p.mnc, ss.mnc_three_digits)?)));
    let names = |p: &qmi::nas::Plmn, numeric: String| {
        let name = p.description.trim_end_matches('\0').trim().to_string();
        OperatorInfo {
            alpha_long: name.clone(),
            alpha_short: name,
            operator_numeric: numeric,
            status: OperatorInfo::STATUS_CURRENT,
        }
    };
    // Cell and PLMN only where the phone is on a cell: registered, or
    // camped with limited service.
    let result = |state: RegState| match plmn
        .as_ref()
        .filter(|_| state.is_registered() || camped(ss))
    {
        Some((p, (mcc, mnc))) => RegStateResult {
            reg_state: state,
            rat,
            reason_for_denial: 0,
            cell_identity: cell_identity(ss, rat, mcc, mnc, names(p, format!("{mcc}{mnc}"))),
            registered_plmn: format!("{mcc}{mnc}"),
        },
        None => RegStateResult {
            reg_state: state,
            rat,
            ..Default::default()
        },
    };
    Registration {
        voice: result(voice_state),
        data: result(data_state),
        operator: plmn
            .as_ref()
            .filter(|_| base.is_registered())
            .map(|(p, (mcc, mnc))| names(p, format!("{mcc}{mnc}"))),
    }
}

/// Sets `reasonForDenial` (AIDL `RegistrationFailCause`, the 3GPP
/// mobility management cause) from a NAS Network Reject on the states that
/// aren't registered in the domain it names: data for PS, voice for CS,
/// and voice for PS too on LTE and NR (no circuit switching there, the
/// voice state reports the PS domain).
pub fn fill_reject_cause(reg: &mut Registration, r: &qmi::nas::NetworkReject) {
    use qmi::nas::{radio_interface, service_domain};
    let cs = matches!(r.domain, service_domain::CS | service_domain::CS_PS);
    let ps = matches!(r.domain, service_domain::PS | service_domain::CS_PS);
    let ps_only_rat = matches!(
        r.radio_interface,
        radio_interface::LTE | radio_interface::NR5G
    );
    let cause = i32::from(r.cause);
    for (res, applies) in [
        (&mut reg.voice, cs || (ps && ps_only_rat)),
        (&mut reg.data, ps),
    ] {
        if applies && !res.reg_state.is_registered() {
            res.reason_for_denial = cause;
        }
    }
}

/// Long and short operator names from QMI NAS Get PLMN Name, decoded
/// ([`crate::text::network_name`]). Either may stand in for the other
/// when the modem gives only one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkNames {
    pub long: String,
    pub short: String,
}

impl NetworkNames {
    /// From a Get PLMN Name response; `None` if it holds no name.
    pub fn from_plmn_name(n: &qmi::nas::PlmnName) -> Option<Self> {
        let long = crate::text::network_name(&n.long);
        let short = crate::text::network_name(&n.short);
        match (long.is_empty(), short.is_empty()) {
            (true, true) => None,
            (true, false) => Some(NetworkNames {
                long: short.clone(),
                short,
            }),
            (false, true) => Some(NetworkNames {
                short: long.clone(),
                long,
            }),
            (false, false) => Some(NetworkNames { long, short }),
        }
    }
}

/// Fills empty operator names (`getOperator` and the cells'
/// `operatorNames`) with `names`. Names the serving system gave are kept.
pub fn fill_operator_names(reg: &mut Registration, names: &NetworkNames) {
    let fill = |op: &mut OperatorInfo| {
        if op.alpha_long.is_empty() && op.alpha_short.is_empty() {
            op.alpha_long.clone_from(&names.long);
            op.alpha_short.clone_from(&names.short);
        }
    };
    if let Some(op) = reg.operator.as_mut() {
        fill(op);
    }
    for r in [&mut reg.voice, &mut reg.data] {
        match &mut r.cell_identity {
            CellIdentity::Gsm(f)
            | CellIdentity::Wcdma(f)
            | CellIdentity::TdScdma(f)
            | CellIdentity::Lte(f)
            | CellIdentity::Nr(f) => fill(&mut f.operator_names),
            CellIdentity::None => {}
        }
    }
}

/// Camped on a cell with limited service (not registered, but the cell
/// would take emergency calls): the detailed status says LIMITED or
/// LIMITED_REGIONAL. A modem that sends no detailed status (an older
/// one) but reports a serving PLMN and a radio technology while "not
/// registered" or "searching" is camped too: it wouldn't know either
/// without a cell.
fn camped(ss: &ServingSystem) -> bool {
    match ss.detailed_status {
        Some(d) => matches!(
            d.status,
            service_status::LIMITED | service_status::LIMITED_REGIONAL
        ),
        None => {
            matches!(
                ss.registration.state,
                registration_state::NOT_REGISTERED | registration_state::SEARCHING
            ) && ss.plmn.is_some()
                && radio_technology(ss) != RadioTechnology::Unknown
        }
    }
}

fn cell_identity(
    ss: &ServingSystem,
    rat: RadioTechnology,
    mcc: &str,
    mnc: &str,
    operator_names: OperatorInfo,
) -> CellIdentity {
    // NR's TAC (24 bits) and NCI (36 bits, unavailable is LONG_MAX) aren't
    // in these TLVs: the LTE TAC and 32-bit cell id don't apply.
    let (area, cell) = match rat {
        RadioTechnology::Nr => (None, None),
        RadioTechnology::Lte => (ss.lte_tac.map(|t| *t.expose() as i32), ss.cell_id),
        _ => (ss.lac.map(|l| *l.expose() as i32), ss.cell_id),
    };
    let cell_unavailable = if rat == RadioTechnology::Nr {
        VALUE_UNAVAILABLE_LONG
    } else {
        VALUE_UNAVAILABLE as i64
    };
    let f = CellIdentityFields {
        mcc: mcc.to_string(),
        mnc: mnc.to_string(),
        area: Sensitive::new(area.unwrap_or(VALUE_UNAVAILABLE)),
        cell: Sensitive::new(cell.map_or(cell_unavailable, |c| *c.expose() as i64)),
        operator_names,
    };
    match rat {
        RadioTechnology::Lte => CellIdentity::Lte(f),
        RadioTechnology::Nr => CellIdentity::Nr(f),
        RadioTechnology::TdScdma => CellIdentity::TdScdma(f),
        RadioTechnology::Umts
        | RadioTechnology::Hsdpa
        | RadioTechnology::Hsupa
        | RadioTechnology::Hspa
        | RadioTechnology::Hspap => CellIdentity::Wcdma(f),
        RadioTechnology::Gsm | RadioTechnology::Gprs | RadioTechnology::Edge => {
            CellIdentity::Gsm(f)
        }
        RadioTechnology::Unknown => CellIdentity::None,
    }
}

/// RSSI in dBm to ASU (TS 27.007 8.5: 0 is -113 dBm or less, 31 is -51
/// dBm or more, 2 dB steps). 0 dBm and above isn't a measurement (the
/// modem's "none" value): unavailable, not full bars.
fn rssi_asu(dbm: i8) -> i32 {
    if dbm >= 0 {
        return VALUE_UNAVAILABLE;
    }
    ((dbm as i32 + 113) / 2).clamp(0, 31)
}

/// An SNR in 0.1 dB: clamped to `lo..=hi` when plausible (-30 to 50 dB),
/// unavailable otherwise (e.g. -32768, a "none" value).
fn snr_tenths(v: i16, lo: i32, hi: i32) -> i32 {
    if (-300..=500).contains(&v) {
        (v as i32).clamp(lo, hi)
    } else {
        VALUE_UNAVAILABLE
    }
}

/// `-v` clamped to `lo..=hi`, or unavailable for values outside `valid`
/// (what the modem sends when it has no measurement).
fn negated(v: i32, valid: std::ops::RangeInclusive<i32>, lo: i32, hi: i32) -> i32 {
    if valid.contains(&v) {
        (-v).clamp(lo, hi)
    } else {
        VALUE_UNAVAILABLE
    }
}

/// Maps a Get Signal Info response or Signal Info indication. Only the
/// technologies the modem reports are filled; the rest stay unavailable.
pub fn signal_strength(si: &SignalInfo) -> SignalStrength {
    let mut out = SignalStrength::default();
    if let Some(rssi) = si.gsm_rssi {
        out.gsm = GsmSignalStrength {
            signal_strength: rssi_asu(rssi),
            ..Default::default()
        };
    }
    if let Some(w) = si.wcdma {
        out.wcdma = WcdmaSignalStrength {
            signal_strength: rssi_asu(w.rssi),
            // Ec/Io in -0.5 dB steps: 0 is 0 dB (index 49), 49 is -24.5 dB
            // (index 0).
            ecno: if w.ecio >= 0 {
                (49 - w.ecio as i32).clamp(0, 49)
            } else {
                VALUE_UNAVAILABLE
            },
            ..Default::default()
        };
    }
    if let Some(l) = si.lte {
        out.lte = LteSignalStrength {
            signal_strength: rssi_asu(l.rssi),
            rsrp: negated(l.rsrp as i32, -200..=-1, 44, 140),
            rsrq: negated(l.rsrq as i32, -40..=-1, 3, 20),
            rssnr: snr_tenths(l.snr, -200, 300),
            ..Default::default()
        };
    }
    if let Some(n) = si.nr5g {
        out.nr = NrSignalStrength {
            ss_rsrp: negated(n.rsrp as i32, -200..=-1, 44, 140),
            ss_rsrq: si
                .nr5g_rsrq
                .map_or(VALUE_UNAVAILABLE, |q| negated(q as i32, -43..=20, -20, 43)),
            // 0.1 dB to dB.
            ss_sinr: match snr_tenths(n.snr, -230, 400) {
                VALUE_UNAVAILABLE => VALUE_UNAVAILABLE,
                v => v / 10,
            },
            ..Default::default()
        };
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use qmi::nas::msg;
    use qmi::{Message, MessageType};

    /// Serving system TLVs: registration (state, cs, ps, [radio ifs]),
    /// roaming, data capabilities, PLMN, detailed status, TAC, MNC
    /// 3-digit flag. Indication TLV numbering if `ind`.
    #[allow(clippy::too_many_arguments)]
    pub fn serving_system_msg(
        ind: bool,
        state: u8,
        cs: u8,
        ps: u8,
        ifs: &[i8],
        roam: Option<u8>,
        caps: &[u8],
        plmn: Option<(u16, u16, &str)>,
        status: Option<u8>,
    ) -> Message {
        let mut v = vec![
            0x01,
            5 + ifs.len() as u8,
            0,
            state,
            cs,
            ps,
            2,
            ifs.len() as u8,
        ];
        v.extend(ifs.iter().map(|&i| i as u8));
        if let Some(r) = roam {
            v.extend_from_slice(&[0x10, 1, 0, r]);
        }
        if !caps.is_empty() {
            v.extend_from_slice(&[0x11, 1 + caps.len() as u8, 0, caps.len() as u8]);
            v.extend_from_slice(caps);
        }
        if let Some((mcc, mnc, name)) = plmn {
            v.extend_from_slice(&[0x12, 5 + name.len() as u8, 0]);
            v.extend_from_slice(&mcc.to_le_bytes());
            v.extend_from_slice(&mnc.to_le_bytes());
            v.push(name.len() as u8);
            v.extend_from_slice(name.as_bytes());
        }
        let (ds, tac) = if ind { (0x22, 0x25) } else { (0x21, 0x24) };
        if let Some(s) = status {
            v.extend_from_slice(&[ds, 5, 0, s, 3, 0, 0, 0]);
        }
        v.extend_from_slice(&[tac, 2, 0, 0x34, 0x12]);
        let t = if ind {
            MessageType::Indication
        } else {
            MessageType::Response
        };
        Message::new(t, 1, msg::SERVING_SYSTEM, v).unwrap()
    }

    fn ss(m: &Message) -> ServingSystem {
        ServingSystem::parse(m).unwrap()
    }

    const LTE: i8 = radio_interface::LTE;

    #[test]
    fn registered_on_lte_home() {
        let m = serving_system_msg(
            true,
            registration_state::REGISTERED,
            attach_state::DETACHED,
            attach_state::ATTACHED,
            &[LTE],
            Some(roaming::OFF),
            &[11],
            Some((204, 8, "KPN")),
            Some(service_status::AVAILABLE),
        );
        let r = registration(&ss(&m), false);
        // On LTE the voice state follows the PS domain.
        assert_eq!(r.voice.reg_state, RegState::RegHome);
        assert_eq!(r.data.reg_state, RegState::RegHome);
        assert_eq!(r.voice.rat, RadioTechnology::Lte);
        assert_eq!(r.data.registered_plmn, "20408");
        let op = r.operator.clone().unwrap();
        assert_eq!(op.operator_numeric, "20408");
        assert_eq!(
            (op.alpha_long.as_str(), op.alpha_short.as_str()),
            ("KPN", "KPN")
        );
        assert_eq!(op.status, OperatorInfo::STATUS_CURRENT);
        let CellIdentity::Lte(c) = &r.data.cell_identity else {
            panic!("not LTE: {:?}", r.data.cell_identity);
        };
        assert_eq!((c.mcc.as_str(), c.mnc.as_str()), ("204", "08"));
        assert_eq!(*c.area.expose(), 0x1234);
        assert_eq!(*c.cell.expose(), VALUE_UNAVAILABLE as i64);
        // Location stays out of Debug output.
        assert!(!format!("{r:?}").contains("4660"));
    }

    #[test]
    fn roaming_and_three_digit_mnc() {
        let m = serving_system_msg(
            false,
            registration_state::REGISTERED,
            attach_state::ATTACHED,
            attach_state::ATTACHED,
            &[LTE],
            Some(roaming::ON),
            &[],
            Some((310, 260, "T-Mobile")),
            None,
        );
        let r = registration(&ss(&m), false);
        assert_eq!(r.voice.reg_state, RegState::RegRoaming);
        assert_eq!(r.operator.unwrap().operator_numeric, "310260");
        assert_eq!(
            plmn_numeric(1, 1, Some(true)),
            Some(("001".into(), "001".into()))
        );
        assert_eq!(
            plmn_numeric(1, 1, Some(false)),
            Some(("001".into(), "01".into()))
        );
        assert_eq!(plmn_numeric(1, 1, None), Some(("001".into(), "01".into())));
        assert_eq!(plmn_numeric(0xffff, 1, None), None);
    }

    #[test]
    fn gsm_and_umts_technologies() {
        let reg = |ifs: &[i8], caps: &[u8], cs| {
            registration(
                &ss(&serving_system_msg(
                    false,
                    registration_state::REGISTERED,
                    cs,
                    attach_state::ATTACHED,
                    ifs,
                    None,
                    caps,
                    Some((262, 1, "")),
                    None,
                )),
                false,
            )
        };
        let gsm = radio_interface::GSM;
        let umts = radio_interface::UMTS;
        assert_eq!(
            reg(&[gsm], &[], attach_state::ATTACHED).data.rat,
            RadioTechnology::Gsm
        );
        assert_eq!(
            reg(&[gsm], &[1, 2], attach_state::ATTACHED).data.rat,
            RadioTechnology::Edge
        );
        assert_eq!(
            reg(&[umts], &[5], attach_state::ATTACHED).data.rat,
            RadioTechnology::Umts
        );
        assert_eq!(
            reg(&[umts], &[3, 4], attach_state::ATTACHED).data.rat,
            RadioTechnology::Hspa
        );
        assert_eq!(
            reg(&[umts], &[3, 4, 12], attach_state::ATTACHED).data.rat,
            RadioTechnology::Hspap
        );
        // Newest interface wins.
        assert_eq!(
            reg(&[gsm, LTE], &[], attach_state::ATTACHED).data.rat,
            RadioTechnology::Lte
        );
        // On GSM/UMTS a CS-detached phone has no voice registration.
        let r = reg(&[umts], &[5], attach_state::DETACHED);
        assert_eq!(r.voice.reg_state, RegState::NotRegMtNotSearchingOp);
        assert_eq!(r.data.reg_state, RegState::RegHome);
        let CellIdentity::Wcdma(c) = &r.data.cell_identity else {
            panic!()
        };
        // No LAC TLV in the message.
        assert_eq!(*c.area.expose(), VALUE_UNAVAILABLE);
        // An empty network name stays empty: Android shows the numeric.
        assert_eq!(r.operator.unwrap().alpha_long, "");
    }

    #[test]
    fn searching_denied_and_limited() {
        let m = serving_system_msg(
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
        let r = registration(&ss(&m), true);
        assert_eq!(r.voice.reg_state, RegState::NotRegMtSearchingOp);
        assert_eq!(r.voice.rat, RadioTechnology::Unknown);
        assert_eq!(r.voice.cell_identity, CellIdentity::None);
        assert_eq!(r.operator, None);

        // No SIM: camped on LTE with limited service.
        let limited = serving_system_msg(
            true,
            registration_state::NOT_REGISTERED,
            0,
            0,
            &[LTE],
            None,
            &[],
            Some((204, 16, "")),
            Some(service_status::LIMITED),
        );
        let r = registration(&ss(&limited), false);
        assert_eq!(r.voice.reg_state, RegState::NotRegMtNotSearchingOp);
        assert_eq!(r.voice.rat, RadioTechnology::Lte);
        assert_eq!(r.operator, None);
        let r = registration(&ss(&limited), true);
        assert_eq!(r.voice.reg_state, RegState::NotRegMtNotSearchingOpEm);
        assert_eq!(r.voice.rat, RadioTechnology::Lte);
        assert_eq!(r.data.reg_state, RegState::NotRegMtNotSearchingOp);

        // The same without the detailed status TLV, camped with a PLMN:
        // still emergency only; and "searching" on a cell likewise.
        for st in [
            registration_state::NOT_REGISTERED,
            registration_state::SEARCHING,
        ] {
            let m =
                serving_system_msg(true, st, 0, 0, &[LTE], None, &[], Some((204, 16, "")), None);
            let r = registration(&ss(&m), true);
            let want = if st == registration_state::SEARCHING {
                RegState::NotRegMtSearchingOpEm
            } else {
                RegState::NotRegMtNotSearchingOpEm
            };
            assert_eq!(r.voice.reg_state, want);
            assert_eq!(r.voice.rat, RadioTechnology::Lte);
            assert_ne!(r.voice.cell_identity, CellIdentity::None);
        }
        // Detailed status NONE (no service) is not camped even with a PLMN.
        let none = serving_system_msg(
            true,
            registration_state::SEARCHING,
            0,
            0,
            &[LTE],
            None,
            &[],
            Some((204, 16, "")),
            Some(service_status::NONE),
        );
        assert_eq!(
            registration(&ss(&none), true).voice.reg_state,
            RegState::NotRegMtSearchingOp
        );
        // Limited regional counts as limited.
        let lr = serving_system_msg(
            false,
            registration_state::NOT_REGISTERED,
            0,
            0,
            &[LTE],
            None,
            &[],
            Some((204, 16, "")),
            Some(service_status::LIMITED_REGIONAL),
        );
        assert_eq!(
            registration(&ss(&lr), true).voice.reg_state,
            RegState::NotRegMtNotSearchingOpEm
        );

        let denied = serving_system_msg(
            false,
            registration_state::DENIED,
            0,
            0,
            &[LTE],
            None,
            &[],
            None,
            None,
        );
        assert_eq!(
            registration(&ss(&denied), false).voice.reg_state,
            RegState::RegDenied
        );
    }

    #[test]
    fn nr_cell_identity_unavailable() {
        let m = serving_system_msg(
            false,
            registration_state::REGISTERED,
            attach_state::ATTACHED,
            attach_state::ATTACHED,
            &[radio_interface::NR5G],
            None,
            &[],
            Some((204, 8, "")),
            None,
        );
        let r = registration(&ss(&m), false);
        let CellIdentity::Nr(c) = &r.data.cell_identity else {
            panic!()
        };
        // The LTE TAC in the message isn't used for NR.
        assert_eq!(*c.area.expose(), VALUE_UNAVAILABLE);
        assert_eq!(*c.cell.expose(), VALUE_UNAVAILABLE_LONG);
    }

    #[test]
    fn registered_without_known_rat_is_unknown() {
        let m = serving_system_msg(
            false,
            registration_state::REGISTERED,
            1,
            1,
            &[radio_interface::CDMA_1X],
            None,
            &[],
            None,
            None,
        );
        let r = registration(&ss(&m), false);
        assert_eq!(r.voice.reg_state, RegState::Unknown);
        assert_eq!(r.voice.rat, RadioTechnology::Unknown);
    }

    fn signal_msg(tlvs: &[u8]) -> SignalInfo {
        SignalInfo::parse(
            &Message::new(MessageType::Indication, 0, msg::SIGNAL_INFO, tlvs.to_vec()).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn lte_signal() {
        // RSSI -65 dBm, RSRQ -10 dB, RSRP -95 dBm, SNR 12.5 dB.
        let mut t = vec![0x14, 6, 0, (-65i8) as u8, (-10i8) as u8];
        t.extend_from_slice(&(-95i16).to_le_bytes());
        t.extend_from_slice(&125i16.to_le_bytes());
        let s = signal_strength(&signal_msg(&t));
        assert_eq!(s.lte.signal_strength, 24);
        assert_eq!(s.lte.rsrp, 95);
        assert_eq!(s.lte.rsrq, 10);
        assert_eq!(s.lte.rssnr, 125);
        assert_eq!(s.lte.cqi, VALUE_UNAVAILABLE);
        assert_eq!(s.gsm, GsmSignalStrength::default());
        assert_eq!(s.nr, NrSignalStrength::default());
        // Out of range: clamped; no measurement (0): unavailable.
        let mut t = vec![0x14, 6, 0, (-125i8) as u8, (-25i8) as u8];
        t.extend_from_slice(&(-150i16).to_le_bytes());
        t.extend_from_slice(&400i16.to_le_bytes());
        let s = signal_strength(&signal_msg(&t));
        assert_eq!(
            (s.lte.signal_strength, s.lte.rsrp, s.lte.rsrq, s.lte.rssnr),
            (0, 140, 20, 300)
        );
        let mut t = vec![0x14, 6, 0, 0, 0];
        t.extend_from_slice(&[0, 0, 0, 0]);
        let s = signal_strength(&signal_msg(&t));
        assert_eq!(
            (s.lte.rsrp, s.lte.rsrq),
            (VALUE_UNAVAILABLE, VALUE_UNAVAILABLE)
        );
        // RSSI 0 (no measurement) isn't full bars; SNR -32768 is none.
        assert_eq!(s.lte.signal_strength, VALUE_UNAVAILABLE);
        assert_eq!(s.lte.rssnr, 0);
        let mut t = vec![0x14, 6, 0, (-80i8) as u8, (-10i8) as u8];
        t.extend_from_slice(&(-100i16).to_le_bytes());
        t.extend_from_slice(&i16::MIN.to_le_bytes());
        assert_eq!(
            signal_strength(&signal_msg(&t)).lte.rssnr,
            VALUE_UNAVAILABLE
        );
        let mut t = vec![0x17, 4, 0];
        t.extend_from_slice(&(-100i16).to_le_bytes());
        t.extend_from_slice(&i16::MIN.to_le_bytes());
        assert_eq!(
            signal_strength(&signal_msg(&t)).nr.ss_sinr,
            VALUE_UNAVAILABLE
        );
        assert_eq!(
            signal_strength(&signal_msg(&[0x12, 1, 0, 0]))
                .gsm
                .signal_strength,
            VALUE_UNAVAILABLE
        );
    }

    #[test]
    fn gsm_wcdma_nr_signal() {
        let mut t = vec![0x12, 1, 0, (-89i8) as u8];
        // WCDMA RSSI -80 dBm, Ec/Io -7 dB (14 half-dB steps).
        t.extend_from_slice(&[0x13, 3, 0, (-80i8) as u8, 14, 0]);
        // NR RSRP -100 dBm, SNR 15.0 dB; RSRQ -11 dB.
        t.extend_from_slice(&[0x17, 4, 0]);
        t.extend_from_slice(&(-100i16).to_le_bytes());
        t.extend_from_slice(&150i16.to_le_bytes());
        t.extend_from_slice(&[0x18, 2, 0]);
        t.extend_from_slice(&(-11i16).to_le_bytes());
        let s = signal_strength(&signal_msg(&t));
        assert_eq!(s.gsm.signal_strength, 12);
        assert_eq!(s.gsm.bit_error_rate, VALUE_UNAVAILABLE);
        assert_eq!((s.wcdma.signal_strength, s.wcdma.ecno), (16, 35));
        assert_eq!(s.wcdma.rscp, VALUE_UNAVAILABLE);
        assert_eq!((s.nr.ss_rsrp, s.nr.ss_rsrq, s.nr.ss_sinr), (100, 11, 15));
        assert!(s.nr.csi_cqi_report.is_empty());
        assert_eq!(s.lte, LteSignalStrength::default());
    }
}
