// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The two pages a store keeps its data in.
//!
//! [`PagePair`] (blocking) and [`asynch::PagePair`](crate::asynch::PagePair) are what the stores
//! use: two pages of the same size, read, written and erased by offset within the page. A page is
//! one erase unit of the flash.
//!
//! `flashflip-embedded-storage` implements both for two pages of any `embedded-storage` NOR
//! flash, and says where to put them. A HAL with a flash API of its own can implement them
//! directly.
//!
//! The two pages are two places in memory managed by one flash controller. Pages on two
//! controllers are out of scope for now.
//!
//! A and B are names for the two pages, nothing more: which page holds the newest state comes
//! from the records in it, never from which page it is.

/// One of the two pages.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    A,
    B,
}

impl Page {
    /// The other page.
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Page::A => Page::B,
            Page::B => Page::A,
        }
    }
}

/// Two pages, blocking.
///
/// Offsets count bytes from the start of a page.
pub trait PagePair {
    type Error;
    /// The size of a word, the smallest unit written: a power of two. A record fills whole words.
    const WRITE_SIZE: usize;

    /// Bytes in a page, the same for both: a multiple of [`WRITE_SIZE`](Self::WRITE_SIZE).
    fn page_size(&self) -> usize;

    /// Read `bytes.len()` bytes at `offset` in `page`. `offset` and the length are multiples of
    /// [`WRITE_SIZE`](Self::WRITE_SIZE).
    ///
    /// A word a power cut tore may hold an uncorrectable ECC error. Reading it must return an
    /// error, never fault: the store then takes the record as invalid.
    ///
    /// # Errors
    ///
    /// The flash's, including an uncorrectable ECC error, or one for an access past the page's
    /// end.
    fn read(&mut self, page: Page, offset: usize, bytes: &mut [u8]) -> Result<(), Self::Error>;

    /// Write `bytes` at `offset` in `page`, which is erased there. `offset` and the length are
    /// multiples of [`WRITE_SIZE`](Self::WRITE_SIZE).
    ///
    /// # Errors
    ///
    /// The flash's, or one for an access past the page's end.
    fn write(&mut self, page: Page, offset: usize, bytes: &[u8]) -> Result<(), Self::Error>;

    /// Erase `page`.
    ///
    /// # Errors
    ///
    /// The flash's.
    fn erase(&mut self, page: Page) -> Result<(), Self::Error>;
}

/// Borrowed pages are pages.
impl<T: PagePair + ?Sized> PagePair for &mut T {
    type Error = T::Error;
    const WRITE_SIZE: usize = T::WRITE_SIZE;

    fn page_size(&self) -> usize {
        T::page_size(self)
    }

    fn read(&mut self, page: Page, offset: usize, bytes: &mut [u8]) -> Result<(), Self::Error> {
        T::read(self, page, offset, bytes)
    }

    fn write(&mut self, page: Page, offset: usize, bytes: &[u8]) -> Result<(), Self::Error> {
        T::write(self, page, offset, bytes)
    }

    fn erase(&mut self, page: Page) -> Result<(), Self::Error> {
        T::erase(self, page)
    }
}
