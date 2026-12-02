// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Settings: a small key-value store in two pages, whose live values are the caller's own
//! [`State`] in RAM.
//!
//! [`Settings`] works over blocking pages ([`set`](Settings::set), [`remove`](Settings::remove)) and
//! over async ones ([`set_async`](Settings::set_async), [`remove_async`](Settings::remove_async)),
//! from one implementation.
//!
//! # How it works
//!
//! - **Every page starts with a snapshot**: a record for each key that has a value, then a commit
//!   record. A page without a commit record is ignored, so a power cut while a snapshot is
//!   written leaves the other page in charge, which still holds every value.
//! - **Opening only reads.** It finds the newest page with a commit record and applies its
//!   records to the [`State`] in order: the snapshot, then each change after it.
//! - **A change** (a [`set`](Settings::set) or a [`remove`](Settings::remove)) is one
//!   record after the last in the page. The first change after opening, a change that doesn't fit
//!   the page, or one whose write failed goes to the other page instead, erased first: a snapshot
//!   of the values with the change made, then the commit record. A failed write is tried once
//!   more that way; if that fails too, the change returns the error.
//! - **The change is applied to the [`State`] once it is in flash**, never before.
//! - **A change that changes nothing** (a value set to what it is, a key removed that has none)
//!   writes nothing.
//! - **A compact** ([`compact`](Settings::compact)) is a flip with no change: a snapshot of the
//!   values as the [`State`] gives them now, written even when nothing has changed.
//! - **Small data only.** A change is refused if a snapshot of the values with it, and the commit
//!   record, would not fit in one page: the limit is checked at every change, not found at a flip.
//!   Leave room for changes, or every change erases a page.
//!
//! A power cut loses at most the change being made: a change that returned an error, or never
//! returned, may or may not be in flash, and the next open shows which.
//!
//! # The buffer
//!
//! `N` bytes, through which every record is read and written whole. It holds the largest record:
//! a value of up to [`record::max_data`]`(N, write size)` bytes; [`record::size`] gives the `N`
//! that holds a value of a given length. Opening pages holding a value longer than that, as one
//! written with a larger `N` would, leaves it out of the [`State`] ([`unread`](Settings::unread)
//! says so), and the store then refuses every change with [`Error::Unread`], so that no snapshot
//! loses it.
//!
//! So `N` holds the largest record that any version of the program has written to the pages, not
//! only the largest it writes now. A new version may make its values shorter, or stop using a key
//! (a [`set`](Settings::set) takes a value of any length up to the limit, and a key can be
//! removed), but must not make `N` smaller while a record written with the larger one may still be
//! in flash, unless it makes the records shorter first.
//!
//! ## Making `N` smaller
//!
//! A version whose values are shorter than an earlier one's can make the records shorter at
//! start-up, while memory is to spare, and keep a smaller `N` after:
//!
//! 1. Open the pages with the smaller `N`. If no value was [`unread`](Settings::unread), that's
//!    all.
//! 2. Otherwise take the pages back, and open them with a larger `N`, one that holds the longest
//!    record ever written. The [`State`] takes in each value in its new, shorter form.
//! 3. [`compact`](Settings::compact): a snapshot of the values in that form.
//! 4. Open the pages with the smaller `N` again.
//!
//! The larger buffer is needed only while that runs, on the stack or wherever the store is, but
//! it must still hold the longest record ever written. A power cut part way leaves the records as
//! they were, or shortened, and the steps start again at the next boot.
//!
//! ```
//! use flashflip::settings::{Error, Settings};
//! use flashflip::{PagePair, State};
//!
//! /// The settings with a 64-byte buffer, after versions that wrote with 256.
//! fn open<P: PagePair, S: State + Default>(pages: P) -> Result<Settings<P, S, 64>, Error<P::Error>> {
//!     let settings = Settings::<_, _, 64>::open(pages, S::default());
//!     if !settings.unread() {
//!         return Ok(settings);
//!     }
//!     let (pages, _) = settings.into_inner();
//!     let mut large = Settings::<_, _, 256>::open(pages, S::default());
//!     large.compact()?;
//!     let (pages, _) = large.into_inner();
//!     Ok(Settings::open(pages, S::default()))
//! }
//! ```
//!
//! # Changing the values between versions
//!
//! The values outlive the program that wrote them: an update opens what the version before it
//! wrote, and going back to an earlier version (a failed trial of an update, or a rollback) opens
//! what a later one wrote. The store keeps no version of its own and never changes a value it reads, so
//! these are the program's to handle. Keeping to these rules across every version that can open
//! the pages, the oldest a rollback reaches included, handles them:
//!
//! - **Pick `N` once, with room to spare, and keep it.** A version with a smaller `N` can't read
//!   a longer record an earlier one wrote (unless it makes the records shorter first, as above),
//!   and an earlier version can't read one a later version wrote with a larger `N`: either makes
//!   no change until it is replaced.
//! - **Grow by adding keys, not by making values longer.** `N` bounds one record, not the whole:
//!   new data in a new key costs only room in the page.
//! - **Never change what a key's value means.** A new encoding goes under a new key, and the old
//!   key is removed once no version that may open the pages reads it.
//! - **Ignore what you don't know.** [`State::apply`] passes over a key it doesn't know, and a
//!   value longer than it expects is read as far as it knows.
//!
//! An earlier version opening a later one's values drops the keys it doesn't know at its first
//! change, as its snapshot holds only the keys its [`State`] lists: when the later version comes
//! back, those keys have no value. Going back doesn't restore the values the earlier version
//! had: they were in flash the later version may have written over.
//!
//! # Example
//!
//! ```
//! use flashflip::settings::{Error, Settings};
//! use flashflip::{Key, PagePair, State};
//!
//! const VOLUME: Key = Key(1);
//!
//! /// The live values: a volume, one byte.
//! #[derive(Default)]
//! struct Live {
//!     volume: Option<u8>,
//! }
//!
//! impl State for Live {
//!     fn apply(&mut self, key: Key, value: Option<&[u8]>) {
//!         if key == VOLUME {
//!             self.volume = value.and_then(|v| v.first().copied());
//!         }
//!     }
//!
//!     fn keys(&self) -> impl Iterator<Item = Key> + '_ {
//!         self.volume.map(|_| VOLUME).into_iter()
//!     }
//!
//!     fn value(&self, key: Key, buf: &mut [u8]) -> Option<usize> {
//!         let volume = self.volume.filter(|_| key == VOLUME)?;
//!         *buf.first_mut()? = volume;
//!         Some(1)
//!     }
//! }
//!
//! /// Open the settings and turn the volume up one.
//! fn turn_up<P: PagePair>(pages: P) -> Result<(), Error<P::Error>> {
//!     let mut settings = Settings::<_, _, 32>::open(pages, Live::default());
//!     let volume = settings.state().volume.unwrap_or(5);
//!     settings.set(VOLUME, &[volume.saturating_add(1)])
//! }
//! # #[cfg(feature = "testing")] {
//! # let mut pages = flashflip::testing::TestPages::<4, 256>::new();
//! # turn_up(&mut pages).unwrap();
//! # turn_up(&mut pages).unwrap();
//! # assert_eq!(Settings::<_, _, 32>::open(&mut pages, Live::default()).state().volume, Some(7));
//! # }
//! ```

use crate::State;
use crate::asynch::PagePair as Pages;
use crate::blocking::{Blocking, run};
use crate::io::{Io, Scan, current};
use crate::pages::{Page, PagePair};
use crate::record::{self, HEADER, Header, Key, Kind};

/// A settings store's errors.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error<E> {
    /// The flash's.
    Flash(E),
    /// The value is longer than the store's buffer holds, or the [`State`] gave none, or one too
    /// long, for a key it lists.
    DataTooLong,
    /// A snapshot of the values with this change would not fit in a page.
    Full,
    /// Opening left out a value it couldn't read (one longer than the buffer, or a read that
    /// failed): the store makes no change until it is opened again and reads every value.
    Unread,
}

/// Where the store stands: what [`Settings`] keeps in RAM besides the [`State`].
#[derive(Clone, Copy, Debug, Default)]
struct Cursor {
    /// The page whose snapshot is the newest, and its newest record's sequence number.
    current: Option<(Page, u16)>,
    /// The page this session writes to, and where its next record goes.
    active: Option<(Page, usize)>,
    /// The next record's sequence number.
    next_seq: u16,
    /// Opening left a value out.
    unread: bool,
}

/// Settings in two pages, their live values in `S`, with a buffer of `N` bytes that holds the
/// largest record. `N` is a multiple of the pages' write size, and holds a record with no data.
#[derive(Clone)]
pub struct Settings<P, S, const N: usize> {
    pages: P,
    buf: [u8; N],
    state: S,
    cursor: Cursor,
}

impl<P, S, const N: usize> Settings<P, S, N> {
    /// The live values.
    pub fn state(&self) -> &S {
        &self.state
    }

    /// Whether opening left a value out: one longer than the buffer holds, or one whose read
    /// failed. The store then refuses every change, and [`compact`](Settings::compact), with
    /// [`Error::Unread`].
    pub fn unread(&self) -> bool {
        self.cursor.unread
    }

    /// The pages and the live values, back.
    pub fn into_inner(self) -> (P, S) {
        (self.pages, self.state)
    }

    #[cfg(all(test, feature = "testing"))]
    pub(crate) fn pages_mut(&mut self) -> &mut P {
        &mut self.pages
    }
}

impl<P: PagePair, S: State, const N: usize> Settings<P, S, N> {
    /// The settings in `pages`, blocking, as the last power cut left them, applied to `state`.
    /// Opening only reads.
    ///
    /// `state` should start with no values: every key it lists when a page fills goes into the
    /// snapshot.
    pub fn open(mut pages: P, mut state: S) -> Self {
        let mut buf = [0xFF; N];
        let cursor = run(Io::<_, N>::new(Blocking(&mut pages), &mut buf).replay(&mut state));
        Self { pages, buf, state, cursor }
    }

    /// Set `key` to `value`, in flash and then in the [`State`].
    ///
    /// # Errors
    ///
    /// [`Error::Flash`] if the write failed on both pages; [`Error::DataTooLong`],
    /// [`Error::Full`] or [`Error::Unread`] as they say. The [`State`] is left as it was.
    pub fn set(&mut self, key: Key, value: &[u8]) -> Result<(), Error<P::Error>> {
        run(Io::<_, N>::new(Blocking(&mut self.pages), &mut self.buf).change(&mut self.cursor, &self.state, key, Some(value)))?;
        self.state.apply(key, Some(value));
        Ok(())
    }

    /// Remove `key`, in flash and then in the [`State`].
    ///
    /// # Errors
    ///
    /// [`Error::Flash`] if the write failed on both pages; [`Error::Unread`] as it says. The
    /// [`State`] is left as it was.
    pub fn remove(&mut self, key: Key) -> Result<(), Error<P::Error>> {
        run(Io::<_, N>::new(Blocking(&mut self.pages), &mut self.buf).change(&mut self.cursor, &self.state, key, None))?;
        self.state.apply(key, None);
        Ok(())
    }

    /// Write a snapshot of the [`State`] as it is to the other page, erased first, with no change:
    /// every value as the [`State`] gives it now. It writes even when nothing has changed.
    ///
    /// # Errors
    ///
    /// [`Error::Flash`] if the write failed on both tries; [`Error::DataTooLong`],
    /// [`Error::Full`] or [`Error::Unread`] as they say.
    pub fn compact(&mut self) -> Result<(), Error<P::Error>> {
        run(Io::<_, N>::new(Blocking(&mut self.pages), &mut self.buf).compact(&mut self.cursor, &self.state))
    }
}

impl<P: Pages, S: State, const N: usize> Settings<P, S, N> {
    /// As [`Settings::open`], on async pages.
    pub async fn open_async(mut pages: P, mut state: S) -> Self {
        let mut buf = [0xFF; N];
        let cursor = Io::<_, N>::new(&mut pages, &mut buf).replay(&mut state).await;
        Self { pages, buf, state, cursor }
    }

    /// As [`Settings::set`], on async pages.
    ///
    /// # Errors
    ///
    /// As [`Settings::set`].
    pub async fn set_async(&mut self, key: Key, value: &[u8]) -> Result<(), Error<P::Error>> {
        Io::<_, N>::new(&mut self.pages, &mut self.buf).change(&mut self.cursor, &self.state, key, Some(value)).await?;
        self.state.apply(key, Some(value));
        Ok(())
    }

    /// As [`Settings::remove`], on async pages.
    ///
    /// # Errors
    ///
    /// As [`Settings::remove`].
    pub async fn remove_async(&mut self, key: Key) -> Result<(), Error<P::Error>> {
        Io::<_, N>::new(&mut self.pages, &mut self.buf).change(&mut self.cursor, &self.state, key, None).await?;
        self.state.apply(key, None);
        Ok(())
    }

    /// As [`Settings::compact`], on async pages.
    ///
    /// # Errors
    ///
    /// As [`Settings::compact`].
    pub async fn compact_async(&mut self) -> Result<(), Error<P::Error>> {
        Io::<_, N>::new(&mut self.pages, &mut self.buf).compact(&mut self.cursor, &self.state).await
    }
}

/// Only a page whose snapshot is whole counts.
fn committed(scan: Scan) -> Scan {
    if scan.committed { scan } else { Scan::default() }
}

impl<Q: Pages, const N: usize> Io<'_, Q, N> {
    const HOLDS_A_RECORD: () = assert!(record::size(0, Q::WRITE_SIZE) <= N, "N must hold a record with no data");

    /// The longest value a record in the buffer holds.
    const fn max_value() -> usize {
        let n = record::max_data(N, Q::WRITE_SIZE);
        if n < u16::MAX as usize { n } else { u16::MAX as usize }
    }

    /// Applies the newest committed page to `state`, in order.
    async fn replay<S: State>(&mut self, state: &mut S) -> Cursor {
        let () = Self::HOLDS_A_RECORD;
        let a = committed(self.scan(Page::A).await);
        let b = committed(self.scan(Page::B).await);
        let current = current(a, b);
        let mut cursor = Cursor {
            current,
            active: None,
            next_seq: current.map_or(0, |(_, seq)| seq.wrapping_add(1)),
            unread: false,
        };
        let Some((page, _)) = current else { return cursor };
        let count = if page == Page::A { a.count } else { b.count };
        let mut offset = 0;
        for _ in 0..count {
            let Some(header) = self.header(page, offset).await else {
                cursor.unread = true;
                break;
            };
            let size = header.size(Q::WRITE_SIZE);
            if header.kind != Kind::Commit {
                if size > N || self.pages.read(page, offset, &mut self.buf[..size]).await.is_err() {
                    cursor.unread = true;
                } else {
                    let data = &self.buf[HEADER..HEADER + usize::from(header.data_len)];
                    state.apply(header.key, (header.kind == Kind::Data).then_some(data));
                }
            }
            offset += size;
        }
        cursor
    }

    /// Writes the record of `kind`, `key` and `seq` whose `len` bytes of data are in the buffer
    /// after the header's room, at `offset` of `page`: its size.
    async fn put(&mut self, page: Page, offset: usize, kind: Kind, key: Key, seq: u16, len: usize) -> Result<usize, Q::Error> {
        #[expect(clippy::cast_possible_truncation, reason = "at most max_value, a u16")]
        let header = Header { kind, key, data_len: len as u16, seq };
        let size = record::seal(header, Q::WRITE_SIZE, &mut self.buf[..]);
        self.pages.write(page, offset, &self.buf[..size]).await?;
        Ok(size)
    }

    /// `key`'s value in `state`, into the buffer after the header's room: its length.
    fn value<S: State>(&mut self, state: &S, key: Key) -> Option<usize> {
        state.value(key, &mut self.buf[HEADER..HEADER + Self::max_value()])
    }

    /// Writes, at the start of `page`, erased first, a snapshot of `state` with the change made
    /// (a key set to a value, or removed, for `None`), if any, then the commit record: where the
    /// next record goes.
    async fn flip<S: State>(&mut self, cursor: &mut Cursor, state: &S, page: Page, change: Option<(Key, Option<&[u8]>)>) -> Result<usize, Error<Q::Error>> {
        self.pages.erase(page).await.map_err(Error::Flash)?;
        let key = change.map(|(key, _)| key);
        let mut offset = 0;
        for k in state.keys().filter(|k| Some(*k) != key) {
            let len = self.value(state, k).ok_or(Error::DataTooLong)?;
            offset += self.record(cursor, page, offset, Kind::Data, k, len).await?;
        }
        if let Some((key, Some(value))) = change {
            self.buf[HEADER..HEADER + value.len()].copy_from_slice(value);
            offset += self.record(cursor, page, offset, Kind::Data, key, value.len()).await?;
        }
        offset += self.record(cursor, page, offset, Kind::Commit, Key::NONE, 0).await?;
        Ok(offset)
    }

    /// The bytes a snapshot of `state`'s values, but `except`'s, and the commit record take.
    fn snapshot<S: State>(&mut self, state: &S, except: Option<Key>) -> Result<usize, Error<Q::Error>> {
        let w = Q::WRITE_SIZE;
        let mut size = record::size(0, w);
        for k in state.keys().filter(|k| Some(*k) != except) {
            size += record::size(self.value(state, k).ok_or(Error::DataTooLong)?, w);
        }
        Ok(size)
    }

    /// Writes a snapshot of `state` to the page without the newest, erased first, with no change:
    /// tried once more on a failed write, as a change's flip is.
    async fn compact<S: State>(&mut self, cursor: &mut Cursor, state: &S) -> Result<(), Error<Q::Error>> {
        if cursor.unread {
            return Err(Error::Unread);
        }
        if self.snapshot(state, None)? > self.pages.page_size() {
            return Err(Error::Full);
        }
        let mut error = Error::Full;
        for _ in 0..2 {
            cursor.active = None;
            let page = cursor.current.map_or(Page::A, |(page, _)| page.other());
            let before = cursor.current;
            match self.flip(cursor, state, page, None).await {
                Ok(end) => {
                    cursor.active = Some((page, end));
                    return Ok(());
                }
                Err(e) => {
                    // Its snapshot isn't whole: the page before is still the newest.
                    cursor.current = before;
                    match e {
                        Error::Flash(_) => error = e,
                        _ => return Err(e),
                    }
                }
            }
        }
        Err(error)
    }

    /// As [`put`](Self::put), with the next sequence number, used up whether the write works or
    /// not: the record may be in flash after all.
    async fn record(&mut self, cursor: &mut Cursor, page: Page, offset: usize, kind: Kind, key: Key, len: usize) -> Result<usize, Error<Q::Error>> {
        let seq = cursor.next_seq;
        cursor.next_seq = seq.wrapping_add(1);
        let size = self.put(page, offset, kind, key, seq, len).await.map_err(Error::Flash)?;
        cursor.current = Some((page, seq));
        Ok(size)
    }

    /// Puts the change of `key` to `value` (`None` to remove it) in flash: `state` is the values
    /// before it.
    async fn change<S: State>(&mut self, cursor: &mut Cursor, state: &S, key: Key, value: Option<&[u8]>) -> Result<(), Error<Q::Error>> {
        if cursor.unread {
            return Err(Error::Unread);
        }
        let max = Self::max_value();
        let len = value.map_or(0, <[u8]>::len);
        if len > max {
            return Err(Error::DataTooLong);
        }
        // Nothing to change.
        match (self.value(state, key), value) {
            (None, None) => return Ok(()),
            (Some(n), Some(value)) if self.buf[HEADER..HEADER + n] == *value => return Ok(()),
            _ => {}
        }
        // The snapshot with the change made, and its commit, fit a page.
        let w = Q::WRITE_SIZE;
        let snapshot = self.snapshot(state, Some(key))? + value.map_or(0, |_| record::size(len, w));
        let page_size = self.pages.page_size();
        if snapshot > page_size {
            return Err(Error::Full);
        }
        let mut error = Error::Full;
        for _ in 0..2 {
            let written = match cursor.active {
                Some((page, offset)) if offset + record::size(len, w) <= page_size => {
                    if let Some(value) = value {
                        self.buf[HEADER..HEADER + len].copy_from_slice(value);
                    }
                    // Moved on before the write: a record that fails is never written over.
                    cursor.active = Some((page, offset + record::size(len, w)));
                    let kind = if value.is_some() { Kind::Data } else { Kind::Remove };
                    self.record(cursor, page, offset, kind, key, len).await.map(|size| (page, offset + size))
                }
                // The first change of a session, a full page, or another try after a failed
                // write: the page without the newest snapshot, which may be the one that failed.
                _ => {
                    cursor.active = None;
                    let page = cursor.current.map_or(Page::A, |(page, _)| page.other());
                    let before = cursor.current;
                    let flipped = self.flip(cursor, state, page, Some((key, value))).await.map(|end| (page, end));
                    if flipped.is_err() {
                        // Its snapshot isn't whole: the page before is still the newest.
                        cursor.current = before;
                    }
                    flipped
                }
            };
            match written {
                Ok((page, end)) => {
                    cursor.active = Some((page, end));
                    return Ok(());
                }
                Err(Error::Flash(e)) => {
                    cursor.active = None;
                    error = Error::Flash(e);
                }
                Err(e) => return Err(e),
            }
        }
        Err(error)
    }
}

#[cfg(all(test, feature = "testing"))]
mod tests;
