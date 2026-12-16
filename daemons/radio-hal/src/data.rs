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
//! **Safety gate**: [`GATE_PROP`] must be `1` for `setupDataCall` to do
//! anything; otherwise it fails with `REQUEST_NOT_SUPPORTED` before any
//! QMI or netlink request. Default off. Mobile data is only allowed
//! on the test phone with a data SIM in (doha_android#229): set the
//! property by hand for such a test and clear it after.
//! The property isn't persistent, so a reboot closes the gate. A SIM that
//! is removed or inserted (a modem restart counts) closes it too, whatever
//! the property says, until the property has been seen off and is set
//! again; so does a start of this service with the property already set.
//! Calls that are up when the gate closes are ended ([`GATE_POLL`]).
//!
//! Privacy: APN user names and passwords are never logged (ril-core keeps
//! them [`qmi::Sensitive`]); IP addresses go to the debug log only.

use crate::rmnet::{LinkSpec, Links};
use qmi::wds::{self, CurrentSettings, Endpoint, StartNetwork, StartResult};
use qmi::{dpm, wda, Transport};
use ril_core::data::{self, cause, CallPlan, DataCallResult, DataProfile};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// `1` lets `setupDataCall` start calls; anything else (the default,
/// unset) refuses them.
/// Deliberately not a `persist.` property: permission for one SIM must not
/// outlive the boot (the former `persist.vendor.radio.open.data` is not
/// read).
pub const GATE_PROP: &str = "vendor.radio.open.data";
/// How often the gate is looked at while a call is up, or while the
/// property has yet to be seen off after a SIM change.
pub const GATE_POLL: Duration = Duration::from_secs(2);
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
    fn wds(&mut self) -> Result<wds::Wds<T>, qmi::Error>;
    fn wda(&mut self) -> Result<wda::Wda<T>, qmi::Error>;
    fn dpm(&mut self) -> Result<dpm::Dpm<T>, qmi::Error>;
    fn links(&mut self) -> &mut dyn Links;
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

/// Ends a call outside the radio's lock: Stop Network on each leg (unless
/// the network already ended it), close the clients, delete the link.
pub struct Teardown<T: Transport> {
    pub platform: Platform<T>,
    pub call: Call<T>,
    pub stop: bool,
}

impl<T: Transport> Teardown<T> {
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
            legs: Err(cause::ERROR_UNSPECIFIED),
        };
        if self.need_port {
            // Without it the modem refuses the data format (QMI error 70).
            let d = lock(&self.platform).dpm();
            let r = d.and_then(|mut d| d.open_port(&self.config.hardware_port(), TIMEOUT));
            match r {
                Ok(()) => {
                    info!("DPM port open");
                    out.port_done = true;
                }
                // The port may be open from before a restart of this
                // service: the data format below tells.
                Err(e @ qmi::Error::Qmi(_)) => warn!("DPM Open Port: {e}; going on"),
                Err(e) => {
                    warn!("DPM Open Port: {e}");
                    return out;
                }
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
        let modem_mtu = |l: &Leg<T>| l.settings.mtu.filter(|&m| m > 0);
        let spec = LinkSpec {
            name: name.clone(),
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
        info!("{name}: {} address(es), MTU {mtu}", spec.addresses.len());
        out.legs = Ok((legs, mtu));
        out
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
    /// Mux ids of setups in flight.
    pub reserved: Vec<u8>,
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
    /// The gate's refusal was logged (once until data is allowed again).
    pub gate_logged: bool,
    /// Closed whatever the property says, until it is seen off.
    pub gate_latched: bool,
    /// Counts [`Data::close_gate`], so a setup that spans one is dropped.
    pub gate_epoch: u64,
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
            reserved: Vec::new(),
            port_open: false,
            format_set: false,
            generation: 0,
            profiles: Vec::new(),
            attach_apn: None,
            allowed: true,
            gate_logged: false,
            gate_latched: false,
            gate_epoch: 0,
            gate_next: None,
            ending: Vec::new(),
        }
    }
}

impl<T: Transport> Data<T> {
    /// The lowest mux id neither in use nor reserved.
    pub fn free_mux(&self) -> Option<u8> {
        (1..=MAX_CALLS)
            .find(|m| !self.reserved.contains(m) && !self.calls.iter().any(|c| c.mux == *m))
    }

    pub fn config(&self) -> Option<DataConfig> {
        self.platform.as_ref().map(|p| DataConfig::read(&**lock(p)))
    }

    /// Whether calls are allowed now: [`GATE_PROP`] is `1`, and was set
    /// since the gate was last closed. Seeing it off ends the latch.
    pub fn gate_open(&mut self) -> bool {
        let set = self.gate_set();
        if !set {
            self.gate_latched = false;
        }
        set && !self.gate_latched
    }

    /// Closes the gate until the property is set anew: a value set before
    /// was meant for the SIM that was in then.
    pub fn close_gate(&mut self) {
        self.gate_latched = self.gate_set();
        self.gate_epoch += 1;
        self.gate_next = None;
        self.gate_logged = false;
    }

    /// Whether [`GATE_PROP`] is `1`.
    fn gate_set(&self) -> bool {
        self.platform
            .as_ref()
            .is_some_and(|p| lock(p).prop(GATE_PROP).as_deref() == Some("1"))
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
