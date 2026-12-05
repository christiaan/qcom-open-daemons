// SPDX-License-Identifier: Apache-2.0

//! QMI DMS operating mode to `IRadioModem`'s radio state.

use crate::aidl::RadioState;
use qmi::dms::operating_mode;

/// Maps a DMS operating mode (Get Operating Mode response or the Event
/// Report indication's TLV 0x14).
///
/// Online is on and the low-power modes are off: `setRadioPower` moves
/// between those two. Offline (the modem needs a reset to come back),
/// factory test, resetting, shutting down and unknown values are
/// unavailable, so Android waits instead of asking for radio power.
pub fn radio_state(mode: u8) -> RadioState {
    match mode {
        operating_mode::ONLINE => RadioState::On,
        operating_mode::LOW_POWER
        | operating_mode::PERSISTENT_LOW_POWER
        | operating_mode::MODE_ONLY_LOW_POWER => RadioState::Off,
        _ => RadioState::Unavailable,
    }
}

/// The DMS operating mode that `setRadioPower(on)` asks for.
pub fn operating_mode_for_power(on: bool) -> u8 {
    if on {
        operating_mode::ONLINE
    } else {
        operating_mode::LOW_POWER
    }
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
        assert_eq!(
            radio_state(operating_mode::OFFLINE),
            RadioState::Unavailable
        );
        assert_eq!(
            radio_state(operating_mode::RESETTING),
            RadioState::Unavailable
        );
        assert_eq!(radio_state(0x55), RadioState::Unavailable);
        for on in [true, false] {
            assert_eq!(
                radio_state(operating_mode_for_power(on)) == RadioState::On,
                on
            );
        }
    }
}
