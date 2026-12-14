# vibrator-hal-open

A clean-room vibrator HAL for Android 17: `android.hardware.vibrator.IVibrator/default`
(AIDL version 4) over a Linux force-feedback input device. On doha that
is the AW8695 driver's `aw8695-haptics` (FF_RUMBLE, ff-memless; doha_android
#234). Written from AOSP's AIDL files, AOSP's example vibrator (for the
call semantics) and the kernel's input FF API; no vendor code.

## Behaviour

| `IVibrator` | State |
|---|---|
| `getCapabilities` | `CAP_ON_CALLBACK`, `CAP_PERFORM_CALLBACK`, `CAP_AMPLITUDE_CONTROL` |
| `on(ms, cb)` | uploads one FF_RUMBLE effect (`replay.length` = ms, strong magnitude from the amplitude) and plays it; the kernel stops it. A timer thread calls `onComplete` after `ms` (not when cancelled). Lengths above 65535 ms are cut to the kernel's u16 limit |
| `off` | EV_FF write with value 0; cancels the timer |
| `setAmplitude(a)` | `a` in (0, 1] maps to 1..0xffff (default 1.0); a running `on` is re-uploaded with its remaining time |
| `perform` | CLICK 12 ms, TICK 8 ms, HEAVY_CLICK 20 ms, DOUBLE_CLICK 12 + 50 gap + 12 ms (returns the total); LIGHT/MEDIUM/STRONG scale the magnitude to 1/3, 2/3, full. Other effects: UNSUPPORTED_OPERATION |
| `getSupportedEffects` | the four above |
| everything else (compose, PWLE, always-on, external control, vendor effects, frequency queries) | UNSUPPORTED_OPERATION or an empty list |

Device search (`src/evdev.rs`): every `/dev/input/event*` is probed with
EVIOCGNAME and EVIOCGBIT(EV_FF); the node named `aw8695-haptics` wins,
else the first one with FF_RUMBLE. The node is opened on the first call
(so a late-probing driver is fine) and again after ENODEV.

Layout: `src/vib.rs` the engine behind the `FfDevice` trait (host-tested
with a fake device), `src/evdev.rs` the real device, `src/hal.rs` the
binder glue (Android only).

## Tests

```
PATH=~/android/doha-24.0/prebuilts/rust-toolchain/linux-x86/1.93.1/bin:$PATH \
  cargo test --offline -p vibrator-hal-open
AOSP=~/android/doha-24.0 gen/typecheck-android.sh
```
The tests cover the on/off/amplitude/perform mapping, argument checks,
the callback timer and its cancellation, the double click, and the device
choice. `gen/typecheck-android.sh` type-checks the crate for
`aarch64-linux-android` (generates the V4 AIDL Rust backend and its
imports); it hasn't been built by Soong or run on a phone.

## Product integration (doha mainline)

1. Make this repository visible to Soong and add `vibrator-hal-open` to
   `PRODUCT_PACKAGES`; it installs `/vendor/bin/hw/vibrator-hal-open`, its
   init rc (`user system`, `group system input`) and the VINTF fragment
   (`android.hardware.vibrator` V4, `IVibrator/default`). Leave AOSP's
   example vibrator (`android.hardware.vibrator-service.example`) out.
2. SELinux (the `hal_vibrator` attribute exists in AOSP): domain
   `hal_vibrator_default` for the binary:
   - file_contexts: `/vendor/bin/hw/vibrator-hal-open u:object_r:hal_vibrator_default_exec:s0`
   - `allow hal_vibrator_default input_device:dir r_dir_perms;`
   - `allow hal_vibrator_default input_device:chr_file rw_file_perms;`
     (open, ioctl, write; allow the EVIOCGNAME/EVIOCGBIT/EVIOCSFF ioctls
     with `allowxperm ... ioctl { 0x4506 0x4535 0x4580 }`-style rules if the
     policy uses xperms for input_device)
   - the binder rules come from AOSP's `hal_server_domain(hal_vibrator_default, hal_vibrator)`.
3. DAC: `/dev/input/event*` is `root:input 0660` by default (ueventd),
   and the service runs as `system` with group `input`, so nothing more is
   needed; if the product's ueventd.rc differs, give the event nodes
   `0660 root input`.
4. Logcat: `logcat -s vibrator-hal-open`.

## First hardware run: what to check

- `service list` shows `android.hardware.vibrator.IVibrator/default`;
  `cmd vibrator_manager synced oneshot 200 255` buzzes, and 64 gives a
  weaker buzz (amplitude);
- `cmd vibrator_manager synced prebaked 0` (click) is felt;
- the log says which node was chosen; the effect is the kernel's
  ff-memless rumble, so the feel depends on the AW8695 driver's mapping
  of `strong_magnitude`.
