// SPDX-License-Identifier: Apache-2.0

//! A wrapper for values that must not end up in logs.

use std::fmt;

/// A decoded value that identifies a person, a device or a place: IMEI,
/// ICCID, IMSI, phone numbers, SMS PDUs (they carry numbers and text), cell
/// ids and positions.
///
/// `Debug` prints only `Sensitive(..)` and there is no `Display`, so a
/// `{:?}` of a decoded message can't leak it. Read the value with
/// [`Sensitive::expose`] where it is really needed (handing it to Android's
/// telephony framework, say), never for logging.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Sensitive<T>(T);

impl<T> Sensitive<T> {
    pub const fn new(v: T) -> Self {
        Sensitive(v)
    }

    pub fn expose(&self) -> &T {
        &self.0
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Sensitive<T> {
    fn from(v: T) -> Self {
        Sensitive(v)
    }
}

impl<T> fmt::Debug for Sensitive<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sensitive(..)")
    }
}

/// Overwrites `buf` with zeros in a way the compiler can't drop as a dead
/// store (the buffer is usually freed right after). For payloads that
/// carried a PIN, once sent.
pub fn wipe(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_value() {
        let s = Sensitive::new("000000000000001".to_string());
        assert_eq!(format!("{s:?}"), "Sensitive(..)");
        assert_eq!(format!("{:?}", Some(&s)), "Some(Sensitive(..))");
        assert_eq!(s.expose(), "000000000000001");
    }
}
