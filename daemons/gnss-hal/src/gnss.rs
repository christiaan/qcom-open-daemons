// SPDX-License-Identifier: Apache-2.0

//! The service's GNSS engine: gnss-core's state, the LOC client it
//! drives, and the callbacks it feeds. No threads and no binder: the
//! service thread and the binder threads call it under one lock
//! ([`crate::service::Shared`]), and the host tests drive it with a mock
//! LOC service.
//!
//! Callbacks are handed to [`Callbacks::notify`] while the lock is held,
//! in the order gnss-core produced them; the service queues them for a
//! separate thread, so no binder call to the framework is made under the
//! lock.

use gnss_core::driver::{self, Failure};
use gnss_core::{Action, Callback, Event, GnssState, Now, Request};
use qmi::loc::Loc;
use qmi::Transport;
use std::collections::VecDeque;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// How long one LOC request (and Set Operation Mode's outcome) may take.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

/// The first back-off before a failed command is tried again; it doubles
/// up to [`RETRY_MAX`] while the modem keeps refusing.
pub const RETRY_FIRST: Duration = Duration::from_secs(5);
pub const RETRY_MAX: Duration = Duration::from_secs(300);

/// Where the `IGnssCallback` calls go.
pub trait Callbacks {
    fn notify(&self, cb: Callback);
}

/// The service: a queue read by the callback thread.
impl Callbacks for Sender<Callback> {
    fn notify(&self, cb: Callback) {
        // Only fails when the callback thread is gone, i.e. at exit.
        let _ = self.send(cb);
    }
}

pub struct Gnss<T: Transport, C: Callbacks> {
    state: GnssState,
    loc: Option<Loc<T>>,
    cb: C,
    clock: fn() -> Now,
    /// When to apply [`Event::Retry`], while the state wants one.
    retry_at: Option<Instant>,
    backoff: Duration,
    /// When `start()` was called, until the first fix after it (for the
    /// time-to-first-fix log line).
    started: Option<Instant>,
}

impl<T: Transport, C: Callbacks> Gnss<T, C> {
    /// Disconnected and stopped. `clock` stamps every event
    /// (`CLOCK_BOOTTIME` and the wall clock on the phone).
    pub fn new(cb: C, clock: fn() -> Now) -> Self {
        Gnss {
            state: GnssState::new(),
            loc: None,
            cb,
            clock,
            retry_at: None,
            backoff: RETRY_FIRST,
            started: None,
        }
    }

    /// A LOC client connected: registers events and, if the framework
    /// wants a session, starts it.
    pub fn attach(&mut self, loc: Loc<T>) {
        self.loc = Some(loc);
        self.apply(Event::ServiceUp);
        self.drain();
    }

    /// The LOC service left: drops the client and forgets the modem's
    /// session (the framework's wishes are kept for the next attach).
    pub fn detach(&mut self) {
        self.loc = None;
        self.apply(Event::ServiceGone);
    }

    /// True once the attached client saw its service leave.
    pub fn is_gone(&mut self) -> bool {
        self.loc.as_mut().is_some_and(|l| l.client().is_gone())
    }

    /// The attached client's transport (for polling its socket).
    pub fn transport(&mut self) -> Option<&T> {
        self.loc.as_mut().map(|l| l.client().transport())
    }

    /// The LOC session id running on the modem, if any.
    #[cfg(test)]
    pub fn session(&self) -> Option<u8> {
        self.state.session()
    }

    /// An `IGnss` call.
    pub fn request(&mut self, r: Request) {
        // Start/stop and the position mode options (mode, interval,
        // accuracy); no position.
        info!("framework request {r:?}");
        if r == Request::Start && self.started.is_none() {
            self.started = Some(Instant::now());
        }
        if r == Request::Stop {
            self.started = None;
        }
        self.apply(Event::Framework(r));
        self.drain();
    }

    /// Reads what the LOC socket has (without waiting) and applies its
    /// indications.
    pub fn process(&mut self) {
        loop {
            let Some(loc) = self.loc.as_mut() else { return };
            let c = loc.client();
            let next = match c.next_indication(Some(Duration::ZERO)) {
                Ok(Some(m)) => Ok(m),
                // Nothing queued: read one datagram without waiting (an
                // indication is queued by it, anything else dropped).
                Ok(None) => match c.process(Some(Duration::ZERO)) {
                    Ok(true) => continue,
                    Ok(false) => return,
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            };
            match next {
                Ok(m) => self.indication(&m),
                Err(e) => return self.read_error(e),
            }
        }
    }

    /// When the service should call [`Gnss::retry`].
    pub fn retry_due(&self) -> Option<Instant> {
        self.retry_at
    }

    /// Tries a failed command again once its back-off has passed.
    pub fn retry(&mut self, now: Instant) {
        if self.retry_at.is_some_and(|at| now >= at) {
            self.retry_at = None;
            self.backoff = (self.backoff * 2).min(RETRY_MAX);
            self.apply(Event::Retry);
            self.drain();
        }
    }

    /// Applies the indications queued in the client meanwhile (they arrive
    /// while a request waits for its response).
    fn drain(&mut self) {
        loop {
            let Some(loc) = self.loc.as_mut() else { return };
            match loc.client().next_indication(Some(Duration::ZERO)) {
                Ok(Some(m)) => self.indication(&m),
                Ok(None) => return,
                Err(e) => return self.read_error(e),
            }
        }
    }

    fn read_error(&mut self, e: qmi::Error) {
        match e {
            qmi::Error::ServiceGone => self.apply(Event::ServiceGone),
            e => warn!("LOC socket: {e}"),
        }
    }

    fn indication(&mut self, m: &qmi::Message) {
        match Event::from_indication(m) {
            Ok(Some(e)) => self.apply(e),
            Ok(None) => {}
            // The error names TLVs and lengths, never their values.
            Err(e) => warn!("LOC indication 0x{:04x}: {e}", m.msg_id()),
        }
    }

    /// Applies `event` and what follows from it: sends the commands (a
    /// failure skips the rest of its batch and is applied in turn), makes
    /// the callbacks, and schedules a retry if the state wants one.
    fn apply(&mut self, event: Event) {
        let mut queue = VecDeque::from([event]);
        while let Some(e) = queue.pop_front() {
            let actions = self.state.apply(e, (self.clock)());
            let mut failed = false;
            for a in actions {
                match a {
                    Action::Notify(c) => {
                        if matches!(c, Callback::Location(_)) {
                            if let Some(t) = self.started.take() {
                                // Elapsed time only, never the position.
                                info!("first fix {} ms after start", t.elapsed().as_millis());
                            }
                        }
                        if let Callback::SvStatus(list) = &c {
                            static FIRST: std::sync::atomic::AtomicBool =
                                std::sync::atomic::AtomicBool::new(true);
                            if FIRST.swap(false, std::sync::atomic::Ordering::Relaxed) {
                                // Count only.
                                info!("first SV status: {} satellites", list.len());
                            }
                        }
                        self.cb.notify(c)
                    }
                    Action::Send(_) if failed => {}
                    Action::Send(command) => {
                        let Some(loc) = self.loc.as_mut() else {
                            // The state only sends while attached.
                            failed = true;
                            continue;
                        };
                        if let Err(error) = driver::send(loc, &command, COMMAND_TIMEOUT) {
                            // Commands carry session ids, modes and
                            // intervals; no position.
                            warn!("{command:?} failed: {error}");
                            failed = true;
                            queue.push_back(Failure { command, error }.event());
                        }
                    }
                }
            }
        }
        if !self.state.wants_retry() {
            self.retry_at = None;
            self.backoff = RETRY_FIRST;
        } else if self.retry_at.is_none() {
            self.retry_at = Some(Instant::now() + self.backoff);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use gnss_core::aidl::{
        location_flags, sv_flags, GnssConstellationType, GnssPositionMode, GnssStatusValue,
        PositionModeOptions,
    };
    use gnss_core::{CAPABILITIES, EVENTS};
    use qmi::error_code;
    use qmi::loc::{msg, operation_mode, session_status, status, system};

    /// Attached to `mock` and started (session 1).
    fn started(mock: &'static MockLoc, rec: &Recorder) -> Gnss<&'static MockLoc, Recorder> {
        let mut g = gnss(mock, rec);
        g.request(Request::Start);
        assert_eq!(g.session(), Some(1));
        g
    }

    #[test]
    fn registers_on_attach_then_starts_standalone() {
        let mock = MockLoc::leak();
        let rec = Recorder::default();
        let mut g = Gnss::new(rec.clone(), clock);
        g.attach(mock.loc());
        // Nothing wanted yet: only Register Events.
        assert_eq!(mock.sent_ids(), [msg::REGISTER_EVENTS]);
        assert_eq!(mock.sent(0).get::<u64>(0x01), Ok(Some(EVENTS)));
        assert!(rec.take().is_empty());

        g.request(Request::SetPositionMode(PositionModeOptions {
            mode: GnssPositionMode::MsBased,
            min_interval_ms: 500,
            ..Default::default()
        }));
        g.request(Request::Start);
        assert_eq!(
            mock.sent_ids(),
            [msg::REGISTER_EVENTS, msg::SET_OPERATION_MODE, msg::START]
        );
        // MS-based falls back to standalone (no A-GNSS capability).
        assert_eq!(
            mock.sent(1).get::<u32>(0x01),
            Ok(Some(operation_mode::STANDALONE))
        );
        let start = mock.sent(2);
        assert_eq!(start.get::<u8>(0x01), Ok(Some(1)));
        assert_eq!(start.get::<u32>(0x10), Ok(Some(1))); // periodic
        assert_eq!(start.get::<u32>(0x13), Ok(Some(1000))); // at least 1 s
        assert_eq!(
            rec.take(),
            [Callback::Status(GnssStatusValue::SessionBegin)]
        );
        assert_eq!(g.retry_due(), None);
        assert_eq!(CAPABILITIES, gnss_core::aidl::capability::SCHEDULING);
    }

    #[test]
    fn start_before_the_modem_is_up_starts_on_attach() {
        let mock = MockLoc::leak();
        let rec = Recorder::default();
        let mut g: Gnss<&MockLoc, _> = Gnss::new(rec.clone(), clock);
        g.request(Request::Start);
        assert_eq!(g.session(), None);
        g.attach(mock.loc());
        assert_eq!(
            mock.sent_ids(),
            [msg::REGISTER_EVENTS, msg::SET_OPERATION_MODE, msg::START]
        );
        assert_eq!(g.session(), Some(1));
    }

    #[test]
    fn fix_report_becomes_a_location() {
        let mock = MockLoc::leak();
        let rec = Recorder::default();
        let mut g = started(mock, &rec);
        rec.take();
        mock.indicate(msg::POSITION_REPORT, &fix(1, &[5, 12]));
        g.process();
        let got = rec.take();
        let [Callback::Location(l)] = got.as_slice() else {
            panic!("expected one location, got {got:?}");
        };
        let want = location_flags::HAS_LAT_LONG
            | location_flags::HAS_ALTITUDE
            | location_flags::HAS_SPEED
            | location_flags::HAS_BEARING
            | location_flags::HAS_HORIZONTAL_ACCURACY
            | location_flags::HAS_VERTICAL_ACCURACY;
        assert_eq!(l.gnss_location_flags & want, want);
        assert_eq!(*l.latitude_degrees.expose(), FIX_LAT);
        assert_eq!(*l.longitude_degrees.expose(), FIX_LON);
        assert_eq!(*l.altitude_meters.expose(), f64::from(FIX_ALT));
        assert_eq!(l.horizontal_accuracy_meters, 8.0);
        assert_eq!(l.speed_meters_per_sec, 1.5);
        assert_eq!(l.bearing_degrees, 90.0);
        assert_eq!(l.timestamp_millis, FIX_UTC_MS as i64);
        assert_eq!(l.elapsed_realtime.timestamp_ns, NOW.elapsed_realtime_ns);
        // `{:?}` of what reaches the callback thread shows no position.
        let shown = format!("{got:?}");
        assert!(
            !shown.contains("12.5") && !shown.contains("45.25"),
            "{shown}"
        );
    }

    #[test]
    fn sv_info_marks_the_satellites_used_in_the_last_fix() {
        let mock = MockLoc::leak();
        let rec = Recorder::default();
        let mut g = gnss(mock, &rec);
        g.request(Request::StartSvStatus);
        g.request(Request::Start);
        mock.indicate(msg::POSITION_REPORT, &fix(1, &[5]));
        mock.indicate(
            msg::GNSS_SV_INFO,
            &sv_info(&[
                (system::GPS, 5, 45.0, 180.0, 38.5),
                (system::GPS, 12, 10.0, 90.0, 21.0),
                (system::GLONASS, 70, 30.0, 270.0, 30.0),
            ]),
        );
        g.process();
        let got = rec.take();
        let Some(Callback::SvStatus(list)) = got.last() else {
            panic!("expected an SV status last, got {got:?}");
        };
        assert_eq!(list.len(), 3);
        let gps5 = &list[0];
        assert_eq!(gps5.constellation, GnssConstellationType::Gps);
        assert_eq!(gps5.svid, 5);
        assert_eq!(gps5.c_n0_dbhz, 38.5);
        assert_eq!(gps5.elevation_degrees, 45.0);
        assert_eq!(gps5.azimuth_degrees, 180.0);
        assert_ne!(gps5.sv_flag & sv_flags::USED_IN_FIX, 0);
        assert_eq!(list[1].svid, 12);
        assert_eq!(list[1].sv_flag & sv_flags::USED_IN_FIX, 0);
        // GLONASS 65-96 in NMEA numbering is slot 70 - 64 = 6.
        assert_eq!(list[2].constellation, GnssConstellationType::Glonass);
        assert_eq!(list[2].svid, 6);
    }

    #[test]
    fn sv_info_and_nmea_only_when_asked() {
        let mock = MockLoc::leak();
        let rec = Recorder::default();
        let mut g = started(mock, &rec);
        rec.take();
        mock.indicate(
            msg::GNSS_SV_INFO,
            &sv_info(&[(system::GPS, 5, 1.0, 2.0, 3.0)]),
        );
        mock.indicate(msg::NMEA, &nmea(GSV));
        g.process();
        assert!(rec.take().is_empty());

        g.request(Request::StartNmea);
        mock.indicate(msg::NMEA, &nmea(&format!("{GSV}\r\n{GSV}")));
        g.process();
        let got = rec.take();
        assert_eq!(got.len(), 2);
        let Callback::Nmea {
            timestamp_ms,
            sentence,
        } = &got[0]
        else {
            panic!("{got:?}")
        };
        assert_eq!(*timestamp_ms, NOW.unix_time_ms);
        assert_eq!(sentence.expose(), &format!("{GSV}\r\n"));
    }

    #[test]
    fn failed_session_reports_no_fix() {
        let mock = MockLoc::leak();
        let rec = Recorder::default();
        let mut g = started(mock, &rec);
        rec.take();
        // The engine gave up on this fix: no position, a failure status.
        mock.indicate(
            msg::POSITION_REPORT,
            &position_status(1, session_status::GENERAL_FAILURE),
        );
        mock.indicate(
            msg::POSITION_REPORT,
            &position_status(1, session_status::TIMEOUT),
        );
        // A success for a session that isn't ours.
        mock.indicate(msg::POSITION_REPORT, &fix(9, &[]));
        // Undecodable: the mandatory session id is missing.
        mock.indicate(msg::POSITION_REPORT, &[0x01, 4, 0, 0, 0, 0, 0]);
        g.process();
        assert!(rec.take().is_empty());
        // The session keeps running; the next good fix gets through.
        mock.indicate(msg::POSITION_REPORT, &fix(1, &[]));
        g.process();
        assert!(matches!(rec.take()[..], [Callback::Location(_)]));
    }

    #[test]
    fn refused_start_is_retried_after_a_back_off() {
        let mock = MockLoc::leak();
        let rec = Recorder::default();
        let mut g = gnss(mock, &rec);
        mock.fail_once(msg::START, error_code::DEVICE_NOT_READY);
        let before = Instant::now();
        g.request(Request::Start);
        assert_eq!(g.session(), None);
        let due = g.retry_due().expect("a retry is scheduled");
        assert!(due >= before + RETRY_FIRST);

        // Too early: nothing happens.
        g.retry(before);
        assert_eq!(mock.sent_ids().len(), 3);
        g.retry(due);
        // The failed Start may have started session 1: stop it first,
        // then start session 2.
        assert_eq!(
            mock.sent_ids()[3..],
            [msg::STOP, msg::SET_OPERATION_MODE, msg::START]
        );
        assert_eq!(mock.sent(3).get::<u8>(0x01), Ok(Some(1)));
        assert_eq!(mock.sent(5).get::<u8>(0x01), Ok(Some(2)));
        assert_eq!(g.session(), Some(2));
        assert_eq!(g.retry_due(), None);
    }

    #[test]
    fn refused_operation_mode_skips_start_and_backs_off() {
        let mock = MockLoc::leak();
        let rec = Recorder::default();
        let mut g = gnss(mock, &rec);
        mock.set_mode_outcome(status::ENGINE_BUSY);
        g.request(Request::Start);
        assert_eq!(
            mock.sent_ids(),
            [msg::REGISTER_EVENTS, msg::SET_OPERATION_MODE]
        );
        let first = g.retry_due().unwrap();
        let before = Instant::now();
        g.retry(first);
        // Still busy: the next back-off is twice as long.
        let second = g.retry_due().unwrap();
        assert!(second >= before + RETRY_FIRST * 2);
        mock.set_mode_outcome(status::SUCCESS);
        g.retry(second);
        // Sessions 1 and 2 were never started; 3 is.
        assert_eq!(g.session(), Some(3));
        assert_eq!(
            mock.sent_ids()[2..],
            [msg::SET_OPERATION_MODE, msg::SET_OPERATION_MODE, msg::START]
        );
        assert_eq!(g.retry_due(), None);
    }

    #[test]
    fn stop_ends_the_session() {
        let mock = MockLoc::leak();
        let rec = Recorder::default();
        let mut g = started(mock, &rec);
        rec.take();
        g.request(Request::Stop);
        assert_eq!(mock.sent_ids().last(), Some(&msg::STOP));
        assert_eq!(mock.sent(3).get::<u8>(0x01), Ok(Some(1)));
        assert_eq!(rec.take(), [Callback::Status(GnssStatusValue::SessionEnd)]);
        // A late fix of the stopped session isn't reported.
        mock.indicate(msg::POSITION_REPORT, &fix(1, &[]));
        g.process();
        assert!(rec.take().is_empty());
    }

    #[test]
    fn engine_state_is_reported() {
        let mock = MockLoc::leak();
        let rec = Recorder::default();
        let mut g = started(mock, &rec);
        rec.take();
        mock.indicate(msg::ENGINE_STATE, &engine_state(qmi::loc::engine_state::ON));
        g.process();
        assert_eq!(rec.take(), [Callback::Status(GnssStatusValue::EngineOn)]);
    }

    #[test]
    fn modem_restart_restarts_the_session() {
        let mock = MockLoc::leak();
        let rec = Recorder::default();
        let mut g = started(mock, &rec);
        mock.gone();
        g.process();
        assert!(g.is_gone());
        assert_eq!(g.session(), None);
        g.detach();

        let again = MockLoc::leak();
        g.attach(again.loc());
        assert_eq!(
            again.sent_ids(),
            [msg::REGISTER_EVENTS, msg::SET_OPERATION_MODE, msg::START]
        );
        assert_eq!(g.session(), Some(2));
        again.indicate(msg::POSITION_REPORT, &fix(2, &[]));
        g.process();
        assert!(matches!(rec.take().last(), Some(Callback::Location(_))));
    }

    #[test]
    fn indications_queued_during_a_request_are_applied() {
        let mock = MockLoc::leak();
        let rec = Recorder::default();
        let mut g = gnss(mock, &rec);
        // The engine turns on while Start waits for its response.
        mock.indicate_after(
            msg::START,
            msg::ENGINE_STATE,
            engine_state(qmi::loc::engine_state::ON),
        );
        g.request(Request::Start);
        assert_eq!(
            rec.take(),
            [
                Callback::Status(GnssStatusValue::SessionBegin),
                Callback::Status(GnssStatusValue::EngineOn)
            ]
        );
    }
}
