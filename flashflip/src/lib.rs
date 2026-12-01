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
//! - [`State`], the caller's live values that [`settings::Settings`] keeps;
//! - [`asynch`]: the pages' trait again, for async flash;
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

/// The live values a [`settings::Settings`] store keeps: the caller's own, in whatever form it likes. The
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

/// The pages' trait again, async: for flash on `embedded-storage-async`, so that an erase waits
/// without blocking.
pub mod asynch {
    // The futures are as Send as the flash's; an executor on one core needs no more.
    #![allow(async_fn_in_trait)]

    pub use crate::pages::Page;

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
}
