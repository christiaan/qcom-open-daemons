// SPDX-License-Identifier: Apache-2.0

//! Rust mirrors of the `android.hardware.radio` AIDL types this crate
//! fills in, with the same names, numeric values and "unknown" conventions
//! (from the AIDL files in AOSP `hardware/interfaces/radio/aidl`, Android
//! 17, interface version 5). The AIDL service converts them field by field
//! into the generated binder types; this crate doesn't depend on those, so
//! it builds and tests on a host without Soong.
//!
//! Fields the modem doesn't report here are left at the AIDL's "unknown"
//! value ([`VALUE_UNAVAILABLE`], `UNKNOWN` enum members, empty strings).
//! Fields of the AIDL parcelables that aren't mirrored (CDMA and EVDO
//! signal, cell identity details like PCI or EARFCN, ATR, EID) are for the
//! service to fill with those same values.

use qmi::Sensitive;

/// `RadioConst.VALUE_UNAVAILABLE`: an int field the radio doesn't report.
pub const VALUE_UNAVAILABLE: i32 = 0x7FFF_FFFF;
/// `RadioConst.VALUE_UNAVAILABLE_LONG`.
pub const VALUE_UNAVAILABLE_LONG: i64 = 0x7FFF_FFFF_FFFF_FFFF;
/// `RadioConst.CARD_MAX_APPS`: most applications a [`CardStatus`] lists.
pub const CARD_MAX_APPS: usize = 8;

/// `android.hardware.radio.modem.RadioState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum RadioState {
    Off = 0,
    /// Resetting or not booted.
    Unavailable = 1,
    On = 10,
}

/// `android.hardware.radio.RadioTechnology`. Only the members this crate
/// produces; the discriminants are the AIDL values. The legacy CDMA ones
/// are deprecated in the AIDL and never produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum RadioTechnology {
    Unknown = 0,
    Gprs = 1,
    Edge = 2,
    Umts = 3,
    Hsdpa = 9,
    Hsupa = 10,
    Hspa = 11,
    Lte = 14,
    /// HSPA+.
    Hspap = 15,
    /// GSM without packet data.
    Gsm = 16,
    TdScdma = 17,
    /// 5G NR standalone.
    Nr = 20,
}

/// `android.hardware.radio.network.RegState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum RegState {
    NotRegMtNotSearchingOp = 0,
    RegHome = 1,
    NotRegMtSearchingOp = 2,
    RegDenied = 3,
    Unknown = 4,
    RegRoaming = 5,
    /// The `_EM` states: as the plain one, but emergency calls work.
    NotRegMtNotSearchingOpEm = 10,
    NotRegMtSearchingOpEm = 12,
    RegDeniedEm = 13,
    UnknownEm = 14,
}

impl RegState {
    /// Registered, home or roaming.
    pub fn is_registered(self) -> bool {
        matches!(self, RegState::RegHome | RegState::RegRoaming)
    }
}

/// `android.hardware.radio.sim.PinState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum PinState {
    #[default]
    Unknown = 0,
    EnabledNotVerified = 1,
    EnabledVerified = 2,
    Disabled = 3,
    EnabledBlocked = 4,
    EnabledPermBlocked = 5,
}

/// `android.hardware.radio.sim.PersoSubstate` (an AIDL enum without
/// explicit values: members count from 0 in declaration order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum PersoSubstate {
    #[default]
    Unknown = 0,
    InProgress = 1,
    Ready = 2,
    SimNetwork = 3,
    SimNetworkSubset = 4,
    SimCorporate = 5,
    SimServiceProvider = 6,
    SimSim = 7,
    SimNetworkPuk = 8,
    SimNetworkSubsetPuk = 9,
    SimCorporatePuk = 10,
    SimServiceProviderPuk = 11,
    SimSimPuk = 12,
    RuimNetwork1 = 13,
    RuimNetwork2 = 14,
    RuimHrpd = 15,
    RuimCorporate = 16,
    RuimServiceProvider = 17,
    RuimRuim = 18,
    RuimNetwork1Puk = 19,
    RuimNetwork2Puk = 20,
    RuimHrpdPuk = 21,
    RuimCorporatePuk = 22,
    RuimServiceProviderPuk = 23,
    RuimRuimPuk = 24,
    SimSpn = 25,
    SimSpnPuk = 26,
    SimSpEhplmn = 27,
    SimSpEhplmnPuk = 28,
    SimIccid = 29,
    SimIccidPuk = 30,
    SimImpi = 31,
    SimImpiPuk = 32,
    SimNsSp = 33,
    SimNsSpPuk = 34,
}

/// `android.hardware.radio.sim.AppStatus` constants.
pub mod app {
    pub const STATE_UNKNOWN: i32 = 0;
    pub const STATE_DETECTED: i32 = 1;
    pub const STATE_PIN: i32 = 2;
    pub const STATE_PUK: i32 = 3;
    pub const STATE_SUBSCRIPTION_PERSO: i32 = 4;
    pub const STATE_READY: i32 = 5;

    pub const TYPE_UNKNOWN: i32 = 0;
    pub const TYPE_SIM: i32 = 1;
    pub const TYPE_USIM: i32 = 2;
    pub const TYPE_RUIM: i32 = 3;
    pub const TYPE_CSIM: i32 = 4;
    pub const TYPE_ISIM: i32 = 5;
}

/// `android.hardware.radio.sim.AppStatus`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppStatus {
    /// [`app`]`::TYPE_*`.
    pub app_type: i32,
    /// [`app`]`::STATE_*`.
    pub app_state: i32,
    /// Meaningful when `app_state` is [`app::STATE_SUBSCRIPTION_PERSO`].
    pub perso_substate: PersoSubstate,
    /// `aidPtr`: the AID in upper-case hex ("A0000000871002...").
    pub aid: String,
    /// `appLabelPtr`; QMI card status has no label, so empty.
    pub app_label: String,
    pub pin1_replaced: bool,
    pub pin1: PinState,
    pub pin2: PinState,
}

/// `android.hardware.radio.sim.CardStatus` constants.
pub mod card {
    pub const STATE_ABSENT: i32 = 0;
    pub const STATE_PRESENT: i32 = 1;
    pub const STATE_ERROR: i32 = 2;
    pub const STATE_RESTRICTED: i32 = 3;
}

/// `android.hardware.radio.sim.CardStatus`, minus `atr`, `eid` and
/// `supportedMepMode` (the service sends "", "" and `NONE`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardStatus {
    /// [`card`]`::STATE_*`.
    pub card_state: i32,
    pub universal_pin_state: PinState,
    /// Index into `applications`, -1 for none.
    pub gsm_umts_subscription_app_index: i32,
    /// Always -1 (legacy CDMA is unsupported).
    pub cdma_subscription_app_index: i32,
    /// Index of the ISIM application, -1 for none.
    pub ims_subscription_app_index: i32,
    /// At most [`CARD_MAX_APPS`].
    pub applications: Vec<AppStatus>,
    /// Digits of EF ICCID (0x2FE2), once read; `None` sends "".
    pub iccid: Option<Sensitive<String>>,
    /// `slotMap.physicalSlotId`.
    pub physical_slot_id: i32,
    /// `slotMap.portId`.
    pub port_id: i32,
}

/// `android.hardware.radio.RadioError` values the SIM requests answer
/// with (`RadioResponseInfo.error`).
pub mod radio_error {
    pub const NONE: i32 = 0;
    pub const RADIO_NOT_AVAILABLE: i32 = 1;
    pub const PASSWORD_INCORRECT: i32 = 3;
    pub const MISSING_RESOURCE: i32 = 16;
    pub const NO_SUCH_ELEMENT: i32 = 17;
    pub const SIM_PIN2: i32 = 4;
    pub const SIM_PUK2: i32 = 5;
    pub const REQUEST_NOT_SUPPORTED: i32 = 6;
    pub const NO_MEMORY: i32 = 37;
    pub const INTERNAL_ERR: i32 = 38;
    pub const SIM_ERR: i32 = 43;
    pub const INVALID_STATE: i32 = 41;
    pub const INVALID_ARGUMENTS: i32 = 44;
    pub const INVALID_SIM_STATE: i32 = 45;
}

/// `android.hardware.radio.sim.IccIo`: an `iccIoForApp` request (TS 27.007
/// +CRSM). `data` and `pin2` aren't mirrored: only reads are supported so
/// far.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IccIo {
    /// The +CRSM command: READ BINARY 176 (0xB0), READ RECORD 178 (0xB2),
    /// GET RESPONSE 192 (0xC0), ...
    pub command: i32,
    pub file_id: i32,
    /// File ids of the DFs above the EF, in hex, e.g. `"3F007FFF"`; with
    /// or without the MF.
    pub path: String,
    pub p1: i32,
    pub p2: i32,
    pub p3: i32,
    /// The application's AID in hex; empty for card-level files.
    pub aid: String,
}

/// `android.hardware.radio.sim.SimApdu`: an APDU for
/// `iccTransmitApdu{Basic,Logical}Channel`. `isEs10` isn't mirrored (no
/// eUICC).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SimApdu {
    /// The logical channel (0 for the basic channel).
    pub session_id: i32,
    pub cla: i32,
    pub instruction: i32,
    pub p1: i32,
    pub p2: i32,
    /// Lc or Le; negative for a 4-byte APDU (no P3).
    pub p3: i32,
    /// Command data in hex. [`Sensitive`]: it can carry anything written to
    /// the card.
    pub data: Sensitive<String>,
}

/// `android.hardware.radio.sim.IccIoResult`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IccIoResult {
    pub sw1: i32,
    pub sw2: i32,
    /// The bytes read, in hex. [`Sensitive`]: EF ICCID, EF IMSI and the
    /// phone book are read this way.
    pub sim_response: Sensitive<String>,
}

/// `android.hardware.radio.network.OperatorInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OperatorInfo {
    pub alpha_long: String,
    pub alpha_short: String,
    /// MCC and MNC, 5 or 6 digits.
    pub operator_numeric: String,
    /// [`OperatorInfo::STATUS_CURRENT`] etc.
    pub status: i32,
}

impl OperatorInfo {
    pub const STATUS_UNKNOWN: i32 = 0;
    pub const STATUS_AVAILABLE: i32 = 1;
    pub const STATUS_CURRENT: i32 = 2;
    pub const STATUS_FORBIDDEN: i32 = 3;
}

/// The fields every 3GPP `CellIdentity*` parcelable has. The location
/// fields are [`Sensitive`]: with the PLMN they locate the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellIdentityFields {
    pub mcc: String,
    pub mnc: String,
    /// `lac` (GSM, WCDMA, TD-SCDMA) or `tac` (LTE, NR);
    /// [`VALUE_UNAVAILABLE`] if not reported.
    pub area: Sensitive<i32>,
    /// `cid` (GSM, WCDMA, TD-SCDMA), `ci` (LTE) or `nci` (NR);
    /// [`VALUE_UNAVAILABLE`] (as i64) if not reported.
    pub cell: Sensitive<i64>,
    pub operator_names: OperatorInfo,
}

/// `android.hardware.radio.network.CellIdentity` (a union). The variant's
/// remaining fields (ARFCN, PCI, PSC, BSIC, bands, ...) aren't reported by
/// the QMI messages used here: the service sends them as unavailable.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CellIdentity {
    /// `noinit`.
    #[default]
    None,
    Gsm(CellIdentityFields),
    Wcdma(CellIdentityFields),
    TdScdma(CellIdentityFields),
    Lte(CellIdentityFields),
    Nr(CellIdentityFields),
}

/// `android.hardware.radio.network.RegStateResult`, minus
/// `accessTechnologySpecificInfo` (the service sends `noinit`, or
/// `eutranInfo` once it knows the LTE VoPS state).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegStateResult {
    pub reg_state: RegState,
    /// Not [`RadioTechnology::Unknown`] when registered.
    pub rat: RadioTechnology,
    /// `RegistrationFailCause`; 0 (`NONE`): the serving system messages
    /// don't carry the network's reject cause.
    pub reason_for_denial: i32,
    pub cell_identity: CellIdentity,
    /// MCC + MNC of the network registered on, "" if none.
    pub registered_plmn: String,
}

impl Default for RegStateResult {
    /// The AIDL defaults: not registered, not searching, unknown RAT.
    fn default() -> Self {
        RegStateResult {
            reg_state: RegState::NotRegMtNotSearchingOp,
            rat: RadioTechnology::Unknown,
            reason_for_denial: 0,
            cell_identity: CellIdentity::None,
            registered_plmn: String::new(),
        }
    }
}

/// `GsmSignalStrength`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GsmSignalStrength {
    /// ASU, 0..=31 (TS 27.007 8.5).
    pub signal_strength: i32,
    pub bit_error_rate: i32,
    pub timing_advance: i32,
}

/// `WcdmaSignalStrength`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WcdmaSignalStrength {
    /// ASU, 0..=31.
    pub signal_strength: i32,
    pub bit_error_rate: i32,
    /// 0..=96 (TS 27.007 8.69).
    pub rscp: i32,
    /// Ec/No index 0..=49 (TS 27.007 8.69).
    pub ecno: i32,
}

/// `TdscdmaSignalStrength`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TdscdmaSignalStrength {
    pub signal_strength: i32,
    pub bit_error_rate: i32,
    pub rscp: i32,
}

/// `LteSignalStrength`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LteSignalStrength {
    /// ASU from RSSI, 0..=31.
    pub signal_strength: i32,
    /// RSRP in dBm times -1, 44..=140.
    pub rsrp: i32,
    /// RSRQ in dB times -1, 3..=20.
    pub rsrq: i32,
    /// RS-SNR in 0.1 dB, -200..=300.
    pub rssnr: i32,
    pub cqi: i32,
    pub timing_advance: i32,
    pub cqi_table_index: i32,
}

/// `NrSignalStrength`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NrSignalStrength {
    /// SS-RSRP in dBm times -1, 44..=140.
    pub ss_rsrp: i32,
    /// SS-RSRQ in dB times -1, -20..=43.
    pub ss_rsrq: i32,
    /// SS-SINR in dB, -23..=40.
    pub ss_sinr: i32,
    pub csi_rsrp: i32,
    pub csi_rsrq: i32,
    pub csi_sinr: i32,
    pub csi_cqi_table_index: i32,
    /// Empty: no CQI report.
    pub csi_cqi_report: Vec<u8>,
    pub timing_advance: i32,
}

/// `android.hardware.radio.network.SignalStrength` without the deprecated
/// `cdma` and `evdo` members (the service sends them all
/// [`VALUE_UNAVAILABLE`]). A technology not in use has every field
/// unavailable, as the AIDL asks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SignalStrength {
    pub gsm: GsmSignalStrength,
    pub tdscdma: TdscdmaSignalStrength,
    pub wcdma: WcdmaSignalStrength,
    pub lte: LteSignalStrength,
    pub nr: NrSignalStrength,
}

const U: i32 = VALUE_UNAVAILABLE;

impl Default for GsmSignalStrength {
    fn default() -> Self {
        GsmSignalStrength {
            signal_strength: U,
            bit_error_rate: U,
            timing_advance: U,
        }
    }
}

impl Default for WcdmaSignalStrength {
    fn default() -> Self {
        WcdmaSignalStrength {
            signal_strength: U,
            bit_error_rate: U,
            rscp: U,
            ecno: U,
        }
    }
}

impl Default for TdscdmaSignalStrength {
    fn default() -> Self {
        TdscdmaSignalStrength {
            signal_strength: U,
            bit_error_rate: U,
            rscp: U,
        }
    }
}

impl Default for LteSignalStrength {
    fn default() -> Self {
        LteSignalStrength {
            signal_strength: U,
            rsrp: U,
            rsrq: U,
            rssnr: U,
            cqi: U,
            timing_advance: U,
            cqi_table_index: U,
        }
    }
}

impl Default for NrSignalStrength {
    fn default() -> Self {
        NrSignalStrength {
            ss_rsrp: U,
            ss_rsrq: U,
            ss_sinr: U,
            csi_rsrp: U,
            csi_rsrq: U,
            csi_sinr: U,
            csi_cqi_table_index: U,
            csi_cqi_report: Vec::new(),
            timing_advance: U,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spot checks against the AIDL files' numbering.
    #[test]
    fn aidl_values() {
        assert_eq!(RadioState::On as i32, 10);
        assert_eq!(RadioTechnology::Lte as i32, 14);
        assert_eq!(RadioTechnology::Gsm as i32, 16);
        assert_eq!(RadioTechnology::Nr as i32, 20);
        assert_eq!(RegState::RegRoaming as i32, 5);
        assert_eq!(RegState::UnknownEm as i32, 14);
        assert_eq!(PinState::EnabledPermBlocked as i32, 5);
        assert_eq!(PersoSubstate::SimSimPuk as i32, 12);
        assert_eq!(PersoSubstate::SimSpn as i32, 25);
        assert_eq!(PersoSubstate::SimNsSpPuk as i32, 34);
        assert_eq!(LteSignalStrength::default().rsrp, 0x7fff_ffff);
        assert_eq!(radio_error::SIM_ERR, 43);
        assert_eq!(radio_error::INVALID_SIM_STATE, 45);
    }
}
