// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the stores share: reading a page's records and finding the current page.

use crate::asynch::PagePair as Pages;
use crate::crc::Crc32;
use crate::pages::Page;
use crate::record::{self, CRC, HEADER, Header, Kind};

/// A page's records as found: the run from its start that checks.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Scan {
    pub(crate) count: usize,
    pub(crate) last: Option<u16>,
    /// Whether the run holds a commit record: a settings page's snapshot is whole.
    pub(crate) committed: bool,
}

/// The page holding the newest record, and its sequence number: of two, the one whose last
/// record is newer, or on a tie (a retried append found in both) the one with more records.
pub(crate) fn current(a: Scan, b: Scan) -> Option<(Page, u16)> {
    match (a.last, b.last) {
        (Some(x), Some(y)) if record::newer(y, x) || (x == y && b.count > a.count) => Some((Page::B, y)),
        (Some(x), _) => Some((Page::A, x)),
        (None, Some(y)) => Some((Page::B, y)),
        (None, None) => None,
    }
}

/// Copies into `dst`, which holds bytes `at..at + dst.len()` of a record, the part of `src`
/// (bytes `from..from + src.len()` of it) that falls there.
pub(crate) fn overlay(dst: &mut [u8], at: usize, src: &[u8], from: usize) {
    let start = from.max(at);
    let end = (from + src.len()).min(at + dst.len());
    if start < end {
        dst[start - at..end - at].copy_from_slice(&src[start - from..end - from]);
    }
}

/// The part of a record's bytes `range` that falls in `at..at + len`, as a range within `at`.
pub(crate) fn within(range: core::ops::Range<usize>, at: usize, len: usize) -> core::ops::Range<usize> {
    let start = range.start.clamp(at, at + len);
    let end = range.end.clamp(at, at + len);
    start - at..end - at
}

/// The pages and the buffer, for the length of one operation.
pub(crate) struct Io<'b, Q, const N: usize> {
    pub(crate) pages: Q,
    pub(crate) buf: &'b mut [u8; N],
}

impl<'b, Q: Pages, const N: usize> Io<'b, Q, N> {
    const CHECK: () = assert!(N % Q::WRITE_SIZE == 0 && N >= Q::WRITE_SIZE && N >= 8, "N must be whole words, at least one and at least 8 bytes");

    pub(crate) fn new(pages: Q, buf: &'b mut [u8; N]) -> Self {
        let () = Self::CHECK;
        Self { pages, buf }
    }

    /// Bytes read to get a header: whole words.
    const fn header_read() -> usize {
        HEADER.div_ceil(Q::WRITE_SIZE) * Q::WRITE_SIZE
    }

    /// The header of the record at `offset` of `page`, if it parses and the record fits the page.
    pub(crate) async fn header(&mut self, page: Page, offset: usize) -> Option<Header> {
        let n = Self::header_read();
        if offset + n > self.pages.page_size() {
            return None;
        }
        self.pages.read(page, offset, &mut self.buf[..n]).await.ok()?;
        let header = Header::parse(self.buf[..HEADER].try_into().ok()?)?;
        (offset + header.size(Q::WRITE_SIZE) <= self.pages.page_size()).then_some(header)
    }

    /// The header of the record at `offset` of `page`, if the record is whole: its CRC checks.
    async fn verify(&mut self, page: Page, offset: usize) -> Option<Header> {
        let header = self.header(page, offset).await?;
        let size = header.size(Q::WRITE_SIZE);
        let end = HEADER + usize::from(header.data_len);
        let mut crc = Crc32::new();
        let mut stored = [0u8; CRC];
        let mut at = 0;
        while at < size {
            let n = N.min(size - at);
            self.pages.read(page, offset + at, &mut self.buf[..n]).await.ok()?;
            crc.update(&self.buf[within(0..end, at, n)]);
            overlay(&mut stored, end, &self.buf[..n], at);
            at += n;
        }
        (crc.finish().to_le_bytes() == stored).then_some(header)
    }

    pub(crate) async fn scan(&mut self, page: Page) -> Scan {
        let mut scan = Scan::default();
        let mut offset = 0;
        while let Some(header) = self.verify(page, offset).await {
            scan.count += 1;
            scan.last = Some(header.seq);
            scan.committed |= header.kind == Kind::Commit;
            offset += header.size(Q::WRITE_SIZE);
        }
        scan
    }
}
