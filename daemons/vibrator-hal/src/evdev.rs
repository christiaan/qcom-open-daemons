// SPDX-License-Identifier: Apache-2.0

//! The real force-feedback device: finds the input node, uploads the
//! rumble effect (EVIOCSFF) and starts or stops it with EV_FF writes.
//! Written from the kernel's input documentation (`input.h`,
//! `Documentation/input/ff.rst`).

use crate::vib::FfDevice;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// The doha kernel's AW8695 driver registers this input name.
pub const DEVICE_NAME: &str = "aw8695-haptics";

const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;

// linux/input.h structures. The union is only ever used for the rumble
// member; the periodic member is declared so size and alignment match the
// kernel's `struct ff_effect` (a pointer inside makes it differ between
// 32 and 64 bit).
#[repr(C)]
#[derive(Clone, Copy)]
struct Rumble {
    strong: u16,
    weak: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Periodic {
    waveform: u16,
    period: u16,
    magnitude: i16,
    offset: i16,
    phase: u16,
    envelope: [u16; 4],
    custom_len: u32,
    custom_data: *mut i16,
}

#[repr(C)]
union EffectData {
    rumble: Rumble,
    periodic: Periodic,
}

#[repr(C)]
struct FfEffect {
    kind: u16,
    id: i16,
    direction: u16,
    trigger_button: u16,
    trigger_interval: u16,
    replay_length: u16,
    replay_delay: u16,
    u: EffectData,
}

const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const fn ioc(dir: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((b'E' as u32) << 8) | nr
}

fn eviocsff() -> u32 {
    ioc(IOC_WRITE, 0x80, std::mem::size_of::<FfEffect>())
}
fn eviocgname(len: usize) -> u32 {
    ioc(IOC_READ, 0x06, len)
}
fn eviocgbit(ev: u32, len: usize) -> u32 {
    ioc(IOC_READ, 0x20 + ev, len)
}

fn ioctl<T>(f: &File, req: u32, arg: *mut T) -> io::Result<()> {
    // SAFETY: `arg` points to a live object of the size encoded in `req`.
    let r = unsafe { libc::ioctl(f.as_raw_fd(), req as _, arg) };
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// An input node as seen by the search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub path: PathBuf,
    pub name: String,
    pub has_rumble: bool,
}

/// The node to use: the one named [`DEVICE_NAME`] (if it can rumble),
/// else the first one that can rumble.
pub fn choose(c: &[Candidate]) -> Option<usize> {
    c.iter()
        .position(|c| c.has_rumble && c.name == DEVICE_NAME)
        .or_else(|| c.iter().position(|c| c.has_rumble))
}

fn probe(path: &Path) -> Option<(File, Candidate)> {
    let f = OpenOptions::new().read(true).write(true).open(path).ok()?;
    let mut name = [0u8; 80];
    let mut bits = [0u8; 16]; // FF_MAX is 0x7f
    ioctl(&f, eviocgname(name.len()), name.as_mut_ptr()).ok()?;
    ioctl(&f, eviocgbit(EV_FF as u32, bits.len()), bits.as_mut_ptr()).ok()?;
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    let has_rumble = bits[(FF_RUMBLE / 8) as usize] & (1 << (FF_RUMBLE % 8)) != 0;
    let c = Candidate {
        path: path.to_path_buf(),
        name: String::from_utf8_lossy(&name[..end]).into_owned(),
        has_rumble,
    };
    Some((f, c))
}

fn find(dir: &Path) -> io::Result<File> {
    let mut found = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        let is_event = p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("event"));
        if is_event {
            if let Some(x) = probe(&p) {
                found.push(x);
            }
        }
    }
    // Stable order, so the fallback is the same on every boot.
    found.sort_by(|a, b| a.1.path.cmp(&b.1.path));
    let cands: Vec<_> = found.iter().map(|x| x.1.clone()).collect();
    match choose(&cands) {
        Some(i) => {
            info!("using {} ({})", cands[i].path.display(), cands[i].name);
            Ok(found.swap_remove(i).0)
        }
        None => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no force-feedback input device",
        )),
    }
}

/// The device, opened on first use and again after it vanished.
pub struct Evdev {
    dir: PathBuf,
    file: Option<File>,
}

impl Evdev {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Evdev {
            dir: dir.into(),
            file: None,
        }
    }

    fn file(&mut self) -> io::Result<&File> {
        if self.file.is_none() {
            self.file = Some(find(&self.dir)?);
        }
        Ok(self.file.as_ref().unwrap())
    }

    /// Forgets the node after a fatal error (unplugged, module reload).
    fn check<T>(&mut self, r: io::Result<T>) -> io::Result<T> {
        if let Err(e) = &r {
            if e.raw_os_error() == Some(libc::ENODEV) {
                self.file = None;
            }
        }
        r
    }
}

impl FfDevice for Evdev {
    fn upload(&mut self, id: Option<i16>, length_ms: u16, strong: u16) -> io::Result<i16> {
        let mut fx = FfEffect {
            kind: FF_RUMBLE,
            id: id.unwrap_or(-1),
            direction: 0,
            trigger_button: 0,
            trigger_interval: 0,
            replay_length: length_ms,
            replay_delay: 0,
            u: EffectData {
                periodic: Periodic {
                    waveform: 0,
                    period: 0,
                    magnitude: 0,
                    offset: 0,
                    phase: 0,
                    envelope: [0; 4],
                    custom_len: 0,
                    custom_data: std::ptr::null_mut(),
                },
            },
        };
        fx.u.rumble = Rumble { strong, weak: 0 };
        let r = self
            .file()
            .and_then(|f| ioctl(f, eviocsff(), &mut fx as *mut FfEffect));
        self.check(r).map(|()| fx.id)
    }

    fn play(&mut self, id: i16, start: bool) -> io::Result<()> {
        let ev = libc::input_event {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            type_: EV_FF,
            code: id as u16,
            value: start as i32,
        };
        // SAFETY: input_event is plain old data; the slice covers exactly it.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &ev as *const libc::input_event as *const u8,
                std::mem::size_of::<libc::input_event>(),
            )
        };
        let r = self.file().and_then(|mut f| f.write_all(bytes));
        self.check(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, rumble: bool, n: u32) -> Candidate {
        Candidate {
            path: format!("/dev/input/event{n}").into(),
            name: name.into(),
            has_rumble: rumble,
        }
    }

    #[test]
    fn prefers_the_named_device_over_an_earlier_rumble_device() {
        let l = [c("gamepad", true, 0), c("aw8695-haptics", true, 1)];
        assert_eq!(choose(&l), Some(1));
    }

    #[test]
    fn falls_back_to_the_first_rumble_device() {
        let l = [
            c("gpio-keys", false, 0),
            c("pad", true, 1),
            c("pad2", true, 2),
        ];
        assert_eq!(choose(&l), Some(1));
    }

    #[test]
    fn named_device_without_rumble_is_not_chosen() {
        let l = [c("aw8695-haptics", false, 0)];
        assert_eq!(choose(&l), None);
        assert_eq!(choose(&[]), None);
    }

    #[test]
    fn ioctl_numbers_match_linux_input_h() {
        // EVIOCGNAME(80) and EVIOCGBIT(EV_FF, 16) on any arch.
        assert_eq!(eviocgname(80), 0x8050_4506);
        assert_eq!(eviocgbit(0x15, 16), 0x8010_4535);
        // struct ff_effect: 48 bytes on 64-bit, 44 on 32-bit.
        let want = if cfg!(target_pointer_width = "64") {
            48
        } else {
            44
        };
        assert_eq!(std::mem::size_of::<FfEffect>(), want);
        assert_eq!(eviocsff() & 0xffff, 0x4580);
    }
}
