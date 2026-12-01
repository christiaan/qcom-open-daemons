// SPDX-License-Identifier: Apache-2.0

//! The start-up sequence and the indication loop.
//!
//! Start-up follows the layer-2 doc's "Start-up order" and sections A-E:
//!
//! 1. endpoint pair from the kernel (4.14: `GET_EP_PAIR`)
//! 2. DPM: message 0x0022, then Open Port (config switch; open question 3)
//! 3. modem netdev ready and up (backend), start-up writes from the config
//! 4. `RTM_NEWLINK` create for every link, forward then reverse; `EEXIST`
//!    is fine (leftovers from an earlier instance)
//! 5. WDA Set Data Format, then Get Data Format
//! 6. egress data format (4.14), `IFLA_RMNET_FLAGS` on every link, UL
//!    aggregation on the first forward link (4.14)
//! 7. per link: mux channel (4.14, forward links), per-link writes, the
//!    start-up event, and for forward links one WDS client per IP family
//!    bound to the link's mux ID
//!
//! Deliberately left out of this milestone (TODOs, each tied to the doc):
//! - QOS clients per link (doc E rows 6-9; QOS 0x002A/0x002F are unnamed,
//!   open question 4) and QoS flows.
//! - Reverse-link (iWLAN) clients: WDS with Bind Mux TLV 0x12, WDS 0x008D,
//!   DFS 0x0021/0x0003 (doc E; open question 4).
//! - The global DSD/DFS/DMS messages (doc F) and modem-proxy port
//!   reservation (doc G, DFS 0x0032/0x0033).
//! - iptables/tc (doc H; first-boot rules are open question 6).
//! - Call-time behaviour beyond link up/down (doc I; open question 2) and
//!   netd HAL registration (doc J).
//! - `NETLINK_ROUTE` link/address and `NETLINK_XFRM` watching (doc
//!   start-up step 4; use not observed).
//! - Modem restart (SSR, open question 8): when a QMI service goes away the
//!   daemon exits and init restarts it; a new instance copes with existing
//!   links.

use crate::backend::{dpm_endpoints, BackendKind, KernelBackend};
use crate::config::{Config, Write};
use crate::events::EventSink;
use crate::qmimsg::{self, msg, service, ConnStatus, DataFormat, Endpoint, HwDataPort};
use crate::rtnl::{Created, LinkOps, UlAggParams};
use qmi::{Client, Message, Transport};
use std::io;
use std::time::Duration;

/// Opens a QMI client for a service, waiting for it to appear.
pub trait QmiConnector {
    type T: Transport;
    fn connect(&mut self, service: u32) -> Result<Client<Self::T>, qmi::Error>;
}

/// Writes to sysfs/procfs, as a trait so tests can record them.
pub trait Sysfs {
    fn write(&mut self, path: &str, value: &str) -> io::Result<()>;
}

/// Plain file writes.
pub struct RealSysfs;

impl Sysfs for RealSysfs {
    fn write(&mut self, path: &str, value: &str) -> io::Result<()> {
        std::fs::write(path, value)
    }
}

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn err(ctx: impl std::fmt::Display, e: impl std::fmt::Display) -> Error {
    Error(format!("{ctx}: {e}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub name: String,
    pub mux_id: u8,
    pub reverse: bool,
    /// Created or found existing.
    pub present: bool,
    /// We set it up for a connected call.
    pub up: bool,
}

/// A WDS client bound to one link's mux ID and one IP family.
pub struct WdsBinding<T: Transport> {
    pub link: usize,
    pub family: u8,
    pub client: Client<T>,
    pub status: ConnStatus,
}

pub struct Daemon<C: QmiConnector> {
    cfg: Config,
    qmi: C,
    backend: Box<dyn KernelBackend>,
    rtnl: Box<dyn LinkOps>,
    events: Box<dyn EventSink>,
    sysfs: Box<dyn Sysfs>,
    pub links: Vec<Link>,
    pub wds: Vec<WdsBinding<C::T>>,
    /// Kept open so a modem restart is noticed (and in case closing them
    /// undoes their settings; not known).
    pub dpm: Option<Client<C::T>>,
    pub wda: Option<Client<C::T>>,
    parent: u32,
}

fn expand(w: &Write, ifname: &str) -> String {
    w.path.replace("{ifname}", ifname)
}

impl<C: QmiConnector> Daemon<C> {
    pub fn new(
        cfg: Config,
        qmi: C,
        backend: Box<dyn KernelBackend>,
        rtnl: Box<dyn LinkOps>,
        events: Box<dyn EventSink>,
        sysfs: Box<dyn Sysfs>,
    ) -> Self {
        let mut links = Vec::new();
        for i in 0..cfg.fwd_links {
            links.push(Link {
                name: format!("{}{i}", cfg.fwd_prefix),
                mux_id: i + 1,
                reverse: false,
                present: false,
                up: false,
            });
        }
        for i in 0..cfg.rev_links {
            links.push(Link {
                name: format!("{}{i}", cfg.rev_prefix),
                mux_id: cfg.fwd_links + i + 1,
                reverse: true,
                present: false,
                up: false,
            });
        }
        Daemon {
            cfg,
            qmi,
            backend,
            rtnl,
            events,
            sysfs,
            links,
            wds: Vec::new(),
            dpm: None,
            wda: None,
            parent: 0,
        }
    }

    fn ep(&self) -> Endpoint {
        Endpoint {
            ep_type: self.cfg.ep_type,
            iface: self.cfg.ep_iface,
        }
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.cfg.request_timeout_s.max(1))
    }

    /// One request; a failure result in the response is an error too.
    fn request(
        client: &mut Client<C::T>,
        svc: u32,
        id: u16,
        payload: &[u8],
        t: Duration,
    ) -> Result<Message, Error> {
        let what = || format!("{} {id:#06x}", service::name(svc));
        let m = client.request(id, payload, t).map_err(|e| err(what(), e))?;
        m.check_result().map_err(|e| err(what(), e))?;
        Ok(m)
    }

    fn connect(&mut self, svc: u32) -> Result<Client<C::T>, Error> {
        self.qmi
            .connect(svc)
            .map_err(|e| err(format!("waiting for QMI {}", service::name(svc)), e))
    }

    fn write_all(&mut self, writes: &[Write], ifname: &str) {
        for w in writes {
            let path = expand(w, ifname);
            if let Err(e) = self.sysfs.write(&path, &w.value) {
                warn!("write {path} = {}: {e}", w.value);
            }
        }
    }

    /// Runs the start-up sequence. Returns an error only for what leaves
    /// the daemon useless (a QMI service never appears, the modem netdev
    /// can't be brought up); other failures are logged and skipped, since
    /// on a restart some steps are expected to find their work done.
    pub fn startup(&mut self) -> Result<(), Error> {
        let t = self.timeout();
        let ep = self.ep();

        // 1-2. DPM Open Port.
        if self.cfg.dpm_enabled {
            let kernel = match self.backend.ep_pair() {
                Ok(p) => p,
                Err(e) => {
                    warn!("{e}");
                    None
                }
            };
            let (rx_ep, tx_ep) = dpm_endpoints(&self.cfg, kernel);
            let mut dpm = self.connect(service::DPM)?;
            if self.cfg.dpm_query {
                match Self::request(&mut dpm, service::DPM, msg::DPM_QUERY_0022, &[], t) {
                    Ok(m) => info!("DPM 0x0022: {}", crate::cmdsock::hex(m.payload(), 32)),
                    Err(e) => warn!("{e}"),
                }
            }
            let port = HwDataPort { ep, rx_ep, tx_ep };
            match Self::request(
                &mut dpm,
                service::DPM,
                msg::DPM_OPEN_PORT,
                &qmimsg::dpm_open_port(port),
                t,
            ) {
                Ok(_) => info!("DPM Open Port: RX endpoint {rx_ep}, TX endpoint {tx_ep}"),
                Err(e) => warn!("{e}"),
            }
            self.dpm = Some(dpm);
        }

        // 3. Modem netdev.
        let phys = self.cfg.phys_dev.clone();
        self.backend
            .open_modem_netdev()
            .map_err(|e| err(format!("bringing up {phys}"), e))?;
        let writes = self.cfg.writes.clone();
        self.write_all(&writes, &phys);

        // 4. Links.
        self.parent = self
            .rtnl
            .ifindex(&phys)
            .map_err(|e| err(format!("ifindex of {phys}"), e))?;
        for i in 0..self.links.len() {
            let (name, mux) = (self.links[i].name.clone(), self.links[i].mux_id);
            match self
                .rtnl
                .create(&name, self.parent, mux, self.cfg.num_tx_queues)
            {
                Ok(c) => {
                    if c == Created::Existed {
                        info!("{name} exists already");
                    }
                    self.links[i].present = true;
                }
                Err(e) => warn!("creating {name} (mux {mux}): {e}"),
            }
        }

        // 5. WDA data format.
        let mut agreed = None;
        if self.cfg.wda_enabled {
            let mut wda = self.connect(service::WDA)?;
            let f = DataFormat {
                link_layer: self.cfg.link_layer,
                ul_agg_protocol: self.cfg.ul_agg_protocol,
                dl_agg_protocol: self.cfg.dl_agg_protocol,
                dl_max_datagrams: self.cfg.dl_max_datagrams,
                dl_max_size: self.cfg.dl_max_size,
                ep,
                extra_tlvs: self.cfg.wda_extra_tlvs,
                ul_max_datagrams: self.cfg.ul_max_datagrams,
                ul_max_size: self.cfg.ul_max_size,
            };
            let set = qmimsg::wda_set_data_format(&f);
            match Self::request(&mut wda, service::WDA, msg::WDA_SET_DATA_FORMAT, &set, t) {
                Ok(m) => {
                    let r = qmimsg::DataFormatResp::parse(&m);
                    info!("WDA Set Data Format: {r:?}");
                    agreed = r.ok();
                }
                Err(e) => warn!("{e}"),
            }
            // TODO(doc C): WDA Set Capability (0x0030) is left out; the modem
            // answered it with InvalidQmiCommand and netmgrd carried on.
            let get = qmimsg::wda_get_data_format(ep);
            match Self::request(&mut wda, service::WDA, msg::WDA_GET_DATA_FORMAT, &get, t) {
                Ok(m) => match qmimsg::DataFormatResp::parse(&m) {
                    Ok(r) => {
                        info!("WDA Get Data Format: {r:?}");
                        agreed = Some(r);
                    }
                    Err(e) => warn!("WDA Get Data Format response: {e}"),
                },
                Err(e) => warn!("{e}"),
            }
            self.wda = Some(wda);
        }

        // 6. Egress format, rmnet flags, UL aggregation.
        if let Err(e) = self.backend.set_egress_format() {
            warn!("{e}");
        }
        let f = self.cfg.rmnet_flags;
        for l in self.links.iter().filter(|l| l.present) {
            if let Err(e) = self.rtnl.set_flags(&l.name, self.parent, l.mux_id, f, f) {
                warn!("rmnet flags on {}: {e}", l.name);
            }
        }
        self.ul_aggregation(agreed.as_ref());

        // 7. Per link.
        let mut first_wds = true;
        for i in 0..self.links.len() {
            let l = self.links[i].clone();
            if !l.present {
                continue;
            }
            if !l.reverse {
                if let Err(e) = self.backend.add_mux_channel(l.mux_id, &l.name) {
                    warn!("{e}");
                }
            }
            let writes = if l.reverse {
                self.cfg.rev_link_writes.clone()
            } else {
                self.cfg.link_writes.clone()
            };
            self.write_all(&writes, &l.name);
            if let Some(ev) = self.cfg.startup_link_event {
                if let Err(e) = self.events.send(ev) {
                    warn!("netmgr event {ev} for {}: {e}", l.name);
                }
            }
            if l.reverse {
                // TODO(doc E, reverse link; open question 4): iWLAN clients.
                continue;
            }
            for fam in self.cfg.ip_families.clone() {
                match self.bind_wds(i, fam, first_wds) {
                    Ok(b) => self.wds.push(b),
                    Err(e) => warn!("{} IPv{fam}: {e}", l.name),
                }
                first_wds = false;
            }
            // TODO(doc E rows 6-9): QOS client per family.
        }
        info!(
            "start-up done: {} of {} links present, {} WDS clients",
            self.links.iter().filter(|l| l.present).count(),
            self.links.len(),
            self.wds.len()
        );
        Ok(())
    }

    /// Doc D.3. The modem answered UL max datagrams 1 (no uplink
    /// aggregation) and netmgrd set count 0 and size 0; with more than one
    /// datagram we pass the modem's limits on *(inferred)*.
    fn ul_aggregation(&mut self, agreed: Option<&qmimsg::DataFormatResp>) {
        let Some(r) = agreed else { return };
        let Some(link) = self.links.iter().find(|l| !l.reverse && l.present).cloned() else {
            return;
        };
        let count = r.ul_max_datagrams.unwrap_or(0);
        let (size, count) = if count <= 1 {
            (0, 0)
        } else {
            (
                r.ul_max_size.unwrap_or(0).min(u16::MAX.into()) as u16,
                count.min(u8::MAX.into()) as u8,
            )
        };
        match self.backend.kind() {
            BackendKind::Downstream => {
                let p = UlAggParams {
                    agg_size: size,
                    agg_count: count,
                    agg_features: 0,
                    agg_time_ns: self.cfg.ul_agg_time_ns,
                };
                if let Err(e) = self
                    .rtnl
                    .set_ul_agg(&link.name, self.parent, link.mux_id, p)
                {
                    warn!("UL aggregation on {}: {e}", link.name);
                }
            }
            BackendKind::Mainline => {
                if count > 0 {
                    // TODO(doc D, mainline): ethtool coalesce
                    // tx-aggr-max-bytes/frames/time-usecs on the rmnet device.
                    warn!("UL aggregation ({count} x {size} bytes) not set: ethtool coalesce not implemented");
                }
            }
        }
    }

    /// Doc E, forward link rows 1-5.
    fn bind_wds(
        &mut self,
        link: usize,
        family: u8,
        first: bool,
    ) -> Result<WdsBinding<C::T>, Error> {
        let t = self.timeout();
        let ep = self.ep();
        let mux = self.links[link].mux_id;
        let mut c = self.connect(service::WDS)?;
        let w = service::WDS;
        Self::request(
            &mut c,
            w,
            msg::WDS_BIND_MUX_DATA_PORT,
            &qmimsg::wds_bind_mux_data_port(ep, mux),
            t,
        )?;
        Self::request(
            &mut c,
            w,
            msg::WDS_SET_IP_FAMILY,
            &qmimsg::wds_set_ip_family(family),
            t,
        )?;
        let reg = qmimsg::wds_indication_register(first && self.cfg.wds_ind_tlv_1f);
        Self::request(&mut c, w, msg::WDS_INDICATION_REGISTER, &reg, t)?;
        Self::request(
            &mut c,
            w,
            msg::WDS_BIND_SUBSCRIPTION,
            &qmimsg::wds_bind_subscription(0xff),
            t,
        )?;
        Self::request(
            &mut c,
            w,
            msg::WDS_SET_EVENT_REPORT,
            &qmimsg::wds_set_event_report(),
            t,
        )?;
        Ok(WdsBinding {
            link,
            family,
            client: c,
            status: ConnStatus::Unknown,
        })
    }

    /// Reads what has arrived on WDS client `i` without blocking and
    /// handles its indications.
    pub fn pump(&mut self, i: usize) -> Result<(), Error> {
        let name = self.links[self.wds[i].link].name.clone();
        let fam = self.wds[i].family;
        let msgs = drain(&mut self.wds[i].client)
            .map_err(|e| err(format!("WDS client {name} IPv{fam}"), e))?;
        for m in msgs {
            self.on_indication(i, &m);
        }
        Ok(())
    }

    /// Doc E/I: Packet Service Status per mux ID. A link is connected
    /// while any of its families is.
    pub fn on_indication(&mut self, i: usize, m: &Message) {
        let link = self.wds[i].link;
        let name = self.links[link].name.clone();
        let fam = self.wds[i].family;
        match m.msg_id() {
            msg::WDS_PACKET_SERVICE_STATUS => {
                let s = match qmimsg::PacketServiceStatus::parse(m) {
                    Ok(s) => s,
                    Err(e) => {
                        warn!("{name} IPv{fam}: bad Packet Service Status: {e}");
                        return;
                    }
                };
                info!("{name} IPv{fam}: {s:?}");
                self.wds[i].status = s.status;
                let connected = self
                    .wds
                    .iter()
                    .any(|b| b.link == link && b.status == ConnStatus::Connected);
                // TODO(open question 2): the blob's call-time sequence
                // (Get Current Settings? sysctls, tc, INetd, client events)
                // isn't known; only the link state follows the call.
                if self.cfg.link_updown_on_call && connected != self.links[link].up {
                    match self.backend.set_link_up(&name, connected) {
                        Ok(()) => self.links[link].up = connected,
                        Err(e) => warn!("{name} {}: {e}", if connected { "up" } else { "down" }),
                    }
                }
            }
            msg::WDS_EXTENDED_IP_CONFIG => {
                // TODO(open question 2): whether netmgrd reacts (e.g. Get
                // Current Settings) isn't known.
                info!(
                    "{name} IPv{fam}: Extended IP Config {:?}",
                    m.get::<u32>(0x10)
                );
            }
            id => info!("{name} IPv{fam}: indication {id:#06x}"),
        }
    }

    /// Checks the global clients for a modem restart without blocking.
    pub fn pump_global(&mut self) -> Result<(), Error> {
        for (c, n) in [(&mut self.dpm, "DPM"), (&mut self.wda, "WDA")] {
            if let Some(c) = c {
                for m in drain(c).map_err(|e| err(n, e))? {
                    info!("{n}: indication {:#06x}", m.msg_id());
                }
            }
        }
        Ok(())
    }
}

/// Handles every datagram already waiting on `c` and returns the queued
/// indications.
fn drain<T: Transport>(c: &mut Client<T>) -> Result<Vec<Message>, qmi::Error> {
    while c.process(Some(Duration::ZERO))? {}
    let mut out = Vec::new();
    // The queue is read before the (zero) timeout is checked.
    while let Some(m) = c.next_indication(Some(Duration::ZERO))? {
        out.push(m);
    }
    Ok(out)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl<C: QmiConnector> Daemon<C>
where
    C::T: std::os::fd::AsRawFd,
{
    /// Waits for traffic on every QMI client and handles it; returns only
    /// on an error (e.g. a service went away with a modem restart).
    pub fn run(&mut self) -> Result<(), Error> {
        use std::os::fd::AsRawFd;
        loop {
            let mut fds: Vec<libc::pollfd> = self
                .wds
                .iter()
                .map(|b| b.client.transport().as_raw_fd())
                .chain(self.dpm.iter().map(|c| c.transport().as_raw_fd()))
                .chain(self.wda.iter().map(|c| c.transport().as_raw_fd()))
                .map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            if fds.is_empty() {
                // Nothing to watch (all QMI disabled); just stay alive.
                std::thread::park();
                continue;
            }
            // SAFETY: fds is a valid array of pollfd of the given length.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err("poll", e));
            }
            for (i, p) in fds.iter().enumerate() {
                if p.revents == 0 {
                    continue;
                }
                if i < self.wds.len() {
                    self.pump(i)?;
                } else {
                    self.pump_global()?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend;
    use crate::config::BackendChoice;
    use crate::testutil::*;
    use qmi::TlvWriter;

    fn daemon(cfg: Config, log: &Log, links: MockLinks) -> (Daemon<MockQmi>, MockQmi) {
        let qmi = MockQmi::new(log);
        let mut io = MockIoctl::new(log);
        if cfg.backend == BackendChoice::Auto {
            io.ext_errno = Some(libc::EOPNOTSUPP);
        }
        let be = backend::select(&cfg, io).unwrap();
        log.take(); // drop the probe
        let d = Daemon::new(
            cfg,
            qmi.clone(),
            be,
            Box::new(links),
            Box::new(MockEvents(log.clone())),
            Box::new(MockSysfs(log.clone())),
        );
        (d, qmi)
    }

    fn small(backend: BackendChoice) -> Config {
        Config {
            backend,
            fwd_links: 2,
            rev_links: 1,
            ..Config::default()
        }
    }

    /// The observed WDA response (doc C).
    fn wda_resp() -> Vec<u8> {
        let mut w = TlvWriter::new();
        w.put(0x11, &2u32)
            .put(0x12, &8u32)
            .put(0x13, &8u32)
            .put(0x15, &10u32)
            .put(0x16, &63u32)
            .put(0x17, &1u32)
            .put(0x18, &31744u32)
            .put(0x1b, &1u8);
        w.finish().unwrap()
    }

    const WDA_SET: &str = "qmi WDA 0x0020 11 04 00 02 00 00 00 12 04 00 08 00 00 00 13 04 00 08 00 00 00 15 04 00 0a 00 00 00 16 04 00 00 20 00 00 17 08 00 04 00 00 00 01 00 00 00 19 04 00 00 00 00 00 1a 01 00 01 1b 04 00 00 00 00 00 1c 04 00 00 00 00 00";

    fn wds_bind(mux: u8, fam: u8, tlv_1f: bool) -> Vec<String> {
        vec![
            "connect WDS".into(),
            format!("qmi WDS 0x00a2 10 08 00 04 00 00 00 01 00 00 00 11 01 00 {mux:02x}"),
            format!("qmi WDS 0x004d 01 01 00 {fam:02x}"),
            if tlv_1f {
                "qmi WDS 0x0003 12 01 00 01 1f 01 00 01".into()
            } else {
                "qmi WDS 0x0003 12 01 00 01".into()
            },
            "qmi WDS 0x00af 01 04 00 ff 00 00 00".into(),
            "qmi WDS 0x0001 1e 01 00 01".into(),
        ]
    }

    #[test]
    fn downstream_startup_sequence() {
        let log = Log::default();
        let (mut d, qmi) = daemon(small(BackendChoice::Downstream), &log, MockLinks::new(&log));
        qmi.answer(
            service::WDA,
            msg::WDA_GET_DATA_FORMAT,
            Answer::Ok(wda_resp()),
        );
        d.startup().unwrap();
        let mut want: Vec<String> = [
            "ioctl rmnet_ipa0 GET_EP_PAIR",
            "connect DPM",
            "qmi DPM 0x0022 ",
            "qmi DPM 0x0020 11 11 00 01 04 00 00 00 01 00 00 00 01 00 00 00 09 00 00 00",
            "ioctl rmnet_ipa0 GET_EPID",
            "ioctl rmnet_ipa0 0x89f2",
            "ioctl rmnet_ipa0 SET_MRU 8192",
            "ioctl rmnet_ipa0 0x89f8",
            "up rmnet_ipa0",
            "ifindex rmnet_ipa0",
            "create rmnet_data0 mux 1 parent 7 txq 31",
            "create rmnet_data1 mux 2 parent 7 txq 31",
            "create r_rmnet_data0 mux 3 parent 7 txq 31",
            "connect WDA",
            WDA_SET,
            "qmi WDA 0x0021 10 08 00 04 00 00 00 01 00 00 00",
            "ioctl rmnet_ipa0 GET_SUPPORTED_FEATURES",
            "ioctl rmnet_ipa0 SET_EGRESS_DATA_FORMAT 26",
            "flags rmnet_data0 mux 1 0xd/0xd",
            "flags rmnet_data1 mux 2 0xd/0xd",
            "flags r_rmnet_data0 mux 3 0xd/0xd",
            // Modem said UL max datagrams 1: aggregation off.
            "ul_agg rmnet_data0 mux 1 size 0 count 0 time 3000000",
            "ioctl rmnet_ipa0 GET_SUPPORTED_FEATURES",
            "ioctl rmnet_ipa0 ADD_MUX_CHANNEL 1 rmnet_data0",
            "event 10",
        ]
        .map(String::from)
        .to_vec();
        want.extend(wds_bind(1, 4, true));
        want.extend(wds_bind(1, 6, false));
        want.extend(
            [
                "ioctl rmnet_ipa0 GET_SUPPORTED_FEATURES",
                "ioctl rmnet_ipa0 ADD_MUX_CHANNEL 2 rmnet_data1",
                "event 10",
            ]
            .map(String::from),
        );
        want.extend(wds_bind(2, 4, false));
        want.extend(wds_bind(2, 6, false));
        // Reverse link: no mux channel, no clients, but its event.
        want.push("event 10".into());
        assert_eq!(log.take(), want);
        assert_eq!(d.wds.len(), 4);
        assert!(d.links.iter().all(|l| l.present));
    }

    #[test]
    fn mainline_startup_has_no_private_ioctls() {
        let log = Log::default();
        let (mut d, qmi) = daemon(small(BackendChoice::Auto), &log, MockLinks::new(&log));
        qmi.answer(
            service::WDA,
            msg::WDA_GET_DATA_FORMAT,
            Answer::Ok(wda_resp()),
        );
        d.startup().unwrap();
        let got = log.take();
        assert!(!got.iter().any(|l| l.starts_with("ioctl")), "{got:#?}");
        assert!(!got.iter().any(|l| l.starts_with("ul_agg")));
        // Open Port uses IPA v4.2's endpoints 1 and 9.
        assert!(got.contains(
            &"qmi DPM 0x0020 11 11 00 01 04 00 00 00 01 00 00 00 01 00 00 00 09 00 00 00".into()
        ));
        assert_eq!(got.iter().position(|l| l == "up rmnet_ipa0"), Some(3));
        assert_eq!(got.iter().filter(|l| *l == "event 10").count(), 3);
        assert_eq!(d.wds.len(), 4);
    }

    #[test]
    fn switches_and_writes() {
        let log = Log::default();
        let cfg = Config {
            backend: BackendChoice::Mainline,
            fwd_links: 1,
            rev_links: 1,
            dpm_enabled: false,
            wda_enabled: false,
            ip_families: vec![4],
            startup_link_event: None,
            writes: vec![Write {
                path: "/proc/sys/net/core/netdev_max_backlog".into(),
                value: "10000".into(),
            }],
            link_writes: vec![Write {
                path: "/proc/sys/net/ipv6/conf/{ifname}/accept_ra".into(),
                value: "2".into(),
            }],
            rev_link_writes: vec![Write {
                path: "/proc/sys/net/ipv4/conf/{ifname}/accept_local".into(),
                value: "1".into(),
            }],
            ..Config::default()
        };
        let (mut d, _) = daemon(cfg, &log, MockLinks::new(&log));
        d.startup().unwrap();
        let mut want: Vec<String> = [
            "up rmnet_ipa0",
            "write /proc/sys/net/core/netdev_max_backlog 10000",
            "ifindex rmnet_ipa0",
            "create rmnet_data0 mux 1 parent 7 txq 31",
            "create r_rmnet_data0 mux 2 parent 7 txq 31",
            "flags rmnet_data0 mux 1 0xd/0xd",
            "flags r_rmnet_data0 mux 2 0xd/0xd",
            "write /proc/sys/net/ipv6/conf/rmnet_data0/accept_ra 2",
        ]
        .map(String::from)
        .to_vec();
        want.extend(wds_bind(1, 4, true));
        want.push("write /proc/sys/net/ipv4/conf/r_rmnet_data0/accept_local 1".into());
        assert_eq!(log.take(), want);
    }

    #[test]
    fn restart_tolerates_leftovers_and_failures() {
        let log = Log::default();
        let mut links = MockLinks::new(&log);
        links.existing.insert("rmnet_data0".into());
        links.failing.insert("rmnet_data1".into());
        let (mut d, qmi) = daemon(small(BackendChoice::Mainline), &log, links);
        // DPM Open Port and WDA failing are logged, not fatal.
        qmi.answer(service::DPM, msg::DPM_OPEN_PORT, Answer::Err(0x47));
        qmi.answer(service::WDA, msg::WDA_SET_DATA_FORMAT, Answer::Err(0x47));
        qmi.answer(service::WDA, msg::WDA_GET_DATA_FORMAT, Answer::Err(0x47));
        d.startup().unwrap();
        let got = log.take();
        assert_eq!(
            d.links.iter().map(|l| l.present).collect::<Vec<_>>(),
            [true, false, true]
        );
        // No flags, event or clients for the link that couldn't be made.
        assert!(!got.iter().any(|l| l.starts_with("flags rmnet_data1")));
        assert_eq!(got.iter().filter(|l| *l == "event 10").count(), 2);
        assert_eq!(d.wds.len(), 2);
        assert!(d.wds.iter().all(|b| b.link == 0));
    }

    #[test]
    fn missing_service_is_fatal() {
        let log = Log::default();
        let (mut d, qmi) = daemon(small(BackendChoice::Mainline), &log, MockLinks::new(&log));
        qmi.missing.borrow_mut().insert(service::WDA);
        let e = d.startup().unwrap_err();
        assert!(e.0.contains("WDA"), "{e}");
    }

    fn pss(status: u8) -> Vec<u8> {
        let mut w = TlvWriter::new();
        w.put(0x01, &[status, 0u8]);
        w.finish().unwrap()
    }

    #[test]
    fn call_state_drives_link_up_down() {
        let log = Log::default();
        let (mut d, _) = daemon(small(BackendChoice::Mainline), &log, MockLinks::new(&log));
        d.startup().unwrap();
        log.take();
        // wds[0] = rmnet_data0 IPv4, wds[1] = rmnet_data0 IPv6.
        d.wds[0]
            .client
            .transport()
            .indicate(msg::WDS_PACKET_SERVICE_STATUS, pss(2));
        d.pump(0).unwrap();
        assert!(d.links[0].up);
        // IPv6 connects too: no second "up".
        d.wds[1]
            .client
            .transport()
            .indicate(msg::WDS_PACKET_SERVICE_STATUS, pss(2));
        d.pump(1).unwrap();
        // IPv4 goes down, IPv6 still up: link stays up.
        d.wds[0]
            .client
            .transport()
            .indicate(msg::WDS_PACKET_SERVICE_STATUS, pss(1));
        d.pump(0).unwrap();
        assert!(d.links[0].up);
        // Malformed and unrelated indications are ignored.
        d.wds[1]
            .client
            .transport()
            .indicate(msg::WDS_PACKET_SERVICE_STATUS, vec![]);
        d.wds[1]
            .client
            .transport()
            .indicate(msg::WDS_EXTENDED_IP_CONFIG, vec![]);
        d.wds[1]
            .client
            .transport()
            .indicate(msg::WDS_PACKET_SERVICE_STATUS, pss(1));
        d.pump(1).unwrap();
        assert!(!d.links[0].up);
        assert_eq!(log.take(), ["up rmnet_data0", "down rmnet_data0"]);
    }

    #[test]
    fn link_updown_switch_off() {
        let log = Log::default();
        let cfg = Config {
            link_updown_on_call: false,
            ..small(BackendChoice::Mainline)
        };
        let (mut d, _) = daemon(cfg, &log, MockLinks::new(&log));
        d.startup().unwrap();
        log.take();
        d.wds[2]
            .client
            .transport()
            .indicate(msg::WDS_PACKET_SERVICE_STATUS, pss(2));
        d.pump(2).unwrap();
        assert!(log.take().is_empty());
        assert_eq!(d.wds[2].status, ConnStatus::Connected);
    }

    #[test]
    fn doha_defaults_make_twenty_links() {
        let log = Log::default();
        let (d, _) = daemon(Config::default(), &log, MockLinks::new(&log));
        assert_eq!(d.links.len(), 20);
        assert_eq!(
            (d.links[10].name.as_str(), d.links[10].mux_id),
            ("rmnet_data10", 11)
        );
        assert_eq!(
            (
                d.links[11].name.as_str(),
                d.links[11].mux_id,
                d.links[11].reverse
            ),
            ("r_rmnet_data0", 12, true)
        );
        assert_eq!(
            (d.links[19].name.as_str(), d.links[19].mux_id),
            ("r_rmnet_data8", 20)
        );
    }
}
