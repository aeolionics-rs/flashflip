// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Small data kept in two pages of NOR flash, safe across a power cut at any point, never writing
//! a flash word twice between erases.
//!
//! This crate holds what the stores share:
//!
//! - [`pages`]: the two pages a store keeps its data in ([`PagePair`]);
//! - [`record`]: the record format;
//! - [`records`]: records read out of a log into the caller's buffer, and the iterator over them;
//! - [`log`]: the change log, [`log::ChangeLog`];
//! - [`settings`]: settings, [`settings::Settings`];
//! - the traits a store implements: [`Log`] and [`Settings`], blocking, and their twins in
//!   [`asynch`]; and [`State`], the caller's live values that [`Settings`] keeps;
//! - [`Resume`]: whether a store may append, after a reboot, to a page written before it;
//! - with the `testing` feature, the `testing` module: two pages of RAM flash that refuse a second
//!   write to a word and can cut the power at any write or erase, and a driver that cuts it at
//!   every one.
//!
//! The stores are [`log::ChangeLog`], a change log, and [`settings::Settings`], a small key-value
//! store whose live values are the caller's own, in RAM. `flashflip-embedded-storage` puts the two
//! pages on any NOR flash that implements `embedded-storage`.
//!
//! # What a store survives
//!
//! - A write the power cut short, leaving a word in any state, including one that reads as
//!   erased although the flash counts it as written.
//! - Flash that refuses a second write to a word between erases, as flash with ECC does.
//! - An erase the power cut short, leaving any mix of old and erased bits.
//! - A read that fails, as one of a torn word may with ECC: the record is taken as invalid.
//!
//! A power cut costs at most the change being written: opening a store never writes, and no page
//! holding the newest complete state is ever erased.

#![no_std]

#[cfg(feature = "testing")]
extern crate std;

mod blocking;
mod crc;
mod io;
pub mod log;
pub mod pages;
pub mod record;
pub mod records;
pub mod settings;
#[cfg(feature = "testing")]
pub mod testing;

pub use crc::crc32;
pub use pages::{Page, PagePair};
pub use record::Key;
pub use records::Records;

/// Whether a store may append, after a reboot, to a page written before it.
///
/// A write the power cut short so early that nothing shows reads as erased flash, though the
/// flash counts it as written. A store that appended there would write those words a second time,
/// which flash with ECC refuses. So by default the first write after a store opens goes to the
/// other page, erased first.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Resume {
    /// The first write after open erases the other page and goes there: always safe, at the cost
    /// of an erase per session that writes.
    #[default]
    EraseFirst,
    /// The first write after open appends after the current page's last whole record, if the page
    /// ends cleanly there, and is read back to check it. Safe only on flash where writing a word
    /// that reads erased but was torn either works or is refused without harming anything else.
    Append,
}

/// The live values a [`Settings`] store keeps: the caller's own, in whatever form it likes. The
/// store sees each value as bytes.
pub trait State {
    /// `key`'s value as read back, at open or after a change: `None` once it's removed.
    fn apply(&mut self, key: Key, value: Option<&[u8]>);

    /// The keys that have a value now, for a snapshot.
    fn keys(&self) -> impl Iterator<Item = Key> + '_;

    /// `key`'s value, written into `buf`: its length, or `None` if it has none or `buf` is too
    /// short.
    fn value(&self, key: Key, buf: &mut [u8]) -> Option<usize>;
}

/// A change log, blocking: records appended over time and read back newest first.
///
/// ```ignore
/// let mut buf = [0; 64];
/// for data in log.read_newest(0, &mut buf)? {
///     // the newest record first
/// }
/// ```
pub trait Log {
    type Error;

    /// Append a record holding `data`.
    ///
    /// # Errors
    ///
    /// The store's: the flash failed, or the data is longer than a record can be.
    fn append(&mut self, data: &[u8]) -> Result<(), Self::Error>;

    /// The newest records, newest first, read into `buf` after skipping the `skip` newest: as
    /// many as fit. Each takes [`records::LENGTH`] bytes besides its data. If older records didn't
    /// fit, [`Records::more`] says so, and a read with a larger `skip` gets them.
    ///
    /// The records are copied out of flash: nothing assumes it is memory-mapped.
    ///
    /// # Errors
    ///
    /// The store's, if the flash fails.
    fn read_newest<'b>(&mut self, skip: usize, buf: &'b mut [u8]) -> Result<Records<'b>, Self::Error>;
}

/// A small key-value store whose live values are a [`State`] in RAM, blocking.
pub trait Settings {
    type State: State;
    type Error;

    /// The live values.
    fn state(&self) -> &Self::State;

    /// Set `key` to `value`, in flash and then in the [`State`].
    ///
    /// # Errors
    ///
    /// The store's: the flash failed, the value is too long, or the live values with this one
    /// would not fit a page. The [`State`] is left as it was.
    fn set(&mut self, key: Key, value: &[u8]) -> Result<(), Self::Error>;

    /// Remove `key`, in flash and then in the [`State`].
    ///
    /// # Errors
    ///
    /// The store's, if the flash fails. The [`State`] is left as it was.
    fn remove(&mut self, key: Key) -> Result<(), Self::Error>;
}

/// The traits again, async: for flash on `embedded-storage-async`, so that an erase waits without
/// blocking.
pub mod asynch {
    // The futures are as Send as the flash's; an executor on one core needs no more.
    #![allow(async_fn_in_trait)]

    pub use crate::pages::Page;
    use crate::{Key, Records, State};

    /// Two pages, async: as [`crate::PagePair`].
    pub trait PagePair {
        type Error;
        /// As [`crate::PagePair::WRITE_SIZE`].
        const WRITE_SIZE: usize;

        /// As [`crate::PagePair::page_size`].
        fn page_size(&self) -> usize;

        /// As [`crate::PagePair::read`].
        async fn read(&mut self, page: Page, offset: usize, bytes: &mut [u8]) -> Result<(), Self::Error>;

        /// As [`crate::PagePair::write`].
        async fn write(&mut self, page: Page, offset: usize, bytes: &[u8]) -> Result<(), Self::Error>;

        /// As [`crate::PagePair::erase`].
        async fn erase(&mut self, page: Page) -> Result<(), Self::Error>;
    }

    /// Borrowed pages are pages.
    impl<T: PagePair + ?Sized> PagePair for &mut T {
        type Error = T::Error;
        const WRITE_SIZE: usize = T::WRITE_SIZE;

        fn page_size(&self) -> usize {
            T::page_size(self)
        }

        async fn read(&mut self, page: Page, offset: usize, bytes: &mut [u8]) -> Result<(), Self::Error> {
            T::read(self, page, offset, bytes).await
        }

        async fn write(&mut self, page: Page, offset: usize, bytes: &[u8]) -> Result<(), Self::Error> {
            T::write(self, page, offset, bytes).await
        }

        async fn erase(&mut self, page: Page) -> Result<(), Self::Error> {
            T::erase(self, page).await
        }
    }

    /// As [`crate::Log`], async.
    pub trait Log {
        type Error;

        /// As [`crate::Log::append`].
        async fn append(&mut self, data: &[u8]) -> Result<(), Self::Error>;

        /// As [`crate::Log::read_newest`]: the reading is async, the iteration that follows isn't.
        async fn read_newest<'b>(&mut self, skip: usize, buf: &'b mut [u8]) -> Result<Records<'b>, Self::Error>;
    }

    /// As [`crate::Settings`], async.
    pub trait Settings {
        type State: State;
        type Error;

        /// As [`crate::Settings::state`].
        fn state(&self) -> &Self::State;

        /// As [`crate::Settings::set`].
        async fn set(&mut self, key: Key, value: &[u8]) -> Result<(), Self::Error>;

        /// As [`crate::Settings::remove`].
        async fn remove(&mut self, key: Key) -> Result<(), Self::Error>;
    }
}
