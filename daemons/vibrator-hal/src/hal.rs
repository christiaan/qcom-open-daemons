// SPDX-License-Identifier: Apache-2.0

//! Binder glue (Android only): `android.hardware.vibrator.IVibrator/default`,
//! AIDL version 4. Supported: on, off, setAmplitude, perform (CLICK, TICK,
//! DOUBLE_CLICK, HEAVY_CLICK) and the two callbacks. Everything else says
//! UNSUPPORTED_OPERATION or returns an empty list, as the AIDL allows for
//! capabilities that aren't advertised.

#![allow(non_snake_case)]

use crate::evdev::Evdev;
use crate::vib::{self, Done, Error, Vibrator};
use android_hardware_vibrator::aidl::android::hardware::vibrator as v;
use binder::{BinderFeatures, ExceptionCode, Interface, Status, Strong};
use std::process::ExitCode;
use v::Braking::Braking;
use v::CompositeEffect::CompositeEffect;
use v::CompositePrimitive::CompositePrimitive;
use v::CompositePwleV2::CompositePwleV2;
use v::Effect::Effect;
use v::EffectStrength::EffectStrength;
use v::FrequencyAccelerationMapEntry::FrequencyAccelerationMapEntry;
use v::IVibrator::{BnVibrator, IVibrator};
use v::IVibratorCallback::IVibratorCallback;
use v::PrimitivePwle::PrimitivePwle;
use v::VendorEffect::VendorEffect;

const INPUT_DIR: &str = "/dev/input";

type R<T> = binder::Result<T>;

fn unsupported<T>() -> R<T> {
    Err(Status::from(ExceptionCode::UNSUPPORTED_OPERATION))
}

fn status(e: Error) -> Status {
    match e {
        Error::InvalidArgument => Status::from(ExceptionCode::ILLEGAL_ARGUMENT),
        Error::Io(e) => {
            warn!("device: {e}");
            Status::from(ExceptionCode::ILLEGAL_STATE)
        }
    }
}

fn done(cb: Option<&Strong<dyn IVibratorCallback>>) -> Option<Done> {
    let cb = cb?.clone();
    Some(Box::new(move || {
        if let Err(e) = cb.onComplete() {
            warn!("onComplete: {e:?}");
        }
    }))
}

fn effect(e: Effect) -> Option<vib::Effect> {
    match e {
        Effect::CLICK => Some(vib::Effect::Click),
        Effect::TICK => Some(vib::Effect::Tick),
        Effect::DOUBLE_CLICK => Some(vib::Effect::DoubleClick),
        Effect::HEAVY_CLICK => Some(vib::Effect::HeavyClick),
        _ => None,
    }
}

fn strength(s: EffectStrength) -> Option<vib::Strength> {
    match s {
        EffectStrength::LIGHT => Some(vib::Strength::Light),
        EffectStrength::MEDIUM => Some(vib::Strength::Medium),
        EffectStrength::STRONG => Some(vib::Strength::Strong),
        _ => None,
    }
}

struct VibratorHal(Vibrator<Evdev>);

impl Interface for VibratorHal {}

impl IVibrator for VibratorHal {
    fn getCapabilities(&self) -> R<i32> {
        Ok(vib::CAPABILITIES)
    }

    fn off(&self) -> R<()> {
        info!("off");
        self.0.off().map_err(status)
    }

    fn on(&self, timeout_ms: i32, cb: Option<&Strong<dyn IVibratorCallback>>) -> R<()> {
        info!("on {timeout_ms} ms");
        self.0.on(timeout_ms, done(cb)).map_err(status)
    }

    fn perform(
        &self,
        e: Effect,
        s: EffectStrength,
        cb: Option<&Strong<dyn IVibratorCallback>>,
    ) -> R<i32> {
        let Some(e) = effect(e) else {
            return unsupported();
        };
        let Some(s) = strength(s) else {
            return Err(Status::from(ExceptionCode::ILLEGAL_ARGUMENT));
        };
        let r = self.0.perform(e, s, done(cb)).map_err(status);
        if let Ok(ms) = &r {
            info!("perform {e:?} {s:?} -> {ms} ms");
        }
        r
    }

    fn getSupportedEffects(&self) -> R<Vec<Effect>> {
        Ok(vec![
            Effect::CLICK,
            Effect::DOUBLE_CLICK,
            Effect::TICK,
            Effect::HEAVY_CLICK,
        ])
    }

    fn setAmplitude(&self, amplitude: f32) -> R<()> {
        info!("setAmplitude {amplitude}");
        self.0.set_amplitude(amplitude).map_err(status)
    }

    fn setExternalControl(&self, _enabled: bool) -> R<()> {
        unsupported()
    }

    fn getCompositionDelayMax(&self) -> R<i32> {
        unsupported()
    }

    fn getCompositionSizeMax(&self) -> R<i32> {
        unsupported()
    }

    fn getSupportedPrimitives(&self) -> R<Vec<CompositePrimitive>> {
        Ok(vec![])
    }

    fn getPrimitiveDuration(&self, _p: CompositePrimitive) -> R<i32> {
        unsupported()
    }

    fn compose(
        &self,
        _c: &[CompositeEffect],
        _cb: Option<&Strong<dyn IVibratorCallback>>,
    ) -> R<()> {
        unsupported()
    }

    fn getSupportedAlwaysOnEffects(&self) -> R<Vec<Effect>> {
        Ok(vec![])
    }

    fn alwaysOnEnable(&self, _id: i32, _e: Effect, _s: EffectStrength) -> R<()> {
        unsupported()
    }

    fn alwaysOnDisable(&self, _id: i32) -> R<()> {
        unsupported()
    }

    fn getResonantFrequency(&self) -> R<f32> {
        unsupported()
    }

    fn getQFactor(&self) -> R<f32> {
        unsupported()
    }

    fn getFrequencyResolution(&self) -> R<f32> {
        unsupported()
    }

    fn getFrequencyMinimum(&self) -> R<f32> {
        unsupported()
    }

    fn getBandwidthAmplitudeMap(&self) -> R<Vec<f32>> {
        unsupported()
    }

    fn getPwlePrimitiveDurationMax(&self) -> R<i32> {
        unsupported()
    }

    fn getPwleCompositionSizeMax(&self) -> R<i32> {
        unsupported()
    }

    fn getSupportedBraking(&self) -> R<Vec<Braking>> {
        Ok(vec![])
    }

    fn composePwle(
        &self,
        _c: &[PrimitivePwle],
        _cb: Option<&Strong<dyn IVibratorCallback>>,
    ) -> R<()> {
        unsupported()
    }

    fn performVendorEffect(
        &self,
        _e: &VendorEffect,
        _cb: Option<&Strong<dyn IVibratorCallback>>,
    ) -> R<()> {
        unsupported()
    }

    fn getFrequencyToOutputAccelerationMap(&self) -> R<Vec<FrequencyAccelerationMapEntry>> {
        unsupported()
    }

    fn getPwleV2PrimitiveDurationMaxMillis(&self) -> R<i32> {
        unsupported()
    }

    fn getPwleV2CompositionSizeMax(&self) -> R<i32> {
        unsupported()
    }

    fn getPwleV2PrimitiveDurationMinMillis(&self) -> R<i32> {
        unsupported()
    }

    fn composePwleV2(
        &self,
        _c: &CompositePwleV2,
        _cb: Option<&Strong<dyn IVibratorCallback>>,
    ) -> R<()> {
        unsupported()
    }
}

pub fn main() -> ExitCode {
    info!("starting");
    let hal = BnVibrator::new_binder(
        VibratorHal(Vibrator::new(Evdev::new(INPUT_DIR))),
        BinderFeatures::default(),
    );
    let name = format!(
        "{}/default",
        <v::IVibrator::BpVibrator as IVibrator>::get_descriptor()
    );
    if let Err(e) = binder::add_service(&name, hal.as_binder()) {
        error!("registering {name}: {e:?}");
        return ExitCode::FAILURE;
    }
    info!("registered {name}");
    binder::ProcessState::start_thread_pool();
    binder::ProcessState::join_thread_pool();
    ExitCode::SUCCESS
}
