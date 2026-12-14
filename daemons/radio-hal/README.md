# radio-hal-open

A clean-room radio HAL for Android 17: the `android.hardware.radio.*`
AIDL interfaces (version 5) for one SIM slot, over the modem's QMI DMS,
NAS, UIM and WMS services on QRTR. M9a and M9b of doha_android's RIL
plan (SIM and signal, doha_android#222; SMS, doha_android#228). Built on `crates/ril-core` (the model) and
`crates/qmi` (the clients). Written from AOSP's AIDL files, libqmi's QMI
definitions and the specifications ril-core cites; no RIL code was used.

## What it serves

| Service (VINTF instance) | State |
|---|---|
| `IRadioConfig/default` | `getSimSlotsStatus` (card state, ICCID), `getPhoneCapability` (1 modem, 1 data, 1 voice), `getNumOfLiveModems` 1, `getHalDeviceCapabilities` (full set); `simSlotsStatusChanged` |
| `IRadioModem/slot1` | `getBasebandVersion` (DMS revision), `getImei`, `setRadioPower` and `requestShutdown` (DMS operating mode), `getRadioCapability`, `getModemStackStatus`; `rilConnected`, `radioStateChanged` |
| `IRadioSim/slot1` | `getIccCardStatus`, `iccIoForApp` (reads), `getImsiForApp`, PIN/PUK supply and change, `getFacilityLockForApp("SC")` from the card status, `setFacilityLockForApp("SC")`, logical channels and APDUs (basic and logical), `areUiccApplicationsEnabled`; `simStatusChanged`. Activates the primary GW provisioning session on the USIM when the modem leaves it `DETECTED` with no GW session (doha's modem does) |
| `IRadioNetwork/slot1` | voice and data registration, `getOperator`, `getSignalStrength`, `setSignalStrengthReportingCriteria` (GERAN RSSI, EUTRAN RSRP/RSRQ to NAS thresholds), `getVoiceRadioTechnology`, `getNetworkSelectionMode` (automatic), `getAllowedNetworkTypesBitmap`, `get`/`setUsageSetting` (NAS System Selection Preference usage, set until the modem restarts); `networkStateChanged`, `currentSignalStrength` |
| `IRadioData/slot1` | stub: **`setupDataCall` always fails** (`REQUEST_NOT_SUPPORTED`), `getDataCallList` is empty. Mobile data is off by construction until M9d. |
| `IRadioMessaging/slot1` | GSM SMS over WMS (#228): `sendSms`/`sendSmsExpectMore` (Raw Send, SMSC field + TPDU; message ref and TS 27.005 cause back; temporary network failures answer `SMS_SEND_FAIL_RETRY`), `acknowledgeLastIncomingGsmSms` (Send Ack), `getSmscAddress`/`setSmscAddress`, `set`/`getGsmBroadcastConfig` and `setGsmBroadcastActivation` (sent to WMS; a modem refusal is logged and answered `NONE`), `reportSmsMemoryStatus` (`NONE`, the ack cause carries it); `newSms`, `newSmsStatusReport`, `newSmsOnSim`. CDMA and IMS SMS, SIM SMS write/delete: `REQUEST_NOT_SUPPORTED`. |
| `IRadioVoice/slot1` | CS calls over QMI Voice (doha_android#267): `dial` (CLIR as `#31#`/`*31#` prefix), `acceptCall`, `rejectCall`, `hangup` (`gsmIndex` is the modem's call id), `getCurrentCalls`, `sendDtmf`/`startDtmf`/`stopDtmf`/`sendBurstDtmf`; `callStateChanged` from the All Call Status indication. No `emergencyDial`, conference, hold/switch, call waiting or forwarding, USSD (all `REQUEST_NOT_SUPPORTED`); `getLastCallFailCause` unsupported too. Host-tested against a mock modem only: not run on the phone, and call audio is a separate ticket (#240). |

`IRadioIms` and `ISap` are optional for Android's `RIL.java` and not
declared.

Every other method answers through its response callback at once:
`REQUEST_NOT_SUPPORTED`, or `NONE` with default values for settings that
need nothing from the modem (`setIndicationFilter`, `setCellInfoListRate`,
`setLocationUpdates`, `enableModem`, `sendDeviceState`, ...) and for
empty lists (cell info, hardware config). Nothing is left unanswered, so
no request of Android's waits for a timeout.

## Registration diagnostics and usage setting (doha_android#222)

NAS Network Reject indications are registered; each is logged (RAT,
domain, 3GPP cause, PLMN) and its cause is the `reasonForDenial` of the
not-registered voice/data states until the next registration. At attach
and after each registration change the HAL also reads Get System
Selection Preference (mode preference, disabled modes, usage, voice
domain) and the LTE part of Get System Info (service status, the
modem's LTE reject info, LTE/IMS voice support) and logs whichever
changed.

At attach the HAL sets the usage setting with Set System Selection
Preference, change duration "power cycle" (no NV write), from the
property `persist.vendor.radio.open.usage`: `data` (the default, also
when unset), `voice`, or `modem` (send nothing). Data-centric because
there is no IMS voice: a voice-centric UE without voice on LTE disables
E-UTRA (TS 24.301 section 4.3). Android sets its own value later through
`setUsageSetting` (`config_default_cellular_usage_setting`, 1 =
voice-centric in AOSP), so a product without IMS also needs that
overlaid to 2.

## SMS (#228)

At attach the HAL turns on WMS's new-message indications and sets the
routes (ril-core's `sms`): MT point-to-point messages of classes 0, 1, 3
and none are passed through ("transfer only") and status reports go to
the client too. Each becomes `newSms` (SMS-DELIVER) or
`newSmsStatusReport` (TP-MTI 2) with the PDU as WMS gives it, SMSC
address first, which is what the AIDL asks for; the modem waits for the
ack, sent as WMS Send Ack when Android calls
`acknowledgeLastIncomingGsmSms` (failure: RP 22/TP 0xD3 for memory full,
else RP 111/TP 0xFF). A message Android can't take (no messaging
callback yet) is refused at once so that the SMSC retries. Class 2 is
stored on the SIM (`newSmsOnSim`, the WMS index + 1, unverified). If the
modem refuses these routes, classes 0 and 1 are stored in NV and the
HAL reads, forwards and deletes each one (the modem acked it already).
The log shows kinds, lengths, message refs, transaction ids and causes,
never a PDU, number or text. Untested on the phone: the PDU layout of
Raw Send and of MT messages (SMSC first, as ModemManager handles them),
whether doha's modem accepts the transfer routes, and whether Dutch
networks deliver SMS outside IMS at all.

## Layout

- `src/radio.rs`: the slot. Owns the QMI clients and ril-core's
  `RilState`; runs the start-up sequence of ril-core's README, applies
  indications and their follow-ups (NAS queries after the radio turns
  on, SPN once the subscription is ready, EF ICCID, Get PLMN Name) and
  answers the requests with ril-core's mirror types and `RadioError`
  values. Unsolicited changes go to the `Callbacks` trait. Host-tested
  against a mock modem (`src/testutil.rs`).
- `src/service.rs` (Linux, Android): the modem thread. Waits for DMS, NAS,
  UIM and WMS (and briefly Voice) on QRTR, attaches, polls the sockets and applies what
  arrives; on `DEL_SERVER` (modem restart) detaches (Android sees the
  radio `UNAVAILABLE`) and waits again. Binder threads run requests on
  the slot under the same mutex (blocking QMI requests, 5 s timeout
  each, 45 s for WMS Raw Send, which waits for the network) and answer
  after releasing it.
- `src/hal/` (Android only): binder glue. `generated.rs` implements every
  method of the seven interfaces; it is written by `gen/gen_hal.py` from
  AOSP's frozen AIDL dumps (`hardware/interfaces/radio/aidl/aidl_api/*/5`)
  and checked in. To change which methods are hand-written or answer
  `NONE`, edit the tables in the script and run

  ```
  python3 gen/gen_hal.py <aosp>/hardware/interfaces/radio/aidl/aidl_api > src/hal/generated.rs
  ```

  `handwritten.rs` holds the delegated `h_*` methods, `convert.rs` the
  mirror-to-binder conversions, `mod.rs` the services and `main`.

Privacy: IMEI, IMSI, ICCID, SIM file contents, SMS PDUs and the SMSC
address only travel as `qmi::Sensitive` (its `Debug` hides them) or
plain bytes that are wiped (Raw Send) until they are put into the binder
parcel; nothing logs them. The log (tag `radio-hal-open`) has the
firmware revision, radio state, card state and app count, registration
state and RAT, and SMS kinds, lengths, message refs and causes.

## Tests

```
cargo test --offline -p radio-hal-open
```

covers `radio.rs`: start-up with and without a SIM, radio off, ICCID and
SPN reads, DMS/UIM indications, modem restart, `setRadioPower` (including
QMI "no effect", an offline or factory-test modem, `DEVICE_NOT_READY`
retries with backoff, persistent low power through low power), IMEI hiding, file reads and IMSI, PIN results and
format checks, signal criteria mapping, error mapping.

The binder glue has no host test. `gen/typecheck-android.sh` type-checks
the whole crate for `aarch64-linux-android` (vendor) without Soong: it
generates the radio AIDL Rust backends with the tree's `aidl` and compiles
against the vendor `libbinder_rs` and Rust sysroot a previous build left
in `out/` (`AOSP=~/android/doha-24.0 gen/typecheck-android.sh`; writes
only to `/tmp`). It passes with no warnings on the LineageOS 24 tree;
the service hasn't been built by Soong or run yet.

## Product integration (doha mainline, `amogus_doha_mainline`)

1. Make this repository visible to Soong (e.g. `vendor/open/qcom-daemons`)
   and add `radio-hal-open` to `PRODUCT_PACKAGES`. The binary installs as
   `/vendor/bin/hw/radio-hal-open` with `/vendor/etc/init/radio-hal-open.rc`
   (`class hal`, user `radio`) and its VINTF fragment
   `radio-hal-open.xml` (radio config/modem/sim/network/data/messaging/
   voice, V5; config as `default`, the rest as `slot1`).
2. Telephony features: `android.hardware.telephony`,
   `.radio.access`, `.subscription`, `.gsm`, and, since the data,
   messaging and voice services are declared, `.data`, `.messaging` and
   `.calling` (`RIL.java` only logs a mismatch; leaving `.calling` out
   hides the dialer).
3. Drop AOSP `rild` from the product if it is there: it has no vendor RIL
   to load and must not be confused with this service.
4. SELinux (permissive for now): a domain for the binary, e.g.
   `hal_radio_open` with `hal_server_domain(hal_radio_open, hal_radio)`
   (AOSP's `hal_radio` rules let it add the `android.hardware.radio.*`
   services, labelled `hal_radio_service`), `init_daemon_domain` with a
   `vendor_file_type` exec label for `/vendor/bin/hw/radio-hal-open`, and
   `create_socket_perms_no_ioctl` on its own `qipcrtr_socket`.
5. Optional: `persist.vendor.radio.open.usage` (see above) and the
   framework overlay `config_default_cellular_usage_setting` = 2. No
   config file. Logcat:
   `logcat -s radio-hal-open`.

## Open points

- Nothing here has run against doha's modem yet (see ril-core's README
  for the QMI assumptions still unchecked).
- `iccIoForApp` writes, facility locks other than "SC", network scans,
  manual selection, cell info lists and NITZ aren't there yet.
- Dual-SIM variants (XT2019-2): one slot only (`Config::slot` 0).
