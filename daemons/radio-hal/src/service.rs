// SPDX-License-Identifier: Apache-2.0

//! The slot shared between binder threads and the modem thread, and the
//! modem thread's loop: wait for DMS, NAS, UIM and WMS on QRTR, attach, read
//! indications as they arrive, detach and start over when the modem's
//! services leave.

use crate::data::DataPlatform;
use crate::radio::{Callbacks, Clients, Radio, Svc, TIMEOUT};
use crate::rmnet::{Links, Rtnl};
use qmi::{dms, dpm, nas, uim, voice, wda, wds, wms};
use ril_core::data::{DataCallResult, DataProfile};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long one wait for a modem service lasts before it is logged and
/// started again.
const SERVICE_WAIT: Duration = Duration::from_secs(60);

/// How long to wait for the Voice service once the others are up, before
/// attaching without it. A published service answers the lookup at once.
const VOICE_WAIT: Duration = Duration::from_millis(500);
/// One background wait for a Voice service that wasn't there: how soon
/// the waiting thread notices that the modem left.
const VOICE_RETRY: Duration = Duration::from_secs(5);

/// One slot's radio behind a mutex, plus an eventfd that wakes the modem
/// thread when a binder thread saw the modem leave.
pub struct Shared<C: Callbacks + Send> {
    radio: Mutex<Radio<qrtr::Socket, C>>,
    wake: OwnedFd,
    /// Counts detaches (changed under the radio's lock), so that a late
    /// Voice client isn't given to another start of the modem.
    detaches: AtomicU64,
}

impl<C: Callbacks + Send> Shared<C> {
    pub fn new(radio: Radio<qrtr::Socket, C>) -> io::Result<Self> {
        // SAFETY: plain syscall; the result is checked before use.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Shared {
            radio: Mutex::new(radio),
            // SAFETY: `fd` is a new descriptor nobody else owns.
            wake: unsafe { OwnedFd::from_raw_fd(fd) },
            detaches: AtomicU64::new(0),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Radio<qrtr::Socket, C>> {
        self.radio.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Runs `f` on the radio (blocking QMI requests included). Wakes the
    /// modem thread if a request found the modem gone, or changed the data
    /// calls, the data gate or the card retries, which the thread's poll depends on.
    pub fn with<R>(&self, f: impl FnOnce(&mut Radio<qrtr::Socket, C>) -> R) -> R {
        let mut r = self.lock();
        let before = r.data_watch();
        let v = f(&mut r);
        if r.is_gone() || r.data_watch() != before {
            self.wake();
        }
        v
    }

    /// `sendSms`: the radio's lock is held for the checks and for applying
    /// the answer, not for the wait on the network (up to 45 s), which
    /// would block every other request (doha_android#228).
    pub fn send_sms(&self, smsc: &str, pdu: &str) -> (i32, ril_core::sms::SendResult) {
        let p = match self.with(|r| r.begin_send_sms(smsc, pdu)) {
            Ok(p) => p,
            Err(r) => return r,
        };
        let out = p.run();
        self.with(|r| r.finish_send_sms(out))
    }

    /// `setupDataCall`: as [`Shared::send_sms`], the lock is held for the
    /// checks and the bookkeeping, not for Start Network's wait on the
    /// network (up to `data::START_TIMEOUT` per family).
    pub fn setup_data_call(&self, profile: &DataProfile) -> (i32, DataCallResult) {
        let s = match self.with(|r| r.begin_setup_data_call(profile)) {
            Ok(s) => s,
            Err(r) => return *r,
        };
        let out = s.run();
        let (r, ending) = self.with(|r| (r.finish_setup_data_call(out), r.take_ending()));
        // Undone because the gate closed meanwhile.
        for t in ending {
            t.run();
        }
        r
    }

    /// `deactivateDataCall`: Stop Network and the link removal run
    /// without the lock; then Android gets `dataCallListChanged`.
    pub fn deactivate_data_call(&self, cid: i32) -> i32 {
        match self.with(|r| r.begin_deactivate_data_call(cid)) {
            Ok(t) => {
                t.run();
                self.with(|r| r.finish_deactivate_data_call());
                crate::radio::error::NONE
            }
            Err(e) => e,
        }
    }

    fn wake(&self) {
        let one: u64 = 1;
        // SAFETY: writes 8 bytes from a valid u64.
        unsafe { libc::write(self.wake.as_raw_fd(), &one as *const u64 as *const _, 8) };
    }

    fn clear_wake(&self) {
        let mut v: u64 = 0;
        // SAFETY: reads at most 8 bytes into a valid u64.
        unsafe { libc::read(self.wake.as_raw_fd(), &mut v as *mut u64 as *mut _, 8) };
    }

    /// The modem thread: never returns.
    pub fn run(self: &Arc<Self>) -> !
    where
        C: 'static,
    {
        loop {
            let clients = connect();
            let voice = clients.voice.is_some();
            self.with(|r| r.attach(clients));
            info!("attached to the modem's DMS, NAS, UIM and WMS services");
            if !voice {
                let (me, n) = (self.clone(), self.detaches.load(Ordering::Relaxed));
                let t = std::thread::Builder::new().name("voice-wait".into());
                if let Err(e) = t.spawn(move || me.wait_for_voice(n)) {
                    error!("voice-wait thread: {e}; no calls until the modem restarts");
                }
            }
            self.serve();
            self.with(|r| {
                r.detach();
                self.detaches.fetch_add(1, Ordering::Relaxed);
            });
            warn!("modem services gone; waiting for them to come back");
        }
    }

    /// Waits for the Voice service the modem didn't have at attach number
    /// `n`, without holding the radio's lock, and adds it. Gives up when
    /// the modem leaves: the next attach looks again.
    fn wait_for_voice(&self, n: u64) {
        while self.detaches.load(Ordering::Relaxed) == n {
            match voice::Voice::connect(VOICE_RETRY) {
                Ok(v) => {
                    self.with(|r| {
                        if self.detaches.load(Ordering::Relaxed) == n {
                            r.attach_voice(v);
                        }
                    });
                    // Its socket joins the poll.
                    self.wake();
                    return;
                }
                Err(qmi::Error::Timeout) => {}
                Err(_) => std::thread::sleep(Duration::from_secs(1)),
            }
        }
    }

    /// Polls the clients' sockets until the modem leaves.
    fn serve(&self) {
        loop {
            let fds: Vec<(Svc, RawFd)> = self
                .lock()
                .with_clients(|c| {
                    Svc::ALL
                        .iter()
                        .filter_map(|&s| Some((s, c.client(s)?.transport().as_raw_fd())))
                        .collect()
                })
                .unwrap_or_default();
            if fds.is_empty() {
                return;
            }
            let data_fds: Vec<RawFd> = self.lock().data_clients(|c| c.transport().as_raw_fd());
            let mut pfds: Vec<libc::pollfd> = fds
                .iter()
                .map(|&(_, fd)| fd)
                .chain(data_fds.iter().copied())
                .chain([self.wake.as_raw_fd()])
                .map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            // Wake for a pending radio power or card retry or a look at the
            // data gate, else wait for input. This clock stands still in
            // suspend, so none of them wakes the phone.
            let timeout = {
                let r = self.lock();
                [
                    r.power_retry_due(),
                    r.mode_poll_due(),
                    r.card_retry_due(),
                    r.data_gate_due(Instant::now()),
                ]
                .into_iter()
                .flatten()
                .min()
            }
            .map_or(-1, |due| {
                let ms = due.saturating_duration_since(Instant::now()).as_millis();
                ms.min(i32::MAX as u128) as i32
            });
            // SAFETY: `pfds` is a valid array of pollfd.
            let n = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout) };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    error!("poll: {e}");
                    std::thread::sleep(Duration::from_secs(1));
                }
                continue;
            }
            if pfds.last().is_some_and(|p| p.revents != 0) {
                self.clear_wake();
            }
            let data_ready = pfds[fds.len()..fds.len() + data_fds.len()]
                .iter()
                .any(|p| p.revents != 0);
            let ready: Vec<Svc> = fds
                .iter()
                .zip(&pfds)
                .filter(|(_, p)| p.revents != 0)
                .map(|(&(s, _), _)| s)
                .collect();
            let (gone, ending) = {
                let mut r = self.lock();
                for s in ready {
                    r.process(s);
                }
                if data_ready {
                    r.process_data();
                }
                r.retry_power(Instant::now());
                r.poll_mode(Instant::now());
                r.retry_card(Instant::now());
                r.check_data_gate(Instant::now());
                (r.is_gone(), r.take_ending())
            };
            for t in ending {
                t.run();
            }
            if gone {
                return;
            }
        }
    }
}

/// Waits until DMS, NAS, UIM and WMS are all published and connects to them.
fn connect() -> Clients<qrtr::Socket> {
    let mut logged = false;
    loop {
        let c = (|| {
            Ok::<_, qmi::Error>(Clients {
                dms: dms::Dms::connect(SERVICE_WAIT)?,
                nas: nas::Nas::connect(SERVICE_WAIT)?,
                uim: uim::Uim::connect(SERVICE_WAIT)?,
                wms: wms::Wms::connect(SERVICE_WAIT)?,
                wms_tx: Some(wms::Wms::connect(SERVICE_WAIT)?),
                // The modem publishes it with the others; if not, SMS and
                // registration work without it and `wait_for_voice` adds it.
                voice: voice::Voice::connect(VOICE_WAIT).ok(),
            })
        })();
        match c {
            Ok(c) => return c,
            Err(e) => {
                if !logged {
                    warn!("waiting for the modem's QMI services: {e}");
                    logged = true;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

/// The service's [`DataPlatform`]: system properties, WDS, WDA and DPM clients
/// over QRTR, rmnet links over rtnetlink.
#[derive(Default)]
pub struct SysData {
    links: Rtnl,
}

impl DataPlatform<qrtr::Socket> for SysData {
    fn prop(&self, name: &str) -> Option<String> {
        crate::data::system_property(name)
    }

    fn set_prop(&mut self, name: &str, value: &str) -> bool {
        crate::data::set_system_property(name, value)
    }

    fn wds(&mut self) -> Result<wds::Wds<qrtr::Socket>, qmi::Error> {
        wds::Wds::connect(TIMEOUT)
    }

    fn wda(&mut self) -> Result<wda::Wda<qrtr::Socket>, qmi::Error> {
        wda::Wda::connect(TIMEOUT)
    }

    fn dpm(&mut self) -> Result<dpm::Dpm<qrtr::Socket>, qmi::Error> {
        dpm::Dpm::connect(TIMEOUT)
    }

    fn links(&mut self) -> &mut dyn Links {
        &mut self.links
    }
}
