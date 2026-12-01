// SPDX-License-Identifier: Apache-2.0

//! Builds `tests/c/abi_test.c` against `include/mdm_detect.h` and the
//! `libmdmdetect.so` cargo just built, and runs it on fake sysfs trees.
//! This checks the C header and the exported symbols, not only the Rust
//! side. Skipped when no host C compiler (`$CC` or `cc`) is found.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_cdylib() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let deps = exe.parent()?;
    [deps, deps.parent()?]
        .iter()
        .map(|d| d.join("libmdmdetect.so"))
        .find(|p| p.exists())
}

fn write_name(dir: &Path, name: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("name"), format!("{name}\n")).unwrap();
}

#[test]
fn c_program_through_the_shared_library() {
    let Some(lib) = find_cdylib() else {
        panic!("libmdmdetect.so not found next to the test binary");
    };
    let cc = env::var("CC").unwrap_or_else(|_| "cc".into());
    if Command::new(&cc).arg("--version").output().is_err() {
        eprintln!("skipped: no C compiler ({cc})");
        return;
    }

    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let work = Path::new(env!("CARGO_TARGET_TMPDIR")).join("mdmdetect-c-abi");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).unwrap();

    // doha on 4.14, an empty bus, and no bus at all.
    let doha = work.join("doha");
    for (i, name) in ["modem", "adsp", "cdsp", "ipa_fws", "venus", "a610_zap"]
        .iter()
        .enumerate()
    {
        write_name(
            &doha.join(format!("sys/bus/msm_subsys/devices/subsys{i}")),
            name,
        );
    }
    let empty = work.join("empty");
    fs::create_dir_all(empty.join("sys/bus/msm_subsys/devices")).unwrap();
    let missing = work.join("missing");
    fs::create_dir_all(&missing).unwrap();

    let exe = work.join("abi_test");
    let libdir = lib.parent().unwrap();
    let status = Command::new(&cc)
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror"])
        .arg("-I")
        .arg(manifest.join("include"))
        .arg(manifest.join("tests/c/abi_test.c"))
        .arg("-o")
        .arg(&exe)
        .arg(format!("-L{}", libdir.display()))
        .arg(format!("-Wl,-rpath,{}", libdir.display()))
        .arg("-lmdmdetect")
        .status()
        .expect("run C compiler");
    assert!(status.success(), "compiling abi_test.c failed");

    let out = Command::new(&exe)
        .args([&doha, &empty, &missing])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "abi_test failed:\n{stdout}{stderr}");
    assert!(stdout.contains("all checks passed"), "{stdout}");
}
