// SPDX-License-Identifier: Apache-2.0

//! `IRadioData` over QMI WDS: what to ask the modem for a data profile
//! (IP families, APN, authentication), the `SetupDataCallResult` from Get
//! Current Settings, and WDS call end reasons as `DataCallFailCause`.
//!
//! The AIDL side is AOSP's `android.hardware.radio.data` (V5):
//! `DataProfileInfo`, `SetupDataCallResult`, `PdpProtocolType`,
//! `ApnAuthType`, `DataCallFailCause`. The QMI side is the `qmi` crate's
//! `wds` module (libqmi's definitions). WDS reports 3GPP rejects with the
//! TS 24.008/24.301 ESM cause, which `DataCallFailCause` uses as its own
//! value; the other reasons are matched by name.
//!
//! Privacy: the profile's user name and password are [`Sensitive`]; IP
//! addresses are plain strings and are logged at debug level only.

use qmi::wds::{self, ip_family, CurrentSettings};
use qmi::Sensitive;
use std::net::{IpAddr, Ipv4Addr};

/// `PdpProtocolType`.
pub mod protocol {
    pub const UNKNOWN: i32 = -1;
    pub const IP: i32 = 0;
    pub const IPV6: i32 = 1;
    pub const IPV4V6: i32 = 2;
    pub const PPP: i32 = 3;
    pub const NON_IP: i32 = 4;
    pub const UNSTRUCTURED: i32 = 5;
}

/// `ApnAuthType`.
pub mod auth_type {
    pub const NO_PAP_NO_CHAP: i32 = 0;
    pub const PAP_NO_CHAP: i32 = 1;
    pub const NO_PAP_CHAP: i32 = 2;
    pub const PAP_CHAP: i32 = 3;
}

/// `SetupDataCallResult.DATA_CONNECTION_STATUS_*`.
pub mod link_status {
    pub const INACTIVE: i32 = 0;
    pub const ACTIVE: i32 = 2;
}

/// The `DataCallFailCause` values this module returns by name.
pub mod cause {
    pub const NONE: i32 = 0;
    pub const OPERATOR_BARRED: i32 = 0x08;
    pub const LLC_SNDCP: i32 = 0x19;
    pub const INSUFFICIENT_RESOURCES: i32 = 0x1A;
    pub const MISSING_UNKNOWN_APN: i32 = 0x1B;
    pub const UNKNOWN_PDP_ADDRESS_TYPE: i32 = 0x1C;
    pub const USER_AUTHENTICATION: i32 = 0x1D;
    pub const ACTIVATION_REJECT_GGSN: i32 = 0x1E;
    pub const ACTIVATION_REJECT_UNSPECIFIED: i32 = 0x1F;
    pub const SERVICE_OPTION_NOT_SUPPORTED: i32 = 0x20;
    pub const SERVICE_OPTION_NOT_SUBSCRIBED: i32 = 0x21;
    pub const SERVICE_OPTION_OUT_OF_ORDER: i32 = 0x22;
    pub const NSAPI_IN_USE: i32 = 0x23;
    pub const REGULAR_DEACTIVATION: i32 = 0x24;
    pub const QOS_NOT_ACCEPTED: i32 = 0x25;
    pub const NETWORK_FAILURE: i32 = 0x26;
    pub const UMTS_REACTIVATION_REQ: i32 = 0x27;
    pub const TFT_SEMANTIC_ERROR: i32 = 0x29;
    pub const TFT_SYTAX_ERROR: i32 = 0x2A;
    pub const UNKNOWN_PDP_CONTEXT: i32 = 0x2B;
    pub const FILTER_SEMANTIC_ERROR: i32 = 0x2C;
    pub const FILTER_SYTAX_ERROR: i32 = 0x2D;
    pub const PDP_WITHOUT_ACTIVE_TFT: i32 = 0x2E;
    pub const MAX_ACTIVE_PDP_CONTEXT_REACHED: i32 = 0x41;
    pub const INVALID_TRANSACTION_ID: i32 = 0x51;
    pub const MESSAGE_INCORRECT_SEMANTIC: i32 = 0x5F;
    pub const INVALID_MANDATORY_INFO: i32 = 0x60;
    pub const MESSAGE_TYPE_UNSUPPORTED: i32 = 0x61;
    pub const MSG_TYPE_NONCOMPATIBLE_STATE: i32 = 0x62;
    pub const UNKNOWN_INFO_ELEMENT: i32 = 0x63;
    pub const CONDITIONAL_IE_ERROR: i32 = 0x64;
    pub const PROTOCOL_ERRORS: i32 = 0x6F;
    pub const SIGNAL_LOST: i32 = -3;
    pub const ERROR_UNSPECIFIED: i32 = 0xffff;
    pub const CLOSE_IN_PROGRESS: i32 = 0x7EE;
    pub const NETWORK_INITIATED_TERMINATION: i32 = 0x7EF;
    pub const PDP_PPP_NOT_SUPPORTED: i32 = 0x7F6;
    pub const NON_IP_NOT_SUPPORTED: i32 = 0x815;
    pub const DATA_SETTINGS_DISABLED: i32 = 0x80F;
}

/// The 3GPP ESM/SM causes (TS 24.008 10.5.6.6, TS 24.301 9.9.4.4) that
/// `DataCallFailCause` lists under the same value.
const THREE_GPP_CAUSES: &[i32] = &[
    0x08, 0x0E, 0x19, 0x1A, 0x1B, 0x1C, 0x1D, 0x1E, 0x1F, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26,
    0x27, 0x28, 0x29, 0x2A, 0x2B, 0x2C, 0x2D, 0x2E, 0x30, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38,
    0x39, 0x3A, 0x3B, 0x3C, 0x41, 0x42, 0x51, 0x5F, 0x60, 0x61, 0x62, 0x63, 0x64, 0x65, 0x6F, 0x70,
    0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x7B, 0x7C, 0x7F, 0x80,
];

/// WDS internal verbose reasons (`QmiWdsVerboseCallEndReasonInternal`) and
/// the `DataCallFailCause` of the same name.
const INTERNAL_CAUSES: &[(i16, i32)] = &[
    (205, 0x7EE), // CLOSE_IN_PROGRESS
    (206, 0x7EF), // NETWORK_INITIATED_TERMINATION
    (207, 0x7F0), // APP_PREEMPTED -> MODEM_APP_PREEMPTED
    (208, 0x7F1), // PDN_IPV4_CALL_DISALLOWED
    (209, 0x7F2), // PDN_IPV4_CALL_THROTTLED
    (210, 0x7F3), // PDN_IPV6_CALL_DISALLOWED
    (211, 0x7F4), // PDN_IPV6_CALL_THROTTLED
    (212, 0x7F5), // MODEM_RESTART
    (213, 0x7F6), // PDP_PPP_NOT_SUPPORTED
    (214, 0x7F7), // UNPREFERRED_RAT
    (215, 0x7F8), // PHYSICAL_LINK_CLOSE_IN_PROGRESS
    (216, 0x7F9), // APN_PENDING_HANDOVER
    (217, 0x7FA), // PROFILE_BEARER_INCOMPATIBLE
    (218, 0x7FB), // MMGDSI_CARD_EVENT -> SIM_CARD_CHANGED
    (219, 0x7FC), // LPM_OR_POWER_DOWN -> LOW_POWER_MODE_OR_POWERING_DOWN
    (220, 0x7FD), // APN_DISABLED
    (221, 0x7FE), // MPIT_EXPIRED -> MAX_PPP_INACTIVITY_TIMER_EXPIRED
    (222, 0x7FF), // IPV6_ADDRESS_TRANSFER_FAILED
    (223, 0x800), // TRAT_SWAP_FAILED
    (226, 0x802), // MIP_CONFIG_FAILURE
    (227, 0x803), // PDN_INACTIVITY_TIMER_EXPIRED
    (228, 0x804), // MAX_V4_CONNECTIONS
    (229, 0x805), // MAX_V6_CONNECTIONS
    (230, 0x806), // APN_MISMATCH
    (231, 0x807), // IP_VERSION_MISMATCH
    (232, 0x808), // DUN_CALL_DISALLOWED
    (234, 0x809), // EPC_NONEPC_TRANSITION
    (237, 0x80A), // INTERFACE_IN_USE
    (239, 0x80B), // APN_DISALLOWED_ON_ROAMING
    (240, 0x80C), // APN_PARAMETER_CHANGE
    (242, 0x80D), // NULL_APN_DISALLOWED
    (243, 0x80E), // THERMAL_MITIGATION
    (245, 0x80F), // DATA_SETTINGS_DISABLED
    (246, 0x810), // DATA_ROAMING_SETTINGS_DISABLED
    (254, 0x813), // DDS_SWITCH_IN_PROGRESS
    (255, 0x814), // CALL_DISALLOWED_IN_ROAMING
    (257, 0x815), // NON_IP_NOT_SUPPORTED
    (258, 0x816), // PDN_NON_IP_CALL_THROTTLED
    (259, 0x817), // PDN_NON_IP_CALL_DISALLOWED
];

/// Generic WDS call end reasons (`QmiWdsCallEndReason`) and their
/// `DataCallFailCause`.
fn generic_cause(reason: u16) -> Option<i32> {
    use cause::*;
    Some(match reason {
        2 | 5 | 1008 => REGULAR_DEACTIVATION, // client end, release normal
        3 | 4 | 1002 => SIGNAL_LOST,          // no service, fade
        9 => CLOSE_IN_PROGRESS,
        10 => USER_AUTHENTICATION,
        1003 => NETWORK_INITIATED_TERMINATION,
        1004 => LLC_SNDCP,
        1005 => INSUFFICIENT_RESOURCES,
        1006 => SERVICE_OPTION_OUT_OF_ORDER,
        1007 => NSAPI_IN_USE,
        1009 => NETWORK_FAILURE,
        1010 => UMTS_REACTIVATION_REQ,
        1011 => PROTOCOL_ERRORS,
        1012 => OPERATOR_BARRED,
        1013 => MISSING_UNKNOWN_APN,
        1014 => UNKNOWN_PDP_ADDRESS_TYPE,
        1015 => ACTIVATION_REJECT_GGSN,
        1016 => ACTIVATION_REJECT_UNSPECIFIED,
        1017 => SERVICE_OPTION_NOT_SUPPORTED,
        1018 => SERVICE_OPTION_NOT_SUBSCRIBED,
        1019 => QOS_NOT_ACCEPTED,
        1020 => TFT_SEMANTIC_ERROR,
        1021 => TFT_SYTAX_ERROR,
        1022 => UNKNOWN_PDP_CONTEXT,
        1023 => FILTER_SEMANTIC_ERROR,
        1024 => FILTER_SYTAX_ERROR,
        1025 => PDP_WITHOUT_ACTIVE_TFT,
        1026 => INVALID_TRANSACTION_ID,
        1027 => MESSAGE_INCORRECT_SEMANTIC,
        1028 => INVALID_MANDATORY_INFO,
        1029 => MESSAGE_TYPE_UNSUPPORTED,
        1030 => MSG_TYPE_NONCOMPATIBLE_STATE,
        1031 => UNKNOWN_INFO_ELEMENT,
        1032 => CONDITIONAL_IE_ERROR,
        _ => return None,
    })
}

/// The `DataCallFailCause` of a call that failed or ended: the verbose
/// 3GPP cause if WDS gave one Android knows, else the internal verbose
/// reason, else the generic reason, else `ERROR_UNSPECIFIED`.
pub fn fail_cause(end: &wds::CallEnd) -> i32 {
    if let Some((t, r)) = end.verbose {
        let r32 = i32::from(r);
        match t {
            wds::verbose_type::THREE_GPP if THREE_GPP_CAUSES.contains(&r32) => return r32,
            wds::verbose_type::INTERNAL => {
                if let Some(&(_, c)) = INTERNAL_CAUSES.iter().find(|(i, _)| *i == r) {
                    return c;
                }
            }
            _ => {}
        }
    }
    end.reason
        .and_then(generic_cause)
        .unwrap_or(cause::ERROR_UNSPECIFIED)
}

/// `DataProfileInfo`: the fields a call needs. `Debug` hides the
/// credentials.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DataProfile {
    pub profile_id: i32,
    pub apn: String,
    /// [`protocol`].
    pub protocol: i32,
    pub roaming_protocol: i32,
    /// [`auth_type`].
    pub auth_type: i32,
    pub user: Sensitive<String>,
    pub password: Sensitive<String>,
    pub mtu_v4: i32,
    pub mtu_v6: i32,
}

/// What to start for a profile: one WDS call per IP family, as
/// ModemManager does for IPv4v6.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallPlan {
    /// [`ip_family`] values, IPv4 first.
    pub families: Vec<u8>,
    /// [`wds::auth`] bits; `None` when the profile asks for none and has
    /// no user name (the modem's default then applies).
    pub auth: Option<u8>,
}

/// Plans a `setupDataCall` for `p`: the protocol for the current
/// registration (`roaming`) gives the families. PPP and non-IP types
/// fail with their cause.
pub fn plan(p: &DataProfile, roaming: bool) -> Result<CallPlan, i32> {
    let proto = if roaming {
        p.roaming_protocol
    } else {
        p.protocol
    };
    let families = match proto {
        protocol::IP => vec![ip_family::IPV4],
        protocol::IPV6 => vec![ip_family::IPV6],
        protocol::IPV4V6 | protocol::UNKNOWN => vec![ip_family::IPV4, ip_family::IPV6],
        protocol::PPP => return Err(cause::PDP_PPP_NOT_SUPPORTED),
        _ => return Err(cause::NON_IP_NOT_SUPPORTED),
    };
    let bits = match p.auth_type {
        auth_type::PAP_NO_CHAP => wds::auth::PAP,
        auth_type::NO_PAP_CHAP => wds::auth::CHAP,
        auth_type::PAP_CHAP => wds::auth::PAP | wds::auth::CHAP,
        _ => wds::auth::NONE,
    };
    let auth = (bits != wds::auth::NONE || !p.user.expose().is_empty()).then_some(bits);
    Ok(CallPlan { families, auth })
}

/// `SetupDataCallResult`: the fields this HAL fills; the rest keep the
/// AIDL defaults (no QoS, no slice, no traffic descriptors, legacy
/// handover failure mode).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DataCallResult {
    /// `DataCallFailCause`.
    pub cause: i32,
    /// Milliseconds; -1: no suggestion.
    pub suggested_retry_ms: i64,
    pub cid: i32,
    /// [`link_status`].
    pub active: i32,
    /// [`protocol`].
    pub protocol: i32,
    pub ifname: String,
    /// "address/prefix length".
    pub addresses: Vec<String>,
    pub dnses: Vec<String>,
    pub gateways: Vec<String>,
    pub pcscf: Vec<String>,
    pub mtu_v4: i32,
    pub mtu_v6: i32,
}

impl DataCallResult {
    /// A failed setup with `cause`, retry left to Android.
    pub fn failure(cause: i32) -> Self {
        DataCallResult {
            cause,
            suggested_retry_ms: -1,
            protocol: protocol::IP,
            ..Default::default()
        }
    }
}

/// Prefix length of an IPv4 subnet mask (its leading ones).
fn mask_len(m: Ipv4Addr) -> u32 {
    u32::from(m).leading_ones()
}

/// The address the network gave a connected family, with its prefix
/// length. IPv4 without a mask is a /32 point-to-point address.
pub fn leg_address(family: u8, s: &CurrentSettings) -> Option<(IpAddr, u8)> {
    if family == ip_family::IPV6 {
        s.ipv6_address.map(|a| (a.addr.into(), a.prefix_len))
    } else {
        let len = s.ipv4_subnet_mask.map_or(32, mask_len) as u8;
        s.ipv4_address.map(|a| (a.into(), len))
    }
}

/// The result of an active call on `ifname` from each connected family's
/// Get Current Settings. Without an MTU from the modem the profile's
/// applies (0: Android's default).
pub fn call_result(
    cid: i32,
    ifname: &str,
    legs: &[(u8, &CurrentSettings)],
    profile: &DataProfile,
) -> DataCallResult {
    let mut r = DataCallResult {
        cause: cause::NONE,
        suggested_retry_ms: -1,
        cid,
        active: link_status::ACTIVE,
        ifname: ifname.to_string(),
        mtu_v4: profile.mtu_v4,
        mtu_v6: profile.mtu_v6,
        ..Default::default()
    };
    let (mut v4, mut v6) = (false, false);
    for &(family, s) in legs {
        let mtu = s.mtu.and_then(|m| i32::try_from(m).ok()).filter(|&m| m > 0);
        let addr = leg_address(family, s);
        r.addresses
            .extend(addr.map(|(a, len)| format!("{a}/{len}")));
        if family == ip_family::IPV6 {
            v6 |= addr.is_some();
            if let Some(g) = s.ipv6_gateway {
                r.gateways.push(g.addr.to_string());
            }
            r.dnses.extend(s.ipv6_dns.iter().map(|a| a.to_string()));
            if let Some(m) = mtu {
                r.mtu_v6 = m;
            }
        } else {
            v4 |= addr.is_some();
            if let Some(g) = s.ipv4_gateway {
                r.gateways.push(g.to_string());
            }
            r.dnses.extend(s.ipv4_dns.iter().map(|a| a.to_string()));
            if let Some(m) = mtu {
                r.mtu_v4 = m;
            }
        }
        r.pcscf.extend(s.pcscf_v4.iter().map(|a| a.to_string()));
    }
    r.protocol = match (v4, v6) {
        (true, true) => protocol::IPV4V6,
        (false, true) => protocol::IPV6,
        _ => protocol::IP,
    };
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use qmi::wds::{verbose_type, CallEnd, Ipv6Prefixed};

    fn end(reason: Option<u16>, verbose: Option<(u16, i16)>) -> CallEnd {
        CallEnd { reason, verbose }
    }

    #[test]
    fn call_end_reasons_map() {
        // A 3GPP cause Android knows is passed through.
        assert_eq!(
            fail_cause(&end(Some(1013), Some((verbose_type::THREE_GPP, 27)))),
            cause::MISSING_UNKNOWN_APN
        );
        assert_eq!(
            fail_cause(&end(None, Some((verbose_type::THREE_GPP, 0x21)))),
            cause::SERVICE_OPTION_NOT_SUBSCRIBED
        );
        // An unknown 3GPP value falls back to the generic reason.
        assert_eq!(
            fail_cause(&end(Some(1012), Some((verbose_type::THREE_GPP, 3)))),
            cause::OPERATOR_BARRED
        );
        // Internal reasons by name.
        assert_eq!(
            fail_cause(&end(Some(1), Some((verbose_type::INTERNAL, 209)))),
            0x7F2
        );
        assert_eq!(
            fail_cause(&end(None, Some((verbose_type::INTERNAL, 245)))),
            cause::DATA_SETTINGS_DISABLED
        );
        // CM reasons aren't mapped: generic, then unspecified.
        assert_eq!(
            fail_cause(&end(Some(1003), Some((verbose_type::CM, 1000)))),
            cause::NETWORK_INITIATED_TERMINATION
        );
        assert_eq!(fail_cause(&end(Some(10), None)), cause::USER_AUTHENTICATION);
        assert_eq!(fail_cause(&end(Some(4), None)), cause::SIGNAL_LOST);
        assert_eq!(fail_cause(&end(Some(1), None)), cause::ERROR_UNSPECIFIED);
        assert_eq!(fail_cause(&end(None, None)), cause::ERROR_UNSPECIFIED);
    }

    fn profile(proto: i32, auth: i32, user: &str) -> DataProfile {
        DataProfile {
            apn: "internet".into(),
            protocol: proto,
            roaming_protocol: protocol::IP,
            auth_type: auth,
            user: Sensitive::new(user.into()),
            ..Default::default()
        }
    }

    #[test]
    fn plans() {
        let p = profile(protocol::IPV4V6, auth_type::NO_PAP_NO_CHAP, "");
        assert_eq!(
            plan(&p, false),
            Ok(CallPlan {
                families: vec![ip_family::IPV4, ip_family::IPV6],
                auth: None
            })
        );
        // Roaming uses the roaming protocol.
        assert_eq!(plan(&p, true).unwrap().families, vec![ip_family::IPV4]);
        let p = profile(protocol::IPV6, auth_type::PAP_CHAP, "");
        assert_eq!(
            plan(&p, false),
            Ok(CallPlan {
                families: vec![ip_family::IPV6],
                auth: Some(3)
            })
        );
        // A user name with no auth type: say "none" explicitly.
        let p = profile(protocol::IP, auth_type::NO_PAP_NO_CHAP, "user");
        assert_eq!(plan(&p, false).unwrap().auth, Some(0));
        assert_eq!(
            plan(&profile(protocol::PPP, 0, ""), false),
            Err(cause::PDP_PPP_NOT_SUPPORTED)
        );
        assert_eq!(
            plan(&profile(protocol::NON_IP, 0, ""), false),
            Err(cause::NON_IP_NOT_SUPPORTED)
        );
        let dbg = format!("{:?}", profile(protocol::IP, 0, "secretuser"));
        assert!(!dbg.contains("secretuser"), "{dbg}");
    }

    #[test]
    fn results() {
        let s4 = CurrentSettings {
            ipv4_address: Some(Ipv4Addr::new(192, 0, 2, 10)),
            ipv4_gateway: Some(Ipv4Addr::new(192, 0, 2, 1)),
            ipv4_subnet_mask: Some(Ipv4Addr::new(255, 255, 255, 248)),
            ipv4_dns: vec![Ipv4Addr::new(192, 0, 2, 53)],
            mtu: Some(1430),
            ..Default::default()
        };
        let s6 = CurrentSettings {
            ipv6_address: Some(Ipv6Prefixed {
                addr: "2001:db8::10".parse().unwrap(),
                prefix_len: 64,
            }),
            ipv6_gateway: Some(Ipv6Prefixed {
                addr: "2001:db8::1".parse().unwrap(),
                prefix_len: 64,
            }),
            ipv6_dns: vec!["2001:db8::53".parse().unwrap()],
            ..Default::default()
        };
        let p = DataProfile {
            mtu_v6: 1280,
            ..Default::default()
        };
        let r = call_result(1, "rmnet_data0", &[(4, &s4), (6, &s6)], &p);
        assert_eq!(
            r,
            DataCallResult {
                cause: cause::NONE,
                suggested_retry_ms: -1,
                cid: 1,
                active: link_status::ACTIVE,
                protocol: protocol::IPV4V6,
                ifname: "rmnet_data0".into(),
                addresses: vec!["192.0.2.10/29".into(), "2001:db8::10/64".into()],
                dnses: vec!["192.0.2.53".into(), "2001:db8::53".into()],
                gateways: vec!["192.0.2.1".into(), "2001:db8::1".into()],
                pcscf: vec![],
                mtu_v4: 1430,
                mtu_v6: 1280,
            }
        );
        let r = call_result(2, "rmnet_data1", &[(6, &s6)], &p);
        assert_eq!(r.protocol, protocol::IPV6);
        let no_mask = CurrentSettings {
            ipv4_subnet_mask: None,
            ..s4
        };
        let r = call_result(3, "rmnet_data2", &[(4, &no_mask)], &p);
        assert_eq!(
            (r.protocol, r.addresses),
            (protocol::IP, vec!["192.0.2.10/32".to_string()])
        );
        let f = DataCallResult::failure(cause::MISSING_UNKNOWN_APN);
        assert_eq!((f.cause, f.active, f.suggested_retry_ms), (0x1B, 0, -1));
    }
}
