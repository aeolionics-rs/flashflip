// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A change log: records appended over time, read back newest first, in two pages.
//!
//! [`ChangeLog`] implements [`Log`](crate::Log) over blocking pages and
//! [`asynch::Log`](crate::asynch::Log) over async ones, from one implementation.
//!
//! # How it works
//!
//! - **Records go one after another** from the start of a page, each in whole flash words, each
//!   written once. Its sequence number is one more than the record before.
//! - **Opening only reads.** A page's records are the run from its start that check (CRC); the
//!   first that doesn't, or a read that fails, ends it. The current page is the one whose last
//!   record is newer.
//! - **The first append after opening** erases the page that doesn't hold the newest record and
//!   goes there ([`Resume::EraseFirst`](crate::Resume::EraseFirst)), so no word a power cut may
//!   have torn in an earlier session is ever written again. Later appends follow it in the same
//!   page, a cursor in RAM moved on before each write. When the page is full, the other page is
//!   erased and the log goes on there.
//! - **A failed write** (the flash's error) sends the append to the other page, erased first, to
//!   try once more with the same record. If that fails too, the append returns the error, and its
//!   sequence number is not used again.
//! - **Reading back** goes newest first through the current page and then the other, and stops
//!   at the first break in the sequence numbers: what an interrupted erase leaves is not read. A
//!   record found twice in a row (a retried append that had landed after all) is read once.
//!
//! A power cut loses at most the append being made: an append that returned an error, or never
//! returned, may or may not be in the log. History is kept at least back to the start of the
//! current page, and up to a page more.

use crate::asynch::PagePair as Pages;
use crate::blocking::{Blocking, run};
use crate::crc::Crc32;
use crate::pages::{Page, PagePair};
use crate::record::{self, CRC, HEADER, Header, Key, Kind};
use crate::records::{Records, RecordsBuilder};

/// A change log's errors.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error<E> {
    /// The flash's.
    Flash(E),
    /// The data is longer than a record in one page can hold.
    DataTooLong,
}

/// Where the log stands: what [`ChangeLog`] keeps in RAM.
#[derive(Clone, Copy, Debug, Default)]
struct State {
    /// The page holding the newest record, and its sequence number.
    current: Option<(Page, u16)>,
    /// The page this session appends to, and where its next record goes.
    active: Option<(Page, usize)>,
    /// The next record's sequence number.
    next_seq: u16,
}

/// A change log in two pages, with a buffer of `N` bytes through which records are read and
/// written in chunks. `N` is a multiple of the pages' write size, and at least 8 and one word; a
/// record may be longer.
#[derive(Clone)]
pub struct ChangeLog<P, const N: usize> {
    pages: P,
    buf: [u8; N],
    state: State,
}

impl<P, const N: usize> ChangeLog<P, N> {
    /// The pages, back.
    pub fn into_inner(self) -> P {
        self.pages
    }

    #[cfg(all(test, feature = "testing"))]
    pub(crate) fn pages_mut(&mut self) -> &mut P {
        &mut self.pages
    }
}

impl<P: PagePair, const N: usize> ChangeLog<P, N> {
    /// The log in `pages`, blocking, as the last power cut left it. Opening only reads.
    pub fn open(mut pages: P) -> Self {
        let mut buf = [0xFF; N];
        let state = run(Io::<_, N>::new(Blocking(&mut pages), &mut buf).open());
        Self { pages, buf, state }
    }
}

impl<P: Pages, const N: usize> ChangeLog<P, N> {
    /// As [`ChangeLog::open`], on async pages.
    pub async fn open_async(mut pages: P) -> Self {
        let mut buf = [0xFF; N];
        let state = Io::<_, N>::new(&mut pages, &mut buf).open().await;
        Self { pages, buf, state }
    }
}

impl<P: PagePair, const N: usize> crate::Log for ChangeLog<P, N> {
    type Error = Error<P::Error>;

    fn append(&mut self, data: &[u8]) -> Result<(), Self::Error> {
        run(Io::<_, N>::new(Blocking(&mut self.pages), &mut self.buf).append(&mut self.state, data))
    }

    fn read_newest<'b>(&mut self, skip: usize, buf: &'b mut [u8]) -> Result<Records<'b>, Self::Error> {
        Ok(run(Io::<_, N>::new(Blocking(&mut self.pages), &mut self.buf).read_newest(skip, buf)))
    }
}

impl<P: Pages, const N: usize> crate::asynch::Log for ChangeLog<P, N> {
    type Error = Error<P::Error>;

    async fn append(&mut self, data: &[u8]) -> Result<(), Self::Error> {
        Io::<_, N>::new(&mut self.pages, &mut self.buf).append(&mut self.state, data).await
    }

    async fn read_newest<'b>(&mut self, skip: usize, buf: &'b mut [u8]) -> Result<Records<'b>, Self::Error> {
        Ok(Io::<_, N>::new(&mut self.pages, &mut self.buf).read_newest(skip, buf).await)
    }
}

/// A page's records as found: the run from its start that checks.
#[derive(Clone, Copy, Debug, Default)]
struct Scan {
    count: usize,
    last: Option<u16>,
}

/// The page holding the newest record, and its sequence number: of two, the one whose last
/// record is newer, or on a tie (a retried append found in both) the one with more records.
fn current(a: Scan, b: Scan) -> Option<(Page, u16)> {
    match (a.last, b.last) {
        (Some(x), Some(y)) if record::newer(y, x) || (x == y && b.count > a.count) => Some((Page::B, y)),
        (Some(x), _) => Some((Page::A, x)),
        (None, Some(y)) => Some((Page::B, y)),
        (None, None) => None,
    }
}

/// Copies into `dst`, which holds bytes `at..at + dst.len()` of a record, the part of `src`
/// (bytes `from..from + src.len()` of it) that falls there.
fn overlay(dst: &mut [u8], at: usize, src: &[u8], from: usize) {
    let start = from.max(at);
    let end = (from + src.len()).min(at + dst.len());
    if start < end {
        dst[start - at..end - at].copy_from_slice(&src[start - from..end - from]);
    }
}

/// The part of a record's bytes `range` that falls in `at..at + len`, as a range within `at`.
fn within(range: core::ops::Range<usize>, at: usize, len: usize) -> core::ops::Range<usize> {
    let start = range.start.clamp(at, at + len);
    let end = range.end.clamp(at, at + len);
    start - at..end - at
}

/// The pages and the buffer, for the length of one operation.
struct Io<'b, Q, const N: usize> {
    pages: Q,
    buf: &'b mut [u8; N],
}

impl<'b, Q: Pages, const N: usize> Io<'b, Q, N> {
    const CHECK: () = assert!(N % Q::WRITE_SIZE == 0 && N >= Q::WRITE_SIZE && N >= 8, "N must be whole words, at least one and at least 8 bytes");

    fn new(pages: Q, buf: &'b mut [u8; N]) -> Self {
        let () = Self::CHECK;
        Self { pages, buf }
    }

    /// Bytes read to get a header: whole words.
    const fn header_read() -> usize {
        HEADER.div_ceil(Q::WRITE_SIZE) * Q::WRITE_SIZE
    }

    /// The header of the record at `offset` of `page`, if it parses and the record fits the page.
    async fn header(&mut self, page: Page, offset: usize) -> Option<Header> {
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

    async fn scan(&mut self, page: Page) -> Scan {
        let mut scan = Scan::default();
        let mut offset = 0;
        while let Some(header) = self.verify(page, offset).await {
            scan.count += 1;
            scan.last = Some(header.seq);
            offset += header.size(Q::WRITE_SIZE);
        }
        scan
    }

    async fn open(&mut self) -> State {
        let a = self.scan(Page::A).await;
        let b = self.scan(Page::B).await;
        let current = current(a, b);
        State {
            current,
            active: None,
            next_seq: current.map_or(0, |(_, seq)| seq.wrapping_add(1)),
        }
    }

    /// Writes the record of `header` holding `data` at `offset` of `page`, in chunks of whole
    /// words, each word once.
    async fn write(&mut self, page: Page, offset: usize, header: Header, data: &[u8]) -> Result<(), Q::Error> {
        let head = header.to_bytes();
        let mut crc = Crc32::new();
        crc.update(&head);
        crc.update(data);
        let crc = crc.finish().to_le_bytes();
        let size = header.size(Q::WRITE_SIZE);
        let mut at = 0;
        while at < size {
            let n = N.min(size - at);
            let chunk = &mut self.buf[..n];
            chunk.fill(0xFF);
            overlay(chunk, at, &head, 0);
            overlay(chunk, at, data, HEADER);
            overlay(chunk, at, &crc, HEADER + data.len());
            self.pages.write(page, offset + at, chunk).await?;
            at += n;
        }
        Ok(())
    }

    async fn append(&mut self, state: &mut State, data: &[u8]) -> Result<(), Error<Q::Error>> {
        let data_len = u16::try_from(data.len()).map_err(|_| Error::DataTooLong)?;
        let size = record::size(data.len(), Q::WRITE_SIZE);
        let page_size = self.pages.page_size();
        if size > page_size {
            return Err(Error::DataTooLong);
        }
        let seq = state.next_seq;
        let header = Header {
            kind: Kind::Data,
            key: Key::NONE,
            data_len,
            seq,
        };
        let mut error = None;
        for _ in 0..2 {
            let (page, offset) = match state.active {
                Some((page, next)) if next + size <= page_size => (page, next),
                _ => {
                    // The page without the newest record, erased: on the first append of a
                    // session, when this one is full, or to try again after a failed write.
                    state.active = None;
                    let target = state.current.map_or(Page::A, |(page, _)| page.other());
                    if let Err(e) = self.pages.erase(target).await {
                        error = Some(e);
                        continue;
                    }
                    (target, 0)
                }
            };
            // Moved on before the write: a record that fails is never written over.
            state.active = Some((page, offset + size));
            match self.write(page, offset, header, data).await {
                Ok(()) => {
                    state.current = Some((page, seq));
                    state.next_seq = seq.wrapping_add(1);
                    return Ok(());
                }
                Err(e) => {
                    state.active = None;
                    error = Some(e);
                }
            }
        }
        // Its number isn't used again: the record may be in flash after all.
        state.next_seq = seq.wrapping_add(1);
        Err(error.map_or(Error::DataTooLong, Error::Flash))
    }

    /// The `index`th record of `page` (0 the first), and where it is: by walking the headers of
    /// the records before it, which a scan has checked.
    async fn nth(&mut self, page: Page, index: usize) -> Option<(usize, Header)> {
        let mut offset = 0;
        for _ in 0..index {
            offset += self.header(page, offset).await?.size(Q::WRITE_SIZE);
        }
        Some((offset, self.header(page, offset).await?))
    }

    /// Copies the data of the record of `header` at `offset` of `page` into `dst`.
    async fn copy(&mut self, page: Page, offset: usize, header: Header, dst: &mut [u8]) -> bool {
        let data = HEADER..HEADER + usize::from(header.data_len);
        let end = data.end.div_ceil(Q::WRITE_SIZE) * Q::WRITE_SIZE;
        let mut at = 0;
        while at < end {
            let n = N.min(end - at);
            if self.pages.read(page, offset + at, &mut self.buf[..n]).await.is_err() {
                return false;
            }
            let part = within(data.clone(), at, n);
            if !part.is_empty() {
                let into = at + part.start - HEADER;
                dst[into..into + part.len()].copy_from_slice(&self.buf[part]);
            }
            at += n;
        }
        true
    }

    async fn read_newest<'r>(&mut self, skip: usize, out: &'r mut [u8]) -> Records<'r> {
        let mut records = RecordsBuilder::new(out);
        let a = self.scan(Page::A).await;
        let b = self.scan(Page::B).await;
        let Some((newest, _)) = current(a, b) else { return records.finish(false) };
        let scans = |page: Page| if page == Page::A { a } else { b };
        let mut previous: Option<u16> = None;
        let mut skipped = 0;
        for page in [newest, newest.other()] {
            for index in (0..scans(page).count).rev() {
                let Some((offset, header)) = self.nth(page, index).await else { return records.finish(false) };
                if let Some(previous) = previous {
                    if header.seq == previous {
                        continue;
                    }
                    if header.seq != previous.wrapping_sub(1) {
                        return records.finish(false);
                    }
                }
                previous = Some(header.seq);
                if skipped < skip {
                    skipped += 1;
                    continue;
                }
                let len = usize::from(header.data_len);
                let Some(slot) = records.slot(len) else { return records.finish(true) };
                if !self.copy(page, offset, header, slot).await {
                    return records.finish(false);
                }
                records.commit(len);
            }
        }
        records.finish(false)
    }
}

#[cfg(all(test, feature = "testing"))]
mod tests;
