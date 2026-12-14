// SPDX-License-Identifier: Apache-2.0

//! The vibrator engine: maps IVibrator's calls onto one force-feedback
//! effect on a Linux input device, behind the [`FfDevice`] trait so the
//! host tests can use a fake. No binder here.
//!
//! One FF_RUMBLE effect is kept on the device: every `on` and `perform`
//! step re-uploads it (same id, so the kernel updates it) with the wanted
//! length and strong magnitude, then plays it. The kernel's ff-memless
//! layer stops it after `replay.length`; `off` stops it earlier. A
//! generation counter cancels the timer thread (callbacks, the second
//! pulse of a double click) when a newer call or `off` supersedes it.

use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const CAP_ON_CALLBACK: i32 = 1 << 0;
pub const CAP_PERFORM_CALLBACK: i32 = 1 << 1;
pub const CAP_AMPLITUDE_CONTROL: i32 = 1 << 2;
pub const CAPABILITIES: i32 = CAP_ON_CALLBACK | CAP_PERFORM_CALLBACK | CAP_AMPLITUDE_CONTROL;

/// The kernel's `replay.length` is a u16 of milliseconds.
pub const MAX_LENGTH_MS: u16 = u16::MAX;
/// Pause between the two pulses of a double click.
pub const DOUBLE_CLICK_GAP_MS: u32 = 50;

/// What the engine needs from the input device (see `evdev.rs`).
pub trait FfDevice: Send + 'static {
    /// Uploads (`id` None: creates) one rumble effect; returns its id.
    fn upload(&mut self, id: Option<i16>, length_ms: u16, strong: u16) -> io::Result<i16>;
    /// Starts (`start`) or stops the effect.
    fn play(&mut self, id: i16, start: bool) -> io::Result<()>;
}

#[derive(Debug)]
pub enum Error {
    InvalidArgument,
    Io(io::Error),
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Click,
    Tick,
    DoubleClick,
    HeavyClick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strength {
    Light,
    Medium,
    Strong,
}

/// Called when a vibration with a callback has run its full time.
pub type Done = Box<dyn FnOnce() + Send + 'static>;

/// One pulse: ff length and magnitude, and how long after its start the
/// next step (or the end) comes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Step {
    length_ms: u16,
    strong: u16,
    next_after_ms: u32,
}

fn strength_magnitude(s: Strength) -> u16 {
    match s {
        Strength::Light => 0x5555,
        Strength::Medium => 0xaaaa,
        Strength::Strong => 0xffff,
    }
}

/// Maps an amplitude in (0, 1] to the ff magnitude, at least 1 so a small
/// amplitude doesn't turn into "stop".
pub fn amplitude_magnitude(a: f32) -> u16 {
    ((a * 65535.0).round() as u32).clamp(1, 0xffff) as u16
}

fn effect_steps(e: Effect, s: Strength) -> Vec<Step> {
    let strong = strength_magnitude(s);
    let one = |ms: u16| Step {
        length_ms: ms,
        strong,
        next_after_ms: ms as u32,
    };
    match e {
        Effect::Click => vec![one(12)],
        Effect::Tick => vec![one(8)],
        Effect::HeavyClick => vec![one(20)],
        Effect::DoubleClick => vec![
            Step {
                next_after_ms: 12 + DOUBLE_CLICK_GAP_MS,
                ..one(12)
            },
            one(12),
        ],
    }
}

/// Duration `perform` reports: the whole effect including the gap.
pub fn effect_duration_ms(e: Effect) -> i32 {
    effect_steps(e, Strength::Strong)
        .iter()
        .map(|s| s.next_after_ms as i32)
        .sum()
}

struct State<D> {
    dev: D,
    effect: Option<i16>,
    amplitude: f32,
    generation: u64,
    /// End of the running `on` vibration, to re-upload with the rest of
    /// the time when the amplitude changes meanwhile.
    on_until: Option<Instant>,
}

struct Inner<D> {
    state: Mutex<State<D>>,
    cv: Condvar,
}

fn lock<D>(m: &Mutex<State<D>>) -> MutexGuard<'_, State<D>> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl<D: FfDevice> State<D> {
    fn play(&mut self, length_ms: u16, strong: u16) -> io::Result<()> {
        let id = self.dev.upload(self.effect, length_ms, strong)?;
        self.effect = Some(id);
        self.dev.play(id, true)
    }
}

/// Waits until `t`; None when a newer call superseded generation `my`.
fn wait_until<'a, D>(
    inner: &'a Inner<D>,
    mut g: MutexGuard<'a, State<D>>,
    my: u64,
    t: Instant,
) -> Option<MutexGuard<'a, State<D>>> {
    loop {
        if g.generation != my {
            return None;
        }
        let now = Instant::now();
        if now >= t {
            return Some(g);
        }
        g = inner
            .cv
            .wait_timeout(g, t - now)
            .unwrap_or_else(|p| p.into_inner())
            .0;
    }
}

pub struct Vibrator<D> {
    inner: Arc<Inner<D>>,
}

impl<D: FfDevice> Vibrator<D> {
    pub fn new(dev: D) -> Self {
        Vibrator {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    dev,
                    effect: None,
                    amplitude: 1.0,
                    generation: 0,
                    on_until: None,
                }),
                cv: Condvar::new(),
            }),
        }
    }

    /// Vibrates for `timeout_ms` at the amplitude last set; `done` runs
    /// when the time is up (not when cancelled).
    pub fn on(&self, timeout_ms: i32, done: Option<Done>) -> Result<(), Error> {
        if timeout_ms < 0 {
            return Err(Error::InvalidArgument);
        }
        if timeout_ms == 0 {
            self.off()?;
            if let Some(d) = done {
                d();
            }
            return Ok(());
        }
        let len = timeout_ms.min(MAX_LENGTH_MS as i32) as u16;
        let mut st = lock(&self.inner.state);
        let strong = amplitude_magnitude(st.amplitude);
        let step = Step {
            length_ms: len,
            strong,
            next_after_ms: timeout_ms as u32,
        };
        // Beyond the kernel's limit the vibration just ends early.
        self.start(
            &mut st,
            &[step],
            done,
            Some(Duration::from_millis(len as u64)),
        )
    }

    pub fn off(&self) -> Result<(), Error> {
        let mut st = lock(&self.inner.state);
        st.generation += 1;
        st.on_until = None;
        self.inner.cv.notify_all();
        if let Some(id) = st.effect {
            st.dev.play(id, false)?;
        }
        Ok(())
    }

    /// `amplitude` in (0, 1]; applies to the running `on` as well.
    pub fn set_amplitude(&self, amplitude: f32) -> Result<(), Error> {
        if !(amplitude > 0.0 && amplitude <= 1.0) {
            return Err(Error::InvalidArgument);
        }
        let mut st = lock(&self.inner.state);
        st.amplitude = amplitude;
        if let Some(until) = st.on_until {
            let now = Instant::now();
            if until > now {
                // A running effect restarts its clock on upload, so
                // upload it with the time that is left.
                let left = (until - now).as_millis().clamp(1, MAX_LENGTH_MS as u128) as u16;
                if let Some(id) = st.effect {
                    st.effect = Some(st.dev.upload(
                        Some(id),
                        left,
                        amplitude_magnitude(amplitude),
                    )?);
                }
            }
        }
        Ok(())
    }

    /// Plays a predefined effect; returns its duration in ms.
    pub fn perform(&self, e: Effect, s: Strength, done: Option<Done>) -> Result<i32, Error> {
        let steps = effect_steps(e, s);
        let mut st = lock(&self.inner.state);
        self.start(&mut st, &steps, done, None)?;
        Ok(effect_duration_ms(e))
    }

    fn start(
        &self,
        st: &mut State<D>,
        steps: &[Step],
        done: Option<Done>,
        on_for: Option<Duration>,
    ) -> Result<(), Error> {
        st.generation += 1;
        let my = st.generation;
        self.inner.cv.notify_all();
        st.on_until = None;
        let t0 = Instant::now();
        st.play(steps[0].length_ms, steps[0].strong)?;
        st.on_until = on_for.map(|d| t0 + d);
        if steps.len() > 1 || done.is_some() {
            let inner = self.inner.clone();
            let steps = steps.to_vec();
            let spawned = std::thread::Builder::new()
                .name("vib-timer".into())
                .spawn(move || run_steps(inner, my, t0, steps, done));
            if let Err(e) = spawned {
                return Err(Error::Io(e));
            }
        }
        Ok(())
    }
}

/// The timer thread: plays steps 1.. at their times, then calls `done`,
/// unless a newer call or `off` bumped the generation.
fn run_steps<D: FfDevice>(
    inner: Arc<Inner<D>>,
    my: u64,
    t0: Instant,
    steps: Vec<Step>,
    done: Option<Done>,
) {
    let mut t = t0;
    for i in 1..steps.len() {
        t += Duration::from_millis(steps[i - 1].next_after_ms as u64);
        let Some(mut g) = wait_until(&inner, lock(&inner.state), my, t) else {
            return;
        };
        if let Err(e) = g.play(steps[i].length_ms, steps[i].strong) {
            warn!("playing step {i}: {e}");
        }
    }
    t += Duration::from_millis(steps[steps.len() - 1].next_after_ms as u64);
    if wait_until(&inner, lock(&inner.state), my, t).is_some() {
        if let Some(d) = done {
            d();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Op {
        Upload {
            id: Option<i16>,
            len: u16,
            strong: u16,
        },
        Play(i16, bool),
    }

    #[derive(Clone, Default)]
    struct Fake {
        ops: Arc<Mutex<Vec<Op>>>,
        fail: Arc<Mutex<bool>>,
    }

    impl Fake {
        fn ops(&self) -> Vec<Op> {
            self.ops.lock().unwrap().clone()
        }
    }

    impl FfDevice for Fake {
        fn upload(&mut self, id: Option<i16>, len: u16, strong: u16) -> io::Result<i16> {
            if *self.fail.lock().unwrap() {
                return Err(io::Error::from_raw_os_error(19));
            }
            self.ops
                .lock()
                .unwrap()
                .push(Op::Upload { id, len, strong });
            Ok(id.unwrap_or(7))
        }
        fn play(&mut self, id: i16, start: bool) -> io::Result<()> {
            self.ops.lock().unwrap().push(Op::Play(id, start));
            Ok(())
        }
    }

    fn vib() -> (Vibrator<Fake>, Fake) {
        let f = Fake::default();
        (Vibrator::new(f.clone()), f)
    }

    #[test]
    fn on_uploads_length_and_full_magnitude_then_plays() {
        let (v, f) = vib();
        v.on(100, None).unwrap();
        assert_eq!(
            f.ops(),
            [
                Op::Upload {
                    id: None,
                    len: 100,
                    strong: 0xffff
                },
                Op::Play(7, true)
            ]
        );
    }

    #[test]
    fn second_on_reuses_the_effect_id() {
        let (v, f) = vib();
        v.on(100, None).unwrap();
        v.on(50, None).unwrap();
        assert_eq!(
            f.ops()[2],
            Op::Upload {
                id: Some(7),
                len: 50,
                strong: 0xffff
            }
        );
    }

    #[test]
    fn amplitude_maps_zero_to_one_onto_ff_magnitude() {
        assert_eq!(amplitude_magnitude(1.0), 0xffff);
        assert_eq!(amplitude_magnitude(0.5), 0x8000);
        assert_eq!(amplitude_magnitude(0.00001), 1);
        let (v, f) = vib();
        v.set_amplitude(0.5).unwrap();
        v.on(30, None).unwrap();
        assert_eq!(
            f.ops()[0],
            Op::Upload {
                id: None,
                len: 30,
                strong: 0x8000
            }
        );
    }

    #[test]
    fn bad_arguments_are_rejected_without_touching_the_device() {
        let (v, f) = vib();
        for a in [0.0, -1.0, 1.5, f32::NAN] {
            assert!(matches!(v.set_amplitude(a), Err(Error::InvalidArgument)));
        }
        assert!(matches!(v.on(-1, None), Err(Error::InvalidArgument)));
        assert!(f.ops().is_empty());
    }

    #[test]
    fn long_timeouts_clamp_to_the_kernel_limit() {
        let (v, f) = vib();
        v.on(1_000_000, None).unwrap();
        assert_eq!(
            f.ops()[0],
            Op::Upload {
                id: None,
                len: 65535,
                strong: 0xffff
            }
        );
    }

    #[test]
    fn off_stops_the_effect_and_is_a_noop_before_any_on() {
        let (v, f) = vib();
        v.off().unwrap();
        assert!(f.ops().is_empty());
        v.on(100, None).unwrap();
        v.off().unwrap();
        assert_eq!(f.ops().last(), Some(&Op::Play(7, false)));
    }

    #[test]
    fn amplitude_while_running_reuploads_with_the_time_left() {
        let (v, f) = vib();
        v.on(5000, None).unwrap();
        v.set_amplitude(0.25).unwrap();
        match f.ops()[2] {
            Op::Upload {
                id: Some(7),
                len,
                strong,
            } => {
                assert!((4000..=5000).contains(&len), "{len}");
                assert_eq!(strong, amplitude_magnitude(0.25));
            }
            ref o => panic!("{o:?}"),
        }
        v.off().unwrap();
    }

    #[test]
    fn device_errors_surface() {
        let (v, f) = vib();
        *f.fail.lock().unwrap() = true;
        assert!(matches!(v.on(10, None), Err(Error::Io(_))));
    }

    fn notifier() -> (Done, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        (Box::new(move || tx.send(()).unwrap()), rx)
    }

    #[test]
    fn callback_fires_after_the_timeout() {
        let (v, _f) = vib();
        let (d, rx) = notifier();
        let t = Instant::now();
        v.on(60, Some(d)).unwrap();
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(t.elapsed() >= Duration::from_millis(60));
    }

    #[test]
    fn off_and_a_newer_on_cancel_the_callback() {
        let (v, _f) = vib();
        let (d, rx) = notifier();
        v.on(80, Some(d)).unwrap();
        v.off().unwrap();
        let (d2, rx2) = notifier();
        v.on(80, Some(d2)).unwrap();
        // The first callback never comes; the second does.
        rx2.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn perform_durations_and_strengths() {
        assert_eq!(effect_duration_ms(Effect::Click), 12);
        assert_eq!(effect_duration_ms(Effect::Tick), 8);
        assert_eq!(effect_duration_ms(Effect::HeavyClick), 20);
        assert_eq!(effect_duration_ms(Effect::DoubleClick), 12 + 50 + 12);
        let (v, f) = vib();
        assert_eq!(
            v.perform(Effect::HeavyClick, Strength::Light, None)
                .unwrap(),
            20
        );
        assert_eq!(
            f.ops()[0],
            Op::Upload {
                id: None,
                len: 20,
                strong: 0x5555
            }
        );
        v.perform(Effect::Tick, Strength::Strong, None).unwrap();
        assert_eq!(
            f.ops()[2],
            Op::Upload {
                id: Some(7),
                len: 8,
                strong: 0xffff
            }
        );
    }

    #[test]
    fn double_click_plays_twice_then_calls_back() {
        let (v, f) = vib();
        let (d, rx) = notifier();
        let n = v
            .perform(Effect::DoubleClick, Strength::Medium, Some(d))
            .unwrap();
        assert_eq!(n, 74);
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let plays = f
            .ops()
            .iter()
            .filter(|o| matches!(o, Op::Play(_, true)))
            .count();
        assert_eq!(plays, 2);
    }

    #[test]
    fn off_between_the_double_click_pulses_drops_the_second() {
        let (v, f) = vib();
        v.perform(Effect::DoubleClick, Strength::Medium, None)
            .unwrap();
        v.off().unwrap();
        std::thread::sleep(Duration::from_millis(150));
        let plays = f
            .ops()
            .iter()
            .filter(|o| matches!(o, Op::Play(_, true)))
            .count();
        assert_eq!(plays, 1);
    }
}
