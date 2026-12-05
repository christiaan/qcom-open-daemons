// SPDX-License-Identifier: Apache-2.0

//! The GNSS session and report state an AIDL `IGnss` service runs on.

use crate::aidl::{
    capability, GnssLocation, GnssPositionMode, GnssStatusValue, GnssSvInfo, PositionModeOptions,
};
use crate::{location, nmea, sv, Now};
use qmi::loc::{self, PositionReport, SvInfoReport};
use qmi::{DecodeError, Message, MessageType, Sensitive};

/// `gnssSetCapabilitiesCb` value: the modem schedules periodic fixes
/// itself. No MSB/MSA (no A-GNSS yet), no single shot (always periodic,
/// the framework stops the session), no time injection yet.
pub const CAPABILITIES: i32 = capability::SCHEDULING;

/// The LOC events registered: fixes, satellites, NMEA and engine state.
pub const EVENTS: u64 = loc::event::POSITION_REPORT
    | loc::event::GNSS_SV_INFO
    | loc::event::NMEA
    | loc::event::ENGINE_STATE;

/// The shortest fix interval asked of the modem, in milliseconds (the
/// framework's usual 1 Hz; faster rates are untested on doha's modem).
pub const MIN_INTERVAL_MS: u32 = 1000;

/// How often a Stop for one session is sent before giving up on it.
pub const MAX_STOP_ATTEMPTS: u8 = 3;

/// The `IGnss` calls that change the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    SetPositionMode(PositionModeOptions),
    Start,
    /// Also what `close()` does.
    Stop,
    StartSvStatus,
    StopSvStatus,
    StartNmea,
    StopNmea,
}

/// A LOC request for the service to send (see [`crate::driver`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Register Events with these [`loc::event`] bits.
    RegisterEvents(u64),
    /// Set Operation Mode ([`loc::operation_mode`]); fails unless the
    /// outcome indication reports success.
    SetOperationMode(u32),
    Start(loc::Start),
    /// Stop the session with this id.
    Stop(u8),
}

/// What changed the state.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A call from the framework.
    Framework(Request),
    /// A LOC client connected: at start and after the service came back.
    ServiceUp,
    /// The LOC service left (QRTR `DEL_SERVER`, a modem restart): the
    /// modem's session and event registration are gone with it.
    ServiceGone,
    /// A [`Command`] failed (error response, timeout, or an outcome other
    /// than success); the commands after it in the same batch weren't
    /// sent. See [`GnssState::wants_retry`].
    CommandFailed(Command),
    /// Try again after a [`Event::CommandFailed`]: stop a session that
    /// may still run, start the one the framework wants.
    Retry,
    /// LOC indications.
    Position(PositionReport),
    SvInfo(SvInfoReport),
    Nmea(Sensitive<String>),
    /// [`loc::engine_state`].
    EngineState(u32),
}

impl Event {
    /// The event a LOC indication carries; `Ok(None)` for messages that
    /// aren't indications or that this crate doesn't use.
    pub fn from_indication(m: &Message) -> Result<Option<Event>, DecodeError> {
        if m.msg_type() != MessageType::Indication {
            return Ok(None);
        }
        Ok(Some(match m.msg_id() {
            loc::msg::POSITION_REPORT => Event::Position(PositionReport::parse(m)?),
            loc::msg::GNSS_SV_INFO => Event::SvInfo(SvInfoReport::parse(m)?),
            loc::msg::NMEA => Event::Nmea(loc::parse_nmea(m)?),
            loc::msg::ENGINE_STATE => Event::EngineState(loc::parse_engine_state(m)?),
            _ => return Ok(None),
        }))
    }
}

/// An `IGnssCallback` call to make.
#[derive(Debug, Clone, PartialEq)]
pub enum Callback {
    /// `gnssStatusCb`.
    Status(GnssStatusValue),
    /// `gnssLocationCb`.
    Location(GnssLocation),
    /// `gnssSvStatusCb`.
    SvStatus(Vec<GnssSvInfo>),
    /// `gnssNmeaCb(timestamp, nmea)`: one sentence, `timestamp` in Unix
    /// milliseconds (what `OnNmeaMessageListener` hands to apps).
    Nmea {
        timestamp_ms: i64,
        sentence: Sensitive<String>,
    },
}

/// What to do after an event, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Send(Command),
    Notify(Callback),
}

/// The GNSS state: what the framework asked for, what runs on the modem,
/// and the last fix's satellites. Starts disconnected and stopped.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GnssState {
    options: PositionModeOptions,
    /// The framework called `start()` and not `stop()` since.
    wanted: bool,
    sv_status: bool,
    nmea: bool,
    connected: bool,
    registered: bool,
    /// The LOC session id running on the modem.
    running: Option<u8>,
    last_id: u8,
    /// A session that may still run on the modem although nobody wants
    /// it (its Stop failed, or its Start failed and may have started it),
    /// with the Stops sent for it so far.
    stop_pending: Option<(u8, u8)>,
    /// The last Stop sent, with the Stops sent for that session.
    stop_sent: Option<(u8, u8)>,
    /// LOC ids of the satellites in the last fix.
    used: Vec<u16>,
}

impl GnssState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The LOC session id running on the modem, if any.
    pub fn session(&self) -> Option<u8> {
        self.running
    }

    /// A command failed on a connected service, and either the framework
    /// wants a session that doesn't run or a session may run that nobody
    /// wants. The service applies [`Event::Retry`] after a back-off (the
    /// state never retries by itself, so a modem that keeps refusing
    /// can't cause a request loop; a Stop is given up after
    /// [`MAX_STOP_ATTEMPTS`]).
    pub fn wants_retry(&self) -> bool {
        self.connected && (self.stop_pending.is_some() || (self.wanted && self.running.is_none()))
    }

    /// Applies `event`, received at `now`, and returns what to send and
    /// call, in order.
    pub fn apply(&mut self, event: Event, now: Now) -> Vec<Action> {
        let mut out = Vec::new();
        match event {
            Event::Framework(r) => self.request(r, &mut out),
            Event::ServiceUp => {
                self.forget_modem();
                self.connected = true;
                if self.wanted {
                    self.bring_up(&mut out);
                } else {
                    self.register(&mut out);
                }
            }
            Event::ServiceGone => {
                self.forget_modem();
                self.connected = false;
            }
            Event::CommandFailed(c) => {
                match c {
                    Command::RegisterEvents(_) => self.registered = false,
                    Command::Start(req) => self.stop_pending = Some((req.session_id, 0)),
                    Command::Stop(id) => {
                        self.stop_pending = self
                            .stop_sent
                            .filter(|&(i, n)| i == id && n < MAX_STOP_ATTEMPTS);
                    }
                    Command::SetOperationMode(_) => {}
                }
                // Whatever failed, the batch's Start (always last) wasn't
                // confirmed.
                self.running = None;
            }
            Event::Retry => {
                if self.connected {
                    self.flush_stop(&mut out);
                    if self.wanted && self.running.is_none() {
                        self.bring_up(&mut out);
                    }
                }
            }
            Event::Position(p) => {
                if self.wanted && self.running == Some(p.session_id) {
                    self.used = p.satellites_used.clone();
                    if let Some(l) = location::gnss_location(&p, now) {
                        out.push(Action::Notify(Callback::Location(l)));
                    }
                }
            }
            Event::SvInfo(r) => {
                if self.sv_status && self.wanted && self.running.is_some() {
                    let list = sv::gnss_sv_infos(&r, &self.used, now.elapsed_realtime_ns);
                    out.push(Action::Notify(Callback::SvStatus(list)));
                }
            }
            Event::Nmea(text) => {
                if self.nmea && self.wanted && self.running.is_some() {
                    out.extend(nmea::sentences(&text).into_iter().map(|sentence| {
                        Action::Notify(Callback::Nmea {
                            timestamp_ms: now.unix_time_ms,
                            sentence,
                        })
                    }));
                }
            }
            Event::EngineState(s) => {
                let v = match s {
                    loc::engine_state::ON => Some(GnssStatusValue::EngineOn),
                    loc::engine_state::OFF => Some(GnssStatusValue::EngineOff),
                    _ => None,
                };
                out.extend(v.map(|v| Action::Notify(Callback::Status(v))));
            }
        }
        out
    }

    fn request(&mut self, r: Request, out: &mut Vec<Action>) {
        match r {
            Request::SetPositionMode(o) => {
                if o == self.options {
                    return;
                }
                self.options = o;
                // A running session picks up the new interval on restart.
                if let Some(id) = self.running.take() {
                    self.send_stop(id, out);
                    self.bring_up(out);
                }
            }
            Request::Start => {
                if self.wanted {
                    return;
                }
                self.wanted = true;
                out.push(Action::Notify(Callback::Status(
                    GnssStatusValue::SessionBegin,
                )));
                if self.connected {
                    self.bring_up(out);
                }
            }
            Request::Stop => {
                if !self.wanted {
                    return;
                }
                self.wanted = false;
                if let Some(id) = self.running.take() {
                    self.send_stop(id, out);
                }
                self.used.clear();
                out.push(Action::Notify(Callback::Status(
                    GnssStatusValue::SessionEnd,
                )));
            }
            Request::StartSvStatus => self.sv_status = true,
            Request::StopSvStatus => self.sv_status = false,
            Request::StartNmea => self.nmea = true,
            Request::StopNmea => self.nmea = false,
        }
    }

    fn register(&mut self, out: &mut Vec<Action>) {
        if !self.registered {
            self.registered = true;
            out.push(Action::Send(Command::RegisterEvents(EVENTS)));
        }
    }

    /// The modem's session, registration and pending stops are gone (or
    /// about to be: a fresh client after the service came back).
    fn forget_modem(&mut self) {
        self.registered = false;
        self.running = None;
        self.stop_pending = None;
        self.stop_sent = None;
        self.used.clear();
    }

    fn send_stop(&mut self, id: u8, out: &mut Vec<Action>) {
        let before = match self.stop_pending.take() {
            Some((i, n)) if i == id => n,
            _ => 0,
        };
        self.stop_sent = Some((id, before + 1));
        out.push(Action::Send(Command::Stop(id)));
    }

    fn flush_stop(&mut self, out: &mut Vec<Action>) {
        if let Some((id, _)) = self.stop_pending {
            self.send_stop(id, out);
        }
    }

    /// Stops a session that may still run, registers if needed, sets the
    /// operation mode and starts a session with a new id. Only while
    /// connected.
    fn bring_up(&mut self, out: &mut Vec<Action>) {
        self.flush_stop(out);
        self.register(out);
        out.push(Action::Send(Command::SetOperationMode(operation_mode(
            self.options.mode,
        ))));
        self.last_id = self.last_id.checked_add(1).unwrap_or(1);
        self.running = Some(self.last_id);
        self.used.clear();
        out.push(Action::Send(Command::Start(start_request(
            self.last_id,
            &self.options,
        ))));
    }
}

/// The LOC operation mode for an AIDL position mode: standalone for all
/// of them until A-GNSS (SUPL, XTRA) is supported; the AIDL allows a HAL
/// without the MSB capability to do this.
pub fn operation_mode(_mode: GnssPositionMode) -> u32 {
    loc::operation_mode::STANDALONE
}

/// The LOC Start request for `options`: periodic (see [`CAPABILITIES`]),
/// no intermediate reports (only final fixes reach Android), the
/// framework's interval but at least [`MIN_INTERVAL_MS`].
/// `preferredAccuracyMeters`, `preferredTimeMs` and `lowPowerMode` have no
/// LOC Start TLV in libqmi's definition and are ignored.
pub fn start_request(session_id: u8, options: &PositionModeOptions) -> loc::Start {
    loc::Start {
        session_id,
        recurrence: Some(loc::recurrence::PERIODIC),
        intermediate_reports: Some(loc::intermediate_report::DISABLE),
        min_interval_ms: Some(
            u32::try_from(options.min_interval_ms)
                .map_or(MIN_INTERVAL_MS, |v| v.max(MIN_INTERVAL_MS)),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aidl::{location_flags, sv_flags};
    use qmi::loc::{session_status, sv_valid, system, SvInfo};
    use qmi::TlvWriter;

    const NOW: Now = Now {
        elapsed_realtime_ns: 1_000,
        unix_time_ms: 1_700_000_000_000,
    };

    fn fw(r: Request) -> Event {
        Event::Framework(r)
    }

    fn sends(a: &[Action]) -> Vec<Command> {
        a.iter()
            .filter_map(|a| match a {
                Action::Send(c) => Some(*c),
                _ => None,
            })
            .collect()
    }

    fn notifies(a: &[Action]) -> Vec<Callback> {
        a.iter()
            .filter_map(|a| match a {
                Action::Notify(c) => Some(c.clone()),
                _ => None,
            })
            .collect()
    }

    fn start(id: u8, interval: u32) -> Command {
        Command::Start(loc::Start {
            session_id: id,
            recurrence: Some(loc::recurrence::PERIODIC),
            intermediate_reports: Some(loc::intermediate_report::DISABLE),
            min_interval_ms: Some(interval),
        })
    }

    const OP: Command = Command::SetOperationMode(loc::operation_mode::STANDALONE);
    const REG: Command = Command::RegisterEvents(EVENTS);

    /// A made-up fix at (0.5, 0.25) for session `id`, not a real place.
    fn fix(id: u8, used: &[u16]) -> Event {
        Event::Position(PositionReport {
            session_status: session_status::SUCCESS,
            session_id: id,
            latitude: Some(Sensitive::new(0.5)),
            longitude: Some(Sensitive::new(0.25)),
            horizontal_uncertainty_m: Some(8.0),
            satellites_used: used.to_vec(),
            ..Default::default()
        })
    }

    fn svs(ids: &[u16]) -> Event {
        Event::SvInfo(SvInfoReport {
            altitude_assumed: false,
            satellites: ids
                .iter()
                .map(|&id| SvInfo {
                    valid: sv_valid::SYSTEM | sv_valid::GNSS_SVID | sv_valid::SNR,
                    system: system::GPS,
                    sv_id: id,
                    health: 1,
                    status: loc::sv_status::TRACK,
                    nav_data: 0,
                    elevation_deg: 0.0,
                    azimuth_deg: 0.0,
                    snr_dbhz: 30.0,
                })
                .collect(),
        })
    }

    /// Connected, started with SV status and NMEA on: session 1.
    fn running() -> GnssState {
        let mut s = GnssState::new();
        s.apply(Event::ServiceUp, NOW);
        s.apply(fw(Request::StartSvStatus), NOW);
        s.apply(fw(Request::StartNmea), NOW);
        let a = s.apply(fw(Request::Start), NOW);
        assert_eq!(sends(&a), [OP, start(1, 1000)]);
        s
    }

    #[test]
    fn start_stop() {
        let mut s = GnssState::new();
        assert_eq!(sends(&s.apply(Event::ServiceUp, NOW)), [REG]);
        let o = PositionModeOptions {
            min_interval_ms: 5000,
            ..Default::default()
        };
        assert!(s.apply(fw(Request::SetPositionMode(o)), NOW).is_empty());
        let a = s.apply(fw(Request::Start), NOW);
        assert_eq!(
            a,
            [
                Action::Notify(Callback::Status(GnssStatusValue::SessionBegin)),
                Action::Send(OP),
                Action::Send(start(1, 5000)),
            ]
        );
        assert_eq!(s.session(), Some(1));
        // A second start changes nothing.
        assert!(s.apply(fw(Request::Start), NOW).is_empty());
        let a = s.apply(fw(Request::Stop), NOW);
        assert_eq!(
            a,
            [
                Action::Send(Command::Stop(1)),
                Action::Notify(Callback::Status(GnssStatusValue::SessionEnd)),
            ]
        );
        assert!(s.apply(fw(Request::Stop), NOW).is_empty());
        // The next session gets a new id.
        assert_eq!(
            sends(&s.apply(fw(Request::Start), NOW)),
            [OP, start(2, 5000)]
        );
    }

    #[test]
    fn interval_and_mode() {
        let mut o = PositionModeOptions {
            mode: GnssPositionMode::MsBased,
            min_interval_ms: 200,
            ..Default::default()
        };
        assert_eq!(start_request(1, &o).min_interval_ms, Some(1000));
        o.min_interval_ms = -1;
        assert_eq!(start_request(1, &o).min_interval_ms, Some(1000));
        o.min_interval_ms = 60_000;
        assert_eq!(start_request(1, &o).min_interval_ms, Some(60_000));
        assert_eq!(operation_mode(o.mode), loc::operation_mode::STANDALONE);
        // Session ids wrap from 255 to 1, never 0.
        let mut s = GnssState {
            last_id: 255,
            connected: true,
            registered: true,
            ..Default::default()
        };
        assert_eq!(sends(&s.apply(fw(Request::Start), NOW))[1], start(1, 1000));
    }

    #[test]
    fn mode_change_restarts() {
        let mut s = running();
        let o = PositionModeOptions {
            min_interval_ms: 10_000,
            ..Default::default()
        };
        let a = s.apply(fw(Request::SetPositionMode(o)), NOW);
        assert_eq!(sends(&a), [Command::Stop(1), OP, start(2, 10_000)]);
        // The same options again: no restart.
        assert!(s.apply(fw(Request::SetPositionMode(o)), NOW).is_empty());
        assert!(notifies(&a).is_empty());
        // Reports of the old session are dropped.
        assert!(s.apply(fix(1, &[]), NOW).is_empty());
        assert_eq!(s.apply(fix(2, &[]), NOW).len(), 1);
    }

    #[test]
    fn start_before_service() {
        let mut s = GnssState::new();
        let a = s.apply(fw(Request::Start), NOW);
        assert_eq!(
            a,
            [Action::Notify(Callback::Status(
                GnssStatusValue::SessionBegin
            ))]
        );
        assert_eq!(s.session(), None);
        assert_eq!(
            sends(&s.apply(Event::ServiceUp, NOW)),
            [REG, OP, start(1, 1000)]
        );
    }

    #[test]
    fn service_restart_recovers() {
        let mut s = running();
        s.apply(fix(1, &[5]), NOW);
        assert!(s.apply(Event::ServiceGone, NOW).is_empty());
        assert_eq!(s.session(), None);
        assert!(!s.wants_retry());
        // Nothing reaches Android while the service is away.
        assert!(s.apply(fix(1, &[5]), NOW).is_empty());
        assert!(s.apply(svs(&[5]), NOW).is_empty());
        let a = s.apply(Event::ServiceUp, NOW);
        assert_eq!(sends(&a), [REG, OP, start(2, 1000)]);
        assert!(notifies(&a).is_empty());
        // The old fix's satellites aren't "used" in the new session.
        let a = s.apply(svs(&[5]), NOW);
        let Callback::SvStatus(l) = &notifies(&a)[0] else {
            panic!("{a:?}")
        };
        assert_eq!(l[0].sv_flag & sv_flags::USED_IN_FIX, 0);
        // Stopped while the service is away: only re-register when it's
        // back.
        s.apply(Event::ServiceGone, NOW);
        let a = s.apply(fw(Request::Stop), NOW);
        assert!(sends(&a).is_empty());
        assert_eq!(sends(&s.apply(Event::ServiceUp, NOW)), [REG]);
    }

    #[test]
    fn failure_and_retry() {
        let mut s = running();
        // Set Operation Mode failed: Start wasn't sent.
        assert!(s.apply(Event::CommandFailed(OP), NOW).is_empty());
        assert!(s.wants_retry());
        assert!(s.apply(fix(1, &[]), NOW).is_empty());
        assert_eq!(sends(&s.apply(Event::Retry, NOW)), [OP, start(2, 1000)]);
        assert!(!s.wants_retry());
        assert!(s.apply(Event::Retry, NOW).is_empty());

        // Register Events failed: registered again with the retry.
        s.apply(Event::CommandFailed(REG), NOW);
        assert_eq!(
            sends(&s.apply(Event::Retry, NOW)),
            [REG, OP, start(3, 1000)]
        );
        // A failed Start may have started the session: once stopped, the
        // retry stops it, at most MAX_STOP_ATTEMPTS times.
        s.apply(Event::CommandFailed(start(3, 1000)), NOW);
        s.apply(fw(Request::Stop), NOW);
        for _ in 0..MAX_STOP_ATTEMPTS {
            assert!(s.wants_retry());
            assert_eq!(sends(&s.apply(Event::Retry, NOW)), [Command::Stop(3)]);
            s.apply(Event::CommandFailed(Command::Stop(3)), NOW);
        }
        assert!(!s.wants_retry());
        assert!(s.apply(Event::Retry, NOW).is_empty());
    }

    #[test]
    fn failed_stop_is_retried() {
        let mut s = running();
        let a = s.apply(fw(Request::Stop), NOW);
        assert_eq!(sends(&a), [Command::Stop(1)]);
        s.apply(Event::CommandFailed(Command::Stop(1)), NOW);
        assert!(s.wants_retry());
        // Started again before the retry: the old session is stopped
        // first, in the same batch.
        assert_eq!(
            sends(&s.apply(fw(Request::Start), NOW)),
            [Command::Stop(1), OP, start(2, 1000)]
        );
        assert!(!s.wants_retry());
        // A failed Stop during a mode change: the retry stops the old
        // session and starts the new one.
        let o = PositionModeOptions {
            min_interval_ms: 2000,
            ..Default::default()
        };
        s.apply(fw(Request::SetPositionMode(o)), NOW);
        s.apply(Event::CommandFailed(Command::Stop(2)), NOW);
        assert_eq!(
            sends(&s.apply(Event::Retry, NOW)),
            [Command::Stop(2), OP, start(4, 2000)]
        );
        // The service went away: nothing left to stop.
        s.apply(Event::CommandFailed(Command::Stop(2)), NOW);
        s.apply(Event::ServiceGone, NOW);
        s.apply(fw(Request::Stop), NOW);
        assert_eq!(sends(&s.apply(Event::ServiceUp, NOW)), [REG]);
        assert!(!s.wants_retry());
    }

    #[test]
    fn reports() {
        let mut s = running();
        let a = s.apply(fix(1, &[3, 5]), NOW);
        let [Action::Notify(Callback::Location(l))] = a.as_slice() else {
            panic!("{a:?}")
        };
        assert_eq!(
            l.gnss_location_flags,
            location_flags::HAS_LAT_LONG | location_flags::HAS_HORIZONTAL_ACCURACY
        );
        assert!(!format!("{a:?}").contains("0.25"));
        // A report without a fix: nothing for Android, but its (empty)
        // satellite list replaces the last one.
        let mut p = PositionReport {
            session_status: session_status::IN_PROGRESS,
            session_id: 1,
            satellites_used: vec![9],
            ..Default::default()
        };
        assert!(s.apply(Event::Position(p.clone()), NOW).is_empty());
        let a = s.apply(svs(&[5, 9]), NOW);
        let [Action::Notify(Callback::SvStatus(l))] = a.as_slice() else {
            panic!("{a:?}")
        };
        assert_eq!((l[0].sv_flag, l[1].sv_flag), (0, sv_flags::USED_IN_FIX));
        // Another session's reports are dropped.
        p.session_id = 7;
        p.session_status = session_status::SUCCESS;
        assert!(s.apply(Event::Position(p), NOW).is_empty());

        let gsv = "$GPGSV,1,1,00*79\r\n";
        let a = s.apply(Event::Nmea(Sensitive::new(gsv.repeat(2))), NOW);
        assert_eq!(a.len(), 2);
        assert_eq!(
            a[0],
            Action::Notify(Callback::Nmea {
                timestamp_ms: NOW.unix_time_ms,
                sentence: Sensitive::new(gsv.to_string())
            })
        );

        // Streams off: no SV or NMEA callbacks, fixes still.
        s.apply(fw(Request::StopSvStatus), NOW);
        s.apply(fw(Request::StopNmea), NOW);
        assert!(s.apply(svs(&[5]), NOW).is_empty());
        assert!(s
            .apply(Event::Nmea(Sensitive::new(gsv.into())), NOW)
            .is_empty());
        assert_eq!(s.apply(fix(1, &[]), NOW).len(), 1);

        // Stopped: nothing at all, engine state still.
        s.apply(fw(Request::StartSvStatus), NOW);
        s.apply(fw(Request::Stop), NOW);
        assert!(s.apply(fix(1, &[]), NOW).is_empty());
        assert!(s.apply(svs(&[5]), NOW).is_empty());
        assert_eq!(
            s.apply(Event::EngineState(loc::engine_state::OFF), NOW),
            [Action::Notify(Callback::Status(GnssStatusValue::EngineOff))]
        );
        assert!(s.apply(Event::EngineState(9), NOW).is_empty());
    }

    #[test]
    fn from_indications() {
        use qmi::loc::msg;
        let ind = |id, tlvs: Vec<u8>| Message::new(MessageType::Indication, 0, id, tlvs).unwrap();
        let m = ind(msg::ENGINE_STATE, vec![0x01, 4, 0, 1, 0, 0, 0]);
        assert_eq!(
            Event::from_indication(&m),
            Ok(Some(Event::EngineState(loc::engine_state::ON)))
        );
        let mut w = TlvWriter::new();
        w.put(0x01, &session_status::SUCCESS)
            .put(0x02, &1u8)
            .put(0x10, &0.5f64)
            .put(0x11, &0.25f64);
        let m = ind(msg::POSITION_REPORT, w.finish().unwrap());
        let Ok(Some(Event::Position(p))) = Event::from_indication(&m) else {
            panic!()
        };
        assert!(p.has_fix());
        let m = ind(msg::NMEA, [&[0x01, 6, 0][..], b"$GPXX\0"].concat());
        assert!(matches!(
            Event::from_indication(&m),
            Ok(Some(Event::Nmea(_)))
        ));
        let m = ind(msg::GNSS_SV_INFO, vec![0x01, 1, 0, 0]);
        assert!(matches!(
            Event::from_indication(&m),
            Ok(Some(Event::SvInfo(_)))
        ));
        // Set Operation Mode's outcome is the driver's business.
        let m = ind(msg::SET_OPERATION_MODE, vec![0x01, 4, 0, 0, 0, 0, 0]);
        assert_eq!(Event::from_indication(&m), Ok(None));
        let m = Message::new(MessageType::Response, 1, msg::NMEA, vec![]).unwrap();
        assert_eq!(Event::from_indication(&m), Ok(None));
        let m = ind(msg::ENGINE_STATE, vec![]);
        assert_eq!(
            Event::from_indication(&m),
            Err(DecodeError::MissingTlv(0x01))
        );
    }
}
