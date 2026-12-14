// SPDX-License-Identifier: Apache-2.0

//! QMI DMS operating mode to `IRadioModem`'s radio state.

use crate::aidl::RadioState;
use qmi::dms::operating_mode;
use std::time::Duration;

/// Maps a DMS operating mode (Get Operating Mode response or the Event
/// Report indication's TLV 0x14).
///
/// `IRadioModem`'s UNAVAILABLE means the modem can't take requests at
/// all; Android then asks for nothing, not even the baseband version or
/// radio power (its `EVENT_RADIO_AVAILABLE` only fires when the state
/// leaves UNAVAILABLE). A modem that answers DMS is available, whatever
/// its mode: online is on, every other steady mode is off. That includes
/// offline and factory test, from which the modem can't go online without
/// a reset (ModemManager's `load_power_state` also reports offline as
/// powered off). Only the transient resetting and shutting-down modes are
/// unavailable: the modem's services are about to leave.
pub fn radio_state(mode: u8) -> RadioState {
    match mode {
        operating_mode::ONLINE => RadioState::On,
        operating_mode::RESETTING | operating_mode::SHUTTING_DOWN => RadioState::Unavailable,
        _ => RadioState::Off,
    }
}

/// Modes the modem leaves by itself, so one reading isn't the answer:
/// shutting down and resetting. Used to poll Get Operating Mode.
pub fn is_transient(mode: u8) -> bool {
    matches!(
        mode,
        operating_mode::RESETTING | operating_mode::SHUTTING_DOWN
    )
}

/// The DMS operating mode that `setRadioPower(on)` asks for.
pub fn operating_mode_for_power(on: bool) -> u8 {
    if on {
        operating_mode::ONLINE
    } else {
        operating_mode::LOW_POWER
    }
}

/// The low-power modes `setRadioPower(false)` is satisfied with.
pub fn is_low_power(mode: u8) -> bool {
    matches!(
        mode,
        operating_mode::LOW_POWER
            | operating_mode::PERSISTENT_LOW_POWER
            | operating_mode::MODE_ONLY_LOW_POWER
    )
}

/// Whether `mode` already gives what `setRadioPower(on)` asks for, so no
/// Set Operating Mode is needed. Off is satisfied by any mode in which the
/// radio doesn't transmit: the low-power ones, offline and factory test.
/// Asking an offline modem for low power fails with `INVALID_TRANSITION`
/// (only reset leaves offline), and Android sends `setRadioPower(false)`
/// right after `rilConnected`, so that request must not fail.
pub fn power_satisfied(on: bool, mode: u8) -> bool {
    if on {
        mode == operating_mode::ONLINE
    } else {
        is_low_power(mode)
            || mode == operating_mode::OFFLINE
            || mode == operating_mode::FACTORY_TEST
    }
}

/// What to do after Set Operating Mode to `target` failed with QMI
/// `error`, given the mode read back afterwards (`None` if unknown).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerOutcome {
    /// The modem is where it was asked to be: success.
    Done,
    /// `DEVICE_NOT_READY`: the modem is still starting (no PDC/MCFG
    /// configuration yet, say). Try again later, see [`retry_delay`].
    RetryLater,
    /// `INVALID_TRANSITION` to online from a persistent or mode-only
    /// low-power mode: go through plain low power first, once.
    ViaLowPower,
    /// Nothing to retry: answer the error.
    Failed,
}

pub fn after_set_failure(target: u8, error: u16, now: Option<u8>) -> PowerOutcome {
    use qmi::error_code::{DEVICE_NOT_READY, INVALID_TRANSITION, NO_EFFECT};
    let on = target == operating_mode::ONLINE;
    if error == NO_EFFECT || now.is_some_and(|m| power_satisfied(on, m)) {
        return PowerOutcome::Done;
    }
    match (error, now) {
        // Offline and factory test only leave through a reset: retrying
        // online can't help.
        (_, Some(operating_mode::OFFLINE | operating_mode::FACTORY_TEST)) if on => {
            PowerOutcome::Failed
        }
        (DEVICE_NOT_READY, _) => PowerOutcome::RetryLater,
        (
            INVALID_TRANSITION,
            Some(operating_mode::PERSISTENT_LOW_POWER | operating_mode::MODE_ONLY_LOW_POWER),
        ) if on => PowerOutcome::ViaLowPower,
        _ => PowerOutcome::Failed,
    }
}

/// The wait before retry number `attempt` (0 = the first retry) of a Set
/// Operating Mode that failed with `DEVICE_NOT_READY`: 1, 2, 4, 8, 16, 30,
/// 30, ... seconds, ten retries (about two and a half minutes), then
/// `None`.
pub const POWER_RETRIES: u32 = 10;

pub fn retry_delay(attempt: u32) -> Option<Duration> {
    (attempt < POWER_RETRIES).then(|| Duration::from_secs((1u64 << attempt.min(5)).min(30)))
}

/// Get Operating Mode's offline reason bits (TLV 0x10), libqmi's
/// `QmiDmsOfflineReason`, for the log.
pub fn offline_reason_names(bits: u16) -> String {
    const NAMES: [&str; 4] = [
        "host-image-misconfiguration",
        "pri-image-misconfiguration",
        "pri-version-incompatible",
        "device-memory-full",
    ];
    let mut v: Vec<String> = NAMES
        .iter()
        .enumerate()
        .filter(|(i, _)| bits & (1 << i) != 0)
        .map(|(_, n)| n.to_string())
        .collect();
    let rest = bits & !0x000f;
    if rest != 0 {
        v.push(format!("0x{rest:04x}"));
    }
    if v.is_empty() {
        v.push("none".into());
    }
    v.join("|")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        assert_eq!(radio_state(operating_mode::ONLINE), RadioState::On);
        assert_eq!(radio_state(operating_mode::LOW_POWER), RadioState::Off);
        assert_eq!(
            radio_state(operating_mode::PERSISTENT_LOW_POWER),
            RadioState::Off
        );
        // Reachable but not transmitting: off, not unavailable.
        assert_eq!(radio_state(operating_mode::OFFLINE), RadioState::Off);
        assert_eq!(radio_state(operating_mode::FACTORY_TEST), RadioState::Off);
        assert_eq!(
            radio_state(operating_mode::MODE_ONLY_LOW_POWER),
            RadioState::Off
        );
        assert_eq!(
            radio_state(operating_mode::SHUTTING_DOWN),
            RadioState::Unavailable
        );
        assert_eq!(
            radio_state(operating_mode::RESETTING),
            RadioState::Unavailable
        );
        assert_eq!(radio_state(0x55), RadioState::Off);
        for on in [true, false] {
            assert_eq!(
                radio_state(operating_mode_for_power(on)) == RadioState::On,
                on
            );
        }
    }

    #[test]
    fn satisfied() {
        use operating_mode::*;
        assert!(power_satisfied(true, ONLINE));
        assert!(!power_satisfied(true, LOW_POWER));
        for m in [
            LOW_POWER,
            PERSISTENT_LOW_POWER,
            MODE_ONLY_LOW_POWER,
            OFFLINE,
            FACTORY_TEST,
        ] {
            assert!(power_satisfied(false, m), "{m}");
        }
        assert!(!power_satisfied(false, ONLINE));
        assert!(!power_satisfied(false, RESETTING));
    }

    #[test]
    fn set_failures() {
        use operating_mode::*;
        use qmi::error_code::*;
        use PowerOutcome::*;
        // What #222's first run logged: low power from offline (60) and
        // online while not ready (52).
        assert_eq!(
            after_set_failure(LOW_POWER, INVALID_TRANSITION, Some(OFFLINE)),
            Done
        );
        assert_eq!(
            after_set_failure(LOW_POWER, INVALID_TRANSITION, Some(FACTORY_TEST)),
            Done
        );
        assert_eq!(
            after_set_failure(ONLINE, DEVICE_NOT_READY, Some(LOW_POWER)),
            RetryLater
        );
        assert_eq!(
            after_set_failure(ONLINE, DEVICE_NOT_READY, None),
            RetryLater
        );
        assert_eq!(
            after_set_failure(ONLINE, DEVICE_NOT_READY, Some(OFFLINE)),
            Failed
        );
        assert_eq!(
            after_set_failure(ONLINE, INVALID_TRANSITION, Some(FACTORY_TEST)),
            Failed
        );
        // Already there.
        assert_eq!(after_set_failure(ONLINE, NO_EFFECT, None), Done);
        assert_eq!(after_set_failure(ONLINE, INTERNAL, Some(ONLINE)), Done);
        assert_eq!(
            after_set_failure(ONLINE, INVALID_TRANSITION, Some(PERSISTENT_LOW_POWER)),
            ViaLowPower
        );
        assert_eq!(
            after_set_failure(ONLINE, INVALID_TRANSITION, Some(LOW_POWER)),
            Failed
        );
        assert_eq!(after_set_failure(LOW_POWER, INTERNAL, Some(ONLINE)), Failed);
    }

    #[test]
    fn backoff() {
        let d: Vec<u64> = (0..12)
            .filter_map(retry_delay)
            .map(|d| d.as_secs())
            .collect();
        assert_eq!(d, vec![1, 2, 4, 8, 16, 30, 30, 30, 30, 30]);
    }

    #[test]
    fn offline_reasons() {
        assert_eq!(offline_reason_names(0), "none");
        assert_eq!(offline_reason_names(0x0002), "pri-image-misconfiguration");
        assert_eq!(
            offline_reason_names(0x0101),
            "host-image-misconfiguration|0x0100"
        );
    }
}
