// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The record format, the same on every flash and in every store.
//!
//! | Bytes | Field |
//! |---|---|
//! | 0 | kind (high 4 bits) and format version (low 4 bits) |
//! | 1–2 | key, little-endian |
//! | 3–4 | length of the data, little-endian |
//! | 5–6 | sequence number, little-endian |
//! | 7… | data |
//! | after the data | CRC-32 over everything before it, little-endian |
//!
//! A record is padded with 0xFF to whole flash words and written in one write, once. Its first
//! byte is never 0xFF, so erased flash never parses as a header. A record is valid only if its
//! CRC checks: a bad CRC means the length can't be trusted either, so a reader stops there.

use crate::crc::crc32;

/// Bytes before the data.
pub const HEADER: usize = 7;
/// Bytes of CRC after the data.
pub const CRC: usize = 4;
/// Bytes a record takes besides its data, before padding.
pub const OVERHEAD: usize = HEADER + CRC;
/// The format version this crate writes and reads.
pub const VERSION: u8 = 1;

/// A key, which names a setting: a `u16` of its own, so it can't be mistaken for a record's
/// length or sequence number.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct Key(pub u16);

impl Key {
    /// The key of a log record that names none.
    pub const NONE: Key = Key(0);
}

impl From<u16> for Key {
    fn from(key: u16) -> Self {
        Key(key)
    }
}

impl From<Key> for u16 {
    fn from(key: Key) -> Self {
        key.0
    }
}

/// What a record says. Its discriminant is the code in the high 4 bits of the record's first
/// byte.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Kind {
    /// A value: a log entry, or a setting's value.
    Data = 1,
    /// A setting removed.
    Remove = 2,
    /// The end of a page's snapshot: the page holds a complete state.
    Commit = 3,
}

/// A code that names no [`Kind`]: a torn record's, or one of a later format.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct UnknownKind(pub u8);

impl TryFrom<u8> for Kind {
    type Error = UnknownKind;

    fn try_from(code: u8) -> Result<Self, UnknownKind> {
        match code {
            1 => Ok(Kind::Data),
            2 => Ok(Kind::Remove),
            3 => Ok(Kind::Commit),
            _ => Err(UnknownKind(code)),
        }
    }
}

/// A record's header.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    pub kind: Kind,
    pub key: Key,
    /// Bytes of data: the record's [`size`](Self::size) adds the header, the CRC and the
    /// padding.
    pub data_len: u16,
    /// One more than the record before, wrapping: see [`newer`].
    pub seq: u16,
}

impl Header {
    /// The header in `bytes`, if its kind and version are ones this crate knows. Only the CRC,
    /// checked by [`check`], says whether the record is whole.
    #[must_use]
    pub fn parse(bytes: &[u8; HEADER]) -> Option<Self> {
        if bytes[0] & 0x0F != VERSION {
            return None;
        }
        Some(Header {
            kind: Kind::try_from(bytes[0] >> 4).ok()?,
            key: Key(u16::from_le_bytes([bytes[1], bytes[2]])),
            data_len: u16::from_le_bytes([bytes[3], bytes[4]]),
            seq: u16::from_le_bytes([bytes[5], bytes[6]]),
        })
    }

    /// The header as written to flash.
    pub(crate) fn to_bytes(self) -> [u8; HEADER] {
        let mut bytes = [0; HEADER];
        self.write(&mut bytes);
        bytes
    }

    fn write(self, bytes: &mut [u8]) {
        bytes[0] = ((self.kind as u8) << 4) | VERSION;
        bytes[1..3].copy_from_slice(&self.key.0.to_le_bytes());
        bytes[3..5].copy_from_slice(&self.data_len.to_le_bytes());
        bytes[5..7].copy_from_slice(&self.seq.to_le_bytes());
    }

    /// Bytes the whole record takes in flash written in words of `write_size`: header, data, CRC
    /// and padding.
    #[must_use]
    pub const fn size(self, write_size: usize) -> usize {
        size(self.data_len as usize, write_size)
    }
}

/// Bytes a whole record with `data_len` bytes of data takes in flash written in words of
/// `write_size`: header, data, CRC and padding.
#[must_use]
pub const fn size(data_len: usize, write_size: usize) -> usize {
    (OVERHEAD + data_len).div_ceil(write_size) * write_size
}

/// The longest data a record of at most `size` bytes can hold, in words of `write_size`.
#[must_use]
pub const fn max_data(size: usize, write_size: usize) -> usize {
    (size / write_size * write_size).saturating_sub(OVERHEAD)
}

/// Why a record couldn't be encoded.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EncodeError {
    /// The data is longer than a record holds (65,535 bytes).
    DataTooLong,
    /// The buffer is shorter than the record.
    BufferTooShort,
}

/// The record of `kind`, `key` and `seq` holding `data`, written into the front of `buf` with
/// its padding, in words of `write_size`: its size.
///
/// # Errors
///
/// [`EncodeError::DataTooLong`] for data longer than 65,535 bytes, [`EncodeError::BufferTooShort`] if `buf`
/// is shorter than the record.
pub fn encode(kind: Kind, key: Key, seq: u16, data: &[u8], write_size: usize, buf: &mut [u8]) -> Result<usize, EncodeError> {
    let data_len = u16::try_from(data.len()).map_err(|_| EncodeError::DataTooLong)?;
    let header = Header { kind, key, data_len, seq };
    let buf = buf.get_mut(..header.size(write_size)).ok_or(EncodeError::BufferTooShort)?;
    buf[HEADER..HEADER + data.len()].copy_from_slice(data);
    Ok(seal(header, write_size, buf))
}

/// The record of `header` whose data is already in place in `buf`, after the header's room: its
/// header, CRC and padding written round it. Its size; `buf` must hold it.
pub(crate) fn seal(header: Header, write_size: usize, buf: &mut [u8]) -> usize {
    let n = header.size(write_size);
    header.write(buf);
    let end = HEADER + usize::from(header.data_len);
    let crc = crc32(&buf[..end]);
    buf[end..end + CRC].copy_from_slice(&crc.to_le_bytes());
    buf[end + CRC..n].fill(0xFF);
    n
}

/// The record at the front of `bytes`, if it is whole: its header and data. `bytes` must hold at
/// least the record's header, data and CRC.
#[must_use]
pub fn check(bytes: &[u8]) -> Option<(Header, &[u8])> {
    let header = Header::parse(bytes.get(..HEADER)?.try_into().ok()?)?;
    let end = HEADER + usize::from(header.data_len);
    let crc = bytes.get(end..end + CRC)?;
    if crc32(&bytes[..end]).to_le_bytes() != crc {
        return None;
    }
    Some((header, &bytes[HEADER..end]))
}

/// Whether sequence number `a` is newer than `b`: serial-number arithmetic, which holds while the
/// records compared are fewer than 32,768 apart.
#[must_use]
pub const fn newer(a: u16, b: u16) -> bool {
    a != b && a.wrapping_sub(b) < 0x8000
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(kind: Kind, key: Key, seq: u16, data: &[u8], w: usize) -> ([u8; 128], usize) {
        let mut buf = [0u8; 128];
        let n = encode(kind, key, seq, data, w, &mut buf).unwrap();
        (buf, n)
    }

    #[test]
    fn round_trips() {
        for w in [1, 2, 4, 8, 16, 32] {
            for kind in [Kind::Data, Kind::Remove, Kind::Commit] {
                let (buf, n) = encoded(kind, Key(0x1234), 0xBEEF, b"hello", w);
                assert_eq!(n, size(5, w));
                assert_eq!(n % w, 0);
                let (h, data) = check(&buf[..n]).unwrap();
                assert_eq!(
                    h,
                    Header {
                        kind,
                        key: Key(0x1234),
                        data_len: 5,
                        seq: 0xBEEF
                    }
                );
                assert_eq!(data, b"hello");
                // The padding is erased flash.
                assert!(buf[OVERHEAD + 5..n].iter().all(|b| *b == 0xFF));
            }
        }
    }

    /// A record fills one word when its data fits beside the overhead: 5 bytes on 16-byte words,
    /// 21 on 32-byte words.
    #[test]
    fn one_word_records() {
        assert_eq!(size(5, 16), 16);
        assert_eq!(size(6, 16), 32);
        assert_eq!(size(21, 32), 32);
        assert_eq!(size(22, 32), 64);
        assert_eq!(size(0, 2), 12);
        assert_eq!(max_data(32, 32), 21);
        assert_eq!(max_data(2048, 2), 2037);
        assert_eq!(max_data(8, 8), 0);
    }

    /// A record torn anywhere, as a write the power cut short leaves it (the bytes from some
    /// point on still erased), never checks.
    #[test]
    fn torn_records_never_check() {
        for w in [1, 2, 16, 32] {
            let (whole, n) = encoded(Kind::Data, Key(7), 3, b"some settings value", w);
            for cut in 0..OVERHEAD + 19 {
                let mut torn = [0xFFu8; 128];
                torn[..cut].copy_from_slice(&whole[..cut]);
                assert!(check(&torn[..n]).is_none(), "{w}-byte words, torn at {cut}");
            }
        }
    }

    /// Any single bit flipped, toward erased (1) as a weak erase does, or toward programmed, is
    /// caught.
    #[test]
    fn a_flipped_bit_never_checks() {
        let (whole, n) = encoded(Kind::Data, Key(1), 2, &[0x00, 0x55, 0xAA, 0xFF], 4);
        for bit in 0..(OVERHEAD + 4) * 8 {
            let mut bad = whole;
            bad[bit / 8] ^= 1 << (bit % 8);
            assert!(check(&bad[..n]).is_none(), "bit {bit}");
        }
    }

    #[test]
    fn erased_flash_is_no_header() {
        assert_eq!(Header::parse(&[0xFF; HEADER]), None);
        assert_eq!(check(&[0xFF; 64]), None);
        assert_eq!(check(&[0x00; 64]), None);
    }

    #[test]
    fn short_buffers_and_long_data() {
        let mut small = [0u8; 15];
        assert_eq!(encode(Kind::Data, Key::NONE, 0, b"hello", 16, &mut small), Err(EncodeError::BufferTooShort));
        assert_eq!(check(&[0x11, 0, 0, 5, 0, 0, 0, b'h']), None);
    }

    #[test]
    fn kinds_from_their_codes() {
        for kind in [Kind::Data, Kind::Remove, Kind::Commit] {
            assert_eq!(Kind::try_from(kind as u8), Ok(kind));
        }
        assert_eq!(Kind::try_from(0), Err(UnknownKind(0)));
        assert_eq!(Kind::try_from(0x0F), Err(UnknownKind(0x0F)));
    }

    #[test]
    fn serial_number_order() {
        assert!(newer(1, 0));
        assert!(!newer(0, 1));
        assert!(!newer(5, 5));
        assert!(newer(0, 0xFFFF));
        assert!(newer(0x7FFF, 0));
        assert!(!newer(0x8000, 0));
    }
}
