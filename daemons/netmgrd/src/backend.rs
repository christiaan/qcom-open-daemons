// SPDX-License-Identifier: Apache-2.0

//! Kernel backends for the modem netdev (`rmnet_ipa0`).
//!
//! - **Downstream** (msm-4.14 `rmnet_ipa`): the netdev needs the private
//!   ioctl sequence of the layer-2 doc, section B, before rmnet links work,
//!   and each forward mux channel is registered with `ADD_MUX_CHANNEL`.
//! - **Mainline** (`drivers/net/ipa`): the IPA driver configures the
//!   endpoints itself from its built-in data (`ipa_data-v4.2.c`); the netdev
//!   has only open/stop/xmit, so the daemon just brings it up.
//!
//! [`probe`] tells them apart at run time: a downstream netdev answers
//! `RMNET_IOCTL_EXTENDED`/`GET_SUPPORTED_FEATURES`, a mainline one has no
//! private ioctls and rejects it. The config can force either.

use crate::config::{BackendChoice, Config};
use crate::ioctl::{ext, NetIoctl, RmnetIoctlExtended, RMNET_IOCTL_OPEN, RMNET_IOCTL_SET_LLP_IP};
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendKind {
    Mainline,
    Downstream,
}

/// IPA endpoint IDs of the AP-modem pipe as `RMNET_IOCTL_GET_EP_PAIR`
/// reports them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpPair {
    pub consumer: u32,
    pub producer: u32,
}

pub trait KernelBackend {
    fn kind(&self) -> BackendKind;
    /// The endpoint pair from the kernel, where it can tell (4.14 only).
    fn ep_pair(&mut self) -> io::Result<Option<EpPair>>;
    /// Gets the modem netdev ready and up.
    fn open_modem_netdev(&mut self) -> io::Result<()>;
    /// Tells the kernel the egress (uplink) MAP format agreed with the modem.
    fn set_egress_format(&mut self) -> io::Result<()>;
    /// Registers a forward link's mux channel with the modem netdev.
    fn add_mux_channel(&mut self, mux_id: u8, name: &str) -> io::Result<()>;
    /// Sets or clears `IFF_UP` on any netdev.
    fn set_link_up(&mut self, name: &str, up: bool) -> io::Result<()>;
}

/// Runs `RMNET_IOCTL_EXTENDED`/`GET_SUPPORTED_FEATURES` on `phys` and says
/// which backend answered. Errors other than "no such ioctl" (e.g. the
/// netdev is missing) are returned.
pub fn probe(io: &mut dyn NetIoctl, phys: &str) -> io::Result<BackendKind> {
    let mut req = RmnetIoctlExtended::new(ext::GET_SUPPORTED_FEATURES);
    match io.rmnet_extended(phys, &mut req) {
        Ok(()) => Ok(BackendKind::Downstream),
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EOPNOTSUPP) | Some(libc::ENOTTY) | Some(libc::EINVAL)
            ) =>
        {
            Ok(BackendKind::Mainline)
        }
        Err(e) => Err(e),
    }
}

/// Picks the backend for `cfg` (probing when it says `auto`).
pub fn select<I: NetIoctl + 'static>(
    cfg: &Config,
    mut io: I,
) -> io::Result<Box<dyn KernelBackend>> {
    let kind = match cfg.backend {
        BackendChoice::Mainline => BackendKind::Mainline,
        BackendChoice::Downstream => BackendKind::Downstream,
        BackendChoice::Auto => probe(&mut io, &cfg.phys_dev)?,
    };
    info!("kernel backend: {kind:?} ({:?} in config)", cfg.backend);
    Ok(match kind {
        BackendKind::Mainline => Box::new(Mainline {
            io,
            phys: cfg.phys_dev.clone(),
        }),
        BackendKind::Downstream => Box::new(Downstream {
            io,
            phys: cfg.phys_dev.clone(),
            mru: cfg.mru,
            egress_format: cfg.egress_format,
        }),
    })
}

pub struct Mainline<I> {
    io: I,
    phys: String,
}

impl<I: NetIoctl> KernelBackend for Mainline<I> {
    fn kind(&self) -> BackendKind {
        BackendKind::Mainline
    }

    fn ep_pair(&mut self) -> io::Result<Option<EpPair>> {
        Ok(None)
    }

    fn open_modem_netdev(&mut self) -> io::Result<()> {
        self.io.set_up(&self.phys, true)
    }

    fn set_egress_format(&mut self) -> io::Result<()> {
        // The IPA driver sets QMAP and checksum offload per endpoint.
        Ok(())
    }

    fn add_mux_channel(&mut self, _mux_id: u8, _name: &str) -> io::Result<()> {
        // rmnet demuxes by itself; IPA doesn't need to know the channels.
        Ok(())
    }

    fn set_link_up(&mut self, name: &str, up: bool) -> io::Result<()> {
        self.io.set_up(name, up)
    }
}

pub struct Downstream<I> {
    io: I,
    phys: String,
    mru: u32,
    egress_format: u32,
}

impl<I: NetIoctl> Downstream<I> {
    fn ext(&mut self, mut req: RmnetIoctlExtended) -> io::Result<RmnetIoctlExtended> {
        self.io.rmnet_extended(&self.phys, &mut req).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("{} {}: {e}", self.phys, ext::name(req.extended_ioctl)),
            )
        })?;
        Ok(req)
    }

    fn features(&mut self) -> io::Result<u32> {
        Ok(self
            .ext(RmnetIoctlExtended::new(ext::GET_SUPPORTED_FEATURES))?
            .data())
    }
}

impl<I: NetIoctl> KernelBackend for Downstream<I> {
    fn kind(&self) -> BackendKind {
        BackendKind::Downstream
    }

    fn ep_pair(&mut self) -> io::Result<Option<EpPair>> {
        let (consumer, producer) = self
            .ext(RmnetIoctlExtended::new(ext::GET_EP_PAIR))?
            .ep_pair();
        Ok(Some(EpPair { consumer, producer }))
    }

    /// Doc B.2, once. The blob repeats the block 120 times (open question
    /// 7); every step is idempotent. The sysctl writes of that block come
    /// from the config (`write = ...`).
    fn open_modem_netdev(&mut self) -> io::Result<()> {
        let epid = self.ext(RmnetIoctlExtended::new(ext::GET_EPID))?.data();
        info!("{}: endpoint ID {epid}", self.phys);
        self.io.rmnet_plain(&self.phys, RMNET_IOCTL_SET_LLP_IP)?;
        self.ext(RmnetIoctlExtended::with_data(ext::SET_MRU, self.mru))?;
        self.io.rmnet_plain(&self.phys, RMNET_IOCTL_OPEN)?;
        self.io.set_up(&self.phys, true)
    }

    /// Doc B.3. No `SET_INGRESS_DATA_FORMAT`: not seen on a restart;
    /// whether first boot sends it is open question 6.
    fn set_egress_format(&mut self) -> io::Result<()> {
        let f = self.features()?;
        info!("{}: supported features {f:#x}", self.phys);
        self.ext(RmnetIoctlExtended::with_data(
            ext::SET_EGRESS_DATA_FORMAT,
            self.egress_format,
        ))?;
        Ok(())
    }

    /// Doc B.4.
    fn add_mux_channel(&mut self, mux_id: u8, name: &str) -> io::Result<()> {
        self.features()?;
        self.ext(RmnetIoctlExtended::add_mux_channel(mux_id.into(), name))?;
        Ok(())
    }

    fn set_link_up(&mut self, name: &str, up: bool) -> io::Result<()> {
        self.io.set_up(name, up)
    }
}

/// The endpoint IDs for DPM Open Port: config first, then the kernel's
/// pair, else IPA v4.2's `AP_MODEM_TX` = 1 and `AP_MODEM_RX` = 9.
///
/// Mapping the kernel pair: Open Port's "RX endpoint" was observed as 1 and
/// "TX endpoint" as 9, which are IPA's consumer (AP to modem) and producer
/// (modem to AP) endpoints in `ipa_data-v4.2.c`. So RX = consumer and TX =
/// producer. *(inferred: the `GET_EP_PAIR` result wasn't captured; see the
/// daemon README.)*
pub fn dpm_endpoints(cfg: &Config, kernel: Option<EpPair>) -> (u32, u32) {
    let (krx, ktx) = match kernel {
        Some(p) => (p.consumer, p.producer),
        None => (1, 9),
    };
    let rx = cfg.dpm_rx_ep.unwrap_or(krx);
    let tx = cfg.dpm_tx_ep.unwrap_or(ktx);
    if kernel.is_some() && (krx, ktx) != (1, 9) {
        warn!("GET_EP_PAIR gave consumer {krx}, producer {ktx}; doc observed Open Port RX 1, TX 9");
    }
    (rx, tx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{Log, MockIoctl};

    #[test]
    fn probe_tells_backends_apart() {
        let log = Log::default();
        let mut io = MockIoctl::new(&log);
        assert_eq!(
            probe(&mut io, "rmnet_ipa0").unwrap(),
            BackendKind::Downstream
        );

        for errno in [libc::EOPNOTSUPP, libc::ENOTTY, libc::EINVAL] {
            let mut io = MockIoctl::new(&log);
            io.ext_errno = Some(errno);
            assert_eq!(probe(&mut io, "rmnet_ipa0").unwrap(), BackendKind::Mainline);
        }

        let mut io = MockIoctl::new(&log);
        io.ext_errno = Some(libc::ENODEV);
        assert!(probe(&mut io, "rmnet_ipa0").is_err());
    }

    #[test]
    fn config_forces_backend_without_probing() {
        let log = Log::default();
        let cfg = Config {
            backend: BackendChoice::Mainline,
            ..Config::default()
        };
        let b = select(&cfg, MockIoctl::new(&log)).unwrap();
        assert_eq!(b.kind(), BackendKind::Mainline);
        assert!(log.take().is_empty());

        let cfg = Config {
            backend: BackendChoice::Downstream,
            ..Config::default()
        };
        let mut io = MockIoctl::new(&log);
        io.ext_errno = Some(libc::EOPNOTSUPP);
        assert_eq!(select(&cfg, io).unwrap().kind(), BackendKind::Downstream);

        let mut io = MockIoctl::new(&log);
        io.ext_errno = Some(libc::EOPNOTSUPP);
        assert_eq!(
            select(&Config::default(), io).unwrap().kind(),
            BackendKind::Mainline
        );
    }

    #[test]
    fn downstream_sequence() {
        let log = Log::default();
        let cfg = Config {
            backend: BackendChoice::Downstream,
            ..Config::default()
        };
        let mut b = select(&cfg, MockIoctl::new(&log)).unwrap();
        assert_eq!(
            b.ep_pair().unwrap(),
            Some(EpPair {
                consumer: 1,
                producer: 9
            })
        );
        b.open_modem_netdev().unwrap();
        b.set_egress_format().unwrap();
        b.add_mux_channel(1, "rmnet_data0").unwrap();
        assert_eq!(
            log.take(),
            [
                "ioctl rmnet_ipa0 GET_EP_PAIR",
                "ioctl rmnet_ipa0 GET_EPID",
                "ioctl rmnet_ipa0 0x89f2",
                "ioctl rmnet_ipa0 SET_MRU 8192",
                "ioctl rmnet_ipa0 0x89f8",
                "up rmnet_ipa0",
                "ioctl rmnet_ipa0 GET_SUPPORTED_FEATURES",
                "ioctl rmnet_ipa0 SET_EGRESS_DATA_FORMAT 26",
                "ioctl rmnet_ipa0 GET_SUPPORTED_FEATURES",
                "ioctl rmnet_ipa0 ADD_MUX_CHANNEL 1 rmnet_data0",
            ]
        );
    }

    #[test]
    fn mainline_issues_no_private_ioctls() {
        let log = Log::default();
        let cfg = Config {
            backend: BackendChoice::Mainline,
            ..Config::default()
        };
        let mut b = select(&cfg, MockIoctl::new(&log)).unwrap();
        assert_eq!(b.ep_pair().unwrap(), None);
        b.open_modem_netdev().unwrap();
        b.set_egress_format().unwrap();
        b.add_mux_channel(1, "rmnet_data0").unwrap();
        b.set_link_up("rmnet_data0", false).unwrap();
        assert_eq!(log.take(), ["up rmnet_ipa0", "down rmnet_data0"]);
    }

    #[test]
    fn dpm_endpoint_choice() {
        let mut cfg = Config::default();
        assert_eq!(dpm_endpoints(&cfg, None), (1, 9));
        let k = Some(EpPair {
            consumer: 2,
            producer: 7,
        });
        assert_eq!(dpm_endpoints(&cfg, k), (2, 7));
        cfg.dpm_rx_ep = Some(5);
        assert_eq!(dpm_endpoints(&cfg, k), (5, 7));
    }
}
