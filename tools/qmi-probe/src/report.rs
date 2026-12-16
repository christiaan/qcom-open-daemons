// SPDX-License-Identifier: Apache-2.0

//! One-line summaries of decoded QMI data, with every identifier and
//! location left out.

use qmi::{dms, nas, uim, Sensitive};
use std::collections::BTreeMap;
use std::fmt::Display;

/// Control characters replaced, length capped: modem strings go to a
/// terminal.
pub fn printable(s: &str) -> String {
    s.chars()
        .take(128)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// `name(raw)`: the raw value shows when a name is wrong.
fn named<T: Display + Copy>(name: fn(T) -> &'static str, v: T) -> String {
    format!("{}({v})", name(v))
}

/// `present (N chars)` or `absent`; never the value.
fn presence(v: &Option<Sensitive<String>>) -> String {
    match v {
        Some(s) => format!("present ({} chars)", s.expose().chars().count()),
        None => "absent".into(),
    }
}

pub fn describe_ids(ids: &dms::DeviceIds) -> String {
    format!(
        "imei {}, imei-sv {}, esn {}, meid {} (values not shown)",
        presence(&ids.imei),
        presence(&ids.imei_sv),
        presence(&ids.esn),
        presence(&ids.meid)
    )
}

pub fn describe_mode(m: &dms::OperatingMode) -> String {
    let mut s = format!("{} ({})", dms::operating_mode::name(m.mode), m.mode);
    if let Some(r) = m.offline_reason {
        s += &format!(", offline reason {r:#06x}");
    }
    if let Some(h) = m.hardware_restricted {
        s += &format!(", hardware restricted {h}");
    }
    s
}

fn describe_app(a: &uim::Application) -> String {
    format!(
        "{} {} (pin1 {}, {} tries; puk1 {} tries; perso state {})",
        named(uim::app_type::name, a.app_type),
        named(uim::app_state::name, a.state),
        named(uim::pin_state::name, a.pin1_state),
        a.pin1_retries,
        a.puk1_retries,
        a.personalization_state
    )
}

/// One line per card, then the primary GW application.
pub fn describe_card_status(cs: &uim::CardStatus) -> Vec<String> {
    let mut v = Vec::new();
    if cs.cards.is_empty() {
        v.push("no card slots reported".into());
    }
    for (i, c) in cs.cards.iter().enumerate() {
        let mut s = format!("card {i}: {}", named(uim::card_state::name, c.state));
        if c.state == uim::card_state::ERROR {
            s += &format!(" (error {})", c.error);
        }
        if c.state == uim::card_state::PRESENT {
            s += &format!(", upin {}", named(uim::pin_state::name, c.upin_state));
        }
        let apps: Vec<String> = c.applications.iter().map(describe_app).collect();
        if !apps.is_empty() {
            s += &format!(", apps: {}", apps.join("; "));
        }
        v.push(s);
    }
    v.push(match cs.index_gw_primary.get() {
        Some((c, a)) => format!("primary GW app: card {c} app {a}"),
        None => "primary GW app: none".into(),
    });
    v
}

pub fn describe_serving(ss: &nas::ServingSystem) -> String {
    let r = &ss.registration;
    let radios: Vec<String> = r
        .radio_interfaces
        .iter()
        .map(|&i| named(nas::radio_interface::name, i))
        .collect();
    let mut s = format!(
        "{}, cs {}, ps {}, radio [{}]",
        named(nas::registration_state::name, r.state),
        named(nas::attach_state::name, r.cs_attach),
        named(nas::attach_state::name, r.ps_attach),
        radios.join(",")
    );
    if let Some(p) = &ss.plmn {
        // Two MNC digits unless the modem says three; without that TLV a
        // three-digit MNC under 100 shows one zero short.
        let digits = if ss.mnc_three_digits == Some(true) {
            3
        } else {
            2
        };
        s += &format!(
            ", plmn {:03}/{:0digits$} \"{}\"",
            p.mcc,
            p.mnc,
            printable(&String::from_utf8_lossy(&p.description))
        );
    }
    if let Some(ro) = ss.roaming {
        s += if ro == nas::roaming::ON {
            ", roaming"
        } else {
            ", home"
        };
    }
    if let Some(d) = &ss.detailed_status {
        s += &format!(
            ", service {} (domain {}{})",
            named(nas::service_status::name, d.status),
            d.capability,
            if d.forbidden { ", forbidden" } else { "" }
        );
    }
    let cell = ss.lac.is_some() || ss.cell_id.is_some() || ss.lte_tac.is_some();
    s += if cell {
        ", cell location present (not shown)"
    } else {
        ", no cell location"
    };
    s
}

pub fn describe_signal(sig: &nas::SignalInfo) -> String {
    let mut v = Vec::new();
    if let Some(c) = sig.cdma {
        v.push(format!("cdma rssi {} dBm ecio {}", c.rssi, c.ecio));
    }
    if let Some(r) = sig.gsm_rssi {
        v.push(format!("gsm rssi {r} dBm"));
    }
    if let Some(w) = sig.wcdma {
        v.push(format!("wcdma rssi {} dBm ecio {}", w.rssi, w.ecio));
    }
    if let Some(l) = sig.lte {
        v.push(format!(
            "lte rssi {} dBm rsrq {} dB rsrp {} dBm snr {:.1} dB",
            l.rssi,
            l.rsrq,
            l.rsrp,
            l.snr as f32 / 10.0
        ));
    }
    if let Some(n) = sig.nr5g {
        v.push(format!(
            "5g rsrp {} dBm snr {:.1} dB",
            n.rsrp,
            n.snr as f32 / 10.0
        ));
    }
    if v.is_empty() {
        "no radio".into()
    } else {
        v.join("; ")
    }
}

/// `k1 n1, k2 n2` or `none`.
pub fn join_counts<K: Display, V: Display>(m: &BTreeMap<K, V>) -> String {
    if m.is_empty() {
        return "none".into();
    }
    m.iter()
        .map(|(k, v)| format!("{k} {v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_never_printed() {
        let ids = dms::DeviceIds {
            imei: Some(Sensitive::new("000000000000001".into())),
            imei_sv: Some(Sensitive::new("01".into())),
            esn: None,
            meid: None,
        };
        let s = describe_ids(&ids);
        assert_eq!(
            s,
            "imei present (15 chars), imei-sv present (2 chars), esn absent, meid absent \
             (values not shown)"
        );
    }

    #[test]
    fn serving_system_hides_cell() {
        let ss = nas::ServingSystem {
            registration: nas::Registration {
                state: nas::registration_state::REGISTERED,
                cs_attach: nas::attach_state::ATTACHED,
                ps_attach: nas::attach_state::ATTACHED,
                selected_network: nas::network_type::THREEGPP,
                radio_interfaces: vec![nas::radio_interface::LTE],
            },
            roaming: Some(nas::roaming::OFF),
            plmn: Some(nas::Plmn {
                mcc: 1,
                mnc: 1,
                description: "Test\x07".into(),
            }),
            lac: Some(Sensitive::new(4321)),
            cell_id: Some(Sensitive::new(98765)),
            lte_tac: Some(Sensitive::new(1234)),
            ..Default::default()
        };
        let s = describe_serving(&ss);
        assert_eq!(
            s,
            "registered(1), cs attached(1), ps attached(1), radio [lte(8)], plmn 001/01 \"Test?\", \
             home, cell location present (not shown)"
        );
        let ss = nas::ServingSystem {
            mnc_three_digits: Some(true),
            ..ss
        };
        assert!(describe_serving(&ss).contains("plmn 001/001 "));
    }

    #[test]
    fn card_status_lines() {
        let cs = uim::CardStatus {
            index_gw_primary: uim::AppIndex::NONE,
            index_1x_primary: uim::AppIndex::NONE,
            index_gw_secondary: uim::AppIndex::NONE,
            index_1x_secondary: uim::AppIndex::NONE,
            cards: vec![uim::Card {
                state: uim::card_state::ABSENT,
                upin_state: 0,
                upin_retries: 0,
                upuk_retries: 0,
                error: 0,
                applications: vec![],
            }],
        };
        assert_eq!(
            describe_card_status(&cs),
            ["card 0: absent(0)", "primary GW app: none"]
        );
    }

    #[test]
    fn signal_and_mode() {
        let sig = nas::SignalInfo {
            lte: Some(nas::LteSignal {
                rssi: -64,
                rsrq: -10,
                rsrp: -100,
                snr: 123,
            }),
            ..Default::default()
        };
        assert_eq!(
            describe_signal(&sig),
            "lte rssi -64 dBm rsrq -10 dB rsrp -100 dBm snr 12.3 dB"
        );
        assert_eq!(describe_signal(&Default::default()), "no radio");
        let m = dms::OperatingMode {
            mode: 1,
            offline_reason: None,
            hardware_restricted: Some(false),
        };
        assert_eq!(
            describe_mode(&m),
            "low-power (1), hardware restricted false"
        );
    }
}
