// SPDX-License-Identifier: Apache-2.0

//! Walking sysfs and filling a [`DevInfo`].
//!
//! Behaviour from `doha-mainline/docs/clean-room/libmdmdetect.md`
//! ("Library side"), sysfs ABI from the downstream msm-4.14
//! `drivers/soc/qcom/subsystem_restart.c` (bus `msm_subsys`, attribute
//! `name`, char device `/dev/subsys_<name>`) and mainline
//! `Documentation/ABI/testing/sysfs-class-remoteproc`.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::layout::{
    set_str, DevInfo, MdmInfo, MAX_ADDITIONAL, MAX_MODEMS, MDM_TYPE_INTERNAL, MDM_TYPE_SECURE_PROC,
    MDM_TYPE_SENSOR_DSP, NAME_LEN,
};

/// External modems (downstream eSoC framework).
const ESOC_DEVICES: &str = "sys/bus/esoc/devices";
/// Subsystem-restart devices (downstream 4.14).
const MSM_SUBSYS_DEVICES: &str = "sys/bus/msm_subsys/devices";
/// Remote processors on mainline.
const REMOTEPROC_CLASS: &str = "sys/class/remoteproc";
/// Where ramdumps of a subsystem go; `ramdump_path` is this plus the name.
const RAMDUMP_DIR: &[u8] = b"/data/vendor/tombstones/";

/// Where to look and what to do when the downstream bus is missing.
#[derive(Clone, Debug)]
pub struct Options {
    /// The directory that stands for `/` (a fake tree in tests).
    pub root: PathBuf,
    /// Without `/sys/bus/msm_subsys/devices`, read `/sys/class/remoteproc`
    /// instead of failing.
    pub remoteproc_fallback: bool,
}

impl Default for Options {
    /// What the shared library's `get_system_info` uses: the real `/`, and
    /// the remoteproc fallback only when built with feature `remoteproc`.
    fn default() -> Self {
        Options {
            root: PathBuf::from("/"),
            remoteproc_fallback: cfg!(feature = "remoteproc"),
        }
    }
}

/// Why a call failed; `get_system_info` returns 1 for all of them.
#[derive(Debug)]
pub enum Error {
    /// The board has eSoC (external modem) devices. Not implemented: the
    /// document doesn't give every field for them, and doha has none.
    EsocPresent(PathBuf),
    /// `/sys/bus/esoc/devices` exists but can't be listed.
    EsocUnreadable(PathBuf, io::Error),
    /// The subsystem directory can't be listed (missing on mainline).
    NoSubsystems(PathBuf, io::Error),
    /// More than [`MAX_MODEMS`] modems.
    TooManyModems,
    /// More than [`MAX_ADDITIONAL`] additional subsystems.
    TooManyAdditional,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::EsocPresent(p) => {
                write!(f, "external modems in {} are not supported", p.display())
            }
            Error::EsocUnreadable(p, e) => write!(f, "cannot list {}: {e}", p.display()),
            Error::NoSubsystems(p, e) => write!(f, "cannot list {}: {e}", p.display()),
            Error::TooManyModems => write!(f, "more than {MAX_MODEMS} modems"),
            Error::TooManyAdditional => {
                write!(f, "more than {MAX_ADDITIONAL} additional subsystems")
            }
        }
    }
}

impl std::error::Error for Error {}

/// Where a subsystem goes in the result.
#[derive(Debug, PartialEq, Eq)]
enum Class {
    Modem,
    Additional(core::ffi::c_int),
    Ignored,
}

fn classify(name: &[u8]) -> Class {
    if name.starts_with(b"esoc") {
        // eSoC modems also register a subsystem; they belong to the eSoC
        // pass, never to the internal list.
        Class::Ignored
    } else if name.starts_with(b"modem") {
        Class::Modem
    } else if name == b"slpi" {
        Class::Additional(MDM_TYPE_SENSOR_DSP)
    } else if name == b"spss" {
        Class::Additional(MDM_TYPE_SECURE_PROC)
    } else {
        Class::Ignored
    }
}

/// Reads a sysfs `name` attribute: up to the first newline or NUL, at most
/// `NAME_LEN - 1` bytes so it fits the `name` field with its NUL.
fn read_name(path: &Path) -> io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(NAME_LEN);
    File::open(path)?
        .take(NAME_LEN as u64)
        .read_to_end(&mut buf)?;
    if let Some(end) = buf.iter().position(|&b| b == b'\n' || b == 0) {
        buf.truncate(end);
    }
    buf.truncate(NAME_LEN - 1);
    Ok(buf)
}

/// Fills an entry for a subsystem reached through `/dev/subsys_<name>`:
/// the internal modem, and (same fields) `slpi`/`spss`. `extra_link_info`
/// is left as the caller had it.
fn fill_subsystem(entry: &mut MdmInfo, type_: core::ffi::c_int, name: &[u8]) {
    entry.type_ = type_;
    set_str(&mut entry.name, name);
    set_str(&mut entry.link, b"SMD");
    set_str(&mut entry.powerup_node, &[b"/dev/subsys_", name].concat());
    set_str(&mut entry.drv_port, b"N/A");
    set_str(&mut entry.ramdump_path, &[RAMDUMP_DIR, name].concat());
    set_str(&mut entry.esoc_node, b"N/A");
}

/// Is there any entry in the eSoC bus? Missing directory: no.
fn check_esoc(root: &Path) -> Result<(), Error> {
    let dir = root.join(ESOC_DEVICES);
    if fs::symlink_metadata(&dir).is_err() {
        return Ok(());
    }
    let entries = fs::read_dir(&dir).map_err(|e| Error::EsocUnreadable(dir.clone(), e))?;
    let any = entries
        .filter_map(Result::ok)
        .any(|e| !e.file_name().as_encoded_bytes().starts_with(b"."));
    if any {
        Err(Error::EsocPresent(dir))
    } else {
        Ok(())
    }
}

/// Fills `info` the way the vendor library does. Only `num_modems`,
/// `num_additional` and the entries it reports are written; on error the
/// counters hold what was counted so far.
pub fn fill(opts: &Options, info: &mut DevInfo) -> Result<(), Error> {
    info.num_modems = 0;
    info.num_additional = 0;

    check_esoc(&opts.root)?;

    let subsys = opts.root.join(MSM_SUBSYS_DEVICES);
    let entries = match fs::read_dir(&subsys) {
        Ok(entries) => entries,
        Err(e) if !opts.remoteproc_fallback => return Err(Error::NoSubsystems(subsys, e)),
        Err(_) => {
            let rproc = opts.root.join(REMOTEPROC_CLASS);
            fs::read_dir(&rproc).map_err(|e| Error::NoSubsystems(rproc, e))?
        }
    };

    for entry in entries.filter_map(Result::ok) {
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        // Unreadable entries are skipped, as the vendor library does.
        let Ok(name) = read_name(&entry.path().join("name")) else {
            continue;
        };
        match classify(&name) {
            Class::Modem => {
                let n = info.num_modems as usize;
                if n >= MAX_MODEMS {
                    return Err(Error::TooManyModems);
                }
                fill_subsystem(&mut info.mdm_list[n], MDM_TYPE_INTERNAL, &name);
                info.num_modems += 1;
            }
            Class::Additional(type_) => {
                let n = info.num_additional as usize;
                if n >= MAX_ADDITIONAL {
                    return Err(Error::TooManyAdditional);
                }
                fill_subsystem(&mut info.extra_list[n], type_, &name);
                info.num_additional += 1;
            }
            Class::Ignored => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{get_str, MDM_TYPE_EXTERNAL};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh temporary directory standing for `/`, removed on drop.
    struct FakeRoot(PathBuf);

    impl FakeRoot {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "mdmdetect-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            FakeRoot(dir)
        }

        /// Adds `<base>/<dir>/name` containing `name` and a newline, as
        /// sysfs shows it.
        fn add(&self, base: &str, dir: &str, name: &str) -> &Self {
            let d = self.0.join(base).join(dir);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("name"), format!("{name}\n")).unwrap();
            self
        }

        fn subsys(&self, dir: &str, name: &str) -> &Self {
            self.add(MSM_SUBSYS_DEVICES, dir, name)
        }

        fn opts(&self, remoteproc_fallback: bool) -> Options {
            Options {
                root: self.0.clone(),
                remoteproc_fallback,
            }
        }
    }

    impl Drop for FakeRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// doha on the 4.14 kernel (observed tree in the document).
    fn doha_tree() -> FakeRoot {
        let root = FakeRoot::new();
        for (i, name) in ["modem", "adsp", "cdsp", "ipa_fws", "venus", "a610_zap"]
            .iter()
            .enumerate()
        {
            root.subsys(&format!("subsys{i}"), name);
            // Attributes the library must not depend on.
            let d = root.0.join(MSM_SUBSYS_DEVICES).join(format!("subsys{i}"));
            fs::write(d.join("state"), "ONLINE\n").unwrap();
            fs::write(d.join("firmware_name"), format!("{name}\n")).unwrap();
        }
        root
    }

    /// A struct as a caller would pass it in, but filled with a pattern
    /// instead of zeroes, to see which bytes get written.
    fn patterned() -> DevInfo {
        let mut info = DevInfo::zeroed();
        // SAFETY: DevInfo is plain old data (ints and byte arrays), any
        // byte pattern is a valid value.
        unsafe {
            core::ptr::write_bytes(
                &mut info as *mut DevInfo as *mut u8,
                0xa5,
                size_of_val(&info),
            )
        };
        info
    }

    fn assert_modem_entry(e: &MdmInfo, type_: core::ffi::c_int, name: &str) {
        assert_eq!(e.type_, type_);
        assert_eq!(get_str(&e.name), name.as_bytes());
        assert_eq!(get_str(&e.link), b"SMD");
        assert_eq!(
            get_str(&e.powerup_node),
            format!("/dev/subsys_{name}").as_bytes()
        );
        assert_eq!(get_str(&e.drv_port), b"N/A");
        assert_eq!(
            get_str(&e.ramdump_path),
            format!("/data/vendor/tombstones/{name}").as_bytes()
        );
        assert_eq!(get_str(&e.esoc_node), b"N/A");
    }

    #[test]
    fn doha_reports_one_internal_modem() {
        let root = doha_tree();
        let mut info = DevInfo::zeroed();
        fill(&root.opts(false), &mut info).unwrap();
        assert_eq!(info.num_modems, 1);
        assert_eq!(info.num_additional, 0);
        assert_modem_entry(&info.mdm_list[0], MDM_TYPE_INTERNAL, "modem");
        assert_ne!(info.mdm_list[0].type_, MDM_TYPE_EXTERNAL);
        // Not written: stays as the caller's memset left it.
        assert_eq!(info.mdm_list[0].extra_link_info, [0; NAME_LEN]);
        // Nothing else touched.
        let zero = MdmInfo::zeroed();
        for e in info.mdm_list[1..].iter().chain(info.extra_list.iter()) {
            assert_eq!(*e, zero);
        }
    }

    #[test]
    fn fields_are_nul_padded_and_others_untouched() {
        let root = doha_tree();
        let mut info = patterned();
        fill(&root.opts(false), &mut info).unwrap();
        assert_eq!(info.num_modems, 1);
        assert_eq!(info.num_additional, 0);
        let e = &info.mdm_list[0];
        assert_modem_entry(e, MDM_TYPE_INTERNAL, "modem");
        assert!(e.name[5..].iter().all(|&b| b == 0));
        assert!(e.powerup_node[17..].iter().all(|&b| b == 0));
        // Fields and entries the library doesn't fill keep the caller's bytes.
        assert!(e.extra_link_info.iter().all(|&b| b == 0xa5));
        let pattern = patterned();
        assert_eq!(info.mdm_list[1..], pattern.mdm_list[1..]);
        assert_eq!(info.extra_list, pattern.extra_list);
    }

    #[test]
    fn missing_subsys_bus_fails_with_zero_counts() {
        let root = FakeRoot::new();
        let mut info = patterned();
        let err = fill(&root.opts(false), &mut info).unwrap_err();
        assert!(matches!(err, Error::NoSubsystems(..)), "{err}");
        assert_eq!(info.num_modems, 0);
        assert_eq!(info.num_additional, 0);
    }

    #[test]
    fn missing_root_fails() {
        let root = FakeRoot::new();
        let opts = Options {
            root: root.0.join("does-not-exist"),
            remoteproc_fallback: true,
        };
        let mut info = DevInfo::zeroed();
        assert!(matches!(
            fill(&opts, &mut info),
            Err(Error::NoSubsystems(..))
        ));
        assert_eq!((info.num_modems, info.num_additional), (0, 0));
    }

    #[test]
    fn empty_subsys_bus_succeeds_with_zero_counts() {
        let root = FakeRoot::new();
        fs::create_dir_all(root.0.join(MSM_SUBSYS_DEVICES)).unwrap();
        let mut info = patterned();
        fill(&root.opts(false), &mut info).unwrap();
        assert_eq!((info.num_modems, info.num_additional), (0, 0));
    }

    #[test]
    fn classification() {
        let root = FakeRoot::new();
        root.subsys("subsys0", "esoc0")
            .subsys("subsys1", "modem")
            .subsys("subsys2", "slpi")
            .subsys("subsys3", "spss")
            .subsys("subsys4", "adsp")
            .subsys("subsys5", "slpi_extra")
            .subsys(".hidden", "modem");
        let mut info = DevInfo::zeroed();
        fill(&root.opts(false), &mut info).unwrap();
        assert_eq!(info.num_modems, 1);
        assert_modem_entry(&info.mdm_list[0], MDM_TYPE_INTERNAL, "modem");
        assert_eq!(info.num_additional, 2);
        let mut extra: Vec<_> = info.extra_list[..2]
            .iter()
            .map(|e| (e.type_, get_str(&e.name).to_vec()))
            .collect();
        extra.sort();
        assert_eq!(
            extra,
            vec![
                (MDM_TYPE_SENSOR_DSP, b"slpi".to_vec()),
                (MDM_TYPE_SECURE_PROC, b"spss".to_vec())
            ]
        );
        for e in &info.extra_list[..2] {
            assert_modem_entry(e, e.type_, std::str::from_utf8(get_str(&e.name)).unwrap());
        }
    }

    #[test]
    fn unreadable_entries_are_skipped() {
        let root = doha_tree();
        // A device directory without a name attribute.
        fs::create_dir_all(root.0.join(MSM_SUBSYS_DEVICES).join("subsys9")).unwrap();
        let mut info = DevInfo::zeroed();
        fill(&root.opts(false), &mut info).unwrap();
        assert_eq!(info.num_modems, 1);
    }

    #[test]
    fn long_names_are_truncated() {
        let root = FakeRoot::new();
        let long = format!("modem{}", "x".repeat(60));
        root.subsys("subsys0", &long);
        let mut info = DevInfo::zeroed();
        fill(&root.opts(false), &mut info).unwrap();
        let name = get_str(&info.mdm_list[0].name);
        assert_eq!(name.len(), NAME_LEN - 1);
        assert_eq!(name, &long.as_bytes()[..NAME_LEN - 1]);
    }

    #[test]
    fn five_modems_is_an_error_with_four_counted() {
        let root = FakeRoot::new();
        for i in 0..5 {
            root.subsys(&format!("subsys{i}"), &format!("modem{i}"));
        }
        let mut info = DevInfo::zeroed();
        assert!(matches!(
            fill(&root.opts(false), &mut info),
            Err(Error::TooManyModems)
        ));
        assert_eq!(info.num_modems, MAX_MODEMS as i32);
    }

    #[test]
    fn four_modems_fit() {
        let root = FakeRoot::new();
        for i in 0..4 {
            root.subsys(&format!("subsys{i}"), &format!("modem{i}"));
        }
        let mut info = DevInfo::zeroed();
        fill(&root.opts(false), &mut info).unwrap();
        assert_eq!(info.num_modems, 4);
    }

    #[test]
    fn nine_additional_is_an_error() {
        let root = FakeRoot::new();
        for i in 0..9 {
            root.subsys(
                &format!("subsys{i}"),
                if i % 2 == 0 { "slpi" } else { "spss" },
            );
        }
        let mut info = DevInfo::zeroed();
        assert!(matches!(
            fill(&root.opts(false), &mut info),
            Err(Error::TooManyAdditional)
        ));
        assert_eq!(info.num_additional, MAX_ADDITIONAL as i32);
    }

    #[test]
    fn esoc_devices_fail() {
        let root = doha_tree();
        let esoc = root.0.join(ESOC_DEVICES).join("esoc0");
        fs::create_dir_all(&esoc).unwrap();
        let mut info = DevInfo::zeroed();
        assert!(matches!(
            fill(&root.opts(false), &mut info),
            Err(Error::EsocPresent(_))
        ));
        assert_eq!((info.num_modems, info.num_additional), (0, 0));
    }

    #[test]
    fn empty_esoc_bus_is_ignored() {
        let root = doha_tree();
        fs::create_dir_all(root.0.join(ESOC_DEVICES)).unwrap();
        let mut info = DevInfo::zeroed();
        fill(&root.opts(false), &mut info).unwrap();
        assert_eq!(info.num_modems, 1);
    }

    /// A mainline tree: no downstream buses, remote processors in the
    /// remoteproc class.
    fn mainline_tree() -> FakeRoot {
        let root = FakeRoot::new();
        for (i, name) in ["adsp", "cdsp", "modem"].iter().enumerate() {
            root.add(REMOTEPROC_CLASS, &format!("remoteproc{i}"), name);
        }
        root
    }

    #[test]
    fn mainline_without_fallback_fails() {
        let root = mainline_tree();
        let mut info = patterned();
        assert!(matches!(
            fill(&root.opts(false), &mut info),
            Err(Error::NoSubsystems(..))
        ));
        assert_eq!((info.num_modems, info.num_additional), (0, 0));
    }

    #[test]
    fn mainline_with_fallback_reports_the_modem() {
        let root = mainline_tree();
        let mut info = DevInfo::zeroed();
        fill(&root.opts(true), &mut info).unwrap();
        assert_eq!((info.num_modems, info.num_additional), (1, 0));
        assert_modem_entry(&info.mdm_list[0], MDM_TYPE_INTERNAL, "modem");
    }

    #[test]
    fn fallback_prefers_msm_subsys() {
        let root = doha_tree();
        root.add(REMOTEPROC_CLASS, "remoteproc0", "modem");
        root.add(REMOTEPROC_CLASS, "remoteproc1", "modem2");
        let mut info = DevInfo::zeroed();
        fill(&root.opts(true), &mut info).unwrap();
        assert_eq!(info.num_modems, 1);
    }

    #[test]
    fn mainline_with_fallback_and_no_remoteproc_fails() {
        let root = FakeRoot::new();
        let mut info = DevInfo::zeroed();
        assert!(matches!(
            fill(&root.opts(true), &mut info),
            Err(Error::NoSubsystems(..))
        ));
    }
}
