// SPDX-License-Identifier: Apache-2.0

//! Mobile data (`IRadioData`, doha_android#229): one QMI WDS client per
//! call and IP family, bound to an rmnet mux id on the modem's data
//! endpoint, and an `rmnet_dataN` link per call on the IPA modem netdev.
//!
//! The sequence follows ModemManager's `mm-bearer-qmi.c` and oFono's
//! `qmimodem/gprs-context.c`: once per modem start DPM Open Port and WDA
//! Set Data Format (raw IP, QMAPv4), then
//! per family Bind Mux Data Port, Set IP Family, Start Network with the
//! APN Android hands over, Get Current Settings for the addresses; Stop
//! Network and closing the client to end it. Android's side is AOSP's
//! `DataNetwork`/`CellularDataService`: `setupDataCall` gets back
//! `SetupDataCallResult` (ifname, addresses, gateways, DNS, MTU). The HAL
//! puts the addresses and MTU on the link, netd the routes ([`crate::rmnet`]); `dataCallListChanged` reports calls the
//! network ended.
//!
//! **Gate** ([`Data::gate`]): no call is started, and no QMI or netlink
//! request is sent for one, unless all of this holds:
//!
//! 1. [`GATE_PROP`] is `1`. The image sets it; unset or unreadable is
//!    closed, and `0` keeps mobile data off across reboots.
//! 2. Android said (`setUserDataEnabled`) that the mobile data switch is
//!    on. Android itself lets some requests through with the switch off
//!    (IMS, XCAP and other APNs the carrier doesn't meter, restricted
//!    requests, SUPL during an emergency call, emergency APNs, MMS if
//!    allowed); here they are refused, as any packet may cost money. AIDL
//!    calls the method informational and says not to block on it: a
//!    deliberate deviation (doha_android#229).
//! 3. The switch was turned on with this SIM in ([`SIM_PROP`]). On a
//!    single SIM phone Android keeps one switch for all SIMs, so a SIM
//!    put in later would otherwise start using data by itself. Android's
//!    reports don't say who changed the switch; [`Choice`] tells.
//! 4. The modem confirmed that it reports card events, so that a swap is
//!    noticed ([`Closed::NoCardEvents`]).
//!
//! At each setup the ICCID is read again first, in case a swap was missed.
//!
//! Calls that are up when the gate closes are ended ([`GATE_POLL`]).
//!
//! Privacy: APN user names and passwords are never logged (ril-core keeps
//! them [`qmi::Sensitive`]); IP addresses go to the debug log only.

use crate::rmnet::{LinkSpec, Links};
use qmi::wds::{self, CurrentSettings, Endpoint, StartNetwork, StartResult};
use qmi::{dpm, wda, Transport};
use ril_core::data::{self, cause, CallPlan, DataCallResult, DataProfile};
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// `1` (set by the image's build.prop) allows calls while Android's switch
/// is on; anything else, also unset or unreadable, refuses them all.
pub const GATE_PROP: &str = "persist.vendor.radio.open.data";
/// [`sim_id`] of the SIM the mobile data switch was last turned on for;
/// written by this service.
pub const SIM_PROP: &str = "persist.vendor.radio.open.data_sim";
/// Written by this service: [`sim_id`] of the SIM that is in while the
/// switch is on but data isn't allowed for it yet (an approval is
/// pending); empty otherwise. Whatever shows an approval dialog reads it.
pub const NEEDED_PROP: &str = "vendor.radio.open.approval_needed";
/// A person's explicit approval of mobile data for one SIM: the dialog
/// writes the [`sim_id`] it was shown for. Only for that SIM, only while it
/// stays in (cleared at any SIM change), and used up once it counts. SELinux
/// decides who may write it; the service doesn't, and never approves by
/// itself.
pub const APPROVE_PROP: &str = "vendor.radio.open.approve_sim";
/// `1` once Android's setup is finished. radio-hal-open.rc copies it from
/// `persist.sys.device_provisioned`, which system_server sets from
/// `device_provisioned`, for good (until `/data` is wiped); SELinux keeps
/// vendor services from reading that one.
pub const PROVISIONED_PROP: &str = "vendor.radio.open.setup_finished";
/// How often the gate is looked at while a call is up. Also the time
/// Android gets to end its calls itself after the switch went off.
pub const GATE_POLL: Duration = Duration::from_secs(2);
/// The retry time given to Android for a refusal that can end without
/// Android noticing.
const GATE_RETRY_MS: i64 = 10_000;
/// The modem's data endpoint for Bind Mux Data Port and WDA Set Data
/// Format: `<type>,<interface>` (libqmi `QmiDataEndpointType`; 4 is
/// EMBEDDED).
pub const EP_PROP: &str = "persist.vendor.radio.open.data_ep";
/// The modem netdev the rmnet links go on.
pub const DEV_PROP: &str = "persist.vendor.radio.open.data_dev";

/// Default endpoint: EMBEDDED, interface 1, as the stock data daemon used
/// on doha's 4.14 kernel (the netmgrd layer-2 doc, doha_android#121). The
/// modem accepts it on mainline too (DPM, WDA and WDS, p1219c test,
/// doha_android#229). Override with [`EP_PROP`].
pub const DEFAULT_EP: Endpoint = Endpoint {
    ep_type: wds::endpoint_type::EMBEDDED,
    iface: 1,
};
/// The IPA pipes between AP and modem, for DPM Open Port. From the IPA v4.2
/// data in the mainline driver, which SM6125 uses (`compatible =
/// "qcom,sm6125-ipa", "qcom,sc7180-ipa"`, `drivers/net/ipa/data/
/// ipa_data-v4.2.c`): the AP sends on endpoint 1 (`IPA_ENDPOINT_AP_MODEM_TX`)
/// and receives on endpoint 9 (`IPA_ENDPOINT_AP_MODEM_RX`). DPM wants the
/// modem's view, so its RX is the AP's TX, as ModemManager's
/// `dpm_open_port` does. The stock daemon sends the same numbers. They are
/// fixed by the SoC, not by the phone's hardware variant.
pub const IPA_AP_TX_PIPE: u32 = 1;
pub const IPA_AP_RX_PIPE: u32 = 9;
pub const DEFAULT_DEV: &str = "rmnet_ipa0";

/// Downlink aggregation asked of the modem: at most 10 packets and 8192
/// bytes, as the stock daemon does. 8192 is also the size of the IPA
/// driver's receive buffers (`ipa_data-v4.2.c`). Uplink aggregation isn't
/// asked for: the modem allows 1 packet, and rmnet's default is off.
pub const DL_MAX_DATAGRAMS: u32 = 10;
pub const DL_MAX_SIZE: u32 = 8192;

/// The smallest MTU IPv6 works with (RFC 8200); the kernel turns IPv6 off on
/// a link below it.
pub const IPV6_MIN_MTU: u32 = 1280;

/// Calls at once; mux ids 1..=MAX_CALLS, `rmnet_data{mux - 1}`.
pub const MAX_CALLS: u8 = 8;

/// How long Start Network may take: the network's answer to the PDN
/// connectivity request (TS 24.301 T3482 is 8 s, sent up to 5 times).
pub const START_TIMEOUT: Duration = Duration::from_secs(45);

const TIMEOUT: Duration = crate::radio::TIMEOUT;

/// What a data call needs from the system: properties, new QMI clients
/// (WDS per call, DPM and WDA for the data path) and rmnet links. The service's
/// is [`crate::service::SysData`]; tests use a mock.
pub trait DataPlatform<T: Transport>: Send {
    fn prop(&self, name: &str) -> Option<String>;
    /// Sets a property; false if that failed.
    fn set_prop(&mut self, name: &str, value: &str) -> bool;
    fn wds(&mut self) -> Result<wds::Wds<T>, qmi::Error>;
    fn wda(&mut self) -> Result<wda::Wda<T>, qmi::Error>;
    fn dpm(&mut self) -> Result<dpm::Dpm<T>, qmi::Error>;
    fn links(&mut self) -> &mut dyn Links;
}

/// Why the gate is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closed {
    /// [`GATE_PROP`] isn't `1`.
    Property,
    /// Android hasn't told the state of its switch since the start.
    NotTold,
    /// The mobile data switch is off.
    SwitchOff,
    /// No SIM, or its ICCID isn't read yet.
    NoSim,
    /// The switch was turned on for another SIM (or never with this
    /// service).
    OtherSim,
    /// The modem hasn't confirmed that it reports card events: this may be
    /// another SIM than the one read last.
    NoCardEvents,
}

impl Closed {
    /// `SetupDataCallResult.suggestedRetryTime`. Opening by the switch
    /// makes Android look at its requests again, so its own retry rules
    /// (-1) do: a time given here would also hold back that attempt.
    pub fn retry_ms(self) -> i64 {
        match self {
            Closed::SwitchOff | Closed::OtherSim => -1,
            Closed::Property | Closed::NotTold | Closed::NoSim | Closed::NoCardEvents => {
                GATE_RETRY_MS
            }
        }
    }
}

impl fmt::Display for Closed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Closed::Property => write!(f, "{GATE_PROP} is not 1 (or can't be read)"),
            Closed::NotTold => f.write_str("Android hasn't said that mobile data is on"),
            Closed::SwitchOff => f.write_str("the mobile data switch is off"),
            Closed::NoSim => f.write_str("no SIM, or its ICCID is not read yet"),
            Closed::OtherSim => f.write_str(
                "the mobile data switch was not turned on for this SIM; turn it off and on again (twice if once isn't enough)",
            ),
            Closed::NoCardEvents => f.write_str(
                "the modem doesn't report card events (yet), a SIM swap would be missed",
            ),
        }
    }
}

/// What was reported of the switch since the SIM that is in was identified,
/// to tell someone's choice for this SIM from Android's own reports.
///
/// Android's `DataSettingsManager` (Android 17) reports the switch when it
/// starts, when the data service binds, at SIM_LOADED, when device
/// provisioning changes, and when the setting is changed. It reports the
/// setting of the phone's current subscription, or before the setup wizard
/// is done `device_provisioning_mobile_data` (off by default) instead. So
/// off then on also comes from Android alone, with nobody touching the
/// switch: at the end of the setup wizard, with the setting left on by
/// another SIM; and on a phone with a setting per SIM, when the value
/// before a SIM was loaded isn't the one after it.
///
/// Only on, off, on counts therefore, and only what is reported after setup
/// is finished ([`PROVISIONED_PROP`]). Before that a single `svc data
/// enable` gives on, off, on: the new setting, then the provisioning value
/// at the next report (SIM_LOADED, say), then the setting when setup ends.
/// After it Android's own reports change at most once per SIM load, when
/// the subscription becomes known. Anything that starts another such round
/// clears this ([`Data::forget_choice`]). For a new SIM someone may have to
/// turn the switch off and on once more, or twice if it shows on but that was
/// only reported before setup was finished; the alternative is data nobody
/// asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Choice {
    /// No on yet.
    #[default]
    Nothing,
    /// On.
    On,
    /// On, then off: the next on is a choice.
    OnOff,
}

impl Choice {
    /// Takes the next report; whether it is someone turning the switch on.
    fn report(&mut self, on: bool) -> bool {
        let (next, chosen) = match (*self, on) {
            (Choice::OnOff, true) => (Choice::On, true),
            (Choice::Nothing, true) => (Choice::On, false),
            (Choice::On, false) => (Choice::OnOff, false),
            (same, _) => (same, false),
        };
        *self = next;
        chosen
    }
}

/// The answer to a setup the gate refuses: no `RadioError`, because
/// Android takes any for RADIO_NOT_AVAILABLE, a permanent failure of the
/// APN that later attempts then skip. This cause isn't permanent.
pub fn gate_failure(why: Closed) -> DataCallResult {
    DataCallResult {
        suggested_retry_ms: why.retry_ms(),
        ..DataCallResult::failure(cause::DATA_SETTINGS_DISABLED)
    }
}

/// Tells SIMs apart without storing the ICCID itself: 32 bits of FNV-1a.
/// Not a secret: ICCIDs have few unknown digits once the issuer is known, so
/// trying them all leaves a short list, and equal values mean the same SIM.
/// Remove [`SIM_PROP`] from bug reports before sharing them.
pub fn sim_id(iccid: &str) -> String {
    let h = iccid.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    format!("{h:08x}")
}

pub type Platform<T> = Arc<Mutex<Box<dyn DataPlatform<T>>>>;

fn lock<T: Transport>(p: &Platform<T>) -> MutexGuard<'_, Box<dyn DataPlatform<T>>> {
    p.lock().unwrap_or_else(|e| e.into_inner())
}

/// A system property (Android); `None` elsewhere or when unset.
pub fn system_property(name: &str) -> Option<String> {
    #[cfg(target_os = "android")]
    {
        use std::ffi::{c_char, CStr, CString};
        let n = CString::new(name).ok()?;
        let mut buf = [0 as c_char; 92]; // PROP_VALUE_MAX
                                         // SAFETY: NUL-terminated name, buffer of PROP_VALUE_MAX bytes.
        let len = unsafe { libc::__system_property_get(n.as_ptr(), buf.as_mut_ptr()) };
        if len <= 0 {
            return None;
        }
        // SAFETY: the call NUL-terminates the value.
        let v = unsafe { CStr::from_ptr(buf.as_ptr()) };
        Some(v.to_string_lossy().into_owned())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = name;
        None
    }
}

/// Sets a system property (Android); false if refused.
pub fn set_system_property(name: &str, value: &str) -> bool {
    #[cfg(target_os = "android")]
    {
        use std::ffi::CString;
        let (Ok(n), Ok(v)) = (CString::new(name), CString::new(value)) else {
            return false;
        };
        // SAFETY: both are NUL-terminated strings that outlive the call.
        unsafe { libc::__system_property_set(n.as_ptr(), v.as_ptr()) == 0 }
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (name, value);
        false
    }
}

/// `<type>,<interface>` as in [`EP_PROP`].
pub fn parse_endpoint(s: &str) -> Option<Endpoint> {
    let (t, i) = s.split_once(',')?;
    Some(Endpoint {
        ep_type: t.trim().parse().ok()?,
        iface: i.trim().parse().ok()?,
    })
}

/// The data path settings from the properties.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataConfig {
    pub ep: Endpoint,
    pub dev: String,
}

impl DataConfig {
    fn read<T: Transport>(p: &dyn DataPlatform<T>) -> Self {
        let ep = match p.prop(EP_PROP) {
            None => DEFAULT_EP,
            Some(s) => parse_endpoint(&s).unwrap_or_else(|| {
                warn!("{EP_PROP}={s:?} is not <type>,<interface>; using the default");
                DEFAULT_EP
            }),
        };
        let dev = p
            .prop(DEV_PROP)
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| DEFAULT_DEV.into());
        DataConfig { ep, dev }
    }

    fn hardware_port(&self) -> dpm::HardwarePort {
        dpm::HardwarePort {
            endpoint: self.ep,
            rx_pipe: IPA_AP_TX_PIPE,
            tx_pipe: IPA_AP_RX_PIPE,
        }
    }

    /// QMAPv4 both ways: the modem, the IPA pipes and rmnet must use the
    /// same framing, and the IPA driver's is fixed (see
    /// [`crate::rmnet::RMNET_FLAGS`]).
    fn data_format(&self) -> wda::DataFormat {
        wda::DataFormat {
            link_layer: wda::link_layer::RAW_IP,
            ul_aggregation: wda::aggregation::QMAPV4,
            dl_aggregation: wda::aggregation::QMAPV4,
            dl_max_datagrams: DL_MAX_DATAGRAMS,
            dl_max_size: DL_MAX_SIZE,
            endpoint: self.ep,
        }
    }
}

/// Whether the modem settled on the framing asked for; a field it left
/// out counts as agreed. With another one no packet gets through.
fn format_agreed(r: &wda::DataFormatResult) -> bool {
    let is = |v: Option<u32>, want| v.is_none_or(|v| v == want);
    is(r.link_layer, wda::link_layer::RAW_IP)
        && is(r.ul_aggregation, wda::aggregation::QMAPV4)
        && is(r.dl_aggregation, wda::aggregation::QMAPV4)
}

pub fn ifname(mux: u8) -> String {
    format!("rmnet_data{}", mux - 1)
}

/// One IP family of a call: its WDS client (closing it ends the call).
pub struct Leg<T: Transport> {
    pub family: u8,
    pub wds: wds::Wds<T>,
    pub handle: u32,
    pub settings: CurrentSettings,
}

impl<T: Transport> Leg<T> {
    fn address(&self) -> Option<(IpAddr, u8)> {
        data::leg_address(self.family, &self.settings)
    }
}

/// An active call.
pub struct Call<T: Transport> {
    pub mux: u8,
    pub ifname: String,
    /// The link's MTU.
    pub mtu: u32,
    pub profile: DataProfile,
    pub legs: Vec<Leg<T>>,
    pub result: DataCallResult,
}

impl<T: Transport> Call<T> {
    pub fn cid(&self) -> i32 {
        self.mux.into()
    }

    pub fn update_result(&mut self) {
        let legs: Vec<(u8, &CurrentSettings)> =
            self.legs.iter().map(|l| (l.family, &l.settings)).collect();
        let mut r = data::call_result(self.cid(), &self.ifname, &legs, &self.profile);
        // Android puts these on the routes, where they win over the
        // link's: no more than the link takes.
        let link = i32::try_from(self.mtu).unwrap_or(i32::MAX);
        for m in [&mut r.mtu_v4, &mut r.mtu_v6] {
            if *m <= 0 || *m > link {
                *m = link;
            }
        }
        self.result = r;
    }

    /// The addresses on the link.
    pub fn addresses(&self) -> Vec<(IpAddr, u8)> {
        self.legs.iter().filter_map(Leg::address).collect()
    }

    /// Takes those of `before` off the link that the call no longer has.
    pub fn remove_lost_addresses(&self, platform: &Platform<T>, before: &[(IpAddr, u8)]) {
        let now = self.addresses();
        for &(a, len) in before.iter().filter(|a| !now.contains(a)) {
            let r = lock(platform).links().remove_address(&self.ifname, a, len);
            if let Err(e) = r {
                warn!("removing an address from {}: {e}", self.ifname);
            }
        }
    }
}

/// Mux ids that must not be handed out: setups in flight and calls being
/// torn down. A leaf lock: nothing else is taken while it is held.
pub type Reserved = Arc<Mutex<Vec<u8>>>;

/// A reservation of a mux id, released when dropped, so that a panic or an
/// early return can't leak it. Counted: reserving the same id twice needs
/// both guards dropped before it is free.
pub struct MuxGuard {
    reserved: Reserved,
    mux: u8,
}

impl MuxGuard {
    pub fn new(reserved: &Reserved, mux: u8) -> Self {
        reserved.lock().unwrap_or_else(|e| e.into_inner()).push(mux);
        MuxGuard {
            reserved: reserved.clone(),
            mux,
        }
    }
}

impl Drop for MuxGuard {
    fn drop(&mut self) {
        let mut r = self.reserved.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = r.iter().position(|&m| m == self.mux) {
            r.remove(i);
        }
    }
}

/// Ends a call outside the radio's lock: Stop Network on each leg (unless
/// the network already ended it), close the clients, delete the link. The
/// call's mux id stays reserved until the teardown has run (or is dropped),
/// or a new call could take it and have its link deleted.
pub struct Teardown<T: Transport> {
    pub platform: Platform<T>,
    pub call: Call<T>,
    pub stop: bool,
    _mux: MuxGuard,
}

impl<T: Transport> Teardown<T> {
    pub fn new(platform: Platform<T>, call: Call<T>, stop: bool, reserved: &Reserved) -> Self {
        let _mux = MuxGuard::new(reserved, call.mux);
        Teardown {
            platform,
            call,
            stop,
            _mux,
        }
    }

    pub fn run(self) {
        let cid = self.call.cid();
        for mut leg in self.call.legs {
            if self.stop {
                if let Err(e) = leg.wds.stop_network(leg.handle, TIMEOUT) {
                    warn!("data call {cid}: WDS Stop Network (IPv{}): {e}", leg.family);
                }
            }
        }
        if let Err(e) = lock(&self.platform).links().delete(&self.call.ifname) {
            warn!("data call {cid}: deleting {}: {e}", self.call.ifname);
        }
        info!("data call {cid} on {} ended", self.call.ifname);
    }
}

/// A `setupDataCall` between `Radio::begin_setup_data_call` and
/// `Radio::finish_setup_data_call`: what the QMI and netlink requests
/// need, so that they run without the radio's lock.
pub struct DataSetup<T: Transport> {
    pub(crate) platform: Platform<T>,
    pub(crate) config: DataConfig,
    pub(crate) mux: u8,
    pub(crate) plan: CallPlan,
    pub(crate) profile: DataProfile,
    pub(crate) need_port: bool,
    pub(crate) need_format: bool,
    pub(crate) generation: u64,
    pub(crate) gate_epoch: u64,
    /// [`Data::gate_epoch`] as it is now, to see a closing of the gate
    /// without the radio's lock.
    pub(crate) epoch_now: Arc<AtomicU64>,
    /// [`Data::sim_unchecked`], likewise.
    pub(crate) sim_unchecked: Arc<AtomicBool>,
    /// Keeps the mux id reserved while the setup runs.
    pub(crate) guard: MuxGuard,
}

/// What [`DataSetup::run`] brought back.
pub struct SetupOutcome<T: Transport> {
    pub(crate) mux: u8,
    pub(crate) generation: u64,
    pub(crate) gate_epoch: u64,
    pub(crate) port_done: bool,
    pub(crate) format_done: bool,
    pub(crate) profile: DataProfile,
    pub(crate) platform: Platform<T>,
    /// Keeps the mux id reserved until the radio has dealt with the outcome.
    pub(crate) _guard: MuxGuard,
    /// The connected legs and the link's MTU, or the `DataCallFailCause`.
    pub(crate) legs: Result<(Vec<Leg<T>>, u32), i32>,
}

impl<T: Transport> DataSetup<T> {
    /// The QMI and netlink part; call it without the radio's lock.
    pub fn run(self) -> SetupOutcome<T> {
        let mut out = SetupOutcome {
            mux: self.mux,
            generation: self.generation,
            gate_epoch: self.gate_epoch,
            port_done: false,
            format_done: false,
            profile: self.profile.clone(),
            platform: self.platform.clone(),
            _guard: MuxGuard::new(&self.guard.reserved, self.mux),
            legs: Err(cause::ERROR_UNSPECIFIED),
        };
        if self.need_port {
            // Without it the modem refuses the data format (QMI error 70).
            let d = lock(&self.platform).dpm();
            match d {
                // No DPM service (other firmware may not have one) or no
                // connection to it: the data format below tells whether
                // the port is usable, as with a refusal.
                Err(e) => warn!("DPM service: {e}; going on"),
                Ok(mut d) => match d.open_port(&self.config.hardware_port(), TIMEOUT) {
                    Ok(()) => {
                        info!("DPM port open");
                        out.port_done = true;
                    }
                    // The port may be open from before a restart of this
                    // service: the data format below tells.
                    Err(e @ qmi::Error::Qmi(_)) => warn!("DPM Open Port: {e}; going on"),
                    // A present service that doesn't answer: its request
                    // may still be in flight and complete after the data
                    // format, so don't go on; the next call tries again.
                    Err(e) => {
                        warn!("DPM Open Port: {e}");
                        return out;
                    }
                },
            }
        }
        if self.need_format {
            let fmt = self.config.data_format();
            // The platform isn't locked during the request: the gate check
            // needs it, under the radio's lock.
            let w = lock(&self.platform).wda();
            let r = w.and_then(|mut w| w.set_data_format(&fmt, TIMEOUT));
            match r {
                Ok(r) if !format_agreed(&r) => {
                    warn!("WDA: the modem chose another data format: {r:?}");
                    return out;
                }
                Ok(r) => {
                    info!("WDA data format: {r:?}");
                    out.format_done = true;
                    out.port_done = true;
                }
                Err(e) => {
                    warn!("WDA Set Data Format: {e}");
                    return out;
                }
            }
        }
        let mut legs = Vec::new();
        let mut first_cause = None;
        for &f in &self.plan.families {
            match self.start_leg(f) {
                Ok(l) => legs.push(l),
                Err(c) => {
                    first_cause.get_or_insert(c);
                }
            }
        }
        if legs.is_empty() {
            out.legs = Err(first_cause.unwrap_or(cause::ERROR_UNSPECIFIED));
            return out;
        }
        let name = ifname(self.mux);
        let (mut spec, mut created) = self.create_link(&name, &legs);
        // IPv6 on the link can fail where IPv4 works (an MTU below 1280
        // turns IPv6 off on the link): then the call goes on with IPv4.
        let has = |legs: &[Leg<T>], f: u8| legs.iter().any(|l| l.family == f);
        let dual = has(&legs, wds::ip_family::IPV4) && has(&legs, wds::ip_family::IPV6);
        if let (Err(e), true) = (&created, dual) {
            warn!("{name}: not configured ({e}); going on with IPv4 only");
            self.stop_family(&mut legs, wds::ip_family::IPV6);
            (spec, created) = self.create_link(&name, &legs);
        }
        let mtu = match created {
            Ok(mtu) => mtu,
            Err(e) => {
                warn!(
                    "creating {name} on {} (mux {}): {e}",
                    self.config.dev, self.mux
                );
                for mut l in legs {
                    let _ = l.wds.stop_network(l.handle, TIMEOUT);
                }
                return out;
            }
        };
        if mtu < IPV6_MIN_MTU && has(&legs, wds::ip_family::IPV6) {
            if has(&legs, wds::ip_family::IPV4) {
                warn!("{name}: MTU {mtu} is too small for IPv6; going on with IPv4 only");
                let v6: Vec<_> = legs
                    .iter()
                    .filter(|l| l.family == wds::ip_family::IPV6)
                    .filter_map(Leg::address)
                    .collect();
                for (a, len) in v6 {
                    let r = lock(&self.platform).links().remove_address(&name, a, len);
                    if let Err(e) = r {
                        warn!("removing an address from {name}: {e}");
                    }
                }
                self.stop_family(&mut legs, wds::ip_family::IPV6);
                spec.addresses = legs.iter().filter_map(Leg::address).collect();
            } else {
                warn!("{name}: MTU {mtu} is too small for IPv6");
                if let Err(e) = lock(&self.platform).links().delete(&name) {
                    warn!("deleting {name}: {e}");
                }
                for mut l in legs {
                    let _ = l.wds.stop_network(l.handle, TIMEOUT);
                }
                return out;
            }
        }
        info!("{name}: {} address(es), MTU {mtu}", spec.addresses.len());
        out.legs = Ok((legs, mtu));
        out
    }

    /// Creates the link for `legs`; also the spec it was made with.
    fn create_link(&self, name: &str, legs: &[Leg<T>]) -> (LinkSpec, io::Result<u32>) {
        let modem_mtu = |l: &Leg<T>| l.settings.mtu.filter(|&m| m > 0);
        let spec = LinkSpec {
            name: name.to_string(),
            parent: self.config.dev.clone(),
            mux_id: self.mux,
            // The families' largest; each route has its own (the result).
            mtu: legs
                .iter()
                .map(modem_mtu)
                .collect::<Option<Vec<_>>>()
                .and_then(|m| m.into_iter().max()),
            addresses: legs.iter().filter_map(Leg::address).collect(),
        };
        let created = lock(&self.platform).links().create(&spec);
        (spec, created)
    }

    /// Stops and drops the legs of `family`.
    fn stop_family(&self, legs: &mut Vec<Leg<T>>, family: u8) {
        for mut l in std::mem::take(legs) {
            if l.family == family {
                if let Err(e) = l.wds.stop_network(l.handle, TIMEOUT) {
                    warn!("data mux {} IPv{family}: WDS Stop Network: {e}", self.mux);
                }
            } else {
                legs.push(l);
            }
        }
    }

    /// Whether the gate is still open: the property is `1`, no check of
    /// the SIM is under way and [`Data::close_gate`] hasn't run since the
    /// setup began. Takes only the platform's lock (the radio's comes
    /// first when both are held).
    fn gate_still_open(&self) -> bool {
        // First: a check that finds another SIM closes the gate before it
        // ends.
        !self.sim_unchecked.load(Ordering::SeqCst)
            && self.epoch_now.load(Ordering::SeqCst) == self.gate_epoch
            && lock(&self.platform).prop(GATE_PROP).as_deref() == Some("1")
    }

    /// Starts one family's call on a new WDS client.
    fn start_leg(&self, family: u8) -> Result<Leg<T>, i32> {
        let fail = |what: &str, e: qmi::Error| {
            warn!("data mux {} IPv{family}: {what}: {e}", self.mux);
            cause::ERROR_UNSPECIFIED
        };
        let mut w = lock(&self.platform)
            .wds()
            .map_err(|e| fail("WDS client", e))?;
        w.bind_mux_data_port(
            self.config.ep,
            self.mux,
            wds::client_type::TETHERED,
            TIMEOUT,
        )
        .map_err(|e| fail("WDS Bind Mux Data Port", e))?;
        if let Err(e) = w.set_ip_family(family, TIMEOUT) {
            // Older firmware may refuse it for IPv4, the default.
            warn!("data mux {} IPv{family}: WDS Set IP Family: {e}", self.mux);
        }
        let req = StartNetwork {
            apn: &self.profile.apn,
            auth: self.plan.auth,
            username: self.profile.user.expose(),
            password: self.profile.password.expose(),
            ip_family: Some(family),
        };
        // Mobile data may have been switched off during the steps before
        // (DPM, WDA, the other family, the requests above): a connection
        // that comes up now costs money.
        if !self.gate_still_open() {
            info!(
                "data mux {} IPv{family}: mobile data closed; not starting the network",
                self.mux
            );
            return Err(cause::DATA_SETTINGS_DISABLED);
        }
        let handle = match w.start_network(&req, START_TIMEOUT) {
            Ok(StartResult::Connected { handle }) => handle,
            Ok(StartResult::Failed { error, end }) => {
                let c = data::fail_cause(&end);
                info!(
                    "data mux {} IPv{family}: Start Network refused: QMI error {error}, {end:?} -> cause {c:#x}",
                    self.mux
                );
                return Err(c);
            }
            Err(e) => return Err(fail("WDS Start Network", e)),
        };
        let settings = match w.current_settings(TIMEOUT) {
            Ok(s) => s,
            Err(e) => {
                let _ = w.stop_network(handle, TIMEOUT);
                return Err(fail("WDS Get Current Settings", e));
            }
        };
        info!(
            "data mux {} IPv{family}: connected, MTU {:?}",
            self.mux, settings.mtu
        );
        debug!("data mux {} IPv{family}: {settings:?}", self.mux);
        Ok(Leg {
            family,
            wds: w,
            handle,
            settings,
        })
    }
}

/// The radio's data state.
pub struct Data<T: Transport> {
    pub platform: Option<Platform<T>>,
    pub calls: Vec<Call<T>>,
    /// Mux ids of setups in flight and of calls being torn down, as
    /// [`MuxGuard`]s hold them.
    pub reserved: Reserved,
    /// DPM Open Port done since the modem's services appeared.
    pub port_open: bool,
    /// WDA Set Data Format done since the modem's services appeared.
    pub format_set: bool,
    /// Counts modem restarts, so a setup that spans one is dropped.
    pub generation: u64,
    /// `setDataProfile` and `setInitialAttachApn`, kept for later use
    /// (nothing is written to the modem's profiles).
    pub profiles: Vec<DataProfile>,
    pub attach_apn: Option<DataProfile>,
    pub allowed: bool,
    /// The reason of the last refusal, logged once until it changes.
    pub gate_logged: Option<Closed>,
    /// `setUserDataEnabled`; `None` until Android calls it.
    pub user_enabled: Option<bool>,
    /// See [`Choice`].
    choice: Choice,
    /// [`SIM_PROP`] as set by this process, which counts even if the
    /// property couldn't be written.
    pub sim: Option<String>,
    /// Clearing [`APPROVE_PROP`] failed: whatever it holds may be an old
    /// approval, so no approval counts until a clear works.
    pub approval_stuck: bool,
    /// Counts [`Data::close_gate`], so a setup that spans one is dropped.
    pub gate_epoch: Arc<AtomicU64>,
    /// The card reported something, or a setup began, and its ICCID isn't
    /// read yet (`RilState::iccid_pending`): it may be another SIM.
    pub sim_unchecked: Arc<AtomicBool>,
    /// When to look at the gate next; `None`: at once.
    pub gate_next: Option<Instant>,
    /// Calls taken out of `calls` whose teardown has yet to run, without
    /// the radio's lock.
    pub ending: Vec<Teardown<T>>,
}

impl<T: Transport> Default for Data<T> {
    fn default() -> Self {
        Data {
            platform: None,
            calls: Vec::new(),
            reserved: Reserved::default(),
            port_open: false,
            format_set: false,
            generation: 0,
            profiles: Vec::new(),
            attach_apn: None,
            allowed: true,
            gate_logged: None,
            user_enabled: None,
            choice: Choice::default(),
            sim: None,
            approval_stuck: false,
            gate_epoch: Arc::new(AtomicU64::new(0)),
            sim_unchecked: Arc::default(),
            gate_next: None,
            ending: Vec::new(),
        }
    }
}

impl<T: Transport> Data<T> {
    /// The lowest mux id neither in use nor reserved.
    pub fn free_mux(&self) -> Option<u8> {
        let reserved = self.reserved.lock().unwrap_or_else(|e| e.into_inner());
        (1..=MAX_CALLS).find(|m| !reserved.contains(m) && !self.calls.iter().any(|c| c.mux == *m))
    }

    /// [`Data::close_gate`]'s count.
    pub fn epoch(&self) -> u64 {
        self.gate_epoch.load(Ordering::SeqCst)
    }

    /// Ends `call` by a [`Teardown`] that keeps its mux id reserved.
    pub fn teardown(&self, platform: Platform<T>, call: Call<T>, stop: bool) -> Teardown<T> {
        Teardown::new(platform, call, stop, &self.reserved)
    }

    pub fn config(&self) -> Option<DataConfig> {
        self.platform.as_ref().map(|p| DataConfig::read(&**lock(p)))
    }

    /// Whether calls are allowed now, with the SIM `sim` ([`sim_id`]) in.
    pub fn gate(&self, sim: Option<&str>) -> Result<(), Closed> {
        let prop = |name| self.platform.as_ref().and_then(|p| lock(p).prop(name));
        if prop(GATE_PROP).as_deref() != Some("1") {
            return Err(Closed::Property);
        }
        match self.user_enabled {
            None => return Err(Closed::NotTold),
            Some(false) => return Err(Closed::SwitchOff),
            Some(true) => {}
        }
        let sim = sim.ok_or(Closed::NoSim)?;
        match self.sim.clone().or_else(|| prop(SIM_PROP)) {
            Some(s) if s == sim => Ok(()),
            _ => Err(Closed::OtherSim),
        }
    }

    /// Android reported the switch with `sim` in (`None`: no SIM, or not
    /// known which). Allows data for it if that was someone's choice.
    pub fn switch_report(&mut self, on: bool, sim: Option<String>) {
        let provisioned = self
            .platform
            .as_ref()
            .and_then(|p| lock(p).prop(PROVISIONED_PROP));
        if provisioned.as_deref() != Some("1") {
            if on {
                info!("switch reported before setup is finished: not taken as a choice");
            }
            self.forget_choice();
            return;
        }
        let Some(sim) = sim else {
            self.forget_choice();
            return;
        };
        if self.choice.report(on) {
            info!("mobile data switched on for this SIM");
            self.allow_sim(sim);
        }
    }

    /// Takes a person's approval ([`APPROVE_PROP`]) for the SIM `sim` that
    /// is in, if there is one that counts: setup is finished, the value is
    /// this SIM's [`sim_id`], and Android's switch is on (the switch stays
    /// the master: approving never turns anything on). Allows the SIM,
    /// and uses the approval up.
    pub fn try_approval(&mut self, sim: Option<&str>) {
        let Some(p) = self.platform.clone() else {
            return;
        };
        if self.approval_stuck && !self.clear_approval() {
            return;
        }
        let (approved, finished) = {
            let l = lock(&p);
            (l.prop(APPROVE_PROP), l.prop(PROVISIONED_PROP))
        };
        let Some(approved) = approved.filter(|a| !a.is_empty()) else {
            return;
        };
        if finished.as_deref() != Some("1") {
            // Written before setup was finished: void, not kept for later.
            self.clear_approval();
            return;
        }
        if self.user_enabled != Some(true) {
            return;
        }
        // A value for another SIM is left alone: it may be for the one
        // that is about to be read. It is cleared when the SIM changes.
        if sim != Some(approved.as_str()) {
            return;
        }
        if self.sim.as_deref() == sim {
            // Allowed already.
            self.clear_approval();
            return;
        }
        // Used up before it counts: if it can't be cleared it could
        // survive a SIM swap, so then it doesn't count at all.
        if !self.clear_approval() {
            return;
        }
        info!("mobile data approved for this SIM");
        self.allow_sim(approved);
    }

    /// Empties [`APPROVE_PROP`]; `false` if that failed, which blocks all
    /// approvals until a clear works.
    fn clear_approval(&mut self) -> bool {
        let ok = match &self.platform {
            Some(p) => lock(p).set_prop(APPROVE_PROP, ""),
            None => true,
        };
        if !ok && !self.approval_stuck {
            warn!("can't clear {APPROVE_PROP}: approvals are refused until it can be");
        }
        self.approval_stuck = !ok;
        ok
    }

    /// Android reported the switch: an approval only counts if it was
    /// written while the switch was on, so one found when the switch is off
    /// or turns on is an old write and is voided. (The writer turns the
    /// switch on first, then writes.)
    pub fn switch_seen(&mut self, on: bool, was: Option<bool>) {
        if !on || was != Some(true) {
            self.clear_approval();
        }
    }

    /// Publishes (or withdraws) [`NEEDED_PROP`].
    pub fn set_needed(&mut self, sim: Option<&str>) {
        if let Some(p) = &self.platform {
            lock(p).set_prop(NEEDED_PROP, sim.unwrap_or(""));
        }
    }

    /// The SIM changed or went: an approval was for the old one.
    pub fn sim_changed(&mut self) {
        self.set_needed(None);
        self.clear_approval();
    }

    /// Android may report the switch by itself now: the SIM changed or is
    /// being loaded, or Android's phone process or the modem restarted.
    pub fn forget_choice(&mut self) {
        self.choice = Choice::Nothing;
    }

    /// Remembers that the switch was turned on for the SIM `sim`.
    fn allow_sim(&mut self, sim: String) {
        if let Some(p) = &self.platform {
            if !lock(p).set_prop(SIM_PROP, &sim) {
                warn!(
                    "can't set {SIM_PROP}: mobile data stops at a reboot until switched on again"
                );
            }
        }
        self.sim = Some(sim);
        self.set_needed(None);
    }

    /// The gate closed, or may have: setups under way are dropped, and the
    /// gate is looked at again at `next` (`None`: at once).
    pub fn close_gate(&mut self, next: Option<Instant>) {
        self.gate_epoch.fetch_add(1, Ordering::SeqCst);
        self.gate_next = next;
        self.gate_logged = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_and_names() {
        assert_eq!(
            parse_endpoint("4, 1"),
            Some(Endpoint {
                ep_type: 4,
                iface: 1
            })
        );
        assert_eq!(parse_endpoint("4"), None);
        assert_eq!(parse_endpoint("x,1"), None);
        assert_eq!(ifname(1), "rmnet_data0");
        assert_eq!(ifname(8), "rmnet_data7");
    }
}
