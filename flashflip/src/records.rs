// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Records read out of a log into the caller's buffer, and the iterator over them.
//!
//! A log's [`read_newest`](crate::log::ChangeLog::read_newest) copies records out of flash into a buffer the
//! caller lends, newest first, as many as fit; [`Records`] then iterates over them as slices of
//! that buffer. The reading is done, async or not, before the iteration starts, so the iteration
//! is a plain [`Iterator`] either way. Nothing assumes the flash is memory-mapped.
//!
//! In the buffer each record is its length (2 bytes, little-endian) and then its data.

/// Bytes in the buffer each record takes besides its data.
pub const LENGTH: usize = 2;

/// Records read into a buffer, newest first: an [`Iterator`] over their data.
#[derive(Clone, Debug)]
pub struct Records<'b> {
    filled: &'b [u8],
    more: bool,
}

impl Records<'_> {
    /// Whether the log holds older records than these, which didn't fit the buffer: read them
    /// with a `skip` of the records seen so far.
    #[must_use]
    pub fn more(&self) -> bool {
        self.more
    }
}

impl<'b> Iterator for Records<'b> {
    type Item = &'b [u8];

    fn next(&mut self) -> Option<&'b [u8]> {
        let (len, rest) = self.filled.split_first_chunk::<LENGTH>()?;
        let len = usize::from(u16::from_le_bytes(*len));
        let (data, rest) = rest.split_at_checked(len)?;
        self.filled = rest;
        Some(data)
    }
}

/// Fills a buffer with records for a [`Records`]: what a log's `read_newest` uses.
#[derive(Debug)]
pub(crate) struct RecordsBuilder<'b> {
    buf: &'b mut [u8],
    used: usize,
}

impl<'b> RecordsBuilder<'b> {
    /// A builder filling `buf` from its start.
    #[must_use]
    pub fn new(buf: &'b mut [u8]) -> Self {
        Self { buf, used: 0 }
    }

    /// The space left for the next record's data: `None` if not even its length fits.
    #[must_use]
    pub fn room(&self) -> Option<usize> {
        (self.buf.len() - self.used).checked_sub(LENGTH)
    }

    /// Add a record holding `data`, after the ones added already. Whether it fit: one that
    /// doesn't is left out, and so should every record after it be.
    #[cfg(test)]
    pub fn push(&mut self, data: &[u8]) -> bool {
        let Ok(len) = u16::try_from(data.len()) else { return false };
        if self.room().is_none_or(|room| room < data.len()) {
            return false;
        }
        self.buf[self.used..self.used + LENGTH].copy_from_slice(&len.to_le_bytes());
        self.buf[self.used + LENGTH..self.used + LENGTH + data.len()].copy_from_slice(data);
        self.used += LENGTH + data.len();
        true
    }

    /// The space for the next record's data, `len` bytes, to fill in place: `None` if it doesn't
    /// fit. The record is added only by [`commit`](Self::commit) with the same `len`.
    pub fn slot(&mut self, len: usize) -> Option<&mut [u8]> {
        if u16::try_from(len).is_err() || self.room().is_none_or(|room| room < len) {
            return None;
        }
        Some(&mut self.buf[self.used + LENGTH..self.used + LENGTH + len])
    }

    /// Add the record whose `len` bytes of data were filled in through [`slot`](Self::slot).
    /// Whether it was added: not if `len` doesn't fit, as [`slot`](Self::slot) would have said.
    pub fn commit(&mut self, len: usize) -> bool {
        let Ok(n) = u16::try_from(len) else { return false };
        if self.room().is_none_or(|room| room < len) {
            return false;
        }
        self.buf[self.used..self.used + LENGTH].copy_from_slice(&n.to_le_bytes());
        self.used += LENGTH + len;
        true
    }

    /// The records added; `more` if the log holds older ones that weren't.
    #[must_use]
    pub fn finish(self, more: bool) -> Records<'b> {
        Records { filled: &self.buf[..self.used], more }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iterates_what_was_pushed() {
        let mut buf = [0u8; 32];
        let mut b = RecordsBuilder::new(&mut buf);
        assert!(b.push(b"newest"));
        assert!(b.push(b""));
        assert!(b.push(b"oldest"));
        let records = b.finish(false);
        assert!(!records.more());
        let all: [&[u8]; 3] = [b"newest", b"", b"oldest"];
        assert!(records.eq(all));
    }

    #[test]
    fn a_record_that_does_not_fit_is_left_out() {
        let mut buf = [0u8; 10];
        let mut b = RecordsBuilder::new(&mut buf);
        assert!(b.push(b"12345"));
        assert_eq!(b.room(), Some(1));
        assert!(!b.push(b"12"));
        assert!(b.push(b"1"));
        assert_eq!(b.room(), None);
        assert!(!b.push(b""));
        let mut records = b.finish(true);
        assert!(records.more());
        assert_eq!(records.next(), Some(&b"12345"[..]));
        assert_eq!(records.next(), Some(&b"1"[..]));
        assert_eq!(records.next(), None);
    }

    #[test]
    fn a_slot_filled_in_place() {
        let mut buf = [0u8; 12];
        let mut b = RecordsBuilder::new(&mut buf);
        b.slot(3).unwrap().copy_from_slice(b"abc");
        assert!(b.commit(3));
        // A slot not committed adds nothing.
        b.slot(2).unwrap().copy_from_slice(b"zz");
        assert!(b.slot(6).is_none());
        assert!(!b.commit(6));
        b.slot(1).unwrap().copy_from_slice(b"d");
        assert!(b.commit(1));
        let all: [&[u8]; 2] = [b"abc", b"d"];
        assert!(b.finish(false).eq(all));
    }

    #[test]
    fn nothing_read() {
        let mut buf = [0u8; 1];
        let mut records = RecordsBuilder::new(&mut buf).finish(false);
        assert_eq!(records.next(), None);
    }
}
