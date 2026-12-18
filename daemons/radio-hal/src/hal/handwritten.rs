// SPDX-License-Identifier: Apache-2.0

//! The requests `generated.rs` delegates (`h_<method>`): each asks the
//! radio under its lock, then answers after the lock is released.

#![allow(non_snake_case)]

use super::*;
use ril_core::pin::{Action, PinResult, Which};

type Resp<T> = Strong<T>;

/// RadioAccessFamily bits (1 << RadioTechnology) of what doha's modem
/// can do: GSM/GPRS/EDGE, UMTS/HSPA/HSPA+, TD-SCDMA (listed by the SoC,
/// unused in Europe) and LTE. No NR, no legacy CDMA.
const RAF: i32 = (1 << 1) // GPRS
    | (1 << 2) // EDGE
    | (1 << 3) // UMTS
    | (1 << 9) // HSDPA
    | (1 << 10) // HSUPA
    | (1 << 11) // HSPA
    | (1 << 14) // LTE
    | (1 << 15) // HSPAP
    | (1 << 16) // GSM
    | (1 << 17); // TD_SCDMA

// ----- IRadioConfig -----

impl RadioConfig {
    pub(super) fn h_setResponseFunctions(
        &self,
        r: &Resp<dyn cfg::IRadioConfigResponse::IRadioConfigResponse>,
        i: &Resp<dyn cfg::IRadioConfigIndication::IRadioConfigIndication>,
    ) -> binder::Result<()> {
        set(&self.resp, r.clone());
        set(&self.ind.config, i.clone());
        Ok(())
    }

    pub(super) fn h_getHalDeviceCapabilities(&self, serial: i32) -> binder::Result<()> {
        // false: the full feature set's indications (no reduced set).
        self.respond(|r| r.r#getHalDeviceCapabilitiesResponse(&info(serial, error::NONE), false))
    }

    pub(super) fn h_getNumOfLiveModems(&self, serial: i32) -> binder::Result<()> {
        self.respond(|r| r.r#getNumOfLiveModemsResponse(&info(serial, error::NONE), 1))
    }

    pub(super) fn h_getPhoneCapability(&self, serial: i32) -> binder::Result<()> {
        let pc = cfg::PhoneCapability::PhoneCapability {
            r#maxActiveData: 1,
            r#maxActiveInternetData: 1,
            r#isInternetLingeringSupported: false,
            r#logicalModemIds: vec![0],
            r#maxActiveVoice: 1,
        };
        self.respond(|r| r.r#getPhoneCapabilityResponse(&info(serial, error::NONE), &pc))
    }

    pub(super) fn h_getSimSlotsStatus(&self, serial: i32) -> binder::Result<()> {
        let s = self.slot.with(|r| r.slot_status());
        match s {
            Ok(s) => self.respond(|r| {
                r.r#getSimSlotsStatusResponse(
                    &info(serial, error::NONE),
                    &[convert::slot_status(&s)],
                )
            }),
            Err(e) => self.respond(|r| r.r#getSimSlotsStatusResponse(&info(serial, e), &[])),
        }
    }
}

// ----- IRadioModem -----

impl RadioModem {
    pub(super) fn h_setResponseFunctions(
        &self,
        r: &Resp<dyn mdm::IRadioModemResponse::IRadioModemResponse>,
        i: &Resp<dyn mdm::IRadioModemIndication::IRadioModemIndication>,
    ) -> binder::Result<()> {
        set(&self.resp, r.clone());
        set(&self.ind.modem, i.clone());
        check("rilConnected", i.r#rilConnected(UNSOLICITED));
        let state = self.slot.with(|r| r.state().radio_state());
        check(
            "radioStateChanged",
            i.r#radioStateChanged(UNSOLICITED, convert::radio_state(state)),
        );
        Ok(())
    }

    pub(super) fn h_getBasebandVersion(&self, serial: i32) -> binder::Result<()> {
        let (e, v) = match self.slot.with(|r| r.baseband_version()) {
            Ok(v) => (error::NONE, v),
            Err(e) => (e, String::new()),
        };
        self.respond(|r| r.r#getBasebandVersionResponse(&info(serial, e), &v))
    }

    pub(super) fn h_getImei(&self, serial: i32) -> binder::Result<()> {
        match self.slot.with(|r| r.imei()) {
            Ok(i) => {
                let v = mdm::ImeiInfo::ImeiInfo {
                    r#type: mdm::ImeiInfo::ImeiType::ImeiType::PRIMARY,
                    r#imei: i.imei.expose().clone(),
                    r#svn: i.svn.expose().clone(),
                };
                self.respond(|r| r.r#getImeiResponse(&info(serial, error::NONE), Some(&v)))
            }
            Err(e) => self.respond(|r| r.r#getImeiResponse(&info(serial, e), None)),
        }
    }

    pub(super) fn h_getModemStackStatus(&self, serial: i32) -> binder::Result<()> {
        self.respond(|r| r.r#getModemStackStatusResponse(&info(serial, error::NONE), true))
    }

    pub(super) fn h_getRadioCapability(&self, serial: i32) -> binder::Result<()> {
        let rc = mdm::RadioCapability::RadioCapability {
            r#session: 0,
            r#phase: mdm::RadioCapability::PHASE_CONFIGURED,
            r#raf: RAF,
            r#logicalModemUuid: String::new(),
            r#status: mdm::RadioCapability::STATUS_NONE,
        };
        self.respond(|r| r.r#getRadioCapabilityResponse(&info(serial, error::NONE), &rc))
    }

    pub(super) fn h_setRadioPower(
        &self,
        serial: i32,
        on: bool,
        _for_emergency_call: bool,
        _preferred_for_emergency_call: bool,
    ) -> binder::Result<()> {
        let e = self.slot.with(|r| r.set_radio_power(on));
        self.respond(|r| r.r#setRadioPowerResponse(&info(serial, e)))
    }

    pub(super) fn h_requestShutdown(&self, serial: i32) -> binder::Result<()> {
        let e = self.slot.with(|r| r.set_radio_power(false));
        self.respond(|r| r.r#requestShutdownResponse(&info(serial, e)))
    }
}

// ----- IRadioSim -----

impl RadioSim {
    pub(super) fn h_setResponseFunctions(
        &self,
        r: &Resp<dyn sim::IRadioSimResponse::IRadioSimResponse>,
        i: &Resp<dyn sim::IRadioSimIndication::IRadioSimIndication>,
    ) -> binder::Result<()> {
        set(&self.resp, r.clone());
        set(&self.ind.sim, i.clone());
        Ok(())
    }

    pub(super) fn h_getIccCardStatus(&self, serial: i32) -> binder::Result<()> {
        match self.slot.with(|r| r.card_status()) {
            Ok(c) => {
                let c = convert::card_status(&c);
                self.respond(|r| r.r#getIccCardStatusResponse(&info(serial, error::NONE), &c))
            }
            Err(e) => self
                .respond(|r| r.r#getIccCardStatusResponse(&info(serial, e), &Default::default())),
        }
    }

    pub(super) fn h_iccIoForApp(&self, serial: i32, io: &sim::IccIo::IccIo) -> binder::Result<()> {
        let io = convert::icc_io(io);
        let (e, res) = self.slot.with(|r| r.icc_io(&io));
        let res = convert::icc_io_result(&res);
        self.respond(|r| r.r#iccIoForAppResponse(&info(serial, e), &res))
    }

    pub(super) fn h_getImsiForApp(&self, serial: i32, aid: &str) -> binder::Result<()> {
        let (e, imsi) = match self.slot.with(|r| r.imsi(aid)) {
            Ok(i) => (error::NONE, i.into_inner()),
            Err(e) => (e, String::new()),
        };
        self.respond(|r| r.r#getImsiForAppResponse(&info(serial, e), &imsi))
    }

    fn pin(&self, aid: &str, which: Which, action: Action<'_>) -> PinResult {
        self.slot.with(|r| r.pin(aid, which, action))
    }

    pub(super) fn h_supplyIccPinForApp(
        &self,
        serial: i32,
        pin: &str,
        aid: &str,
    ) -> binder::Result<()> {
        let p = self.pin(aid, Which::Pin1, Action::Supply(pin));
        self.respond(|r| {
            r.r#supplyIccPinForAppResponse(&info(serial, p.error), p.remaining_retries)
        })
    }

    pub(super) fn h_supplyIccPin2ForApp(
        &self,
        serial: i32,
        pin2: &str,
        aid: &str,
    ) -> binder::Result<()> {
        let p = self.pin(aid, Which::Pin2, Action::Supply(pin2));
        self.respond(|r| {
            r.r#supplyIccPin2ForAppResponse(&info(serial, p.error), p.remaining_retries)
        })
    }

    pub(super) fn h_supplyIccPukForApp(
        &self,
        serial: i32,
        puk: &str,
        pin: &str,
        aid: &str,
    ) -> binder::Result<()> {
        let p = self.pin(aid, Which::Pin1, Action::Unblock { puk, new_pin: pin });
        self.respond(|r| {
            r.r#supplyIccPukForAppResponse(&info(serial, p.error), p.remaining_retries)
        })
    }

    pub(super) fn h_supplyIccPuk2ForApp(
        &self,
        serial: i32,
        puk2: &str,
        pin2: &str,
        aid: &str,
    ) -> binder::Result<()> {
        let p = self.pin(
            aid,
            Which::Pin2,
            Action::Unblock {
                puk: puk2,
                new_pin: pin2,
            },
        );
        self.respond(|r| {
            r.r#supplyIccPuk2ForAppResponse(&info(serial, p.error), p.remaining_retries)
        })
    }

    pub(super) fn h_changeIccPinForApp(
        &self,
        serial: i32,
        old_pin: &str,
        new_pin: &str,
        aid: &str,
    ) -> binder::Result<()> {
        let p = self.pin(aid, Which::Pin1, Action::Change { old_pin, new_pin });
        self.respond(|r| {
            r.r#changeIccPinForAppResponse(&info(serial, p.error), p.remaining_retries)
        })
    }

    pub(super) fn h_changeIccPin2ForApp(
        &self,
        serial: i32,
        old_pin: &str,
        new_pin: &str,
        aid: &str,
    ) -> binder::Result<()> {
        let p = self.pin(aid, Which::Pin2, Action::Change { old_pin, new_pin });
        self.respond(|r| {
            r.r#changeIccPin2ForAppResponse(&info(serial, p.error), p.remaining_retries)
        })
    }

    pub(super) fn h_getFacilityLockForApp(
        &self,
        serial: i32,
        facility: &str,
        _password: &str,
        _service_class: i32,
        app_id: &str,
    ) -> binder::Result<()> {
        let (e, v) = match self.slot.with(|r| r.facility_lock(facility, app_id)) {
            Ok(v) => (error::NONE, v),
            Err(e) => (e, 0),
        };
        self.respond(|r| r.r#getFacilityLockForAppResponse(&info(serial, e), v))
    }

    pub(super) fn h_setFacilityLockForApp(
        &self,
        serial: i32,
        facility: &str,
        lock_state: bool,
        password: &str,
        _service_class: i32,
        app_id: &str,
    ) -> binder::Result<()> {
        let p = self
            .slot
            .with(|r| r.set_facility_lock(facility, lock_state, password, app_id));
        self.respond(|r| {
            r.r#setFacilityLockForAppResponse(&info(serial, p.error), p.remaining_retries)
        })
    }

    pub(super) fn h_iccOpenLogicalChannel(
        &self,
        serial: i32,
        aid: &str,
        p2: i32,
    ) -> binder::Result<()> {
        let (e, ch, select) = match self.slot.with(|r| r.open_channel(aid, p2)) {
            Ok((ch, s)) => (error::NONE, ch, s),
            Err(e) => (e, 0, Vec::new()),
        };
        self.respond(|r| r.r#iccOpenLogicalChannelResponse(&info(serial, e), ch, &select))
    }

    // The deprecated close (Android still calls it on HALs before 2.2).
    #[allow(deprecated)]
    pub(super) fn h_iccCloseLogicalChannel(&self, serial: i32, channel: i32) -> binder::Result<()> {
        let e = self.slot.with(|r| r.close_channel(channel));
        self.respond(|r| r.r#iccCloseLogicalChannelResponse(&info(serial, e)))
    }

    pub(super) fn h_iccCloseLogicalChannelWithSessionInfo(
        &self,
        serial: i32,
        s: &sim::SessionInfo::SessionInfo,
    ) -> binder::Result<()> {
        let e = self.slot.with(|r| r.close_channel(s.r#sessionId));
        self.respond(|r| r.r#iccCloseLogicalChannelWithSessionInfoResponse(&info(serial, e)))
    }

    fn transmit(
        &self,
        a: &sim::SimApdu::SimApdu,
        logical: bool,
    ) -> (i32, sim::IccIoResult::IccIoResult) {
        let a = convert::sim_apdu(a);
        let (e, res) = self.slot.with(|r| r.transmit_apdu(&a, logical));
        (e, convert::icc_io_result(&res))
    }

    pub(super) fn h_iccTransmitApduLogicalChannel(
        &self,
        serial: i32,
        a: &sim::SimApdu::SimApdu,
    ) -> binder::Result<()> {
        let (e, res) = self.transmit(a, true);
        self.respond(|r| r.r#iccTransmitApduLogicalChannelResponse(&info(serial, e), &res))
    }

    pub(super) fn h_iccTransmitApduBasicChannel(
        &self,
        serial: i32,
        a: &sim::SimApdu::SimApdu,
    ) -> binder::Result<()> {
        let (e, res) = self.transmit(a, false);
        self.respond(|r| r.r#iccTransmitApduBasicChannelResponse(&info(serial, e), &res))
    }

    pub(super) fn h_areUiccApplicationsEnabled(&self, serial: i32) -> binder::Result<()> {
        self.respond(|r| r.r#areUiccApplicationsEnabledResponse(&info(serial, error::NONE), true))
    }
}

// ----- IRadioNetwork -----

impl RadioNetwork {
    pub(super) fn h_setResponseFunctions(
        &self,
        r: &Resp<dyn net::IRadioNetworkResponse::IRadioNetworkResponse>,
        i: &Resp<dyn net::IRadioNetworkIndication::IRadioNetworkIndication>,
    ) -> binder::Result<()> {
        set(&self.resp, r.clone());
        set(&self.ind.network, i.clone());
        Ok(())
    }

    pub(super) fn h_getVoiceRegistrationState(&self, serial: i32) -> binder::Result<()> {
        let v = self
            .slot
            .with(|r| convert::reg_state(r.state().voice_registration()));
        self.respond(|r| r.r#getVoiceRegistrationStateResponse(&info(serial, error::NONE), &v))
    }

    pub(super) fn h_getDataRegistrationState(&self, serial: i32) -> binder::Result<()> {
        let v = self
            .slot
            .with(|r| convert::reg_state(r.state().data_registration()));
        self.respond(|r| r.r#getDataRegistrationStateResponse(&info(serial, error::NONE), &v))
    }

    pub(super) fn h_getOperator(&self, serial: i32) -> binder::Result<()> {
        let o = self
            .slot
            .with(|r| r.state().operator().cloned())
            .unwrap_or_default();
        self.respond(|r| {
            r.r#getOperatorResponse(
                &info(serial, error::NONE),
                &o.alpha_long,
                &o.alpha_short,
                &o.operator_numeric,
            )
        })
    }

    pub(super) fn h_getSignalStrength(&self, serial: i32) -> binder::Result<()> {
        let s = self
            .slot
            .with(|r| convert::signal_strength(r.state().signal_strength()));
        self.respond(|r| r.r#getSignalStrengthResponse(&info(serial, error::NONE), &s))
    }

    pub(super) fn h_setSignalStrengthReportingCriteria(
        &self,
        serial: i32,
        infos: &[net::SignalThresholdInfo::SignalThresholdInfo],
    ) -> binder::Result<()> {
        let infos: Vec<_> = infos.iter().map(convert::threshold_info).collect();
        let e = self.slot.with(|r| r.set_signal_criteria(&infos));
        self.respond(|r| r.r#setSignalStrengthReportingCriteriaResponse(&info(serial, e)))
    }

    pub(super) fn h_getVoiceRadioTechnology(&self, serial: i32) -> binder::Result<()> {
        let t = self.slot.with(|r| r.voice_radio_technology());
        self.respond(|r| {
            r.r#getVoiceRadioTechnologyResponse(
                &info(serial, error::NONE),
                convert::radio_technology(t),
            )
        })
    }

    pub(super) fn h_getNetworkSelectionMode(&self, serial: i32) -> binder::Result<()> {
        // The modem selects automatically (manual selection unsupported).
        self.respond(|r| r.r#getNetworkSelectionModeResponse(&info(serial, error::NONE), false))
    }

    pub(super) fn h_getAllowedNetworkTypesBitmap(&self, serial: i32) -> binder::Result<()> {
        self.respond(|r| r.r#getAllowedNetworkTypesBitmapResponse(&info(serial, error::NONE), RAF))
    }

    pub(super) fn h_getUsageSetting(&self, serial: i32) -> binder::Result<()> {
        let (e, u) = match self.slot.with(|r| r.usage_setting()) {
            Ok(u) => (error::NONE, u),
            Err(e) => (e, 0),
        };
        self.respond(|r| {
            r.r#getUsageSettingResponse(&info(serial, e), net::UsageSetting::UsageSetting(u))
        })
    }

    pub(super) fn h_setUsageSetting(
        &self,
        serial: i32,
        u: net::UsageSetting::UsageSetting,
    ) -> binder::Result<()> {
        let e = self.slot.with(|r| r.set_usage_setting(u.0));
        self.respond(|r| r.r#setUsageSettingResponse(&info(serial, e)))
    }
}

// ----- IRadioMessaging -----

impl RadioMessaging {
    pub(super) fn h_setResponseFunctions(
        &self,
        r: &Resp<dyn msg::IRadioMessagingResponse::IRadioMessagingResponse>,
        i: &Resp<dyn msg::IRadioMessagingIndication::IRadioMessagingIndication>,
    ) -> binder::Result<()> {
        set(&self.resp, r.clone());
        set(&self.ind.messaging, i.clone());
        Ok(())
    }

    fn send(
        &self,
        m: &msg::GsmSmsMessage::GsmSmsMessage,
    ) -> (i32, msg::SendSmsResult::SendSmsResult) {
        let (e, res) = self.slot.send_sms(&m.r#smscPdu, &m.r#pdu);
        (e, convert::send_sms_result(&res))
    }

    pub(super) fn h_sendSms(
        &self,
        serial: i32,
        m: &msg::GsmSmsMessage::GsmSmsMessage,
    ) -> binder::Result<()> {
        let (e, res) = self.send(m);
        self.respond(|r| r.r#sendSmsResponse(&info(serial, e), &res))
    }

    pub(super) fn h_sendSmsExpectMore(
        &self,
        serial: i32,
        m: &msg::GsmSmsMessage::GsmSmsMessage,
    ) -> binder::Result<()> {
        let (e, res) = self.send(m);
        self.respond(|r| r.r#sendSmsExpectMoreResponse(&info(serial, e), &res))
    }

    pub(super) fn h_acknowledgeLastIncomingGsmSms(
        &self,
        serial: i32,
        success: bool,
        cause: msg::SmsAcknowledgeFailCause::SmsAcknowledgeFailCause,
    ) -> binder::Result<()> {
        let e = self.slot.with(|r| r.ack_gsm_sms(success, cause.0));
        self.respond(|r| r.r#acknowledgeLastIncomingGsmSmsResponse(&info(serial, e)))
    }

    pub(super) fn h_getSmscAddress(&self, serial: i32) -> binder::Result<()> {
        let (e, a) = match self.slot.with(|r| r.smsc_address()) {
            Ok(a) => (error::NONE, a.into_inner()),
            Err(e) => (e, String::new()),
        };
        self.respond(|r| r.r#getSmscAddressResponse(&info(serial, e), &a))
    }

    pub(super) fn h_setSmscAddress(&self, serial: i32, smsc: &str) -> binder::Result<()> {
        let e = self.slot.with(|r| r.set_smsc_address(smsc));
        self.respond(|r| r.r#setSmscAddressResponse(&info(serial, e)))
    }

    pub(super) fn h_setGsmBroadcastConfig(
        &self,
        serial: i32,
        cfg: &[msg::GsmBroadcastSmsConfigInfo::GsmBroadcastSmsConfigInfo],
    ) -> binder::Result<()> {
        let cfg: Vec<_> = cfg.iter().map(convert::gsm_broadcast_from).collect();
        let e = self.slot.with(|r| r.set_gsm_broadcast_config(&cfg));
        self.respond(|r| r.r#setGsmBroadcastConfigResponse(&info(serial, e)))
    }

    pub(super) fn h_setGsmBroadcastActivation(
        &self,
        serial: i32,
        activate: bool,
    ) -> binder::Result<()> {
        let e = self.slot.with(|r| r.set_gsm_broadcast_activation(activate));
        self.respond(|r| r.r#setGsmBroadcastActivationResponse(&info(serial, e)))
    }

    pub(super) fn h_getGsmBroadcastConfig(&self, serial: i32) -> binder::Result<()> {
        let cfg: Vec<_> = self
            .slot
            .with(|r| r.gsm_broadcast_config())
            .iter()
            .map(convert::gsm_broadcast)
            .collect();
        self.respond(|r| r.r#getGsmBroadcastConfigResponse(&info(serial, error::NONE), &cfg))
    }
}

// ----- IRadioData -----

impl RadioData {
    pub(super) fn h_setResponseFunctions(
        &self,
        r: &Resp<dyn data::IRadioDataResponse::IRadioDataResponse>,
        i: &Resp<dyn data::IRadioDataIndication::IRadioDataIndication>,
    ) -> binder::Result<()> {
        set(&self.resp, r.clone());
        set(&self.ind.data, i.clone());
        self.slot.with(|r| r.data_client_connected());
        Ok(())
    }

    // The access network, reason, addresses and DNS servers to keep (a
    // handover), PDU session, slice and match-all rule are for IWLAN
    // handover and 5G; the modem picks the RAT itself.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn h_setupDataCall(
        &self,
        serial: i32,
        _access_network: base::AccessNetwork::AccessNetwork,
        profile: &data::DataProfileInfo::DataProfileInfo,
        _roaming_allowed: bool,
        _reason: data::DataRequestReason::DataRequestReason,
        _addresses: &[data::LinkAddress::LinkAddress],
        _dnses: &[String],
        _pdu_session_id: i32,
        _slice_info: Option<&data::SliceInfo::SliceInfo>,
        _match_all_rule_allowed: bool,
    ) -> binder::Result<()> {
        let (e, res) = self.slot.setup_data_call(&convert::data_profile(profile));
        let res = convert::data_call_result(&res);
        self.respond(|r| r.r#setupDataCallResponse(&info(serial, e), &res))
    }

    pub(super) fn h_deactivateDataCall(
        &self,
        serial: i32,
        cid: i32,
        _reason: data::DataRequestReason::DataRequestReason,
    ) -> binder::Result<()> {
        let e = self.slot.deactivate_data_call(cid);
        self.respond(|r| r.r#deactivateDataCallResponse(&info(serial, e)))
    }

    pub(super) fn h_getDataCallList(&self, serial: i32) -> binder::Result<()> {
        let list: Vec<_> = self
            .slot
            .with(|r| r.data_call_list())
            .iter()
            .map(convert::data_call_result)
            .collect();
        self.respond(|r| r.r#getDataCallListResponse(&info(serial, error::NONE), &list))
    }

    pub(super) fn h_setDataProfile(
        &self,
        serial: i32,
        profiles: &[data::DataProfileInfo::DataProfileInfo],
    ) -> binder::Result<()> {
        let p = profiles.iter().map(convert::data_profile).collect();
        let e = self.slot.with(|r| r.set_data_profiles(p));
        self.respond(|r| r.r#setDataProfileResponse(&info(serial, e)))
    }

    pub(super) fn h_setInitialAttachApn(
        &self,
        serial: i32,
        profile: Option<&data::DataProfileInfo::DataProfileInfo>,
    ) -> binder::Result<()> {
        let p = profile.map(convert::data_profile);
        let e = self.slot.with(|r| r.set_initial_attach_apn(p));
        self.respond(|r| r.r#setInitialAttachApnResponse(&info(serial, e)))
    }

    pub(super) fn h_setDataAllowed(&self, serial: i32, allow: bool) -> binder::Result<()> {
        let e = self.slot.with(|r| r.set_data_allowed(allow));
        self.respond(|r| r.r#setDataAllowedResponse(&info(serial, e)))
    }

    pub(super) fn h_setUserDataEnabled(&self, serial: i32, enabled: bool) -> binder::Result<()> {
        let e = self.slot.with(|r| r.set_user_data_enabled(enabled));
        self.respond(|r| r.r#setUserDataEnabledResponse(&info(serial, e)))
    }
}

// ----- IRadioVoice -----

impl RadioVoice {
    pub(super) fn h_setResponseFunctions(
        &self,
        r: &Resp<dyn voice::IRadioVoiceResponse::IRadioVoiceResponse>,
        i: &Resp<dyn voice::IRadioVoiceIndication::IRadioVoiceIndication>,
    ) -> binder::Result<()> {
        set(&self.resp, r.clone());
        set(&self.ind.voice, i.clone());
        Ok(())
    }

    pub(super) fn h_dial(&self, serial: i32, d: &voice::Dial::Dial) -> binder::Result<()> {
        let e = self.slot.with(|r| r.dial(&d.r#address, d.r#clir));
        self.respond(|r| r.r#dialResponse(&info(serial, e)))
    }

    /// `emergencyDial` (doha_android#295): `Radio::emergency_dial`. URNs
    /// are IMS only and ignored; the CLIR mode too (no prefix on an
    /// emergency call).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn h_emergencyDial(
        &self,
        serial: i32,
        d: &voice::Dial::Dial,
        categories: i32,
        _urns: &[String],
        routing: voice::EmergencyCallRouting::EmergencyCallRouting,
        known_intent: bool,
        is_testing: bool,
    ) -> binder::Result<()> {
        let e = self.slot.with(|r| {
            r.emergency_dial(
                &d.r#address,
                routing.0,
                known_intent,
                is_testing,
                categories,
            )
        });
        self.respond(|r| r.r#emergencyDialResponse(&info(serial, e)))
    }

    pub(super) fn h_acceptCall(&self, serial: i32) -> binder::Result<()> {
        let e = self.slot.with(|r| r.accept_call());
        self.respond(|r| r.r#acceptCallResponse(&info(serial, e)))
    }

    pub(super) fn h_rejectCall(&self, serial: i32) -> binder::Result<()> {
        let e = self.slot.with(|r| r.reject_call());
        self.respond(|r| r.r#rejectCallResponse(&info(serial, e)))
    }

    pub(super) fn h_hangup(&self, serial: i32, gsm_index: i32) -> binder::Result<()> {
        let e = self.slot.with(|r| r.hangup(gsm_index));
        self.respond(|r| r.r#hangupConnectionResponse(&info(serial, e)))
    }

    pub(super) fn h_hangupWaitingOrBackground(&self, serial: i32) -> binder::Result<()> {
        let e = self.slot.with(|r| r.hangup_waiting_or_background());
        self.respond(|r| r.r#hangupWaitingOrBackgroundResponse(&info(serial, e)))
    }

    pub(super) fn h_hangupForegroundResumeBackground(&self, serial: i32) -> binder::Result<()> {
        let e = self.slot.with(|r| r.hangup_foreground());
        self.respond(|r| r.r#hangupForegroundResumeBackgroundResponse(&info(serial, e)))
    }

    pub(super) fn h_getCurrentCalls(&self, serial: i32) -> binder::Result<()> {
        let (e, calls) = self.slot.with(|r| r.current_calls());
        let calls: Vec<_> = calls.iter().map(convert::call).collect();
        self.respond(|r| r.r#getCurrentCallsResponse(&info(serial, e), &calls))
    }

    pub(super) fn h_sendDtmf(&self, serial: i32, s: &str) -> binder::Result<()> {
        let e = self.slot.with(|r| r.burst_dtmf(s));
        self.respond(|r| r.r#sendDtmfResponse(&info(serial, e)))
    }

    pub(super) fn h_startDtmf(&self, serial: i32, s: &str) -> binder::Result<()> {
        let e = self.slot.with(|r| r.start_dtmf(s));
        self.respond(|r| r.r#startDtmfResponse(&info(serial, e)))
    }

    pub(super) fn h_stopDtmf(&self, serial: i32) -> binder::Result<()> {
        let e = self.slot.with(|r| r.stop_dtmf());
        self.respond(|r| r.r#stopDtmfResponse(&info(serial, e)))
    }

    pub(super) fn h_sendBurstDtmf(
        &self,
        serial: i32,
        dtmf: &str,
        _on: i32,
        _off: i32,
    ) -> binder::Result<()> {
        let e = self.slot.with(|r| r.burst_dtmf(dtmf));
        self.respond(|r| r.r#sendBurstDtmfResponse(&info(serial, e)))
    }
}
