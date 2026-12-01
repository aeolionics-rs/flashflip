// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! flashflip's two pages on any NOR flash that implements `embedded-storage` or
//! `embedded-storage-async`.
//!
//! [`Pages`] implements [`flashflip::PagePair`] and [`flashflip::asynch::PagePair`]: two pages at
//! two offsets within memory managed by one flash controller. Flash offsets are `u32`, as
//! `embedded-storage` has them; the stores see only offsets within a page.
//!
//! Pages on two controllers, or reached through two handles, are out of scope for now.
//!
//! The flash's `read` must return an uncorrectable ECC error as an error, never fault: a word a
//! power cut tore may hold one, and the store takes its record as invalid. On parts with ECC,
//! check what the HAL's read does with one.
//!
//! # Placing the pages
//!
//! - **A page is one erase unit** of the flash, and the two may be anywhere in it, apart or
//!   adjacent.
//! - **Reserve the pages for the store.** Nothing in `embedded-storage` or in the HALs says that a
//!   range of flash belongs to one user, so keep everything else off the pages: shrink the
//!   program's region in the linker script, give them a partition of their own in a partition
//!   table, or keep other partitions' ranges clear of them.
//! - **The flash can stay in use elsewhere.** `F` can be the flash itself, `&mut` to it while the
//!   store lives, or a partition of a flash that other services share (embassy-embedded-hal's
//!   `Partition` or `BlockingPartition`, over the whole flash or over a range holding both pages).
//!   The store only ever touches its two pages, and [`Pages`] refuses any access past either one's
//!   end.
//! - **A and B are names for the two offsets, nothing more.** Which page holds the newest state
//!   comes from the records in it, never from its address. On a part whose flash panels can swap
//!   places (PIC32CK, dual-bank STM32 and others), the two pages can appear at each other's
//!   addresses after a swap, and the store doesn't mind, provided that:
//!   - the two pages are at the **same offset within each panel**, so that both mappings show the
//!     same two physical pages (at different offsets, a swap would point a page's address into the
//!     other panel's contents);
//!   - the panels are **swapped only while no store is open**, at boot, say;
//!   - whatever rewrites a panel, an updater say, erases it page by page and leaves the store's
//!     page alone.

#![no_std]

use embedded_storage::nor_flash::NorFlash;
use embedded_storage_async::nor_flash::{NorFlash as AsyncNorFlash, ReadNorFlash as AsyncReadNorFlash};
use flashflip::{Page, PagePair};

/// Why two pages couldn't be set up.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LayoutError {
    /// A page doesn't start an erase unit, or runs past the flash's end.
    Misplaced,
    /// Both pages are the same erase unit.
    Same,
    /// The flash's write size isn't a power of two, or its read size doesn't divide it, or a page
    /// isn't a whole number of words.
    Geometry,
}

/// [`Pages`]' error: the flash's, or an access past a page's end (a store's bug, refused rather
/// than let it touch flash outside its pages).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PagesError<E> {
    Flash(E),
    OutOfPage,
}

/// Two pages at two offsets within memory managed by one flash controller: see the [crate
/// docs](crate) for where to put them.
pub struct Pages<F> {
    flash: F,
    /// Where pages A and B start in the flash.
    offsets: [u32; 2],
}

/// Whether a page at `offset` of a flash of `capacity` bytes suits a store: it starts an erase
/// unit of `erase` bytes and fits, in words of `write` read in units of `read`.
fn suits(offset: u32, capacity: usize, erase: usize, write: usize, read: usize) -> Result<(), LayoutError> {
    if !write.is_power_of_two() || read == 0 || write % read != 0 || erase % write != 0 {
        return Err(LayoutError::Geometry);
    }
    let at = offset as usize;
    if at % erase != 0 || at.checked_add(erase).is_none_or(|end| end > capacity) {
        return Err(LayoutError::Misplaced);
    }
    Ok(())
}

/// `offset` and `len` inside a page of `size`, as a flash offset from the page's start `base`.
fn within<E>(base: u32, size: usize, offset: usize, len: usize) -> Result<u32, PagesError<E>> {
    if offset.checked_add(len).is_none_or(|end| end > size) {
        return Err(PagesError::OutOfPage);
    }
    u32::try_from(offset).ok().and_then(|o| base.checked_add(o)).ok_or(PagesError::OutOfPage)
}

impl<F> Pages<F> {
    fn new_checked(flash: F, offsets: [u32; 2], capacity: usize, erase: usize, write: usize, read: usize) -> Result<Self, LayoutError> {
        for &offset in &offsets {
            suits(offset, capacity, erase, write, read)?;
        }
        if offsets[0] == offsets[1] {
            return Err(LayoutError::Same);
        }
        Ok(Self { flash, offsets })
    }

    /// The flash, back.
    pub fn into_inner(self) -> F {
        self.flash
    }

    fn base(&self, page: Page) -> u32 {
        match page {
            Page::A => self.offsets[0],
            Page::B => self.offsets[1],
        }
    }
}

impl<F: NorFlash> Pages<F> {
    /// Pages A and B at `offsets` in `flash`, each the start of an erase unit, blocking.
    ///
    /// # Errors
    ///
    /// If either page isn't a whole erase unit inside the flash, the two are the same, or the
    /// flash's geometry doesn't suit a store.
    pub fn new(flash: F, offsets: [u32; 2]) -> Result<Self, LayoutError> {
        let capacity = flash.capacity();
        Self::new_checked(flash, offsets, capacity, F::ERASE_SIZE, F::WRITE_SIZE, F::READ_SIZE)
    }
}

impl<F: AsyncNorFlash> Pages<F> {
    /// As [`Pages::new`], on an async flash.
    ///
    /// # Errors
    ///
    /// As [`Pages::new`].
    pub fn new_async(flash: F, offsets: [u32; 2]) -> Result<Self, LayoutError> {
        let capacity = AsyncReadNorFlash::capacity(&flash);
        Self::new_checked(flash, offsets, capacity, <F as AsyncNorFlash>::ERASE_SIZE, <F as AsyncNorFlash>::WRITE_SIZE, <F as AsyncReadNorFlash>::READ_SIZE)
    }
}

impl<F: NorFlash> PagePair for Pages<F> {
    type Error = PagesError<F::Error>;
    const WRITE_SIZE: usize = F::WRITE_SIZE;

    fn page_size(&self) -> usize {
        F::ERASE_SIZE
    }

    fn read(&mut self, page: Page, offset: usize, bytes: &mut [u8]) -> Result<(), Self::Error> {
        let at = within(self.base(page), F::ERASE_SIZE, offset, bytes.len())?;
        self.flash.read(at, bytes).map_err(PagesError::Flash)
    }

    fn write(&mut self, page: Page, offset: usize, bytes: &[u8]) -> Result<(), Self::Error> {
        let at = within(self.base(page), F::ERASE_SIZE, offset, bytes.len())?;
        self.flash.write(at, bytes).map_err(PagesError::Flash)
    }

    fn erase(&mut self, page: Page) -> Result<(), Self::Error> {
        let from = self.base(page);
        let to = within(from, F::ERASE_SIZE, F::ERASE_SIZE, 0)?;
        self.flash.erase(from, to).map_err(PagesError::Flash)
    }
}

impl<F: AsyncNorFlash> flashflip::asynch::PagePair for Pages<F> {
    type Error = PagesError<F::Error>;
    const WRITE_SIZE: usize = <F as AsyncNorFlash>::WRITE_SIZE;

    fn page_size(&self) -> usize {
        <F as AsyncNorFlash>::ERASE_SIZE
    }

    async fn read(&mut self, page: Page, offset: usize, bytes: &mut [u8]) -> Result<(), Self::Error> {
        let at = within(self.base(page), <F as AsyncNorFlash>::ERASE_SIZE, offset, bytes.len())?;
        AsyncReadNorFlash::read(&mut self.flash, at, bytes).await.map_err(PagesError::Flash)
    }

    async fn write(&mut self, page: Page, offset: usize, bytes: &[u8]) -> Result<(), Self::Error> {
        let at = within(self.base(page), <F as AsyncNorFlash>::ERASE_SIZE, offset, bytes.len())?;
        AsyncNorFlash::write(&mut self.flash, at, bytes).await.map_err(PagesError::Flash)
    }

    async fn erase(&mut self, page: Page) -> Result<(), Self::Error> {
        let size = <F as AsyncNorFlash>::ERASE_SIZE;
        let from = self.base(page);
        let to = within(from, size, size, 0)?;
        AsyncNorFlash::erase(&mut self.flash, from, to).await.map_err(PagesError::Flash)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use core::pin::pin;
    use core::task::{Context, Poll, Waker};
    use std::vec;
    use std::vec::Vec;

    use embedded_storage::nor_flash::{ErrorType, NorFlashError, NorFlashErrorKind, ReadNorFlash};

    use super::*;

    /// NOR flash in RAM: `UNITS` erase units of 64 bytes, 4-byte words, each written once.
    struct Ram<const UNITS: usize> {
        bytes: Vec<u8>,
        written: Vec<bool>,
        erases: Vec<usize>,
    }

    impl<const UNITS: usize> Ram<UNITS> {
        fn new() -> Self {
            Self {
                bytes: vec![0xFF; UNITS * 64],
                written: vec![false; UNITS * 16],
                erases: vec![0; UNITS],
            }
        }
    }

    #[derive(Debug, PartialEq)]
    enum RamError {
        Twice,
        Bounds,
    }

    impl NorFlashError for RamError {
        fn kind(&self) -> NorFlashErrorKind {
            match self {
                RamError::Twice => NorFlashErrorKind::Other,
                RamError::Bounds => NorFlashErrorKind::OutOfBounds,
            }
        }
    }

    impl<const UNITS: usize> ErrorType for Ram<UNITS> {
        type Error = RamError;
    }

    impl<const UNITS: usize> ReadNorFlash for Ram<UNITS> {
        const READ_SIZE: usize = 1;
        fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), RamError> {
            let at = offset as usize;
            bytes.copy_from_slice(self.bytes.get(at..at + bytes.len()).ok_or(RamError::Bounds)?);
            Ok(())
        }
        fn capacity(&self) -> usize {
            self.bytes.len()
        }
    }

    impl<const UNITS: usize> NorFlash for Ram<UNITS> {
        const WRITE_SIZE: usize = 4;
        const ERASE_SIZE: usize = 64;
        fn erase(&mut self, from: u32, to: u32) -> Result<(), RamError> {
            let (from, to) = (from as usize, to as usize);
            self.bytes.get_mut(from..to).ok_or(RamError::Bounds)?.fill(0xFF);
            self.written[from / 4..to / 4].fill(false);
            for count in &mut self.erases[from / 64..to / 64] {
                *count += 1;
            }
            Ok(())
        }
        fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), RamError> {
            let at = offset as usize;
            if self.written.get(at / 4..(at + bytes.len()) / 4).ok_or(RamError::Bounds)?.iter().any(|w| *w) {
                return Err(RamError::Twice);
            }
            self.written[at / 4..(at + bytes.len()) / 4].fill(true);
            self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }
    }

    // The RAM flash answers at once, so its async methods have nothing to await.
    #[allow(clippy::unused_async_trait_impl)]
    impl<const UNITS: usize> embedded_storage_async::nor_flash::ReadNorFlash for Ram<UNITS> {
        const READ_SIZE: usize = 1;
        async fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), RamError> {
            ReadNorFlash::read(self, offset, bytes)
        }
        fn capacity(&self) -> usize {
            self.bytes.len()
        }
    }

    #[allow(clippy::unused_async_trait_impl)]
    impl<const UNITS: usize> AsyncNorFlash for Ram<UNITS> {
        const WRITE_SIZE: usize = 4;
        const ERASE_SIZE: usize = 64;
        async fn erase(&mut self, from: u32, to: u32) -> Result<(), RamError> {
            NorFlash::erase(self, from, to)
        }
        async fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), RamError> {
            NorFlash::write(self, offset, bytes)
        }
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        let mut future = pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
                return value;
            }
        }
    }

    type Small = Ram<4>;

    #[test]
    fn checks_the_layout() {
        assert!(Pages::new(Small::new(), [0, 192]).is_ok());
        assert!(Pages::new(Small::new(), [64, 128]).is_ok());
        assert_eq!(Pages::new(Small::new(), [0, 0]).err(), Some(LayoutError::Same));
        assert_eq!(Pages::new(Small::new(), [16, 192]).err(), Some(LayoutError::Misplaced));
        assert_eq!(Pages::new(Small::new(), [0, 256]).err(), Some(LayoutError::Misplaced));
    }

    #[test]
    fn stays_inside_its_pages() {
        let mut p = Pages::new(Small::new(), [64, 192]).unwrap();
        assert_eq!(p.page_size(), 64);
        p.write(Page::B, 60, &[1, 2, 3, 4]).unwrap();
        assert_eq!(p.write(Page::B, 64, &[0; 4]), Err(PagesError::OutOfPage));
        assert_eq!(p.write(Page::A, 60, &[0; 8]), Err(PagesError::OutOfPage));
        assert_eq!(p.write(Page::B, 60, &[0; 4]), Err(PagesError::Flash(RamError::Twice)));
        let mut out = [0; 4];
        p.read(Page::B, 60, &mut out).unwrap();
        assert_eq!(out, [1, 2, 3, 4]);
        p.erase(Page::A).unwrap();
        let flash = p.into_inner();
        assert_eq!(&flash.bytes[252..256], &[1, 2, 3, 4]);
        assert_eq!(flash.erases, [0, 1, 0, 0]);
    }

    /// Borrowed, the flash is back with the caller once the pages are done with.
    #[test]
    fn pages_of_a_borrowed_flash() {
        let mut flash = Small::new();
        {
            let mut p = Pages::new(&mut flash, [0, 128]).unwrap();
            p.write(Page::A, 0, &[3; 4]).unwrap();
        }
        assert_eq!(&flash.bytes[..4], &[3; 4]);
    }

    #[test]
    fn async_pages_are_the_same_pages() {
        use flashflip::asynch::PagePair as Async;
        let mut p = Pages::new_async(Small::new(), [0, 128]).unwrap();
        block_on(Async::write(&mut p, Page::B, 4, &[5; 4])).unwrap();
        let mut out = [0; 4];
        block_on(Async::read(&mut p, Page::B, 4, &mut out)).unwrap();
        assert_eq!(out, [5; 4]);
        assert_eq!(block_on(Async::write(&mut p, Page::B, 64, &[5; 4])), Err(PagesError::OutOfPage));
        block_on(Async::erase(&mut p, Page::B)).unwrap();
        assert_eq!(p.into_inner().erases, [0, 0, 1, 0]);
    }
}
