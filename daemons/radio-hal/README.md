# radio-hal-open

A clean-room radio HAL for Android 17: the `android.hardware.radio.*`
AIDL interfaces (version 5) for one SIM slot, over the modem's QMI DMS,
NAS, UIM, WMS, WDS and WDA services on QRTR. M9a, M9b and M9d of
doha_android's RIL plan (SIM and signal, doha_android#222; SMS,
doha_android#228; mobile data, doha_android#229). Built on `crates/ril-core` (the model) and
`crates/qmi` (the clients). Written from AOSP's AIDL files, libqmi's QMI
definitions and the specifications ril-core cites; no RIL code was used.

## What it serves

| Service (VINTF instance) | State |
|---|---|
| `IRadioConfig/default` | `getSimSlotsStatus` (card state, ICCID), `getPhoneCapability` (1 modem, 1 data, 1 voice), `getNumOfLiveModems` 1, `getHalDeviceCapabilities` (full set); `simSlotsStatusChanged` |
| `IRadioModem/slot1` | `getBasebandVersion` (DMS revision), `getImei`, `setRadioPower` and `requestShutdown` (DMS operating mode), `getRadioCapability`, `getModemStackStatus`; `rilConnected`, `radioStateChanged` |
| `IRadioSim/slot1` | `getIccCardStatus`, `iccIoForApp` (reads), `getImsiForApp`, PIN/PUK supply and change, `getFacilityLockForApp("SC")` from the card status, `setFacilityLockForApp("SC")`, logical channels and APDUs (basic and logical), `areUiccApplicationsEnabled`; `simStatusChanged`. Activates the primary GW provisioning session on the USIM when the modem leaves it `DETECTED` with no GW session (doha's modem does) |
| `IRadioNetwork/slot1` | voice and data registration, `getOperator`, `getSignalStrength`, `setSignalStrengthReportingCriteria` (GERAN RSSI, EUTRAN RSRP/RSRQ to NAS thresholds), `getVoiceRadioTechnology`, `getNetworkSelectionMode` (automatic), `getAllowedNetworkTypesBitmap`, `get`/`setUsageSetting` (NAS System Selection Preference usage, set until the modem restarts); `networkStateChanged`, `currentSignalStrength` |
| `IRadioData/slot1` | `setupDataCall`, `deactivateDataCall`, `getDataCallList`, `dataCallListChanged` over WDS and rmnet links (#229, see "Mobile data"). `setUserDataEnabled`: **no data call while the switch is off**, see there. `setDataProfile`, `setInitialAttachApn` (kept, not written to the modem), `setDataAllowed`: `NONE`. Throttling, keepalive, PDU session ids, slicing, handover: `REQUEST_NOT_SUPPORTED`. |
| `IRadioMessaging/slot1` | GSM SMS over WMS (#228): `sendSms`/`sendSmsExpectMore` (Raw Send, SMSC field + TPDU; message ref and TS 27.005 cause back; temporary network failures answer `SMS_SEND_FAIL_RETRY`), `acknowledgeLastIncomingGsmSms` (Send Ack), `getSmscAddress`/`setSmscAddress`, `set`/`getGsmBroadcastConfig` and `setGsmBroadcastActivation` (sent to WMS; a modem refusal is logged and answered `NONE`), `reportSmsMemoryStatus` (`NONE`, the ack cause carries it); `newSms`, `newSmsStatusReport`, `newSmsOnSim`. CDMA and IMS SMS, SIM SMS write/delete: `REQUEST_NOT_SUPPORTED`. |
| `IRadioVoice/slot1` | CS calls over QMI Voice (doha_android#267): `dial` (CLIR as `#31#`/`*31#` prefix), `acceptCall`, `rejectCall`, `hangup` (`gsmIndex` is the modem's call id), `hangupWaitingOrBackground` (how Android rejects a ringing call), `hangupForegroundResumeBackground` (radio off during a call; a held call isn't resumed), `getCurrentCalls`, `sendDtmf`/`startDtmf`/`stopDtmf`/`sendBurstDtmf`; `callStateChanged` from the All Call Status indication. `emergencyDial` (see Emergency calls below). No conference, hold/switch, call waiting or forwarding, USSD (all `REQUEST_NOT_SUPPORTED`); `getLastCallFailCause` (Android then assumes normal clearing) and `setMute` (its result is ignored; muting is the audio HAL's) unsupported too. Host-tested against a mock modem only: not run on the phone, and call audio is a separate ticket (#240). |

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

## Mobile data (#229)

**When data is allowed.** `setupDataCall` starts nothing, and sends no QMI
or netlink request, unless all of this holds (`Data::gate`):

1. `persist.vendor.radio.open.data` is `1`. The product must set it in its
   vendor `build.prop`; unset or unreadable is closed. As root,
   `setprop persist.vendor.radio.open.data 0` keeps data off whatever
   Android says, also after a reboot, until it is set to `1` again (or
   `/data` is wiped). The earlier `vendor.radio.open.data` is not read.
2. Android said with `setUserDataEnabled` that the mobile data switch is
   on. Android lets some requests through with the switch off: APN types
   the carrier doesn't meter (IMS, XCAP, CBS, ...), restricted requests,
   SUPL during an emergency call, emergency APNs, and MMS if the user
   allowed that. They are refused here: with the switch off no data call
   exists at all. AIDL calls `setUserDataEnabled` informational and says
   setups must not be blocked on it, so this deviates on purpose, and IMS
   (VoLTE), if it is ever added, needs an exception here.
3. The switch was turned on with this SIM in. A phone with one SIM slot
   has one switch for every SIM (`GlobalSettingsHelper`), so a SIM put in
   later would start using data by itself. Turning the switch on stores 32 bits of a hash of the ICCID in
   `persist.vendor.radio.open.data_sim`; after a reboot, modem restart or
   service crash data works again for that SIM only. With another SIM the
   switch has to be seen on, then off, then on, all with that SIM in: if
   it shows on, turn it off and on; if it was off (also after a wipe),
   turn it on, off and on. If it was already on when setup ended, that on
   may have been reported too early to count, and it takes off, on, off, on.
   The same holds after an update from a version without this.

   The stored value is not a secret: with the issuer known, trying the
   possible ICCIDs leaves a short list, and it shows that two reports come from
   the same SIM. Remove `persist.vendor.radio.open.data_sim` from a bug
   report (`getprop` output) before sharing it.

   Off then on isn't enough, because Android reports that by itself too:
   at the end of the setup wizard (until then it reports
   `device_provisioning_mobile_data`, off by default, then the setting,
   which an earlier SIM may have left on), or on a phone with a setting per
   SIM when the subscription becomes known.

   Before setup is finished Android can even report on, off, on after a
   single `svc data enable`: the new setting, then the provisioning value
   at its next report, then the setting when setup ends. So reports don't
   count until `vendor.radio.open.setup_finished` is `1`; unset or unreadable
   counts as not finished. `radio-hal-open.rc` copies it from
   `persist.sys.device_provisioned`, which system_server sets when setup is
   finished and which SELinux hides from vendor services. The product's
   policy must let `vendor_init` set the copy and the service read it. From
   then on Android's own reports change at most once per SIM load.

   **Explicit approval (doha_android#306).** Instead of off, on, off, on, a
   person can approve the SIM that is in: whatever shows the dialog writes
   that SIM's id (`sim_id`, 8 hex digits) to `vendor.radio.open.approve_sim`.
   The service publishes the id of a SIM that waits for this in
   `vendor.radio.open.approval_needed` (set when it refuses a setup for
   "other SIM", empty otherwise). The approval counts only if setup is
   finished, the value is the id of the SIM that is in, and Android's switch
   is on; it never turns anything on, and nothing here approves by itself.
   It is used up (cleared) when it counts and whenever the SIM is removed,
   replaced or unreadable, so an old approval can't allow a SIM later. It is
   also void if it was written while the switch was off or setup unfinished:
   the service clears the property whenever Android reports the switch off
   or turning on (or setup unfinished when it looks), so the approval must
   be written after the switch is on. If a clear fails (the property can't
   be written), no approval counts until a clear works. The id is a 32-bit
   hash of the ICCID: an approval proves the same hash, a collision between
   two SIMs is negligible.
   **Writer procedure:** (1) turn the switch on (`svc data enable`); data
   stays refused and `approval_needed` is published; (2) read
   `approval_needed` again (the first ICCID read after a SIM change clears
   an approval written earlier) and write that value to `approve_sim`;
   (3) ask Android to try again without turning the switch off (a second
   `svc data enable`, or Android's own report or retry); it is looked at at
   `setUserDataEnabled` and `setupDataCall` (a refusal for another SIM gives
   Android no retry time). Switching off and on after the write voids it.
   The off, on, off, on route stays as well.

   What was seen is forgotten when the SIM is removed, replaced, unreadable
   or loaded again, at a modem restart, and when Android's phone process or
   this service restarts (`data::Choice`). What this can't tell from
   someone's choice: `device_provisioned` or
   `device_provisioning_mobile_data` changed over adb after setup was
   finished once (the property stays `1`), and apps that may set the switch.
4. The modem confirmed UIM Register Events for card status changes, and
   the card status was read after that; otherwise a SIM swap would go
   unnoticed. A failure, timeout or smaller mask is logged and tried again
   after 1, 2, 4, 8, 16 and then every 30 s, ten times, each counted from
   the end of the last try; after that every 10 minutes the phone is awake.
   A card status indication then starts the quick retries again.

The ICCID is read at every card status and again at the start of each
`setupDataCall`. While such a read is under way no network is started, also
not by a setup that was already running. If the ICCID can't be read, data
is off and the read is tried again at the same intervals, ten times, then
at the next card status, and once at each `setupDataCall` that only lacks the
ICCID. The waits don't wake the phone from suspend.

A refusal is logged once per reason (`setupDataCall refused: ...`). The
answer is `RadioError` `NONE` with cause `DATA_SETTINGS_DISABLED`: for any
`RadioError` Android assumes `RADIO_NOT_AVAILABLE`, marks the APN as
permanently failed and skips it from then on, also when the switch is
turned on later. For refusals that can end without the switch (the
property, no ICCID or card events yet, Android hasn't reported the switch)
the suggested retry time is 10 s. For the others it is -1, Android's own
rules, because a time would also hold back the attempt Android makes when the switch goes on.
It is -1 too once the quick retries for the ICCID or the card events have ended.

Calls that are up when the gate closes are ended (Stop Network, link
deleted, `dataCallListChanged`): at once after the SIM is removed, within
about 2 seconds after the property or the switch goes off (Android ends
its own calls first); a modem that doesn't answer Stop
Network adds up to 5 seconds per IP family. A setup under way is undone
when it finishes; until then its link isn't handed to Android.

Sequence per call (ModemManager's `mm-bearer-qmi.c`, oFono's
`qmimodem/gprs-context.c`, libqmi's message definitions):

1. Once per modem start: DPM Open Port (data endpoint, modem RX pipe 1,
   TX pipe 9: the IPA v4.2 AP<->modem pipes), without which WDA fails with
   QMI error 70; then WDA Set Data Format: raw IP, QMAPv4 uplink
   and downlink, at most 10 packets or 8192 bytes per downlink block, on
   the data endpoint. If the modem picks another framing the call fails.
2. A free mux id 1..8 (`rmnet_data<mux-1>`); per IP family of the
   profile (`IP`, `IPV6`, `IPV4V6` = one call each, as ModemManager
   does; roaming uses `roamingProtocol`; PPP and non-IP fail with their
   causes) a new WDS client: Bind Mux Data Port (endpoint, mux id, client
   type tethered), Set IP Family, Start Network (APN, auth bits, user
   name and password from the profile; 45 s), Get Current Settings
   (addresses, gateways, DNS, P-CSCF, MTU, IP family).
3. `ip link add link rmnet_ipa0 name rmnet_dataN type rmnet mux_id N+1`
   with flags 0x0d (de-aggregation, MAPv4 checksum offload both ways)
   over rtnetlink (`src/rmnet.rs`; an old link of that name is
   replaced), parent and link up. The link gets the call's addresses (no
   prefix route; IPv6 without duplicate address detection) and MTU: the
   modem's, at most the parent's 1500 less 8 bytes of QMAP headers, so
   1492. `IRadioData.setupDataCall` wants the interface configured by the
   HAL; netd and Telephony don't add addresses.
4. `SetupDataCallResult`: cid = mux id, ifname, `a.b.c.d/len` from the
   subnet mask, IPv6 `addr/prefix`, gateways, DNS, MTU per family (else
   the profile's; never more than the link's); netd and
   ConnectivityService do the routes and DNS.

A family the network refuses is left out (IPv4v6 then comes up
single-stack); if none comes up the result carries the cause: WDS's
verbose 3GPP cause when Android knows it (it is the TS 24.008/24.301
value `DataCallFailCause` uses), else the internal verbose reason or the
generic reason matched by name (ril-core `data`). `deactivateDataCall`
sends Stop Network on each client, closes them, deletes the link and then
sends `dataCallListChanged` (Android keeps the network as connected until
the call is missing from that list). A
Packet Service Status `DISCONNECTED` drops that family and takes its
address off the link; a call with
none left is removed, its link deleted, and Android gets
`dataCallListChanged` with the remaining calls (the legacy indication:
a call missing from the list is a PDN the network ended). A modem
restart drops every call the same way. Start Network and Stop Network
run without the radio's lock, like SMS sends.

Properties (read at each `setupDataCall`; the first two also every 2 s
while a call is up):

| Property | Default | |
|---|---|---|
| `persist.vendor.radio.open.data` | unset (off) | `1`: the mobile data switch decides; anything else: no data calls |
| `persist.vendor.radio.open.data_sim` | unset | written by the service: the SIM the switch was turned on for (remove it from shared bug reports) |
| `persist.vendor.radio.open.data_ep` | `4,1` | data endpoint `<type>,<interface>` for DPM, WDA and Bind Mux Data Port (4 = EMBEDDED). `4,1` is what the stock daemon used on the 4.14 kernel (netmgrd layer-2 doc, #121); the modem accepts it on mainline too |
| `persist.vendor.radio.open.data_dev` | `rmnet_ipa0` | modem netdev the rmnet links go on (#197) |

Untested on the phone: whether packets flow with QMAPv4 (below), whether Packet Service Status reaches a client that registered
for nothing (ModemManager relies on that), and the initial attach APN
(the modem attaches with its own default profile; writing Android's to
the modem with WDS Modify Profile would change its stored profiles for
good, so it is only kept).

**Framing.** Modem, IPA and rmnet must agree, and the IPA driver's side is
fixed: checksum offload on for both modem pipes, MAPv4 on IPA v4.2 (the
driver's `feature/rx_offload` and `tx_offload` say so). Uplink, the IPA
removes 8 bytes before each packet (QMAP and checksum header); downlink, it
appends an 8-byte checksum trailer. With plain QMAP, as in the first test
(p1219c), rmnet wrote a 4-byte header, so the IPA took the first 4 bytes of
the IP header too and the network got nothing it could answer. That fits
the 84 packets out and 0 in, also on `rmnet_ipa0` itself, but that it is
the only cause needs the phone. The 10 TX drops on `rmnet_ipa0` were not
from the call: `rmnet_data0` sent 84 packets and `rmnet_ipa0` passed on 84.
The driver drops what isn't QMAP, and the kernel's own IPv6 start-up
packets (router solicitations, MLD) of `rmnet_ipa0` aren't. They are
harmless.

Logs: APN names, mux ids, families, causes and MTUs at info level; IP
addresses at debug level only; user names and passwords never (they are
`Sensitive` in ril-core and left out of `StartNetwork`'s `Debug`).

**Product needs** (not in this repo): the init service has
`capabilities NET_ADMIN`; the product's sepolicy for the HAL's domain
must allow `self:capability net_admin`, `self:netlink_route_socket
{ create bind read write getattr setopt nlmsg_read nlmsg_write }`,
reading and setting the `persist.vendor.radio.open.` properties (a type of
their own in `property_contexts`, `set_prop` for the HAL and for
`vendor_init`, which loads the vendor `build.prop`), and the usual `qipcrtr_socket` access;
netd must be allowed to configure `rmnet_data*` (stock policy already
names them for Qualcomm devices).

## Layout

- `src/radio.rs`: the slot. Owns the QMI clients and ril-core's
  `RilState`; runs the start-up sequence of ril-core's README, applies
  indications and their follow-ups (NAS queries after the radio turns
  on, SPN once the subscription is ready, EF ICCID, Get PLMN Name) and
  answers the requests with ril-core's mirror types and `RadioError`
  values. Unsolicited changes go to the `Callbacks` trait. Host-tested
  against a mock modem (`src/testutil.rs`).
- `src/data.rs`: data calls (setup, teardown, Packet Service Status,
  the gate and properties), host-tested with a mock data modem
  and mock links; `src/rmnet.rs`: rtnetlink messages for rmnet links
  and the `Links` implementation.
- `src/service.rs` (Linux, Android): the modem thread. Waits for DMS, NAS,
  UIM and WMS on QRTR (Voice for at most 0.5 s; if it isn't there, a
  background thread adds it once it appears), attaches, polls the sockets
  and applies what arrives; on `DEL_SERVER` (modem restart) detaches (Android sees the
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

## Emergency calls (doha_android#295)

`emergencyDial` places the call through QMI Voice Dial Call with the bare
number (never a CLIR prefix) and call type TLV 0x10 = 9 (emergency, libqmi
`QMI_VOICE_CALL_TYPE_EMERGENCY`). The plan (`ril_core::voice::emergency_plan`,
first match wins):

1. `isTesting` (Android's emergency number test mode): a normal call, never
   type 9; refused (`OPERATION_NOT_ALLOWED`, nothing sent) if the guard's
   number check holds the number for an emergency number or it has at most
   6 digits, as a modem may turn a plain 112 into an emergency call by
   itself.
2. Not dialable: `INVALID_ARGUMENTS`.
3. Routing normal, no known emergency intent, registered with full
   service: a normal call, an emergency call if the modem refuses it.
4. Otherwise: an emergency call. If the modem refuses the request format
   (malformed, invalid argument, not supported), once more without the
   type, so its own 112 recognition can work. After a timeout the call list
   decides; there is never a blind second dial.

Categories and URNs are ignored (a general emergency call; URNs are IMS
only). The log line `emergency dial: plan ..., error ...` has no number.
`dial` also drops the CLIR prefix for 112 and 911. Host-tested against the
mock modem only. **Nobody can show safely that this modem accepts type 9 or
that a network takes the call**; no real emergency call has been made.
Not done yet: waiting for service after the radio was switched on (from
airplane mode Android dials as soon as the radio is on, without waiting for a
cell: `TelephonyConnectionService.isOkToCall` leaves that to `emergencyDial`
on HAL 1.4 and later, so today the modem may refuse it), a Voice
client of its own for emergencies (today one missing QMI service or a slow
request can delay or block it), `getLastCallFailCause`, the SIM's EF_ECC
list (none is sent, so Android uses 112/911 and its database).

### The guard

Every build has a guard that keeps the service from placing an emergency
call by accident (`crates/qmi/src/guard.rs`, doha_android#295). It
sits right before the only `send_to` of `qmi::Client`, so every request to
the Voice service passes it. It refuses: a dial with any call type but
voice; a dial to an emergency number, to any number of up to 6 digits
(the SIM's own emergency numbers can't be longer) or to one that isn't
plain digits; a message it can't parse; and every Voice message not on its
allow-list, so also USSD and supplementary services. Short service numbers
such as a voicemail code are refused too. `dial` and `emergencyDial` then answer
`OPERATION_NOT_ALLOWED`, which Android shows as a call that ended, without
trying again. The log says why, without the number.

At start the service logs `emergency call guard ON`. Don't dial anything
in a phone test if that line is missing.

The guard is on unless the `qmi` crate is built with the feature
`allow-real-emergency-calls` (`features` of `libqmi_rust` in
`crates/qmi/Android.bp`). **Only the owner decides to switch it off.** It
must be off in a build meant for daily use, or 112 can't work there: with
it on, every `emergencyDial` that isn't a test call to an ordinary number
ends in `OPERATION_NOT_ALLOWED`, exactly as before.

It doesn't cover calls the modem starts by itself (SIM toolkit, eCall),
SMS, or other programs that talk to the modem without the `qmi` crate.
Don't run the radio VTS on a phone: it dials 911.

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
