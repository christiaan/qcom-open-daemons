// SPDX-License-Identifier: Apache-2.0

//! Sensor register lists: the `camera-raw/*.tsv` files of the clean-room
//! doc (#127), loaded at run time so the lists themselves stay out of this
//! repository's code.
//!
//! Format: `#` comment lines, one of which carries `addr_type=`,
//! `data_type=`, `setting_delay=` and `entries=`; then a header row and one
//! row per write: `seq addr value delay region`.

use std::fs;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegWrite {
    pub addr: u16,
    pub value: u16,
    pub delay: u32,
}

#[derive(Debug)]
pub struct RegList {
    pub name: String,
    pub addr_type: u32,
    pub data_type: u32,
    pub setting_delay: u16,
    pub writes: Vec<RegWrite>,
}

/// The sensor's OTP control range (camera-raw.md, "OTP and EEPROM rule").
pub const OTP_RANGE: std::ops::RangeInclusive<u16> = 0x0A00..=0x0A43;
/// The only OTP-range write ever observed; sent only with `--otp-0a02`.
pub const OTP_0A02: RegWrite = RegWrite {
    addr: 0x0A02,
    value: 0x00FE,
    delay: 0,
};

fn hex(s: &str) -> Result<u32, String> {
    let t = s.trim();
    let t = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    u32::from_str_radix(t, 16).map_err(|e| format!("bad hex {s:?}: {e}"))
}

impl RegList {
    pub fn parse(name: &str, text: &str, keep_otp_0a02: bool) -> Result<RegList, String> {
        let mut addr_type = None;
        let mut data_type = None;
        let mut setting_delay = 0u16;
        let mut entries = None;
        let mut writes = Vec::new();
        let mut rows = 0usize;
        let mut next_seq = 0usize;
        for line in text.lines() {
            if let Some(c) = line.strip_prefix('#') {
                for tok in c.split_whitespace() {
                    if let Some((k, v)) = tok.split_once('=') {
                        let n: Option<u32> = v.parse().ok();
                        match k {
                            "addr_type" => addr_type = n,
                            "data_type" => data_type = n,
                            "setting_delay" => setting_delay = n.unwrap_or(0) as u16,
                            "entries" => entries = n.map(|x| x as usize),
                            _ => {}
                        }
                    }
                }
                continue;
            }
            if line.trim().is_empty() || line.starts_with("seq") {
                continue;
            }
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 4 {
                return Err(format!("{name}: short row {line:?}"));
            }
            let seq: usize = f[0]
                .trim()
                .parse()
                .map_err(|_| format!("{name}: bad seq {line:?}"))?;
            if seq != next_seq {
                return Err(format!("{name}: rows out of order at seq {seq}"));
            }
            next_seq += 1;
            rows += 1;
            let w = RegWrite {
                addr: hex(f[1])? as u16,
                value: hex(f[2])? as u16,
                delay: f[3]
                    .trim()
                    .parse()
                    .map_err(|_| format!("{name}: bad delay {line:?}"))?,
            };
            let region = f.get(4).map(|s| s.trim()).unwrap_or("");
            let in_otp = OTP_RANGE.contains(&w.addr);
            if in_otp || region == "otp" {
                // Safety rule: only the one observed OTP-range write may be
                // sent, exactly as observed, and only when asked for.
                if w != OTP_0A02 {
                    return Err(format!(
                        "{name}: refusing OTP-range write {:#06x}={:#06x}",
                        w.addr, w.value
                    ));
                }
                if !keep_otp_0a02 {
                    continue;
                }
            }
            writes.push(w);
        }
        let addr_type = addr_type.ok_or(format!("{name}: no addr_type in header"))?;
        let data_type = data_type.ok_or(format!("{name}: no data_type in header"))?;
        if let Some(n) = entries {
            if n != rows {
                return Err(format!("{name}: header says {n} entries, file has {rows}"));
            }
        }
        if writes.is_empty() || writes.len() > 8192 {
            return Err(format!(
                "{name}: {} writes (must be 1..=8192)",
                writes.len()
            ));
        }
        Ok(RegList {
            name: name.to_string(),
            addr_type,
            data_type,
            setting_delay,
            writes,
        })
    }

    pub fn load(dir: &Path, file: &str, keep_otp_0a02: bool) -> Result<RegList, String> {
        let p = dir.join(file);
        let text = fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        RegList::parse(file, &text, keep_otp_0a02)
    }

    /// A per-frame exposure block in the observed 16-write format
    /// (camera-raw.md, "Exposure and gain"): group hold, frame length,
    /// coarse integration, analogue gain, four digital gains of 1x, release.
    pub fn exposure(frame_len: u16, coarse: u16, gain: u16) -> Result<RegList, String> {
        if coarse > frame_len.saturating_sub(8) {
            return Err(format!(
                "coarse {coarse:#x} > frame length {frame_len:#x} - 8"
            ));
        }
        if !(0x0020..=0x0200).contains(&gain) {
            return Err(format!("gain {gain:#x} outside 0x20..=0x200"));
        }
        let b = |addr: u16, value: u16| RegWrite {
            addr,
            value,
            delay: 0,
        };
        let mut w = vec![
            b(0x0104, 1),
            b(0x0340, frame_len >> 8),
            b(0x0341, frame_len & 0xff),
            b(0x0202, coarse >> 8),
            b(0x0203, coarse & 0xff),
            b(0x0204, gain >> 8),
            b(0x0205, gain & 0xff),
        ];
        for a in (0x020E..=0x0214).step_by(2) {
            w.push(b(a, 0x01));
            w.push(b(a + 1, 0x00));
        }
        w.push(b(0x0104, 0));
        Ok(RegList {
            name: "exposure(own)".into(),
            addr_type: 2,
            data_type: 1,
            setting_delay: 0,
            writes: w,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# x\n# addr_type=2 data_type=2 setting_delay=0 entries=3\nseq\taddr\tvalue\tdelay\tregion\n\
0\t0x6028\t0x4000\t0\t\n1\t0x6010\t0x0001\t8\t\n2\t0x0a02\t0x00fe\t0\totp\n";

    #[test]
    fn otp_write_dropped_by_default() {
        let l = RegList::parse("s", SAMPLE, false).unwrap();
        assert_eq!(l.writes.len(), 2);
        assert_eq!(
            l.writes[1],
            RegWrite {
                addr: 0x6010,
                value: 1,
                delay: 8
            }
        );
        let l = RegList::parse("s", SAMPLE, true).unwrap();
        assert_eq!(l.writes[2], OTP_0A02);
    }

    #[test]
    fn other_otp_write_refused() {
        let s = SAMPLE.replace("0x00fe", "0x0001");
        assert!(RegList::parse("s", &s, true).is_err());
        let s = SAMPLE.replace("0x0a02\t0x00fe\t0\totp", "0x0a00\t0x0001\t0\t");
        assert!(RegList::parse("s", &s, false).is_err());
    }

    #[test]
    fn count_mismatch_refused() {
        let s = SAMPLE.replace("entries=3", "entries=4");
        assert!(RegList::parse("s", &s, false).is_err());
    }

    #[test]
    fn exposure_block() {
        let l = RegList::exposure(0x1505, 0x14fd, 0x011c).unwrap();
        assert_eq!(l.writes.len(), 16);
        assert_eq!(l.writes[1].value, 0x15);
        assert_eq!(l.writes[2].value, 0x05);
        assert_eq!(l.writes[6].value, 0x1c);
        assert!(RegList::exposure(0x1000, 0x0ff9, 0x20).is_err());
        assert!(RegList::exposure(0x1000, 0x0ff8, 0x201).is_err());
    }
}
