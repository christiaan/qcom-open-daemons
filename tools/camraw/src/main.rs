// SPDX-License-Identifier: Apache-2.0

//! camraw: proof of concept for doha_android#127. Grabs one RAW10 frame
//! from the Moto G8 Plus (doha) front camera (S5K2X5, slot 1) through the
//! camera_v2 kernel driver's ioctls, without any Qualcomm camera library:
//! sensor power-up and register lists, CSIPHY 2 / CSID 2 / ISPIF, and the
//! VFE0 RDI0 write master into a dma-buf the program allocated itself.
//!
//! Written only from the clean-room document camera-raw.md (private, not
//! in doha-mainline) and the
//! kernel's UAPI headers and GPL driver source. Section numbers in the
//! comments ("doc 8.3") refer to that document.

// c_char is u8 on ARM and i8 on x86 hosts, so `as u8` is needed for host tests.
#![allow(clippy::needless_range_loop, clippy::unnecessary_cast)]

mod ioc;
mod reglist;
#[allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    dead_code,
    clippy::all
)]
mod uapi;

use reglist::RegList;
use std::ffi::CString;
use std::fs;
use std::io::Write;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use uapi::*;

const SENSOR_NAME: &str = "mot_s5k2x5sp";
const WIDTH: u32 = 2880;
const HEIGHT: u32 = 2160;
const SCAN_LINES: u32 = 2176;
const STRIDE: usize = 3600; // RAW10: 2880 * 10 / 8
const BUF_LEN: u32 = 0x778800; // 7835648, as observed
const NUM_BUFS: usize = 3;
const FOURCC_GB10: u32 = 0x30314247;
const BUF_TYPE_MPLANE: u32 = v4l2_buf_type_V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
const MEM_USERPTR: u32 = v4l2_memory_V4L2_MEMORY_USERPTR;
const INIT_FRAME_DROP: u32 = 2;

// ---------------------------------------------------------------- helpers

fn t0() -> Instant {
    use std::sync::OnceLock;
    static T: OnceLock<Instant> = OnceLock::new();
    *T.get_or_init(Instant::now)
}

macro_rules! log {
    ($($a:tt)*) => {{
        let e = t0().elapsed();
        eprintln!("[{:4}.{:03}] {}", e.as_secs(), e.subsec_millis(), format!($($a)*));
    }};
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn errstr(e: i32) -> String {
    format!("{} ({})", std::io::Error::from_raw_os_error(e), e)
}

/// One ioctl, logged. Returns the (non-negative) return value.
fn xioctl<T>(fd: i32, req: u32, arg: *mut T, what: &str) -> Result<i32, String> {
    let rc = unsafe { libc::ioctl(fd, req as _, arg) };
    if rc < 0 {
        let e = errno();
        log!("{what}: FAILED {}", errstr(e));
        return Err(format!("{what}: {}", errstr(e)));
    }
    log!("{what}: ok (rc {rc})");
    Ok(rc)
}

fn open_node(path: &str, flags: i32) -> Result<i32, String> {
    let c = CString::new(path).unwrap();
    let fd = unsafe { libc::open(c.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        let e = errno();
        return Err(format!("open {path}: {}", errstr(e)));
    }
    log!("open {path} -> fd {fd}");
    Ok(fd)
}

fn close(fd: &mut i32) {
    if *fd >= 0 {
        unsafe { libc::close(*fd) };
        *fd = -1;
    }
}

/// Wait for `events` on `fd`; true if they arrived before the timeout.
fn poll1(fd: i32, events: i16, timeout: Duration) -> bool {
    let mut p = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    let rc = unsafe { libc::poll(&mut p, 1, timeout.as_millis() as i32) };
    rc > 0 && (p.revents & events) != 0
}

/// `(device path, sysfs name)` of every video4linux node.
fn v4l_nodes() -> Vec<(String, String)> {
    let mut v = Vec::new();
    if let Ok(rd) = fs::read_dir("/sys/class/video4linux") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if let Ok(name) = fs::read_to_string(e.path().join("name")) {
                v.push((format!("/dev/{n}"), name.trim().to_string()));
            }
        }
    }
    // Numeric order, so the log reads like the doc's table.
    v.sort_by_key(|(p, _)| {
        let digits: String = p.chars().filter(|c| c.is_ascii_digit()).collect();
        (p.contains("subdev"), digits.parse::<u32>().unwrap_or(0))
    });
    v
}

fn nodes_named<'a>(all: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    all.iter()
        .filter(|(_, n)| n == name)
        .map(|(p, _)| p.as_str())
        .collect()
}

fn parse_num(s: &str) -> Result<u32, String> {
    let r = if let Some(h) = s.strip_prefix("0x") {
        u32::from_str_radix(h, 16)
    } else {
        s.parse()
    };
    r.map_err(|e| format!("bad number {s:?}: {e}"))
}

// ---------------------------------------------------------------- options

struct Opts {
    lists: PathBuf,
    out: PathBuf,
    otp_0a02: bool,
    controllable: bool,
    heap_id: u32,
    ion_flags: u32,
    exposure: Option<(u16, u16, u16)>,
    skip_frames: u32,
    dry_run: bool,
}

const USAGE: &str = "usage: camraw [options]
  --lists DIR        register-list directory (default /data/local/tmp/camraw)
  --out FILE         output RAW10 file (default <lists>/frame.raw10)
  --otp-0a02         also send the observed 0x0A02=0x00FE write (doc fallback only)
  --path-b           controllable_output=0 (every frame written; not observed)
  --heap N           ion heap id (default 25, ION_SYSTEM_HEAP_ID)
  --ion-flags N      ion alloc flags (default 0)
  --exposure FL:COARSE:GAIN  own exposure block instead of 04-exposure-first.tsv
                     (hex or decimal; coarse <= FL-8, gain 0x20..0x200)
  --skip N           frames to let pass before requesting one (default 4)
  --dry-run          load and check the lists, find nodes, touch no hardware";

fn parse_opts() -> Result<Opts, String> {
    let mut o = Opts {
        lists: PathBuf::from("/data/local/tmp/camraw"),
        out: PathBuf::new(),
        otp_0a02: false,
        controllable: true,
        heap_id: ion_heap_ids_ION_SYSTEM_HEAP_ID as u32,
        ion_flags: 0,
        exposure: None,
        skip_frames: 4,
        dry_run: false,
    };
    let mut a = std::env::args().skip(1);
    while let Some(arg) = a.next() {
        let mut val = || a.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--lists" => o.lists = PathBuf::from(val()?),
            "--out" => o.out = PathBuf::from(val()?),
            "--otp-0a02" => o.otp_0a02 = true,
            "--path-b" => o.controllable = false,
            "--heap" => o.heap_id = parse_num(&val()?)?,
            "--ion-flags" => o.ion_flags = parse_num(&val()?)?,
            "--skip" => o.skip_frames = parse_num(&val()?)?,
            "--dry-run" => o.dry_run = true,
            "--exposure" => {
                let v = val()?;
                let p: Vec<&str> = v.split(':').collect();
                if p.len() != 3 {
                    return Err("--exposure wants FL:COARSE:GAIN".into());
                }
                o.exposure = Some((
                    parse_num(p[0])? as u16,
                    parse_num(p[1])? as u16,
                    parse_num(p[2])? as u16,
                ));
            }
            "-h" | "--help" => return Err(USAGE.into()),
            _ => return Err(format!("unknown option {arg}\n{USAGE}")),
        }
    }
    if o.out.as_os_str().is_empty() {
        o.out = o.lists.join("frame.raw10");
    }
    if o.heap_id >= 32 {
        return Err("--heap must be < 32".into());
    }
    Ok(o)
}

// ---------------------------------------------------------------- state

struct Buf {
    fd: i32,
    ptr: *mut u8,
}

/// Everything opened or started so far; `teardown` undoes it in the doc's
/// stop and power-down order (doc 14, 15) whatever step failed.
struct Cam {
    config: i32,
    sensor: i32,
    csiphy: i32,
    csid: i32,
    ispif: i32,
    vfe: i32,
    session: i32,
    raw: i32,
    bufs: Vec<Buf>,
    session_id: u32,
    stream_id: u32,
    stream_handle: u32,
    buf_handle: u32,
    csid_version: u32,
    // progress flags
    csid_up: bool,
    csiphy_up: bool,
    powered: bool,
    smmu: bool,
    stream_requested: bool,
    bufs_requested: bool,
    bufq_added: bool,
    raw_streamon: bool,
    reqbufs: bool,
    sensor_streaming: bool,
    vfe_started: bool,
    ispif_started: bool,
    lane: msm_camera_csi_lane_params,
    ispif_params: Box<msm_ispif_param_data_ext>,
}

impl Cam {
    fn new() -> Cam {
        Cam {
            config: -1,
            sensor: -1,
            csiphy: -1,
            csid: -1,
            ispif: -1,
            vfe: -1,
            session: -1,
            raw: -1,
            bufs: Vec::new(),
            session_id: 0,
            stream_id: 0,
            stream_handle: 0,
            buf_handle: 0,
            csid_version: 0,
            csid_up: false,
            csiphy_up: false,
            powered: false,
            smmu: false,
            stream_requested: false,
            bufs_requested: false,
            bufq_added: false,
            raw_streamon: false,
            reqbufs: false,
            sensor_streaming: false,
            vfe_started: false,
            ispif_started: false,
            lane: msm_camera_csi_lane_params {
                csi_lane_assign: 0x4320,
                csi_lane_mask: 0x1f,
            },
            ispif_params: Box::new(unsafe { zeroed() }),
        }
    }

    // ---- sensor

    fn sensor_cfg(&self, cfg: &mut sensorb_cfg_data, what: &str) -> Result<i32, String> {
        xioctl(self.sensor, ioc::SENSOR_CFG, cfg, what)
    }

    fn write_list(&self, l: &RegList, cfgtype: msm_sensor_cfg_type_t) -> Result<(), String> {
        let mut arr: Vec<msm_camera_i2c_reg_array> = l
            .writes
            .iter()
            .map(|w| msm_camera_i2c_reg_array {
                reg_addr: w.addr,
                reg_data: w.value,
                delay: w.delay,
            })
            .collect();
        let mut setting = msm_camera_i2c_reg_setting {
            reg_setting: arr.as_mut_ptr(),
            size: arr.len() as u16,
            addr_type: l.addr_type,
            data_type: l.data_type,
            delay: l.setting_delay,
        };
        let mut cfg: sensorb_cfg_data = unsafe { zeroed() };
        cfg.cfgtype = cfgtype as i32;
        cfg.cfg.setting = &mut setting as *mut _ as *mut libc::c_void;
        let what = format!("sensor cfgtype {cfgtype} {} ({} writes)", l.name, arr.len());
        self.sensor_cfg(&mut cfg, &what).map(|_| ())
    }

    fn sensor_simple(&self, cfgtype: msm_sensor_cfg_type_t, what: &str) -> Result<(), String> {
        let mut cfg: sensorb_cfg_data = unsafe { zeroed() };
        cfg.cfgtype = cfgtype as i32;
        self.sensor_cfg(&mut cfg, what).map(|_| ())
    }

    // ---- CSID / CSIPHY

    fn csid_cfg(&self, cfg: &mut csid_cfg_data, what: &str) -> Result<i32, String> {
        xioctl(self.csid, ioc::CSID_IO_CFG, cfg, what)
    }

    fn csiphy_cfg(&self, cfg: &mut csiphy_cfg_data, what: &str) -> Result<i32, String> {
        xioctl(self.csiphy, ioc::CSIPHY_IO_CFG, cfg, what)
    }

    // ---- ISPIF

    fn ispif_ext(&mut self, cfg_type: ispif_cfg_type_t, what: &str) -> Result<(), String> {
        let mut c = ispif_cfg_data_ext {
            cfg_type,
            data: &mut *self.ispif_params as *mut _ as *mut libc::c_void,
            size: size_of::<msm_ispif_param_data_ext>() as u32,
        };
        xioctl(self.ispif, ioc::ISPIF_CFG_EXT, &mut c, what).map(|_| ())
    }

    // ---- VFE

    fn update_stream(
        &self,
        update_type: msm_vfe_axi_stream_update_type,
        what: &str,
    ) -> Result<(), String> {
        let mut u: Box<msm_vfe_axi_stream_update_cmd> = Box::new(unsafe { zeroed() });
        u.num_streams = 1;
        u.update_type = update_type;
        unsafe {
            u.__bindgen_anon_1.update_info[0].stream_handle = self.stream_handle;
            u.__bindgen_anon_1.update_info[0].output_format = 0;
            u.__bindgen_anon_1.update_info[0].user_stream_id = self.stream_id;
        }
        xioctl(self.vfe, ioc::ISP_UPDATE_STREAM, &mut *u, what).map(|_| ())
    }

    fn request_frame(&self, frame_id: u32) -> Result<(), String> {
        let mut u: Box<msm_vfe_axi_stream_update_cmd> = Box::new(unsafe { zeroed() });
        u.num_streams = 1;
        u.update_type = msm_vfe_axi_stream_update_type_UPDATE_STREAM_REQUEST_FRAMES_VER2;
        unsafe {
            let r = &mut u.__bindgen_anon_1.req_frm_ver2;
            r.stream_handle = self.stream_handle;
            r.user_stream_id = self.stream_id;
            r.frame_id = frame_id;
            r.buf_index = 0xFFFF_FFFF;
        }
        xioctl(
            self.vfe,
            ioc::ISP_UPDATE_STREAM,
            &mut *u,
            &format!("VFE request frame {frame_id}"),
        )
        .map(|_| ())
    }

    fn cfg_stream(&self, cmd: msm_vfe_axi_stream_cmd, what: &str) -> Result<(), String> {
        let mut c: msm_vfe_axi_stream_cfg_cmd = unsafe { zeroed() };
        c.num_streams = 1;
        c.stream_handle[0] = self.stream_handle;
        c.cmd = cmd;
        xioctl(self.vfe, ioc::ISP_CFG_STREAM, &mut c, what).map(|_| ())
    }

    fn smmu(&self, security_mode: u32, iommu_attach_mode: u32, what: &str) -> Result<(), String> {
        let mut s = msm_vfe_smmu_attach_cmd {
            security_mode,
            iommu_attach_mode,
        };
        xioctl(self.vfe, ioc::ISP_SMMU_ATTACH, &mut s, what).map(|_| ())
    }

    // ---- teardown (doc 14 and 15); errors are logged and ignored

    fn teardown(&mut self, stream_off: &Option<RegList>) {
        log!("--- teardown");
        if self.ispif_started {
            let _ = self.ispif_ext(
                ispif_cfg_type_t_ISPIF_STOP_IMMEDIATELY,
                "ISPIF STOP_IMMEDIATELY",
            );
            self.ispif_started = false;
        }
        if self.vfe_started {
            let _ = self.cfg_stream(
                msm_vfe_axi_stream_cmd_STOP_IMMEDIATELY,
                "VFE CFG_STREAM STOP_IMMEDIATELY",
            );
            self.vfe_started = false;
        }
        if self.bufq_added {
            let _ = self.update_stream(
                msm_vfe_axi_stream_update_type_UPDATE_STREAM_REMOVE_BUFQ,
                "VFE REMOVE_BUFQ",
            );
            self.bufq_added = false;
        }
        if self.bufs_requested {
            let mut r: msm_isp_buf_request = unsafe { zeroed() };
            r.session_id = self.session_id;
            r.stream_id = self.stream_id;
            r.handle = self.buf_handle;
            let _ = xioctl(self.vfe, ioc::ISP_RELEASE_BUF, &mut r, "VFE RELEASE_BUF");
            self.bufs_requested = false;
        }
        if self.stream_requested {
            let mut r = msm_vfe_axi_stream_release_cmd {
                stream_handle: self.stream_handle,
            };
            let _ = xioctl(
                self.vfe,
                ioc::ISP_RELEASE_STREAM,
                &mut r,
                "VFE RELEASE_STREAM",
            );
            self.stream_requested = false;
        }
        if self.smmu {
            let _ = self.smmu(0, msm_vfe_iommu_type_IOMMU_DETACH, "VFE SMMU detach");
            self.smmu = false;
        }
        if self.sensor_streaming || self.powered {
            if let Some(l) = stream_off {
                let _ = self.write_list(l, msm_sensor_cfg_type_t_CFG_WRITE_I2C_ARRAY);
            }
            self.sensor_streaming = false;
        }
        if self.raw >= 0 {
            if self.raw_streamon {
                let mut t: i32 = BUF_TYPE_MPLANE as i32;
                let _ = xioctl(self.raw, ioc::STREAMOFF, &mut t, "RAW STREAMOFF");
                self.raw_streamon = false;
            }
            if self.reqbufs {
                let mut rb: v4l2_requestbuffers = unsafe { zeroed() };
                rb.count = 0;
                rb.type_ = BUF_TYPE_MPLANE;
                rb.memory = MEM_USERPTR;
                let _ = xioctl(self.raw, ioc::REQBUFS, &mut rb, "RAW REQBUFS 0");
                self.reqbufs = false;
            }
        }
        close(&mut self.raw);
        close(&mut self.session);
        for b in self.bufs.drain(..) {
            unsafe { libc::munmap(b.ptr as *mut libc::c_void, BUF_LEN as usize) };
            unsafe { libc::close(b.fd) };
        }
        close(&mut self.vfe);
        close(&mut self.ispif);
        if self.csiphy_up {
            let mut lane = self.lane;
            let mut c: csiphy_cfg_data = unsafe { zeroed() };
            c.cfgtype = csiphy_cfg_type_t_CSIPHY_RELEASE;
            c.cfg.csi_lane_params = &mut lane;
            let _ = self.csiphy_cfg(&mut c, "CSIPHY RELEASE");
            self.csiphy_up = false;
        }
        if self.csid_up {
            let mut c: csid_cfg_data = unsafe { zeroed() };
            c.cfgtype = csid_cfg_type_t_CSID_RELEASE;
            let _ = self.csid_cfg(&mut c, "CSID RELEASE");
            self.csid_up = false;
        }
        if self.powered {
            let _ = self.sensor_simple(msm_sensor_cfg_type_t_CFG_POWER_DOWN, "sensor POWER_DOWN");
            self.powered = false;
        }
        close(&mut self.sensor);
        close(&mut self.csiphy);
        close(&mut self.csid);
        close(&mut self.config);
        log!("--- teardown done");
    }
}

// ---------------------------------------------------------------- lists

struct Lists {
    stop_setting: RegList,
    init1: RegList,
    init2: RegList,
    mode: RegList,
    exposure: RegList,
    stream_on: RegList,
    stream_off: RegList,
}

fn load_lists(o: &Opts) -> Result<Lists, String> {
    let d = &o.lists;
    let l = Lists {
        stop_setting: RegList::load(d, "00-stop-stream-setting.tsv", false)?,
        init1: RegList::load(d, "01-init-part1.tsv", o.otp_0a02)?,
        init2: RegList::load(d, "02-init-part2.tsv", false)?,
        mode: RegList::load(d, "03-mode-2880x2160.tsv", false)?,
        exposure: match o.exposure {
            Some((fl, c, g)) => RegList::exposure(fl, c, g)?,
            None => RegList::load(d, "04-exposure-first.tsv", false)?,
        },
        stream_on: RegList::load(d, "05-stream-on.tsv", false)?,
        stream_off: RegList::load(d, "06-stream-off.tsv", false)?,
    };
    for x in [
        &l.stop_setting,
        &l.init1,
        &l.init2,
        &l.mode,
        &l.exposure,
        &l.stream_on,
        &l.stream_off,
    ] {
        log!(
            "list {}: {} writes, addr_type {} data_type {}",
            x.name,
            x.writes.len(),
            x.addr_type,
            x.data_type
        );
    }
    Ok(l)
}

// ---------------------------------------------------------------- run

fn run(o: &Opts, l: &Lists, cam: &mut Cam) -> Result<(), String> {
    let nodes = v4l_nodes();

    // doc 0: camera server node, daemon disabled.
    let cfg_node = *nodes_named(&nodes, "msm-config")
        .first()
        .ok_or("no msm-config node")?;
    cam.config = open_node(cfg_node, libc::O_RDWR)?;
    let mut ev: msm_v4l2_event_data = unsafe { zeroed() };
    xioctl(
        cam.config,
        ioc::DAEMON_DISABLED,
        &mut ev,
        "msm-config DAEMON_DISABLED",
    )?;

    // doc 2: sensor discovery.
    let sensor_node = *nodes_named(&nodes, SENSOR_NAME)
        .first()
        .ok_or("no front sensor subdev")?;
    cam.sensor = open_node(sensor_node, libc::O_RDWR)?;
    let mut si: sensorb_cfg_data = unsafe { zeroed() };
    si.cfgtype = msm_sensor_cfg_type_t_CFG_GET_SENSOR_INFO as i32;
    cam.sensor_cfg(&mut si, "sensor GET_SENSOR_INFO")?;
    let info = unsafe { si.cfg.sensor_info };
    let name: String = info
        .sensor_name
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8 as char)
        .collect();
    let phy_id = info.subdev_id[sensor_sub_module_t_SUB_MODULE_CSIPHY as usize];
    let csid_id = info.subdev_id[sensor_sub_module_t_SUB_MODULE_CSID as usize];
    log!(
        "sensor info: name {name} session {} position {} mount {} csiphy {phy_id} csid {csid_id}",
        info.session_id,
        info.position,
        info.sensor_mount_angle
    );
    if name != SENSOR_NAME || phy_id != 2 || csid_id != 2 {
        return Err("sensor info doesn't match the doc (name, CSIPHY 2, CSID 2)".into());
    }
    cam.session_id = info.session_id;

    // CSIPHY / CSID by GET_SUBDEV_ID, VFE0 by GET_ISP_ID.
    let pick_by_id = |name: &str, want: u32| -> Result<i32, String> {
        for p in nodes_named(&nodes, name) {
            let mut fd = open_node(p, libc::O_RDWR)?;
            let mut id: u32 = 0xffff_ffff;
            xioctl(
                fd,
                ioc::GET_SUBDEV_ID,
                &mut id,
                &format!("{p} GET_SUBDEV_ID"),
            )?;
            log!("{p}: {name} id {id}");
            if id == want {
                return Ok(fd);
            }
            close(&mut fd);
        }
        Err(format!("no {name} with id {want}"))
    };
    cam.csiphy = pick_by_id("msm_csiphy", phy_id as u32)?;
    cam.csid = pick_by_id("msm_csid", csid_id as u32)?;
    let ispif_node = *nodes_named(&nodes, "msm_ispif")
        .first()
        .ok_or("no msm_ispif")?;
    cam.ispif = open_node(ispif_node, libc::O_RDWR | libc::O_NONBLOCK)?;
    for p in nodes_named(&nodes, "vfe") {
        let mut fd = open_node(p, libc::O_RDWR | libc::O_NONBLOCK)?;
        let mut id: u32 = 0xffff_ffff;
        let mut reg: msm_vfe_reg_cfg_cmd = unsafe { zeroed() };
        reg.cmd_type = msm_vfe_reg_cfg_type_GET_ISP_ID;
        let mut c = msm_vfe_cfg_cmd2 {
            num_cfg: 1,
            cmd_len: 4,
            cfg_data: &mut id as *mut _ as *mut libc::c_void,
            cfg_cmd: &mut reg as *mut _ as *mut libc::c_void,
        };
        xioctl(fd, ioc::VFE_REG_CFG, &mut c, &format!("{p} GET_ISP_ID"))?;
        log!("{p}: vfe id {id}");
        if id == 0 {
            cam.vfe = fd;
            break;
        }
        close(&mut fd);
    }
    if cam.vfe < 0 {
        return Err("no VFE0".into());
    }
    let session_node = format!("/dev/video{}", cam.session_id);
    if !nodes
        .iter()
        .any(|(p, n)| *p == session_node && n == "msm-sensor")
    {
        return Err(format!("{session_node} isn't an msm-sensor node"));
    }

    // doc 3: CSID and CSIPHY init.
    let mut c: csid_cfg_data = unsafe { zeroed() };
    c.cfgtype = csid_cfg_type_t_CSID_INIT;
    cam.csid_cfg(&mut c, "CSID INIT")?;
    cam.csid_up = true;
    cam.csid_version = unsafe { c.cfg.csid_version };
    log!("csid_version {:#x}", cam.csid_version);
    let mut c: csiphy_cfg_data = unsafe { zeroed() };
    c.cfgtype = csiphy_cfg_type_t_CSIPHY_INIT;
    cam.csiphy_cfg(&mut c, "CSIPHY INIT")?;
    cam.csiphy_up = true;

    // doc 4: stop-stream setting, power-up.
    cam.write_list(
        &l.stop_setting,
        msm_sensor_cfg_type_t_CFG_SET_STOP_STREAM_SETTING,
    )?;
    cam.sensor_simple(msm_sensor_cfg_type_t_CFG_POWER_UP, "sensor POWER_UP")?;
    cam.powered = true;

    // doc 5: init lists, back to back.
    cam.write_list(&l.init1, msm_sensor_cfg_type_t_CFG_WRITE_I2C_ARRAY)?;
    cam.write_list(&l.init2, msm_sensor_cfg_type_t_CFG_WRITE_I2C_ARRAY)?;

    // doc 6: session and RAW stream fds.
    cam.session = open_node(&session_node, libc::O_RDWR | libc::O_NONBLOCK)?;
    let mut ctl = v4l2_control {
        id: MSM_CAMERA_PRIV_G_SESSION_ID,
        value: -1,
    };
    xioctl(
        cam.session,
        ioc::G_CTRL,
        &mut ctl,
        "session G_CTRL SESSION_ID",
    )?;
    log!("session id from G_CTRL: {}", ctl.value);
    cam.raw = open_node(&session_node, libc::O_RDWR | libc::O_NONBLOCK)?;
    let mut parm: v4l2_streamparm = unsafe { zeroed() };
    parm.type_ = BUF_TYPE_MPLANE;
    xioctl(cam.raw, ioc::S_PARM, &mut parm, "RAW S_PARM")?;
    cam.stream_id = unsafe { parm.parm.capture.extendedmode };
    log!("RAW stream id {}", cam.stream_id);
    if cam.stream_id & ISP_NATIVE_BUF_BIT != 0 {
        return Err("stream id has ISP_NATIVE_BUF_BIT".into());
    }
    let mut f: v4l2_format = unsafe { zeroed() };
    f.type_ = BUF_TYPE_MPLANE;
    let mut fd_: msm_v4l2_format_data = unsafe { zeroed() };
    fd_.type_ = BUF_TYPE_MPLANE;
    fd_.width = WIDTH;
    fd_.height = HEIGHT;
    fd_.pixelformat = FOURCC_GB10;
    fd_.num_planes = 1;
    fd_.plane_sizes[0] = BUF_LEN;
    unsafe {
        std::ptr::copy_nonoverlapping(
            &fd_ as *const _ as *const u8,
            f.fmt.raw_data.as_mut_ptr(),
            size_of::<msm_v4l2_format_data>(),
        )
    };
    xioctl(cam.raw, ioc::S_FMT, &mut f, "RAW S_FMT")?;

    // doc 7: buffers.
    for i in 0..NUM_BUFS {
        let mut ion = open_node("/dev/ion", libc::O_RDONLY)?;
        let mut a = ion_allocation_data {
            len: BUF_LEN as u64,
            heap_id_mask: 1 << o.heap_id,
            flags: o.ion_flags,
            fd: 0,
            unused: 0,
        };
        let r = xioctl(
            ion,
            ioc::ION_IOC_ALLOC,
            &mut a,
            &format!("ION_IOC_ALLOC buf {i} heap {}", o.heap_id),
        );
        close(&mut ion);
        r?;
        let bfd = a.fd as i32;
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                BUF_LEN as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                bfd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            let e = errno();
            unsafe { libc::close(bfd) };
            return Err(format!("mmap buf {i}: {}", errstr(e)));
        }
        unsafe { std::ptr::write_bytes(ptr as *mut u8, 0xAA, BUF_LEN as usize) };
        cam.bufs.push(Buf {
            fd: bfd,
            ptr: ptr as *mut u8,
        });
        log!("buf {i}: dma-buf fd {bfd}");
    }
    let mut rb: v4l2_requestbuffers = unsafe { zeroed() };
    rb.count = NUM_BUFS as u32;
    rb.type_ = BUF_TYPE_MPLANE;
    rb.memory = MEM_USERPTR;
    xioctl(cam.raw, ioc::REQBUFS, &mut rb, "RAW REQBUFS")?;
    cam.reqbufs = true;
    if rb.count != NUM_BUFS as u32 {
        return Err(format!("REQBUFS gave {} buffers", rb.count));
    }
    for i in 0..NUM_BUFS {
        let mut plane: v4l2_plane = unsafe { zeroed() };
        plane.length = BUF_LEN;
        plane.m.userptr = cam.bufs[i].fd as libc::c_ulong;
        let mut b: v4l2_buffer = unsafe { zeroed() };
        b.index = i as u32;
        b.type_ = BUF_TYPE_MPLANE;
        b.memory = MEM_USERPTR;
        b.length = 1;
        b.m.planes = &mut plane;
        xioctl(cam.raw, ioc::QBUF, &mut b, &format!("RAW QBUF {i}"))?;
    }
    let mut t: i32 = BUF_TYPE_MPLANE as i32;
    xioctl(cam.raw, ioc::STREAMON, &mut t, "RAW STREAMON")?;
    cam.raw_streamon = true;

    // doc 8: mode, CSIPHY, CSID, first exposure.
    cam.write_list(&l.mode, msm_sensor_cfg_type_t_CFG_WRITE_I2C_ARRAY)?;
    let mut phy = msm_camera_csiphy_params {
        lane_cnt: 4,
        settle_cnt: 14,
        lane_mask: 0x1f,
        combo_mode: 0,
        csid_core: 2,
        csiphy_clk: 0,
        csi_3phase: 0,
        data_rate: 0,
    };
    let mut c: csiphy_cfg_data = unsafe { zeroed() };
    c.cfgtype = csiphy_cfg_type_t_CSIPHY_CFG;
    c.cfg.csiphy_params = &mut phy;
    cam.csiphy_cfg(&mut c, "CSIPHY CFG")?;
    let mut vc = msm_camera_csid_vc_cfg {
        cid: 0,
        dt: 0x2B,
        decode_format: 0x2,
    };
    let mut cp: Box<msm_camera_csid_params> = Box::new(unsafe { zeroed() });
    cp.lane_cnt = 4;
    cp.lane_assign = 0x4320;
    cp.phy_sel = 2;
    cp.lut_params.num_cid = 1;
    cp.lut_params.vc_cfg_a[0] = vc;
    cp.lut_params.vc_cfg[0] = &mut vc;
    let mut c: csid_cfg_data = unsafe { zeroed() };
    c.cfgtype = csid_cfg_type_t_CSID_CFG;
    c.cfg.csid_params = &mut *cp;
    cam.csid_cfg(&mut c, "CSID CFG")?;
    cam.write_list(&l.exposure, msm_sensor_cfg_type_t_CFG_WRITE_I2C_ARRAY)?;

    // doc 9: ISPIF init.
    let mut ic: Box<ispif_cfg_data> = Box::new(unsafe { zeroed() });
    ic.cfg_type = ispif_cfg_type_t_ISPIF_SET_VFE_INFO;
    ic.__bindgen_anon_1.vfe_info.num_vfe = 2;
    xioctl(cam.ispif, ioc::ISPIF_CFG, &mut *ic, "ISPIF SET_VFE_INFO")?;
    let mut ic: Box<ispif_cfg_data> = Box::new(unsafe { zeroed() });
    ic.cfg_type = ispif_cfg_type_t_ISPIF_INIT;
    ic.__bindgen_anon_1.csid_version = cam.csid_version;
    xioctl(cam.ispif, ioc::ISPIF_CFG, &mut *ic, "ISPIF INIT")?;

    // doc 10: VFE0 input.
    cam.smmu(
        smmu_attach_mode_NON_SECURE_MODE,
        msm_vfe_iommu_type_IOMMU_ATTACH,
        "VFE SMMU attach",
    )?;
    cam.smmu = true;
    let mut inp: msm_vfe_input_cfg = unsafe { zeroed() };
    inp.d.rdi_cfg.cid = 0;
    inp.d.rdi_cfg.frame_based = 1;
    inp.input_src = msm_vfe_input_src_VFE_RAW_0;
    inp.input_pix_clk = 333749984;
    xioctl(cam.vfe, ioc::ISP_INPUT_CFG, &mut inp, "VFE INPUT_CFG RAW_0")?;

    // doc 11: RDI stream and buffers.
    let mut rq: Box<msm_vfe_axi_stream_request_cmd> = Box::new(unsafe { zeroed() });
    rq.session_id = cam.session_id;
    rq.stream_id = cam.stream_id;
    rq.output_format = FOURCC_GB10;
    rq.stream_src = msm_vfe_axi_stream_src_RDI_INTF_0;
    rq.plane_cfg[0].output_width = WIDTH;
    rq.plane_cfg[0].output_height = HEIGHT;
    rq.plane_cfg[0].output_stride = WIDTH;
    rq.plane_cfg[0].output_scan_lines = SCAN_LINES;
    rq.frame_base = 1;
    rq.init_frame_drop = INIT_FRAME_DROP;
    rq.frame_skip_pattern = msm_vfe_frame_skip_pattern_NO_SKIP;
    rq.controllable_output = o.controllable as u32;
    xioctl(
        cam.vfe,
        ioc::ISP_REQUEST_STREAM,
        &mut *rq,
        "VFE REQUEST_STREAM",
    )?;
    cam.stream_requested = true;
    cam.stream_handle = rq.axi_stream_handle;
    log!("axi_stream_handle {:#x}", cam.stream_handle);
    let mut br: msm_isp_buf_request_ver2 = unsafe { zeroed() };
    br.session_id = cam.session_id;
    br.stream_id = cam.stream_id;
    br.num_buf = NUM_BUFS as u8;
    br.buf_type = msm_isp_buf_type_ISP_PRIVATE_BUF;
    br.security_mode = smmu_attach_mode_NON_SECURE_MODE;
    xioctl(
        cam.vfe,
        ioc::ISP_REQUEST_BUF_VER2,
        &mut br,
        "VFE REQUEST_BUF_VER2",
    )?;
    cam.bufs_requested = true;
    cam.buf_handle = br.handle;
    log!("buf handle {:#x}", cam.buf_handle);
    for i in 0..NUM_BUFS {
        let mut q: msm_isp_qbuf_info = unsafe { zeroed() };
        q.handle = cam.buf_handle;
        q.buf_idx = i as i32;
        q.buffer.planes[0].addr = cam.bufs[i].fd as u32;
        q.buffer.planes[0].offset = 0;
        q.buffer.planes[0].length = BUF_LEN;
        q.buffer.num_planes = 1;
        xioctl(
            cam.vfe,
            ioc::ISP_ENQUEUE_BUF,
            &mut q,
            &format!("VFE ENQUEUE_BUF {i}"),
        )?;
    }
    cam.update_stream(
        msm_vfe_axi_stream_update_type_UPDATE_STREAM_ADD_BUFQ,
        "VFE ADD_BUFQ",
    )?;
    cam.bufq_added = true;
    let mask = (1u32 << msm_isp_event_mask_index_ISP_EVENT_MASK_INDEX_SOF)
        | (1u32 << msm_isp_event_mask_index_ISP_EVENT_MASK_INDEX_ERROR)
        | (1u32 << msm_isp_event_mask_index_ISP_EVENT_MASK_INDEX_IOMMU_P_FAULT)
        | (1u32 << msm_isp_event_mask_index_ISP_EVENT_MASK_INDEX_BUF_FATAL_ERROR)
        | (1u32 << msm_isp_event_mask_index_ISP_EVENT_MASK_INDEX_PING_PONG_MISMATCH);
    let mut sub: v4l2_event_subscription = unsafe { zeroed() };
    sub.type_ = mask;
    xioctl(
        cam.vfe,
        ioc::SUBSCRIBE_EVENT,
        &mut sub,
        &format!("VFE SUBSCRIBE_EVENT mask {mask:#x}"),
    )?;

    // doc 12: start.
    cam.write_list(&l.exposure, msm_sensor_cfg_type_t_CFG_WRITE_I2C_ARRAY)?;
    cam.write_list(&l.stream_on, msm_sensor_cfg_type_t_CFG_WRITE_I2C_ARRAY)?;
    cam.sensor_streaming = true;
    std::thread::sleep(Duration::from_millis(20));
    cam.cfg_stream(msm_vfe_axi_stream_cmd_START_STREAM, "VFE CFG_STREAM START")?;
    cam.vfe_started = true;
    {
        let p = &mut *cam.ispif_params;
        p.num = 1;
        p.entries[0].vfe_intf = msm_ispif_vfe_intf_VFE0;
        p.entries[0].intftype = msm_ispif_intftype_RDI0;
        p.entries[0].num_cids = 1;
        p.entries[0].cids = [0, 0, 0];
        p.entries[0].csid = msm_ispif_csid_CSID2;
    }
    cam.ispif_ext(ispif_cfg_type_t_ISPIF_CFG, "ISPIF CFG")?;
    cam.ispif_ext(ispif_cfg_type_t_ISPIF_CFG2, "ISPIF CFG2")?;
    cam.ispif_ext(ispif_cfg_type_t_ISPIF_CFG_STEREO, "ISPIF CFG_STEREO")?;
    cam.ispif_ext(
        ispif_cfg_type_t_ISPIF_START_FRAME_BOUNDARY,
        "ISPIF START_FRAME_BOUNDARY",
    )?;
    cam.ispif_started = true;

    // doc 13: get one frame.
    let idx = get_frame(o, cam)?;
    save_frame(o, cam, idx)
}

/// RDI0 start-of-frame on VFE0 (doc 13).
const SOF_RDI0: u32 = ISP_EVENT_SOF | msm_vfe_input_src_VFE_RAW_0;

/// Drain VFE events; returns the last RDI0 SOF frame id seen, if any.
fn drain_events(cam: &Cam, wait: Duration) -> Option<u32> {
    let mut last = None;
    let deadline = Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if !poll1(cam.vfe, libc::POLLPRI, left) {
            return last;
        }
        loop {
            let mut e: v4l2_event = unsafe { zeroed() };
            let rc = unsafe { libc::ioctl(cam.vfe, ioc::DQEVENT as _, &mut e) };
            if rc < 0 {
                break;
            }
            let d: msm_isp_event_data =
                unsafe { std::ptr::read_unaligned(e.u.data.as_ptr() as *const _) };
            if e.type_ == SOF_RDI0 {
                log!("event SOF RDI0 frame_id {}", d.frame_id);
                last = Some(d.frame_id);
            } else {
                let w: [u32; 8] =
                    unsafe { std::ptr::read_unaligned(e.u.data.as_ptr() as *const _) };
                log!(
                    "event type {:#x} frame_id {} data {:x?}",
                    e.type_,
                    d.frame_id,
                    &w[4..8]
                );
            }
        }
        if last.is_some() {
            return last;
        }
    }
}

fn try_dqbuf(cam: &Cam) -> Option<u32> {
    let mut plane: v4l2_plane = unsafe { zeroed() };
    let mut b: v4l2_buffer = unsafe { zeroed() };
    b.type_ = BUF_TYPE_MPLANE;
    b.memory = MEM_USERPTR;
    b.length = 1;
    b.m.planes = &mut plane;
    let rc = unsafe { libc::ioctl(cam.raw, ioc::DQBUF as _, &mut b) };
    if rc < 0 {
        let e = errno();
        if e != libc::EAGAIN {
            log!("RAW DQBUF: {}", errstr(e));
        }
        return None;
    }
    log!(
        "RAW DQBUF: index {} bytesused {} sequence {}",
        b.index,
        plane.bytesused,
        b.sequence
    );
    Some(b.index)
}

fn get_frame(o: &Opts, cam: &Cam) -> Result<u32, String> {
    let start = Instant::now();
    if !o.controllable {
        // Path B: every frame after the initial drop lands in a buffer.
        while start.elapsed() < Duration::from_secs(5) {
            let _ = drain_events(cam, Duration::from_millis(50));
            if poll1(cam.raw, libc::POLLIN, Duration::from_millis(50)) {
                if let Some(i) = try_dqbuf(cam) {
                    return Ok(i);
                }
            }
        }
        return Err("path B: no buffer in 5 s".into());
    }
    // Path A: wait for SOFs, request the next frame, dequeue.
    let mut seen = 0u32;
    let mut requested: Option<u32> = None;
    while start.elapsed() < Duration::from_secs(6) {
        if let Some(fid) = drain_events(cam, Duration::from_millis(500)) {
            seen += 1;
            if requested.is_none() && seen > o.skip_frames.max(INIT_FRAME_DROP) {
                cam.request_frame(fid + 1)?;
                requested = Some(fid + 1);
            }
        } else if seen == 0 && start.elapsed() > Duration::from_secs(2) {
            return Err("no RDI0 SOF event within 2 s of start".into());
        }
        if requested.is_some() && poll1(cam.raw, libc::POLLIN, Duration::from_millis(1)) {
            if let Some(i) = try_dqbuf(cam) {
                return Ok(i);
            }
        }
    }
    Err(format!(
        "path A: {seen} SOFs, requested {requested:?}, no buffer in 6 s"
    ))
}

fn save_frame(o: &Opts, cam: &Cam, idx: u32) -> Result<(), String> {
    let b = cam
        .bufs
        .get(idx as usize)
        .ok_or(format!("bad buffer index {idx}"))?;
    let mut s = dma_buf_sync {
        flags: (DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ) as u64,
    };
    xioctl(b.fd, ioc::DMA_BUF_IOCTL_SYNC, &mut s, "DMA_BUF sync start")?;
    let data = unsafe { std::slice::from_raw_parts(b.ptr, BUF_LEN as usize) };
    let frame = data[..STRIDE * HEIGHT as usize].to_vec();
    let mut s = dma_buf_sync {
        flags: (DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ) as u64,
    };
    let _ = xioctl(b.fd, ioc::DMA_BUF_IOCTL_SYNC, &mut s, "DMA_BUF sync end");
    let untouched = frame.iter().filter(|&&x| x == 0xAA).count();
    let lines_aa = frame
        .chunks(STRIDE)
        .filter(|l| l.iter().all(|&x| x == 0xAA))
        .count();
    let mean = frame.iter().map(|&x| x as u64).sum::<u64>() as f64 / frame.len() as f64;
    log!(
        "frame: {} bytes, 0xAA bytes {untouched}, all-0xAA lines {lines_aa}, mean byte {mean:.1}",
        frame.len()
    );
    let mut f = fs::File::create(&o.out).map_err(|e| format!("{}: {e}", o.out.display()))?;
    f.write_all(&frame)
        .map_err(|e| format!("{}: {e}", o.out.display()))?;
    log!("wrote {}", o.out.display());
    Ok(())
}

fn main() {
    t0();
    let o = match parse_opts() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let lists = match load_lists(&o) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("camraw: {e}");
            std::process::exit(1);
        }
    };
    if o.dry_run {
        for (p, n) in v4l_nodes() {
            log!("{p}: {n}");
        }
        return;
    }
    let mut cam = Cam::new();
    let r = run(&o, &lists, &mut cam);
    cam.teardown(&Some(lists.stream_off));
    match r {
        Ok(()) => log!("done"),
        Err(e) => {
            log!("camraw: FAILED: {e}");
            std::process::exit(1);
        }
    }
}
