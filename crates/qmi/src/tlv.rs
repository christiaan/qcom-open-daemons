// SPDX-License-Identifier: Apache-2.0

//! TLV encoding and decoding.
//!
//! A QMI payload is a sequence of TLVs: type (`u8`), length (`u16` LE),
//! then `length` bytes of value. Values use the encoding of the kernel's
//! `qmi_encdec.c`:
//!
//! - integers and enums: little-endian, their natural size;
//! - fixed arrays and structs: the elements back to back, no padding;
//! - variable arrays: an element count (`u8` or `u16`, chosen by the
//!   message definition), then the elements;
//! - strings: as a whole TLV value, the bytes alone (the TLV length is the
//!   string length, no NUL); inside a struct, a length prefix first, `u8`
//!   when the declared maximum length is at most 255, else `u16`.

use crate::{DecodeError, EncodeError};

/// Size of a TLV's type and length fields.
pub const TLV_HEADER_LEN: usize = 3;

/// Width of a variable array's element count or a nested string's length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LenPrefix {
    U8,
    U16,
}

impl LenPrefix {
    /// Prefix width for a nested string with maximum length `max`
    /// (`qmi_encode_string_elem()`: `u8` if `max <= 255`).
    pub const fn for_max_len(max: usize) -> Self {
        if max <= u8::MAX as usize {
            LenPrefix::U8
        } else {
            LenPrefix::U16
        }
    }

    /// Largest count the prefix can hold.
    pub const fn max(self) -> usize {
        match self {
            LenPrefix::U8 => u8::MAX as usize,
            LenPrefix::U16 => u16::MAX as usize,
        }
    }

    fn write(self, out: &mut Vec<u8>, n: usize) -> Result<(), EncodeError> {
        if n > self.max() {
            return Err(EncodeError::TooManyElements {
                len: n,
                max: self.max(),
            });
        }
        match self {
            LenPrefix::U8 => out.push(n as u8),
            LenPrefix::U16 => out.extend_from_slice(&(n as u16).to_le_bytes()),
        }
        Ok(())
    }

    fn read(self, r: &mut Reader<'_>) -> Result<usize, DecodeError> {
        Ok(match self {
            LenPrefix::U8 => r.read::<u8>()? as usize,
            LenPrefix::U16 => r.read::<u16>()? as usize,
        })
    }
}

/// A value with a fixed QMI wire encoding.
pub trait Encode {
    fn encode(&self, out: &mut Vec<u8>);
}

/// A value that can be read back from its QMI wire encoding.
pub trait Decode: Sized {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError>;
}

macro_rules! int_codec {
    ($($t:ty),*) => {$(
        impl Encode for $t {
            fn encode(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
        }
        impl Decode for $t {
            fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
                let b = r.bytes(std::mem::size_of::<$t>())?;
                Ok(<$t>::from_le_bytes(b.try_into().expect("length checked")))
            }
        }
    )*};
}

int_codec!(u8, u16, u32, u64, i8, i16, i32, i64);

macro_rules! float_codec {
    ($($t:ty),*) => {$(
        /// IEEE 754, little-endian (QMI `float`/`double`).
        impl Encode for $t {
            fn encode(&self, out: &mut Vec<u8>) {
                self.to_bits().encode(out);
            }
        }
        impl Decode for $t {
            fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
                Ok(<$t>::from_bits(r.read()?))
            }
        }
    )*};
}

float_codec!(f32, f64);

/// One byte, 0 or 1 (QMI `boolean`/`uint8`). Any non-zero byte decodes as true.
impl Encode for bool {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(*self as u8);
    }
}

impl Decode for bool {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(r.read::<u8>()? != 0)
    }
}

/// A fixed-length array: the elements back to back.
impl<T: Encode> Encode for [T] {
    fn encode(&self, out: &mut Vec<u8>) {
        for v in self {
            v.encode(out);
        }
    }
}

impl<T: Encode, const N: usize> Encode for [T; N] {
    fn encode(&self, out: &mut Vec<u8>) {
        self.as_slice().encode(out);
    }
}

impl<T: Decode, const N: usize> Decode for [T; N] {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let mut v = Vec::with_capacity(N);
        for _ in 0..N {
            v.push(T::decode(r)?);
        }
        match v.try_into() {
            Ok(a) => Ok(a),
            Err(_) => unreachable!("exactly N elements"),
        }
    }
}

/// Encodes a variable-length array: count prefix, then the elements.
pub fn encode_var_array<T: Encode>(
    out: &mut Vec<u8>,
    items: &[T],
    prefix: LenPrefix,
) -> Result<(), EncodeError> {
    prefix.write(out, items.len())?;
    items.encode(out);
    Ok(())
}

/// Encodes a string inside a struct: length prefix, then the bytes (no
/// NUL). For a string that is a whole TLV value use
/// [`TlvWriter::put_str`].
pub fn encode_string(out: &mut Vec<u8>, s: &str, prefix: LenPrefix) -> Result<(), EncodeError> {
    prefix.write(out, s.len())?;
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

/// Reads values from a byte slice, front to back.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf }
    }

    /// Bytes not read yet.
    pub fn remaining(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Takes the next `n` bytes.
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if n > self.buf.len() {
            return Err(DecodeError::Truncated {
                needed: n,
                available: self.buf.len(),
            });
        }
        let (head, tail) = self.buf.split_at(n);
        self.buf = tail;
        Ok(head)
    }

    /// Takes everything left.
    pub fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.buf)
    }

    pub fn read<T: Decode>(&mut self) -> Result<T, DecodeError> {
        T::decode(self)
    }

    /// Reads a variable-length array (count prefix, then the elements).
    pub fn var_array<T: Decode>(&mut self, prefix: LenPrefix) -> Result<Vec<T>, DecodeError> {
        let n = prefix.read(self)?;
        // Don't trust the count for the allocation; each element is at least
        // one byte, so the remaining length bounds it.
        let mut v = Vec::with_capacity(n.min(self.remaining()));
        for _ in 0..n {
            v.push(T::decode(self)?);
        }
        Ok(v)
    }

    /// Reads a length-prefixed byte string.
    pub fn prefixed_bytes(&mut self, prefix: LenPrefix) -> Result<&'a [u8], DecodeError> {
        let n = prefix.read(self)?;
        self.bytes(n)
    }

    /// Takes everything left as text: invalid UTF-8 replaced, trailing
    /// NUL bytes dropped. For whole-TLV strings from the modem, which may
    /// carry a terminator or a non-UTF-8 operator name.
    pub fn lossy_string(&mut self) -> String {
        let b = self.rest();
        let end = b.iter().rposition(|&c| c != 0).map_or(0, |i| i + 1);
        String::from_utf8_lossy(&b[..end]).into_owned()
    }

    /// Reads a length-prefixed string (a string inside a struct).
    pub fn string(&mut self, prefix: LenPrefix) -> Result<String, DecodeError> {
        let b = self.prefixed_bytes(prefix)?;
        String::from_utf8(b.to_vec()).map_err(|_| DecodeError::InvalidUtf8)
    }

    /// Fails unless every byte was read.
    pub fn finish(&self) -> Result<(), DecodeError> {
        if self.buf.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes {
                len: self.buf.len(),
            })
        }
    }
}

/// Builds a QMI payload one TLV at a time. Errors (a value longer than
/// 65535 bytes, an array longer than its prefix allows) are kept and
/// returned by [`TlvWriter::finish`], so calls can be chained.
#[derive(Debug, Clone, Default)]
pub struct TlvWriter {
    buf: Vec<u8>,
    err: Option<EncodeError>,
}

impl TlvWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// A writer whose buffer holds `n` bytes before it grows, so a payload
    /// with a secret isn't left behind in a smaller, freed buffer.
    pub fn with_capacity(n: usize) -> Self {
        TlvWriter {
            buf: Vec::with_capacity(n),
            err: None,
        }
    }

    /// Adds a TLV whose value `f` writes.
    pub fn put_with(
        &mut self,
        tlv_type: u8,
        f: impl FnOnce(&mut Vec<u8>) -> Result<(), EncodeError>,
    ) -> &mut Self {
        if self.err.is_some() {
            return self;
        }
        let start = self.buf.len();
        self.buf.push(tlv_type);
        self.buf.extend_from_slice(&[0, 0]);
        if let Err(e) = f(&mut self.buf) {
            self.err = Some(e);
            return self;
        }
        let len = self.buf.len() - start - TLV_HEADER_LEN;
        if len > u16::MAX as usize {
            self.err = Some(EncodeError::TlvTooLong { tlv_type, len });
            return self;
        }
        self.buf[start + 1..start + 3].copy_from_slice(&(len as u16).to_le_bytes());
        self
    }

    /// Adds a TLV holding one encoded value (an integer, a fixed array, a
    /// struct implementing [`Encode`]).
    pub fn put<T: Encode + ?Sized>(&mut self, tlv_type: u8, value: &T) -> &mut Self {
        self.put_with(tlv_type, |out| {
            value.encode(out);
            Ok(())
        })
    }

    /// Adds a TLV holding raw bytes.
    pub fn put_bytes(&mut self, tlv_type: u8, value: &[u8]) -> &mut Self {
        self.put(tlv_type, value)
    }

    /// Adds a string TLV: the bytes alone, no length prefix, no NUL.
    pub fn put_str(&mut self, tlv_type: u8, s: &str) -> &mut Self {
        self.put_bytes(tlv_type, s.as_bytes())
    }

    /// Adds a variable-length array TLV: count prefix, then the elements.
    pub fn put_var_array<T: Encode>(
        &mut self,
        tlv_type: u8,
        items: &[T],
        prefix: LenPrefix,
    ) -> &mut Self {
        self.put_with(tlv_type, |out| encode_var_array(out, items, prefix))
    }

    /// Overwrites the payload built so far with zeros, for payloads that
    /// carried a secret (a PIN) once [`TlvWriter::finish`] has copied it.
    pub(crate) fn wipe(&mut self) {
        crate::sensitive::wipe(&mut self.buf);
    }

    /// The finished payload.
    pub fn finish(&self) -> Result<Vec<u8>, EncodeError> {
        if let Some(e) = self.err {
            return Err(e);
        }
        if self.buf.len() > u16::MAX as usize {
            return Err(EncodeError::MessageTooLong {
                len: self.buf.len(),
            });
        }
        Ok(self.buf.clone())
    }
}

/// Iterates over the TLVs of a payload. Stops at the end or at the first
/// incomplete TLV; use [`check_tlvs`] to tell the two apart.
#[derive(Debug, Clone)]
pub struct TlvIter<'a> {
    buf: &'a [u8],
}

impl<'a> TlvIter<'a> {
    pub fn new(payload: &'a [u8]) -> Self {
        TlvIter { buf: payload }
    }
}

impl<'a> Iterator for TlvIter<'a> {
    /// `(type, value)`
    type Item = (u8, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        if self.buf.len() < TLV_HEADER_LEN {
            return None;
        }
        let t = self.buf[0];
        let len = u16::from_le_bytes([self.buf[1], self.buf[2]]) as usize;
        let rest = &self.buf[TLV_HEADER_LEN..];
        if len > rest.len() {
            return None;
        }
        let (value, tail) = rest.split_at(len);
        self.buf = tail;
        Some((t, value))
    }
}

/// Checks that `payload` is a sequence of whole TLVs.
pub fn check_tlvs(payload: &[u8]) -> Result<(), DecodeError> {
    let mut buf = payload;
    while !buf.is_empty() {
        if buf.len() < TLV_HEADER_LEN {
            return Err(DecodeError::Truncated {
                needed: TLV_HEADER_LEN,
                available: buf.len(),
            });
        }
        let len = u16::from_le_bytes([buf[1], buf[2]]) as usize;
        let avail = buf.len() - TLV_HEADER_LEN;
        if len > avail {
            return Err(DecodeError::Truncated {
                needed: len,
                available: avail,
            });
        }
        buf = &buf[TLV_HEADER_LEN + len..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_are_little_endian() {
        let mut w = TlvWriter::new();
        w.put(0x01, &0x1122_3344u32)
            .put(0x10, &0xabu8)
            .put(0x11, &-2i16)
            .put(0x12, &true);
        assert_eq!(
            w.finish().unwrap(),
            [
                0x01, 4, 0, 0x44, 0x33, 0x22, 0x11, //
                0x10, 1, 0, 0xab, //
                0x11, 2, 0, 0xfe, 0xff, //
                0x12, 1, 0, 1,
            ]
        );
    }

    #[test]
    fn floats_are_ieee_little_endian() {
        let mut out = Vec::new();
        1.5f32.encode(&mut out);
        (-2.0f64).encode(&mut out);
        assert_eq!(out, [0, 0, 0xc0, 0x3f, 0, 0, 0, 0, 0, 0, 0, 0xc0]);
        let mut r = Reader::new(&out);
        assert_eq!(r.read::<f32>(), Ok(1.5));
        assert_eq!(r.read::<f64>(), Ok(-2.0));
        r.finish().unwrap();
    }

    #[test]
    fn u64_round_trip() {
        let mut out = Vec::new();
        0x0102_0304_0506_0708u64.encode(&mut out);
        assert_eq!(out, [8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(
            Reader::new(&out).read::<u64>().unwrap(),
            0x0102_0304_0506_0708
        );
    }

    #[test]
    fn fixed_array() {
        let mut w = TlvWriter::new();
        w.put(0x10, &[1u16, 2, 3]);
        let p = w.finish().unwrap();
        assert_eq!(p, [0x10, 6, 0, 1, 0, 2, 0, 3, 0]);
        let mut r = Reader::new(&p[3..]);
        assert_eq!(r.read::<[u16; 3]>().unwrap(), [1, 2, 3]);
        r.finish().unwrap();
    }

    #[test]
    fn var_array_prefixes() {
        let mut w = TlvWriter::new();
        w.put_var_array(0x10, &[0xaau8, 0xbb], LenPrefix::U8);
        w.put_var_array(0x11, &[0x0102u16], LenPrefix::U16);
        let p = w.finish().unwrap();
        assert_eq!(p, [0x10, 3, 0, 2, 0xaa, 0xbb, 0x11, 4, 0, 1, 0, 0x02, 0x01]);
        let tlvs: Vec<_> = TlvIter::new(&p).collect();
        assert_eq!(
            Reader::new(tlvs[0].1)
                .var_array::<u8>(LenPrefix::U8)
                .unwrap(),
            [0xaa, 0xbb]
        );
        assert_eq!(
            Reader::new(tlvs[1].1)
                .var_array::<u16>(LenPrefix::U16)
                .unwrap(),
            [0x0102]
        );
    }

    #[test]
    fn var_array_too_long_for_prefix() {
        let items = vec![0u8; 256];
        let mut w = TlvWriter::new();
        w.put_var_array(0x10, &items, LenPrefix::U8).put(0x11, &1u8);
        assert_eq!(
            w.finish(),
            Err(EncodeError::TooManyElements { len: 256, max: 255 })
        );
    }

    #[test]
    fn var_array_count_beyond_data() {
        // Count says 5, only 2 elements present.
        let mut r = Reader::new(&[5, 1, 2]);
        assert!(matches!(
            r.var_array::<u8>(LenPrefix::U8),
            Err(DecodeError::Truncated { .. })
        ));
    }

    #[test]
    fn strings() {
        // Whole-TLV string: no prefix, no NUL.
        let mut w = TlvWriter::new();
        w.put_str(0x10, "wlan");
        assert_eq!(w.finish().unwrap(), [0x10, 4, 0, b'w', b'l', b'a', b'n']);

        // Nested strings: prefix width follows the declared maximum length.
        assert_eq!(LenPrefix::for_max_len(255), LenPrefix::U8);
        assert_eq!(LenPrefix::for_max_len(256), LenPrefix::U16);
        let mut out = Vec::new();
        encode_string(&mut out, "ab", LenPrefix::for_max_len(32)).unwrap();
        encode_string(&mut out, "cd", LenPrefix::for_max_len(1024)).unwrap();
        assert_eq!(out, [2, b'a', b'b', 2, 0, b'c', b'd']);
        let mut r = Reader::new(&out);
        assert_eq!(r.string(LenPrefix::U8).unwrap(), "ab");
        assert_eq!(r.string(LenPrefix::U16).unwrap(), "cd");
        r.finish().unwrap();
        assert_eq!(
            Reader::new(&[1, 0xff]).string(LenPrefix::U8),
            Err(DecodeError::InvalidUtf8)
        );
    }

    /// A struct TLV as a message definition would declare it.
    #[derive(Debug, PartialEq)]
    struct Entry {
        id: u32,
        flags: u8,
        name: String,
        data: Vec<u16>,
    }

    impl Encode for Entry {
        fn encode(&self, out: &mut Vec<u8>) {
            self.id.encode(out);
            self.flags.encode(out);
            encode_string(out, &self.name, LenPrefix::for_max_len(64)).unwrap();
            encode_var_array(out, &self.data, LenPrefix::U8).unwrap();
        }
    }

    impl Decode for Entry {
        fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
            Ok(Entry {
                id: r.read()?,
                flags: r.read()?,
                name: r.string(LenPrefix::for_max_len(64))?,
                data: r.var_array(LenPrefix::U8)?,
            })
        }
    }

    #[test]
    fn struct_and_array_of_structs() {
        let e = [
            Entry {
                id: 1,
                flags: 2,
                name: "x".into(),
                data: vec![7],
            },
            Entry {
                id: 3,
                flags: 4,
                name: "".into(),
                data: vec![],
            },
        ];
        let mut w = TlvWriter::new();
        w.put_var_array(0x10, &e, LenPrefix::U8);
        let p = w.finish().unwrap();
        assert_eq!(
            p,
            [
                0x10, 18, 0, 2, // TLV header, element count
                1, 0, 0, 0, 2, 1, b'x', 1, 7, 0, // id, flags, name, data
                3, 0, 0, 0, 4, 0, 0, // empty name and data
            ]
        );
        let (t, v) = TlvIter::new(&p).next().unwrap();
        assert_eq!(t, 0x10);
        let mut r = Reader::new(v);
        assert_eq!(r.var_array::<Entry>(LenPrefix::U8).unwrap(), e);
        r.finish().unwrap();
    }

    #[test]
    fn tlv_framing() {
        assert_eq!(check_tlvs(&[]), Ok(()));
        assert_eq!(check_tlvs(&[1, 1, 0, 9, 2, 0, 0]), Ok(()));
        assert_eq!(
            check_tlvs(&[1, 2, 0, 9]),
            Err(DecodeError::Truncated {
                needed: 2,
                available: 1
            })
        );
        assert_eq!(
            check_tlvs(&[1, 0]),
            Err(DecodeError::Truncated {
                needed: 3,
                available: 2
            })
        );
        let v: Vec<_> = TlvIter::new(&[1, 1, 0, 9, 2, 0, 0]).collect();
        assert_eq!(v, [(1, &[9u8][..]), (2, &[][..])]);
    }

    #[test]
    fn tlv_too_long() {
        let big = vec![0u8; 65536];
        let mut w = TlvWriter::new();
        w.put_bytes(0x10, &big);
        assert_eq!(
            w.finish(),
            Err(EncodeError::TlvTooLong {
                tlv_type: 0x10,
                len: 65536
            })
        );
        // Two TLVs that fit on their own but not together.
        let half = vec![0u8; 40000];
        let mut w = TlvWriter::new();
        w.put_bytes(0x10, &half).put_bytes(0x11, &half);
        assert!(matches!(
            w.finish(),
            Err(EncodeError::MessageTooLong { .. })
        ));
    }
}
