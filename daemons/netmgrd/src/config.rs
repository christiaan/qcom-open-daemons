// SPDX-License-Identifier: Apache-2.0

//! The daemon's own configuration: a `key = value` file (not the vendor
//! `netmgr_config.xml`). The defaults are the values the layer-2 doc
//! observed on doha (its `msmsteppe` section and the observed messages),
//! so the daemon runs on doha without a file. The keys are listed in the
//! daemon's README.

use crate::ioctl::egress;
use crate::rtnl::flags;
use std::fmt;
use std::str::FromStr;

/// Which kernel backend drives the modem netdev.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendChoice {
    /// Probe the modem netdev for the downstream private ioctls.
    Auto,
    Mainline,
    Downstream,
}

/// A `path value` pair to write at start-up. In per-link writes `{ifname}`
/// in the path is replaced by the link's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Write {
    pub path: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub backend: BackendChoice,
    /// The modem netdev the rmnet links sit on (`rmnet_ipa0` on both
    /// kernels).
    pub phys_dev: String,
    /// Seconds to wait for the modem netdev to appear (mainline creates it
    /// only once the modem is up). 0: don't wait.
    pub phys_dev_timeout_s: u64,
    /// Forward links `<fwd_prefix>0..`, mux IDs 1..=fwd_links.
    pub fwd_links: u8,
    pub fwd_prefix: String,
    /// Reverse (iWLAN) links `<rev_prefix>0..`, mux IDs after the forward ones.
    pub rev_links: u8,
    pub rev_prefix: String,
    /// `IFLA_NUM_TX_QUEUES` when creating a link.
    pub num_tx_queues: u32,
    /// QMI endpoint info {type, interface number}: 4 = EMBEDDED, 1.
    pub ep_type: u32,
    pub ep_iface: u32,
    /// Seconds to wait for each QMI service at start; 0: forever.
    pub service_timeout_s: u64,
    /// Seconds to wait for each QMI response.
    pub request_timeout_s: u64,

    /// Send DPM Open Port. Whether the modem needs it on mainline is open
    /// question 3 of the doc.
    pub dpm_enabled: bool,
    /// Send the unnamed DPM message 0x0022 before Open Port (observed).
    pub dpm_query: bool,
    /// IPA endpoint IDs for Open Port. Unset: from `RMNET_IOCTL_GET_EP_PAIR`
    /// on 4.14, else 1 and 9 (IPA v4.2 `AP_MODEM_TX`/`AP_MODEM_RX`).
    pub dpm_rx_ep: Option<u32>,
    pub dpm_tx_ep: Option<u32>,

    /// Send WDA Set Data Format.
    pub wda_enabled: bool,
    pub link_layer: u32,
    pub ul_agg_protocol: u32,
    pub dl_agg_protocol: u32,
    pub dl_max_datagrams: u32,
    pub dl_max_size: u32,
    pub ul_max_datagrams: u32,
    pub ul_max_size: u32,
    /// Also send the observed request TLVs 0x19 (u32 0) and 0x1a (u8 1)
    /// that libqmi doesn't define (open question 4).
    pub wda_extra_tlvs: bool,

    /// 4.14 only: `RMNET_IOCTL_EXTENDED`/`SET_MRU` value.
    pub mru: u32,
    /// 4.14 only: `SET_EGRESS_DATA_FORMAT` value (MAP | MUXING | CHECKSUM).
    pub egress_format: u32,
    /// `IFLA_RMNET_FLAGS` set on every link after the data format is agreed
    /// (INGRESS_DEAGGREGATION | INGRESS_MAP_CKSUMV4 | EGRESS_MAP_CKSUMV4).
    /// Bits 0-3 mean the same on 4.14 and mainline; higher bits don't.
    pub rmnet_flags: u32,
    /// 4.14 only: UL aggregation time for `IFLA_RMNET_UL_AGG_PARAMS`.
    pub ul_agg_time_ns: u32,

    /// IP families to bind a WDS client for on each forward link.
    pub ip_families: Vec<u8>,
    /// The first WDS client's Indication Register also carries TLV 0x1f
    /// (u8 1), as observed; not in libqmi (open question 4).
    pub wds_ind_tlv_1f: bool,
    /// Bring a forward link up when its WDS clients report a connected
    /// call and down on disconnect (inferred from the doc, section I).
    pub link_updown_on_call: bool,

    /// Netmgr event multicast group mask on `NETLINK_GENERIC`.
    pub event_group: u32,
    /// Event sent once per link at start-up (observed value 10, meaning
    /// unknown). `None`: send nothing.
    pub startup_link_event: Option<u32>,
    /// The netmgr command socket. Empty: don't listen.
    pub socket_path: String,

    /// Writes once at start, after the modem netdev is up.
    pub writes: Vec<Write>,
    /// Writes per forward link, after it is created.
    pub link_writes: Vec<Write>,
    /// Writes per reverse link.
    pub rev_link_writes: Vec<Write>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            backend: BackendChoice::Auto,
            phys_dev: "rmnet_ipa0".into(),
            phys_dev_timeout_s: 60,
            fwd_links: 11,
            fwd_prefix: "rmnet_data".into(),
            rev_links: 9,
            rev_prefix: "r_rmnet_data".into(),
            num_tx_queues: 31,
            ep_type: 4,
            ep_iface: 1,
            service_timeout_s: 0,
            request_timeout_s: 5,
            dpm_enabled: true,
            dpm_query: true,
            dpm_rx_ep: None,
            dpm_tx_ep: None,
            wda_enabled: true,
            link_layer: 2,
            ul_agg_protocol: 8,
            dl_agg_protocol: 8,
            dl_max_datagrams: 10,
            dl_max_size: 8192,
            ul_max_datagrams: 0,
            ul_max_size: 0,
            wda_extra_tlvs: true,
            mru: 8192,
            egress_format: egress::MAP | egress::MUXING | egress::CHECKSUM,
            rmnet_flags: flags::INGRESS_DEAGGREGATION
                | flags::INGRESS_MAP_CKSUMV4
                | flags::EGRESS_MAP_CKSUMV4,
            ul_agg_time_ns: 3_000_000,
            ip_families: vec![4, 6],
            wds_ind_tlv_1f: true,
            link_updown_on_call: true,
            event_group: 0x4000_0000,
            startup_link_event: Some(10),
            socket_path: "/dev/socket/netmgr/netmgr_connect_socket".into(),
            writes: Vec::new(),
            link_writes: Vec::new(),
            rev_link_writes: Vec::new(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub msg: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.msg)
    }
}

impl std::error::Error for ParseError {}

/// Integers in decimal or `0x` hex.
fn num<T: FromStr + TryFrom<u64>>(v: &str) -> Result<T, String> {
    let n = match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16),
        None => v.parse::<u64>(),
    }
    .map_err(|_| format!("not a number: {v:?}"))?;
    T::try_from(n).map_err(|_| format!("out of range: {v}"))
}

fn boolean(v: &str) -> Result<bool, String> {
    match v {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(format!("not a boolean: {v:?}")),
    }
}

fn write_pair(v: &str) -> Result<Write, String> {
    let (path, value) = v
        .split_once(char::is_whitespace)
        .ok_or_else(|| format!("expected `<path> <value>`: {v:?}"))?;
    Ok(Write {
        path: path.into(),
        value: value.trim().into(),
    })
}

fn optional<T>(v: &str, f: impl Fn(&str) -> Result<T, String>) -> Result<Option<T>, String> {
    match v {
        "" | "none" => Ok(None),
        _ => f(v).map(Some),
    }
}

impl Config {
    /// Parses a config file on top of the defaults. Lines are
    /// `key = value`; `#` starts a comment; `write`, `link_write` and
    /// `rev_link_write` may repeat, every other key replaces the default.
    /// Unknown keys are errors, so a typo doesn't go unnoticed.
    pub fn parse(text: &str) -> Result<Config, ParseError> {
        let mut c = Config::default();
        for (i, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let err = |msg: String| ParseError { line: i + 1, msg };
            let (k, v) = line
                .split_once('=')
                .ok_or_else(|| err(format!("expected `key = value`: {line:?}")))?;
            c.set(k.trim(), v.trim()).map_err(err)?;
        }
        if u16::from(c.fwd_links) + u16::from(c.rev_links) > 255 {
            return Err(ParseError {
                line: 0,
                msg: "fwd_links + rev_links must fit in a u8 mux ID".into(),
            });
        }
        Ok(c)
    }

    fn set(&mut self, k: &str, v: &str) -> Result<(), String> {
        match k {
            "backend" => {
                self.backend = match v {
                    "auto" => BackendChoice::Auto,
                    "mainline" => BackendChoice::Mainline,
                    "downstream" => BackendChoice::Downstream,
                    _ => {
                        return Err(format!(
                            "backend must be auto, mainline or downstream: {v:?}"
                        ))
                    }
                }
            }
            "phys_dev" => self.phys_dev = v.into(),
            "phys_dev_timeout_s" => self.phys_dev_timeout_s = num(v)?,
            "fwd_links" => self.fwd_links = num(v)?,
            "fwd_prefix" => self.fwd_prefix = v.into(),
            "rev_links" => self.rev_links = num(v)?,
            "rev_prefix" => self.rev_prefix = v.into(),
            "num_tx_queues" => self.num_tx_queues = num(v)?,
            "ep_type" => self.ep_type = num(v)?,
            "ep_iface" => self.ep_iface = num(v)?,
            "service_timeout_s" => self.service_timeout_s = num(v)?,
            "request_timeout_s" => self.request_timeout_s = num(v)?,
            "dpm_enabled" => self.dpm_enabled = boolean(v)?,
            "dpm_query" => self.dpm_query = boolean(v)?,
            "dpm_rx_ep" => self.dpm_rx_ep = optional(v, num)?,
            "dpm_tx_ep" => self.dpm_tx_ep = optional(v, num)?,
            "wda_enabled" => self.wda_enabled = boolean(v)?,
            "link_layer" => self.link_layer = num(v)?,
            "ul_agg_protocol" => self.ul_agg_protocol = num(v)?,
            "dl_agg_protocol" => self.dl_agg_protocol = num(v)?,
            "dl_max_datagrams" => self.dl_max_datagrams = num(v)?,
            "dl_max_size" => self.dl_max_size = num(v)?,
            "ul_max_datagrams" => self.ul_max_datagrams = num(v)?,
            "ul_max_size" => self.ul_max_size = num(v)?,
            "wda_extra_tlvs" => self.wda_extra_tlvs = boolean(v)?,
            "mru" => self.mru = num(v)?,
            "egress_format" => self.egress_format = num(v)?,
            "rmnet_flags" => self.rmnet_flags = num(v)?,
            "ul_agg_time_ns" => self.ul_agg_time_ns = num(v)?,
            "ip_families" => {
                self.ip_families = v
                    .split([',', ' '])
                    .filter(|s| !s.is_empty())
                    .map(|s| match s {
                        "4" => Ok(4),
                        "6" => Ok(6),
                        _ => Err(format!("IP family must be 4 or 6: {s:?}")),
                    })
                    .collect::<Result<_, _>>()?
            }
            "wds_ind_tlv_1f" => self.wds_ind_tlv_1f = boolean(v)?,
            "link_updown_on_call" => self.link_updown_on_call = boolean(v)?,
            "event_group" => self.event_group = num(v)?,
            "startup_link_event" => self.startup_link_event = optional(v, num)?,
            "socket_path" => self.socket_path = v.into(),
            "write" => self.writes.push(write_pair(v)?),
            "link_write" => self.link_writes.push(write_pair(v)?),
            "rev_link_write" => self.rev_link_writes.push(write_pair(v)?),
            _ => return Err(format!("unknown key {k:?}")),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_doha_defaults() {
        let c = Config::parse("# nothing\n\n").unwrap();
        assert_eq!(c, Config::default());
        assert_eq!((c.fwd_links, c.rev_links), (11, 9));
        assert_eq!(c.startup_link_event, Some(10));
        assert_eq!((c.egress_format, c.rmnet_flags), (0x1a, 0x0d));
    }

    #[test]
    fn keys_and_repeats() {
        let c = Config::parse(
            "backend = downstream\n\
             dpm_enabled = off   # comment\n\
             dpm_rx_ep = 0x1\n\
             dpm_tx_ep = 9\n\
             ip_families = 4\n\
             startup_link_event = none\n\
             write = /proc/sys/net/core/netdev_max_backlog 10000\n\
             link_write = /proc/sys/net/ipv6/conf/{ifname}/accept_ra 2\n\
             link_write = /proc/sys/net/ipv6/conf/{ifname}/disable_ipv6 1\n\
             write = /proc/sys/net/ipv4/ip_local_port_range 37000 50000\n",
        )
        .unwrap();
        assert_eq!(c.backend, BackendChoice::Downstream);
        assert!(!c.dpm_enabled);
        assert_eq!((c.dpm_rx_ep, c.dpm_tx_ep), (Some(1), Some(9)));
        assert_eq!(c.ip_families, [4]);
        assert_eq!(c.startup_link_event, None);
        assert_eq!(c.link_writes.len(), 2);
        assert_eq!(
            c.writes[1],
            Write {
                path: "/proc/sys/net/ipv4/ip_local_port_range".into(),
                value: "37000 50000".into()
            }
        );
    }

    #[test]
    fn shipped_config_parses() {
        let c = Config::parse(include_str!("../netmgrd-open.conf")).unwrap();
        assert_eq!(c.writes.len(), 7);
        assert_eq!(c.link_writes.len(), 5);
        assert_eq!(c.rev_link_writes.len(), 5);
    }

    #[test]
    fn errors_name_the_line() {
        let e = Config::parse("fwd_links = 3\nbogus = 1\n").unwrap_err();
        assert_eq!(e.line, 2);
        assert!(Config::parse("fwd_links = 300").is_err());
        assert!(Config::parse("dpm_enabled = maybe").is_err());
        assert!(Config::parse("ip_families = 5").is_err());
        assert!(Config::parse("write = /only/a/path").is_err());
        assert!(Config::parse("no equals sign").is_err());
        assert!(Config::parse("fwd_links = 200\nrev_links = 100").is_err());
    }
}
