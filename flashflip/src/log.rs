// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A change log: records appended over time, read back newest first, in two pages.
//!
//! [`ChangeLog`] works over blocking pages ([`append`](ChangeLog::append),
//! [`read_newest`](ChangeLog::read_newest)) and over async ones
//! ([`append_async`](ChangeLog::append_async), [`read_newest_async`](ChangeLog::read_newest_async)),
//! from one implementation.
//!
//! # How it works
//!
//! - **Records go one after another** from the start of a page, each in whole flash words, each
//!   written once. Its sequence number is one more than the record before.
//! - **Opening only reads.** A page's records are the run from its start that check (CRC); the
//!   first that doesn't, or a read that fails, ends it. The current page is the one whose last
//!   record is newer.
//! - **The first append after opening** erases the page that doesn't hold the newest record and
//!   goes there, so no word a power cut may have torn in an earlier session is ever written
//!   again. Later appends follow it in the same page, a cursor in RAM moved on before each write.
//!   When the page is full, the other page is erased and the log goes on there.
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
//!
//! # Example
//!
//! ```
//! use flashflip::log::{ChangeLog, Error};
//! use flashflip::PagePair;
//!
//! /// Note a boot in the log, then count the boots it holds, a bufferful of records at a time.
//! fn boot<P: PagePair>(pages: P) -> Result<usize, Error<P::Error>> {
//!     let mut log = ChangeLog::<_, 32>::open(pages);
//!     log.append(b"boot")?;
//!     // Larger than the longest record, so that every read gets at least one.
//!     let mut buf = [0; 64];
//!     let (mut seen, mut boots) = (0, 0);
//!     loop {
//!         let records = log.read_newest(seen, &mut buf);
//!         let more = records.more();
//!         for data in records {
//!             seen += 1;
//!             boots += usize::from(data == b"boot");
//!         }
//!         if !more {
//!             return Ok(boots);
//!         }
//!     }
//! }
//! # #[cfg(feature = "testing")] {
//! # let mut pages = flashflip::testing::TestPages::<4, 256>::new();
//! # assert_eq!(boot(&mut pages), Ok(1));
//! # assert_eq!(boot(&mut pages), Ok(2));
//! # }
//! ```

use crate::asynch::PagePair as Pages;
use crate::blocking::{Blocking, run};
use crate::crc::Crc32;
use crate::io::{Io, current, overlay, within};
use crate::pages::{Page, PagePair};
use crate::record::{self, HEADER, Header, Key, Kind};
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

    /// Append a record holding `data`.
    ///
    /// # Errors
    ///
    /// [`Error::Flash`] if the write failed on both pages; [`Error::DataTooLong`] if `data` is
    /// longer than a record in one page can hold.
    pub fn append(&mut self, data: &[u8]) -> Result<(), Error<P::Error>> {
        run(Io::<_, N>::new(Blocking(&mut self.pages), &mut self.buf).append(&mut self.state, data))
    }

    /// The newest records, newest first, read into `buf` after skipping the `skip` newest: as
    /// many as fit. Each takes [`records::LENGTH`](crate::records::LENGTH) bytes besides its data.
    /// If older records didn't fit, [`Records::more`] says so, and a read with a larger `skip` gets
    /// them; a `buf` too short for the next record gets none, and `more`.
    ///
    /// The records are copied out of flash: nothing assumes it is memory-mapped. A read that
    /// fails ends the records there, as it does at open.
    pub fn read_newest<'b>(&mut self, skip: usize, buf: &'b mut [u8]) -> Records<'b> {
        run(Io::<_, N>::new(Blocking(&mut self.pages), &mut self.buf).read_newest(skip, buf))
    }
}

impl<P: Pages, const N: usize> ChangeLog<P, N> {
    /// As [`ChangeLog::open`], on async pages.
    pub async fn open_async(mut pages: P) -> Self {
        let mut buf = [0xFF; N];
        let state = Io::<_, N>::new(&mut pages, &mut buf).open().await;
        Self { pages, buf, state }
    }

    /// As [`ChangeLog::append`], on async pages.
    ///
    /// # Errors
    ///
    /// As [`ChangeLog::append`].
    pub async fn append_async(&mut self, data: &[u8]) -> Result<(), Error<P::Error>> {
        Io::<_, N>::new(&mut self.pages, &mut self.buf).append(&mut self.state, data).await
    }

    /// As [`ChangeLog::read_newest`], on async pages: the reading is async, the iteration that
    /// follows isn't.
    pub async fn read_newest_async<'b>(&mut self, skip: usize, buf: &'b mut [u8]) -> Records<'b> {
        Io::<_, N>::new(&mut self.pages, &mut self.buf).read_newest(skip, buf).await
    }
}

impl<Q: Pages, const N: usize> Io<'_, Q, N> {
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
