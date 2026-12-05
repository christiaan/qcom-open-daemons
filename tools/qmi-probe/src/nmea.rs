// SPDX-License-Identifier: Apache-2.0

//! Counts NMEA 0183 sentences without keeping them.
//!
//! Only these leave this module: the sentence type (the address field,
//! e.g. `GPGSV`, if it is 5 or 6 letters and digits), the GGA fix-quality
//! digit, and the GSV satellites-in-view number. Positions, times and
//! everything else in a sentence are dropped as soon as it is counted.

use std::collections::BTreeMap;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct NmeaCounts {
    pub sentences: u64,
    pub bad_checksum: u64,
    /// Lines that don't start with `$` or have no `*hh` checksum.
    pub malformed: u64,
    /// Sentence type to count; types that don't look like one are "other".
    pub by_type: BTreeMap<String, u64>,
    /// GGA fix quality digit to count.
    pub gga_fix_quality: BTreeMap<u8, u64>,
    /// Talker (e.g. `GP`, `GL`) to the largest GSV satellites-in-view.
    pub gsv_max_in_view: BTreeMap<String, u8>,
}

/// The sentence type if it is a plain 5- or 6-character address.
fn sentence_type(addr: &str) -> Option<&str> {
    ((5..=6).contains(&addr.len()) && addr.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(addr)
}

impl NmeaCounts {
    /// Counts the sentences in one NMEA indication (one or more lines).
    pub fn add(&mut self, text: &str) {
        for line in text.split(['\r', '\n']) {
            let line = line.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
            if !line.is_empty() {
                self.add_sentence(line);
            }
        }
    }

    fn add_sentence(&mut self, s: &str) {
        let Some(body_sum) = s.strip_prefix('$') else {
            self.malformed += 1;
            return;
        };
        let Some((body, sum)) = body_sum.rsplit_once('*') else {
            self.malformed += 1;
            return;
        };
        self.sentences += 1;
        let want = body.bytes().fold(0u8, |a, b| a ^ b);
        if u8::from_str_radix(sum, 16).ok() != Some(want) || sum.len() != 2 {
            self.bad_checksum += 1;
        }
        let mut fields = body.split(',');
        let addr = fields.next().unwrap_or("");
        let Some(ty) = sentence_type(addr) else {
            *self.by_type.entry("other".into()).or_default() += 1;
            return;
        };
        *self.by_type.entry(ty.to_string()).or_default() += 1;
        let fields: Vec<&str> = fields.collect();
        if ty.len() == 5 && ty.ends_with("GGA") {
            // time, lat, N/S, lon, E/W, quality: field 6 of the sentence.
            if let Some(q) = fields.get(5).filter(|q| q.len() == 1) {
                if let Some(d) = q.chars().next().and_then(|c| c.to_digit(10)) {
                    *self.gga_fix_quality.entry(d as u8).or_default() += 1;
                }
            }
        } else if ty.len() == 5 && ty.ends_with("GSV") {
            // total messages, message number, satellites in view.
            if let Some(n) = fields.get(2).and_then(|n| n.parse::<u8>().ok()) {
                let m = self.gsv_max_in_view.entry(ty[..2].to_string()).or_default();
                *m = (*m).max(n);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Appends the checksum to a sentence body.
    fn sentence(body: &str) -> String {
        let sum = body.bytes().fold(0u8, |a, b| a ^ b);
        format!("${body}*{sum:02X}")
    }

    #[test]
    fn counts_types_quality_and_satellites() {
        // Made-up sentences at 0 N 0 E (not a real fix).
        let gga = sentence("GPGGA,120000.00,0000.0000,N,00000.0000,E,1,05,1.0,0.0,M,0.0,M,,");
        let gsv1 = sentence("GPGSV,3,1,11,01,40,083,46,02,17,308,41,12,07,344,39,14,22,228,45");
        let gsv2 = sentence("GLGSV,1,1,04,65,40,083,30,66,17,308,,70,07,344,,71,22,228,");
        let rmc = sentence("GNRMC,120000.00,A,0000.0000,N,00000.0000,E,0.0,0.0,010126,,,A");
        let text = format!("{gga}\r\n{gsv1}\r\n{gsv2}\r\n{rmc}\r\n\0");
        let mut c = NmeaCounts::default();
        c.add(&text);
        c.add(&sentence("GPGGA,,,,,,0,,,,,,,,"));
        assert_eq!(c.sentences, 5);
        assert_eq!((c.bad_checksum, c.malformed), (0, 0));
        assert_eq!(c.by_type["GPGGA"], 2);
        assert_eq!(c.by_type["GNRMC"], 1);
        assert_eq!(c.gga_fix_quality, BTreeMap::from([(0, 1), (1, 1)]));
        assert_eq!(
            c.gsv_max_in_view,
            BTreeMap::from([("GL".into(), 4), ("GP".into(), 11)])
        );
        // Nothing positional is kept.
        assert!(!format!("{c:?}").contains("0000"));
    }

    #[test]
    fn bad_and_odd_sentences() {
        let mut c = NmeaCounts::default();
        c.add("$GPGGA,1,2*00\nnot nmea\n$NOSUM\n");
        c.add(&sentence("P,lots,of,fields")); // address too short
        c.add(&sentence("GP$GSV,1,1,99")); // not alphanumeric
        assert_eq!(c.sentences, 3);
        assert_eq!(c.bad_checksum, 1);
        assert_eq!(c.malformed, 2);
        assert_eq!(c.by_type["other"], 2);
        assert_eq!(c.by_type["GPGGA"], 1);
        assert!(c.gsv_max_in_view.is_empty());
    }
}
