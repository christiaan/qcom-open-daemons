// SPDX-License-Identifier: Apache-2.0

//! `netmgrd-open`: an open replacement for Qualcomm's `netmgrd`, written
//! from the layer-2 interface document `doha-mainline/docs/clean-room/netmgrd.md`
//! and public specifications (libqmi's QMI definitions, the Linux UAPI
//! headers `if_link.h` and msm-4.14's `msm_rmnet.h`). See README.md.
//!
//! Milestone 1: tells the modem how the AP data pipe is set up (DPM, WDA),
//! prepares the modem netdev through one of two kernel backends, creates
//! the rmnet links and binds WDS clients to the forward links' mux IDs.

macro_rules! log_at {
    ($lvl:ident, $($arg:tt)*) => {
        $crate::log::write($crate::log::Level::$lvl, &format!($($arg)*))
    };
}
macro_rules! info { ($($arg:tt)*) => { log_at!(Info, $($arg)*) }; }
macro_rules! warn { ($($arg:tt)*) => { log_at!(Warn, $($arg)*) }; }
macro_rules! error { ($($arg:tt)*) => { log_at!(Error, $($arg)*) }; }

mod backend;
mod cmdsock;
mod config;
mod daemon;
mod events;
mod ioctl;
mod log;
mod qmimsg;
mod rtnl;
#[cfg(test)]
mod testutil;

use config::Config;
use std::process::ExitCode;

const DEFAULT_CONFIG: &str = "/vendor/etc/netmgrd-open.conf";

fn usage() -> ExitCode {
    eprintln!(
        "usage: netmgrd-open [-c CONFIG]  (default {DEFAULT_CONFIG}; missing = built-in defaults)"
    );
    ExitCode::from(2)
}

fn load_config(path: &str, explicit: bool) -> Result<Config, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Config::parse(&t).map_err(|e| format!("{path}: {e}")),
        Err(e) if !explicit && e.kind() == std::io::ErrorKind::NotFound => {
            info!("{path} not found, using built-in defaults");
            Ok(Config::default())
        }
        Err(e) => Err(format!("{path}: {e}")),
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod run {
    use super::*;
    use crate::daemon::{Daemon, QmiConnector, RealSysfs};
    use crate::ioctl::{InetIoctl, NetIoctl};
    use qmi::Client;
    use std::time::{Duration, Instant};

    /// Clients over real QRTR sockets, each with its own name-service
    /// lookup so it hears when the service goes away.
    pub struct QrtrConnector {
        pub timeout: Duration,
    }

    impl QmiConnector for QrtrConnector {
        type T = qrtr::Socket;
        fn connect(&mut self, service: u32) -> Result<Client<qrtr::Socket>, qmi::Error> {
            Client::connect(service, 0, self.timeout)
        }
    }

    fn wait_for_netdev(io: &mut InetIoctl, name: &str, secs: u64) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        let mut logged = false;
        while !io.exists(name) {
            if Instant::now() >= deadline {
                return Err(format!("{name} did not appear within {secs} s"));
            }
            if !logged {
                info!("waiting for {name}");
                logged = true;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Ok(())
    }

    pub fn main(cfg: Config) -> Result<(), String> {
        let mut io = InetIoctl::open().map_err(|e| format!("AF_INET socket: {e}"))?;
        wait_for_netdev(&mut io, &cfg.phys_dev, cfg.phys_dev_timeout_s)?;
        let backend = crate::backend::select(&cfg, io).map_err(|e| format!("backend: {e}"))?;
        let rtnl = crate::rtnl::Rtnl::open().map_err(|e| format!("rtnetlink: {e}"))?;
        let events = crate::events::GenlMulticast::open(cfg.event_group)
            .map_err(|e| format!("netmgr event socket: {e}"))?;
        // service_timeout_s = 0: wait (practically) forever, like the blob.
        let secs = match cfg.service_timeout_s {
            0 => 365 * 24 * 3600,
            s => s,
        };
        let qmi = QrtrConnector {
            timeout: Duration::from_secs(secs),
        };
        let socket_path = cfg.socket_path.clone();
        let mut d = Daemon::new(
            cfg,
            qmi,
            backend,
            Box::new(rtnl),
            Box::new(events),
            Box::new(RealSysfs),
        );
        d.startup().map_err(|e| e.to_string())?;
        if !socket_path.is_empty() {
            match crate::cmdsock::listen(&socket_path) {
                Ok(l) => {
                    info!("listening on {socket_path}");
                    crate::cmdsock::serve(l);
                }
                Err(e) => error!("netmgr socket {socket_path}: {e}"),
            }
        }
        d.run().map_err(|e| e.to_string())
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mut path = DEFAULT_CONFIG.to_string();
    let mut explicit = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "-c" => match args.next() {
                Some(p) => {
                    path = p;
                    explicit = true;
                }
                None => return usage(),
            },
            _ => return usage(),
        }
    }
    let cfg = match load_config(&path, explicit) {
        Ok(c) => c,
        Err(e) => {
            error!("config: {e}");
            return ExitCode::FAILURE;
        }
    };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Err(e) = run::main(cfg) {
        // Init restarts the service; a new instance copes with existing links.
        error!("{e}");
        return ExitCode::FAILURE;
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = cfg;
        error!("netmgrd-open runs on Linux and Android only");
        return ExitCode::FAILURE;
    }
    #[allow(unreachable_code)]
    ExitCode::SUCCESS
}
