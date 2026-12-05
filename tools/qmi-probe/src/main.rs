// SPDX-License-Identifier: Apache-2.0

//! qmi-probe: talks to the modem's QMI services over QRTR with the `qmi`
//! crate's typed clients and prints what a RIL and a GNSS HAL would need.
//!
//! It never prints an IMEI, ICCID, IMSI, phone number, SMS, cell id or
//! position: ids are reported as present/absent with their length, cell
//! location as present/absent, NMEA and position reports only as counts.
//!
//! ```text
//! qmi-probe [-t MS] list            QRTR services (all nodes)
//! qmi-probe [-t MS] info            DMS revision, ids (redacted), operating
//!                                   mode; UIM card status; NAS serving
//!                                   system and signal
//! qmi-probe [-t MS] watch SECONDS   NAS and UIM indications, summarized
//! qmi-probe [-t MS] radio on|off    DMS operating mode online / low-power
//! qmi-probe [-t MS] gnss SECONDS [--mode standalone|default|keep]
//!                                   LOC session; counts NMEA sentences,
//!                                   satellites and fixes
//! ```
//!
//! `-t` is the per-request timeout in milliseconds (default 5000).

mod nmea;
mod report;

#[cfg(any(target_os = "linux", target_os = "android"))]
fn main() {
    match probe::run(std::env::args().skip(1).collect()) {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(e) => {
            eprintln!("qmi-probe: {e}");
            std::process::exit(2);
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn main() {
    eprintln!("qmi-probe runs on Linux and Android only");
    std::process::exit(2);
}

/// Command line, parsed.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    List,
    Info,
    Watch { seconds: u64 },
    Radio { on: bool },
    Gnss { seconds: u64, mode: GnssMode },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GnssMode {
    Standalone,
    Default,
    /// Don't send Set Operation Mode.
    Keep,
}

pub const USAGE: &str = "usage: qmi-probe [-t MS] list | info | watch SECONDS | radio on|off | \
                         gnss SECONDS [--mode standalone|default|keep]";

/// Parses the arguments: `(per-request timeout in ms, command)`.
pub fn parse_args(args: &[String]) -> Result<(u64, Command), String> {
    let mut timeout_ms = 5000;
    let mut rest: Vec<&str> = Vec::new();
    let mut it = args.iter().map(String::as_str);
    let mut mode = GnssMode::Standalone;
    let mut mode_given = false;
    while let Some(a) = it.next() {
        match a {
            "-t" => {
                timeout_ms = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .filter(|&v| v > 0)
                    .ok_or("-t needs a positive number of milliseconds")?;
            }
            "--mode" => {
                mode_given = true;
                mode = match it.next() {
                    Some("standalone") => GnssMode::Standalone,
                    Some("default") => GnssMode::Default,
                    Some("keep") => GnssMode::Keep,
                    _ => return Err("--mode takes standalone, default or keep".into()),
                };
            }
            _ => rest.push(a),
        }
    }
    let seconds = |v: Option<&&str>| -> Result<u64, String> {
        v.and_then(|s| s.parse().ok())
            .filter(|&s| s > 0 && s <= 3600)
            .ok_or_else(|| "SECONDS must be 1..3600".to_string())
    };
    let cmd = match rest.as_slice() {
        ["list"] => Command::List,
        ["info"] => Command::Info,
        ["watch", s] => Command::Watch {
            seconds: seconds(Some(s))?,
        },
        ["radio", "on"] => Command::Radio { on: true },
        ["radio", "off"] => Command::Radio { on: false },
        ["gnss", s] => Command::Gnss {
            seconds: seconds(Some(s))?,
            mode,
        },
        _ => return Err(USAGE.into()),
    };
    if mode_given && !matches!(cmd, Command::Gnss { .. }) {
        return Err("--mode is for gnss only".into());
    }
    Ok((timeout_ms, cmd))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod probe {
    use crate::nmea::NmeaCounts;
    use crate::report::*;
    use crate::{Command, GnssMode};
    use qmi::{dms, loc, nas, service, uim};
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    /// Returns whether every step succeeded.
    pub fn run(args: Vec<String>) -> Result<bool, String> {
        let (ms, cmd) = crate::parse_args(&args)?;
        let t = Duration::from_millis(ms);
        Ok(match cmd {
            Command::List => list(t),
            Command::Info => info(t),
            Command::Watch { seconds } => watch(t, Duration::from_secs(seconds)),
            Command::Radio { on } => radio(t, on),
            Command::Gnss { seconds, mode } => gnss(t, Duration::from_secs(seconds), mode),
        })
    }

    /// Prints `tag  error: e` for a failed step and returns false.
    fn fail(tag: &str, what: &str, e: impl std::fmt::Display) -> bool {
        println!("{tag}  {what}: error: {e}");
        false
    }

    fn list(t: Duration) -> bool {
        let mut recs = match qrtr::lookup(0, 0, t) {
            Ok(r) => r,
            Err(e) => return fail("QRTR", "lookup", e),
        };
        recs.sort_by_key(|r| (r.node, r.service, r.instance));
        println!("QRTR  {} services", recs.len());
        for r in recs {
            println!(
                "QRTR  node {:>2} port {:>5} service {:>4} {:<12} version {} instance {}",
                r.node,
                r.port,
                r.service,
                service::name(r.service).unwrap_or("?"),
                r.version(),
                r.instance_id()
            );
        }
        true
    }

    fn info(t: Duration) -> bool {
        let mut ok = true;
        match dms::Dms::connect(t) {
            Err(e) => ok = fail("DMS ", "connect", e),
            Ok(mut d) => {
                match d.revision(t) {
                    Ok(r) => println!("DMS   revision: {}", printable(&r)),
                    Err(e) => ok &= fail("DMS ", "revision", e),
                }
                match d.ids(t) {
                    Ok(ids) => println!("DMS   ids: {}", describe_ids(&ids)),
                    Err(e) => ok &= fail("DMS ", "ids", e),
                }
                match d.operating_mode(t) {
                    Ok(m) => println!("DMS   operating mode: {}", describe_mode(&m)),
                    Err(e) => ok &= fail("DMS ", "operating mode", e),
                }
            }
        }
        match uim::Uim::connect(t) {
            Err(e) => ok = fail("UIM ", "connect", e),
            Ok(mut u) => match u.card_status(t) {
                Ok(cs) => {
                    for line in describe_card_status(&cs) {
                        println!("UIM   {line}");
                    }
                }
                Err(e) => ok &= fail("UIM ", "card status", e),
            },
        }
        match nas::Nas::connect(t) {
            Err(e) => ok = fail("NAS ", "connect", e),
            Ok(mut n) => {
                match n.serving_system(t) {
                    Ok(ss) => println!("NAS   serving system: {}", describe_serving(&ss)),
                    Err(e) => ok &= fail("NAS ", "serving system", e),
                }
                match n.signal_info(t) {
                    Ok(s) => println!("NAS   signal: {}", describe_signal(&s)),
                    Err(e) => ok &= fail("NAS ", "signal", e),
                }
            }
        }
        ok
    }

    fn radio(t: Duration, on: bool) -> bool {
        let mode = if on {
            dms::operating_mode::ONLINE
        } else {
            dms::operating_mode::LOW_POWER
        };
        let mut d = match dms::Dms::connect(t) {
            Ok(d) => d,
            Err(e) => return fail("DMS ", "connect", e),
        };
        if let Err(e) = d.set_operating_mode(mode, t) {
            return fail("DMS ", "set operating mode", e);
        }
        match d.operating_mode(t) {
            Ok(m) => {
                println!("DMS   operating mode: {}", describe_mode(&m));
                true
            }
            Err(e) => fail("DMS ", "operating mode", e),
        }
    }

    /// NAS and UIM indications for `dur`, one thread per service.
    fn watch(t: Duration, dur: Duration) -> bool {
        let end = Instant::now() + dur;
        let nas = std::thread::spawn(move || -> bool {
            let mut n = match nas::Nas::connect(t) {
                Ok(n) => n,
                Err(e) => return fail("NAS ", "connect", e),
            };
            // Without thresholds the modem sends no Signal Info
            // indications. Every 10 dB, so a reading shows now and then.
            let th = nas::SignalThresholds {
                rssi: vec![-110, -100, -90, -80, -70, -60],
                rsrq: vec![],
                rsrp: vec![-130, -120, -110, -100, -90, -80, -70],
            };
            if let Err(e) = n.config_signal_info(&th, t) {
                // Not fatal: serving system indications still come.
                fail("NAS ", "config signal info", e);
            }
            let reg = nas::IndicationRegistration {
                serving_system: Some(true),
                signal_info: Some(true),
                ..Default::default()
            };
            if let Err(e) = n.register_indications(&reg, t) {
                return fail("NAS ", "register indications", e);
            }
            println!("NAS   registered for serving system and signal indications");
            drain(n.client(), end, "NAS ", |m| match m.msg_id() {
                nas::msg::SERVING_SYSTEM => nas::ServingSystem::parse(m)
                    .map(|s| format!("serving system: {}", describe_serving(&s))),
                nas::msg::SIGNAL_INFO => {
                    nas::SignalInfo::parse(m).map(|s| format!("signal: {}", describe_signal(&s)))
                }
                id => Ok(format!("indication {id:#06x}")),
            })
        });
        let uim = std::thread::spawn(move || -> bool {
            let mut u = match uim::Uim::connect(t) {
                Ok(u) => u,
                Err(e) => return fail("UIM ", "connect", e),
            };
            match u.register_events(uim::event::CARD_STATUS, t) {
                Ok(m) => println!("UIM   registered for card status (mask {m:?})"),
                Err(e) => return fail("UIM ", "register events", e),
            }
            drain(u.client(), end, "UIM ", |m| match m.msg_id() {
                uim::msg::CARD_STATUS => uim::CardStatus::parse(m)
                    .map(|cs| format!("card status: {}", describe_card_status(&cs).join("; "))),
                id => Ok(format!("indication {id:#06x}")),
            })
        });
        let a = nas.join().unwrap_or(false);
        let b = uim.join().unwrap_or(false);
        a && b
    }

    /// Prints each indication through `show` until `end`.
    fn drain<T: qmi::Transport>(
        c: &mut qmi::Client<T>,
        end: Instant,
        tag: &str,
        show: impl Fn(&qmi::Message) -> Result<String, qmi::DecodeError>,
    ) -> bool {
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            match c.next_indication(Some(left)) {
                Ok(None) => return true,
                Ok(Some(m)) => match show(&m) {
                    Ok(s) => println!("{tag}  {s}"),
                    Err(e) => println!("{tag}  indication {:#06x}: decode error: {e}", m.msg_id()),
                },
                Err(e) => return fail(tag, "receive", e),
            }
        }
    }

    const SESSION: u8 = 1;

    fn gnss(t: Duration, dur: Duration, mode: GnssMode) -> bool {
        let mut l = match loc::Loc::connect(t) {
            Ok(l) => l,
            Err(e) => return fail("LOC ", "connect", e),
        };
        let mask = loc::event::POSITION_REPORT
            | loc::event::GNSS_SV_INFO
            | loc::event::NMEA
            | loc::event::ENGINE_STATE;
        if let Err(e) = l.register_events(mask, t) {
            return fail("LOC ", "register events", e);
        }
        println!("LOC   registered for position, SV info, NMEA and engine state");
        let op = match mode {
            GnssMode::Standalone => Some(("standalone", loc::operation_mode::STANDALONE)),
            GnssMode::Default => Some(("default", loc::operation_mode::DEFAULT)),
            GnssMode::Keep => None,
        };
        if let Some((name, m)) = op {
            // A mode the engine refused: don't start a session in
            // whatever mode it is in (default may use the network).
            match l.set_operation_mode(m, t) {
                Ok(loc::status::SUCCESS) => println!("LOC   operation mode {name}: success"),
                Ok(s) => {
                    return fail("LOC ", &format!("operation mode {name}"), loc_status(s));
                }
                Err(e) => return fail("LOC ", "set operation mode", e),
            }
        }
        let start = loc::Start {
            session_id: SESSION,
            recurrence: Some(loc::recurrence::PERIODIC),
            intermediate_reports: Some(loc::intermediate_report::ENABLE),
            min_interval_ms: Some(1000),
        };
        if let Err(e) = l.start(&start, t) {
            return fail("LOC ", "start", e);
        }
        let t0 = Instant::now();
        println!(
            "LOC   session {SESSION} started, counting for {} s",
            dur.as_secs()
        );

        let mut g = GnssCounts::default();
        let mut ok = true;
        let end = t0 + dur;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match l.client().next_indication(Some(left)) {
                Ok(None) => break,
                Ok(Some(m)) => g.add(&m, t0.elapsed()),
                Err(e) => {
                    ok = fail("LOC ", "receive", e);
                    break;
                }
            }
        }
        // Stop even after a receive error, so the engine doesn't keep
        // running; only pointless once the service is gone.
        if !l.client().is_gone() {
            match l.stop(SESSION, t) {
                Ok(()) => println!("LOC   session stopped"),
                Err(e) => ok = fail("LOC ", "stop", e),
            }
        }
        for line in g.lines() {
            println!("LOC   {line}");
        }
        ok
    }

    fn loc_status(s: u32) -> String {
        let n = match s {
            loc::status::SUCCESS => "success",
            loc::status::GENERAL_FAILURE => "general-failure",
            loc::status::UNSUPPORTED => "unsupported",
            loc::status::INVALID_PARAMETER => "invalid-parameter",
            loc::status::ENGINE_BUSY => "engine-busy",
            loc::status::PHONE_OFFLINE => "phone-offline",
            loc::status::TIMEOUT => "timeout",
            _ => "?",
        };
        format!("{n} ({s})")
    }

    /// What `gnss` keeps: counts and maxima only.
    #[derive(Default)]
    struct GnssCounts {
        nmea_indications: u64,
        nmea: NmeaCounts,
        sv_reports: u64,
        sv_max_listed: usize,
        sv_max_tracked: usize,
        sv_max_cn0: f32,
        sv_by_system: BTreeMap<&'static str, usize>,
        positions: BTreeMap<u32, u64>,
        fixes: u64,
        first_fix: Option<Duration>,
        max_sats_used: usize,
        engine: BTreeMap<u32, u64>,
        other: BTreeMap<u16, u64>,
        decode_errors: u64,
    }

    impl GnssCounts {
        fn add(&mut self, m: &qmi::Message, at: Duration) {
            let r: Result<(), qmi::DecodeError> = (|| {
                match m.msg_id() {
                    loc::msg::NMEA => {
                        self.nmea_indications += 1;
                        self.nmea.add(loc::parse_nmea(m)?.expose());
                    }
                    loc::msg::GNSS_SV_INFO => {
                        let r = loc::SvInfoReport::parse(m)?;
                        self.sv_reports += 1;
                        self.sv_max_listed = self.sv_max_listed.max(r.satellites.len());
                        let tracked = r
                            .satellites
                            .iter()
                            .filter(|s| s.status == loc::sv_status::TRACK)
                            .count();
                        self.sv_max_tracked = self.sv_max_tracked.max(tracked);
                        let mut by: BTreeMap<&'static str, usize> = BTreeMap::new();
                        for s in &r.satellites {
                            if s.valid & loc::sv_valid::SNR != 0 && s.snr_dbhz.is_finite() {
                                self.sv_max_cn0 = self.sv_max_cn0.max(s.snr_dbhz);
                            }
                            *by.entry(loc::system::name(s.system)).or_default() += 1;
                        }
                        for (k, v) in by {
                            let e = self.sv_by_system.entry(k).or_default();
                            *e = (*e).max(v);
                        }
                    }
                    loc::msg::POSITION_REPORT => {
                        let p = loc::PositionReport::parse(m)?;
                        *self.positions.entry(p.session_status).or_default() += 1;
                        if p.has_fix() {
                            self.fixes += 1;
                            self.first_fix.get_or_insert(at);
                        }
                        self.max_sats_used = self.max_sats_used.max(p.satellites_used.len());
                    }
                    loc::msg::ENGINE_STATE => {
                        *self.engine.entry(loc::parse_engine_state(m)?).or_default() += 1;
                    }
                    id => *self.other.entry(id).or_default() += 1,
                }
                Ok(())
            })();
            if r.is_err() {
                self.decode_errors += 1;
            }
        }

        fn lines(&self) -> Vec<String> {
            let n = &self.nmea;
            let mut v = vec![
                format!(
                    "NMEA: {} indications, {} sentences, {} bad checksum, {} malformed",
                    self.nmea_indications, n.sentences, n.bad_checksum, n.malformed
                ),
                format!("NMEA types: {}", join_counts(&n.by_type)),
                format!("GGA fix quality: {}", join_counts(&n.gga_fix_quality)),
                format!("GSV max satellites in view: {}", join_counts(&n.gsv_max_in_view)),
                format!(
                    "SV info: {} reports, max {} listed, max {} tracked, max C/N0 {:.1} dB-Hz, by system (max) {}",
                    self.sv_reports,
                    self.sv_max_listed,
                    self.sv_max_tracked,
                    self.sv_max_cn0,
                    join_counts(&self.sv_by_system)
                ),
                format!(
                    "position reports by session status: {}; fixes {}; first fix {}; max satellites used {}",
                    join_counts(&self.positions),
                    self.fixes,
                    self.first_fix
                        .map_or("none".into(), |d| format!("after {:.1} s", d.as_secs_f32())),
                    self.max_sats_used
                ),
                format!("engine state (1 on, 2 off): {}", join_counts(&self.engine)),
            ];
            if !self.other.is_empty() {
                let o: BTreeMap<String, u64> = self
                    .other
                    .iter()
                    .map(|(k, v)| (format!("{k:#06x}"), *v))
                    .collect();
                v.push(format!("other indications: {}", join_counts(&o)));
            }
            if self.decode_errors > 0 {
                v.push(format!("decode errors: {}", self.decode_errors));
            }
            v
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn parses_commands() {
        assert_eq!(parse_args(&args("list")), Ok((5000, Command::List)));
        assert_eq!(parse_args(&args("-t 200 info")), Ok((200, Command::Info)));
        assert_eq!(
            parse_args(&args("watch 30")),
            Ok((5000, Command::Watch { seconds: 30 }))
        );
        assert_eq!(
            parse_args(&args("radio off")),
            Ok((5000, Command::Radio { on: false }))
        );
        assert_eq!(
            parse_args(&args("gnss 120 --mode keep")),
            Ok((
                5000,
                Command::Gnss {
                    seconds: 120,
                    mode: GnssMode::Keep
                }
            ))
        );
        assert!(parse_args(&args("gnss 0")).is_err());
        assert!(parse_args(&args("gnss")).is_err());
        assert!(parse_args(&args("radio")).is_err());
        assert!(parse_args(&args("info --mode default")).is_err());
        assert!(parse_args(&args("watch 5 --mode standalone")).is_err());
        assert!(parse_args(&args("-t x info")).is_err());
        assert!(parse_args(&args("")).is_err());
    }
}
