// SPDX-License-Identifier: Apache-2.0

//! The QMI requests a service sends when the modem's services appear (at
//! start and after [`crate::Event::ModemGone`]), so that the indications
//! [`crate::RilState`] needs start flowing.

use qmi::nas::{IndicationRegistration, SignalThresholds};
use qmi::uim;

/// UIM Register Events mask: card status changes.
pub const UIM_EVENTS: u32 = uim::event::CARD_STATUS;

/// NAS Register Indications: serving system, signal info and network
/// rejects (with System Info indications left as they are: not
/// registered, so not sent).
pub fn nas_indications() -> IndicationRegistration {
    IndicationRegistration {
        serving_system: Some(true),
        signal_info: Some(true),
        network_reject: Some((true, false)),
        ..Default::default()
    }
}

/// NAS Config Signal Info thresholds. The modem sends no Signal Info
/// indication until some are set. These are Android's default level
/// boundaries (CarrierConfig: GSM RSSI -107/-103/-97/-89 dBm, LTE RSRP
/// -128/-118/-108/-98 dBm), so each change of bars is reported. When
/// Android sets its own with `setSignalStrengthReportingCriteria`, the
/// service replaces them.
pub fn signal_thresholds() -> SignalThresholds {
    SignalThresholds {
        rssi: vec![-107, -103, -97, -89],
        rsrq: Vec::new(),
        rsrp: vec![-128, -118, -108, -98],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_encode() {
        let reg = nas_indications().encode();
        // Serving system (0x13), signal info (0x19) and network reject
        // (0x21: enable, don't suppress System Info), nothing else.
        assert_eq!(reg, vec![0x13, 1, 0, 1, 0x19, 1, 0, 1, 0x21, 2, 0, 1, 0]);
        let th = signal_thresholds().encode().unwrap();
        assert!(th.starts_with(&[0x10, 5, 0, 4]));
        assert_eq!(UIM_EVENTS, 1);
    }
}
