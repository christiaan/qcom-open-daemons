// SPDX-License-Identifier: Apache-2.0

//! The slot shared between binder threads and the modem thread, and the
//! modem thread's loop: wait for DMS, NAS, UIM and WMS on QRTR, attach, read
//! indications as they arrive, detach and start over when the modem's
//! services leave.

use crate::radio::{Callbacks, Clients, Radio, Svc};
use qmi::{dms, nas, uim, voice, wms};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long one wait for a modem service lasts before it is logged and
/// started again.
const SERVICE_WAIT: Duration = Duration::from_secs(60);

/// How long to wait for the Voice service once the others are up.
const VOICE_WAIT: Duration = Duration::from_secs(5);

/// One slot's radio behind a mutex, plus an eventfd that wakes the modem
/// thread when a binder thread saw the modem leave.
pub struct Shared<C: Callbacks + Send> {
    radio: Mutex<Radio<qrtr::Socket, C>>,
    wake: OwnedFd,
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
        })
    }

    fn lock(&self) -> MutexGuard<'_, Radio<qrtr::Socket, C>> {
        self.radio.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Runs `f` on the radio (blocking QMI requests included). Wakes the
    /// modem thread if a request found the modem gone.
    pub fn with<R>(&self, f: impl FnOnce(&mut Radio<qrtr::Socket, C>) -> R) -> R {
        let mut r = self.lock();
        let v = f(&mut r);
        if r.is_gone() {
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
    pub fn run(&self) -> ! {
        loop {
            let clients = connect();
            self.with(|r| r.attach(clients));
            info!("attached to the modem's DMS, NAS, UIM and WMS services");
            self.serve();
            self.with(|r| r.detach());
            warn!("modem services gone; waiting for them to come back");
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
            let mut pfds: Vec<libc::pollfd> = fds
                .iter()
                .map(|&(_, fd)| fd)
                .chain([self.wake.as_raw_fd()])
                .map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            // Wake for a pending radio power retry, else wait for input.
            let timeout = {
                let r = self.lock();
                [r.power_retry_due(), r.mode_poll_due()]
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
            let ready: Vec<Svc> = fds
                .iter()
                .zip(&pfds)
                .filter(|(_, p)| p.revents != 0)
                .map(|(&(s, _), _)| s)
                .collect();
            let gone = {
                let mut r = self.lock();
                for s in ready {
                    r.process(s);
                }
                r.retry_power(Instant::now());
                r.poll_mode(Instant::now());
                r.is_gone()
            };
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
                // registration still work.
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
