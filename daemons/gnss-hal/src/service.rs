// SPDX-License-Identifier: Apache-2.0

//! The engine shared between binder threads and the modem thread, and the
//! modem thread's loop: wait for LOC on QRTR, attach, read its
//! indications as they arrive, retry failed commands after their
//! back-off, detach and start over when the service leaves (a modem
//! restart).

use crate::gnss::{Callbacks, Gnss};
use gnss_core::{Now, Request};
use qmi::loc::Loc;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long one wait for the LOC service lasts before it starts again.
const SERVICE_WAIT: Duration = Duration::from_secs(60);

/// The clocks the events are stamped with: `CLOCK_BOOTTIME`
/// (`SystemClock.elapsedRealtimeNanos()`) and the wall clock.
pub fn now() -> Now {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: writes one timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    // time_t and c_long are 32 bits on 32-bit Android.
    #[allow(clippy::unnecessary_cast)]
    Now {
        elapsed_realtime_ns: ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64,
        unix_time_ms: unix,
    }
}

/// The engine behind a mutex, plus an eventfd that wakes the modem thread
/// after a binder call (the call may have scheduled a retry, or found the
/// service gone).
pub struct Shared<C: Callbacks + Send> {
    gnss: Mutex<Gnss<qrtr::Socket, C>>,
    wake: OwnedFd,
}

impl<C: Callbacks + Send> Shared<C> {
    pub fn new(gnss: Gnss<qrtr::Socket, C>) -> io::Result<Self> {
        // SAFETY: plain syscall; the result is checked before use.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Shared {
            gnss: Mutex::new(gnss),
            // SAFETY: `fd` is a new descriptor nobody else owns.
            wake: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    fn lock(&self) -> MutexGuard<'_, Gnss<qrtr::Socket, C>> {
        self.gnss.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// An `IGnss` call (blocking LOC requests included).
    pub fn request(&self, r: Request) {
        self.lock().request(r);
        self.wake();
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
            let loc = connect();
            self.lock().attach(loc);
            info!("attached to the modem's LOC service");
            self.serve();
            self.lock().detach();
            warn!("LOC service gone; waiting for it to come back");
        }
    }

    /// Polls the LOC socket until the service leaves.
    fn serve(&self) {
        loop {
            let (fd, due) = {
                let mut g = self.lock();
                if g.is_gone() {
                    return;
                }
                let Some(fd) = g.transport().map(|t| t.as_raw_fd()) else {
                    return;
                };
                (fd, g.retry_due())
            };
            let mut pfds = [fd, self.wake.as_raw_fd()].map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            let timeout = due.map_or(-1, |due| {
                let ms = due.saturating_duration_since(Instant::now()).as_millis();
                // Round up so the retry is due when poll returns.
                (ms + 1).min(i32::MAX as u128) as i32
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
            if pfds[1].revents != 0 {
                self.clear_wake();
            }
            let mut g = self.lock();
            g.process();
            g.retry(Instant::now());
        }
    }
}

/// Waits until LOC is published and connects to it.
fn connect() -> Loc<qrtr::Socket> {
    let mut logged = false;
    loop {
        match Loc::connect(SERVICE_WAIT) {
            Ok(l) => return l,
            Err(e) => {
                if !logged {
                    warn!("waiting for the modem's LOC service: {e}");
                    logged = true;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}
