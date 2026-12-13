//! Byte reader over a slice with a switchable endianness, used by all Unity container readers.
//!
//! Every read is bounds-checked and fails with `read past end (pos + n > len)`; integers are read
//! big-endian or little-endian according to the flag the reader has at that moment.

use anyhow::{anyhow, Result};

/// Cursor over a byte slice; `be` selects the byte order of the integer reads.
pub struct Rd<'a> {
    /// The bytes being read.
    pub buf: &'a [u8],
    /// Current position in `buf`.
    pub pos: usize,
    /// Whether integers are read big-endian (`true`) or little-endian (`false`).
    pub be: bool,
}

impl<'a> Rd<'a> {
    /// A reader at position 0 of `buf`.
    pub fn new(buf: &'a [u8], be: bool) -> Rd<'a> {
        Rd { buf, pos: 0, be }
    }

    /// The next `n` bytes; the position advances. Fails (position unchanged) when fewer than `n` bytes remain.
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.buf.len());
        match end {
            Some(end) => {
                let s = &self.buf[self.pos..end];
                self.pos = end;
                Ok(s)
            }
            None => Err(anyhow!(
                "read past end ({} + {} > {})",
                self.pos,
                n,
                self.buf.len()
            )),
        }
    }

    fn arr<const N: usize>(&mut self) -> Result<[u8; N]> {
        let s = self.take(N)?;
        let mut a = [0u8; N];
        a.copy_from_slice(s);
        Ok(a)
    }

    /// One byte.
    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.arr::<1>()?[0])
    }

    /// A 16-bit unsigned integer in the current byte order.
    pub fn u16(&mut self) -> Result<u16> {
        let a = self.arr::<2>()?;
        Ok(if self.be {
            u16::from_be_bytes(a)
        } else {
            u16::from_le_bytes(a)
        })
    }

    /// A 16-bit signed integer in the current byte order.
    pub fn i16(&mut self) -> Result<i16> {
        let a = self.arr::<2>()?;
        Ok(if self.be {
            i16::from_be_bytes(a)
        } else {
            i16::from_le_bytes(a)
        })
    }

    /// A 32-bit unsigned integer in the current byte order.
    pub fn u32(&mut self) -> Result<u32> {
        let a = self.arr::<4>()?;
        Ok(if self.be {
            u32::from_be_bytes(a)
        } else {
            u32::from_le_bytes(a)
        })
    }

    /// A 32-bit signed integer in the current byte order.
    pub fn i32(&mut self) -> Result<i32> {
        let a = self.arr::<4>()?;
        Ok(if self.be {
            i32::from_be_bytes(a)
        } else {
            i32::from_le_bytes(a)
        })
    }

    /// A 64-bit unsigned integer in the current byte order.
    pub fn u64(&mut self) -> Result<u64> {
        let a = self.arr::<8>()?;
        Ok(if self.be {
            u64::from_be_bytes(a)
        } else {
            u64::from_le_bytes(a)
        })
    }

    /// A 64-bit signed integer in the current byte order.
    pub fn i64(&mut self) -> Result<i64> {
        let a = self.arr::<8>()?;
        Ok(if self.be {
            i64::from_be_bytes(a)
        } else {
            i64::from_le_bytes(a)
        })
    }

    /// A zero-terminated string (invalid UTF-8 replaced); the position moves just past the `0`.
    /// Fails with `unterminated string` (position unchanged) when there is no `0`.
    pub fn cstr(&mut self) -> Result<String> {
        let rest = self.buf.get(self.pos..).unwrap_or(&[]);
        let n = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| anyhow!("unterminated string"))?;
        let s = String::from_utf8_lossy(&rest[..n]).into_owned();
        self.pos += n + 1;
        Ok(s)
    }

    /// Rounds the position up to a multiple of `n` (no bounds check).
    pub fn align(&mut self, n: usize) {
        self.pos = self.pos.next_multiple_of(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_advances_and_reports_past_end() {
        let data = [1u8, 2, 3, 4, 5];
        let mut r = Rd::new(&data, false);
        assert_eq!(r.take(2).unwrap(), &[1, 2]);
        assert_eq!(r.pos, 2);
        let e = r.take(4).unwrap_err();
        assert_eq!(e.to_string(), "read past end (2 + 4 > 5)");
        assert_eq!(r.pos, 2, "position unchanged after failure");
        assert_eq!(r.take(3).unwrap(), &[3, 4, 5]);
        assert_eq!(r.take(0).unwrap(), &[] as &[u8]);
        assert_eq!(
            r.take(1).unwrap_err().to_string(),
            "read past end (5 + 1 > 5)"
        );
    }

    #[test]
    fn take_huge_does_not_overflow() {
        let data = [0u8; 4];
        let mut r = Rd::new(&data, false);
        r.pos = 2;
        assert!(r.take(usize::MAX).is_err());
        assert_eq!(r.pos, 2);
    }

    #[test]
    fn little_endian_integers() {
        let data: Vec<u8> = (1..=32).collect();
        let mut r = Rd::new(&data, false);
        assert_eq!(r.u8().unwrap(), 1);
        assert_eq!(r.u16().unwrap(), 0x0302);
        assert_eq!(r.i16().unwrap(), 0x0504);
        assert_eq!(r.u32().unwrap(), 0x0908_0706);
        assert_eq!(r.i32().unwrap(), 0x0D0C_0B0A);
        assert_eq!(r.u64().unwrap(), 0x1514_1312_1110_0F0E);
        assert_eq!(r.i64().unwrap(), 0x1D1C_1B1A_1918_1716);
        assert_eq!(r.pos, 1 + 2 + 2 + 4 + 4 + 8 + 8);
    }

    #[test]
    fn big_endian_integers() {
        let data: Vec<u8> = (1..=32).collect();
        let mut r = Rd::new(&data, true);
        assert_eq!(r.u8().unwrap(), 1);
        assert_eq!(r.u16().unwrap(), 0x0203);
        assert_eq!(r.i16().unwrap(), 0x0405);
        assert_eq!(r.u32().unwrap(), 0x0607_0809);
        assert_eq!(r.i32().unwrap(), 0x0A0B_0C0D);
        assert_eq!(r.u64().unwrap(), 0x0E0F_1011_1213_1415);
        assert_eq!(r.i64().unwrap(), 0x1617_1819_1A1B_1C1D);
    }

    #[test]
    fn signed_values_and_endianness_switch() {
        let data = [0xFF, 0xFE, 0xFF, 0xFE];
        let mut r = Rd::new(&data, true);
        assert_eq!(r.i16().unwrap(), -2);
        r.be = false;
        assert_eq!(r.i16().unwrap(), -257);
        let neg = (-5i32).to_le_bytes();
        let mut r = Rd::new(&neg, false);
        assert_eq!(r.i32().unwrap(), -5);
        let neg = (-5i64).to_be_bytes();
        let mut r = Rd::new(&neg, true);
        assert_eq!(r.i64().unwrap(), -5);
    }

    #[test]
    fn int_reads_report_take_errors() {
        let data = [1u8, 2, 3];
        let mut r = Rd::new(&data, false);
        assert_eq!(
            r.u32().unwrap_err().to_string(),
            "read past end (0 + 4 > 3)"
        );
        assert_eq!(r.pos, 0);
        assert_eq!(
            r.u64().unwrap_err().to_string(),
            "read past end (0 + 8 > 3)"
        );
        r.pos = 3;
        assert_eq!(r.u8().unwrap_err().to_string(), "read past end (3 + 1 > 3)");
        assert_eq!(
            r.u16().unwrap_err().to_string(),
            "read past end (3 + 2 > 3)"
        );
        assert_eq!(
            r.i16().unwrap_err().to_string(),
            "read past end (3 + 2 > 3)"
        );
        assert_eq!(
            r.i32().unwrap_err().to_string(),
            "read past end (3 + 4 > 3)"
        );
        assert_eq!(
            r.i64().unwrap_err().to_string(),
            "read past end (3 + 8 > 3)"
        );
    }

    #[test]
    fn cstr_reads_to_zero() {
        let data = b"abc\0de\0f";
        let mut r = Rd::new(data, false);
        assert_eq!(r.cstr().unwrap(), "abc");
        assert_eq!(r.pos, 4);
        assert_eq!(r.cstr().unwrap(), "de");
        assert_eq!(r.pos, 7);
        let e = r.cstr().unwrap_err();
        assert_eq!(e.to_string(), "unterminated string");
        assert_eq!(r.pos, 7, "position unchanged");
    }

    #[test]
    fn cstr_empty_and_lossy() {
        let data = [0u8, 0xFF, 0x41, 0];
        let mut r = Rd::new(&data, false);
        assert_eq!(r.cstr().unwrap(), "");
        assert_eq!(r.pos, 1);
        assert_eq!(r.cstr().unwrap(), "\u{FFFD}A");
        assert_eq!(r.pos, 4);
    }

    #[test]
    fn cstr_after_position_past_end_is_an_error() {
        let data = [1u8, 2];
        let mut r = Rd::new(&data, false);
        r.pos = 16;
        assert_eq!(r.cstr().unwrap_err().to_string(), "unterminated string");
    }

    #[test]
    fn align_rounds_up_without_bounds_check() {
        let data = [0u8; 4];
        let mut r = Rd::new(&data, false);
        r.align(4);
        assert_eq!(r.pos, 0);
        r.pos = 1;
        r.align(4);
        assert_eq!(r.pos, 4);
        r.pos = 17;
        r.align(16);
        assert_eq!(r.pos, 32);
        r.pos = 32;
        r.align(16);
        assert_eq!(r.pos, 32);
        assert!(r.take(1).is_err());
    }
}

#[cfg(test)]
mod diff;
