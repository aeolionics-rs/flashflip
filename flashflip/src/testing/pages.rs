// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Two pages of NOR flash in RAM, write-once per word, with power cuts.

use std::format;
use std::string::String;
use std::vec;
use std::vec::Vec;

use crate::pages::{Page, PagePair};

/// How a write the power cut short leaves the word it was writing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tear {
    /// Nothing shows: the word reads erased, but the flash counts it as written.
    Nothing,
    /// The word's first half of bytes landed.
    Half,
    /// A random half of the bits that should have gone to 0 did.
    Bits,
    /// The whole word landed: the power went just after it.
    Whole,
}

/// Every [`Tear`].
pub const TEARS: [Tear; 4] = [Tear::Nothing, Tear::Half, Tear::Bits, Tear::Whole];

/// [`TestPages`]' errors.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TestError {
    /// The power is off.
    PowerCut,
    /// A word written a second time between erases, at this offset of this page: refused, and
    /// counted.
    Twice(Page, usize),
    /// A read of a torn or weakly erased word, when reads of those fail.
    Uncorrectable(Page, usize),
    /// An access past the page's end.
    OutOfPage,
    /// An offset or length that isn't whole words.
    NotAligned,
}

/// Two pages of `PAGE` bytes, written in words of `W` bytes, each once between erases.
///
/// - A second write to a word is refused with [`TestError::Twice`], writes nothing, and counts as
///   a violation ([`violations`](Self::violations)). A word counts as written once a write starts
///   on it, however it reads afterwards.
/// - [`cut_at`](Self::cut_at) plans a power cut. The cut write lands the words before the cut one
///   whole, tears that one as its [`Tear`] says, and leaves the rest. A cut erase is weak: a
///   random half of each programmed bit of the page goes back to 1, and every word that held
///   anything stays unwritable until the page is erased again. After a cut every operation fails
///   with [`TestError::PowerCut`] until [`power_on`](Self::power_on).
/// - With [`fail_torn_reads`](Self::fail_torn_reads), a read touching a torn or weakly erased word
///   fails, as one with an uncorrectable ECC error may.
#[derive(Clone)]
pub struct TestPages<const W: usize, const PAGE: usize> {
    bytes: [Vec<u8>; 2],
    written: [Vec<bool>; 2],
    torn: [Vec<bool>; 2],
    budget: Option<usize>,
    off: bool,
    tear: Tear,
    rng: u64,
    fail_torn_reads: bool,
    steps: usize,
    erases: [usize; 2],
    violations: Vec<String>,
}

impl<const W: usize, const PAGE: usize> Default for TestPages<W, PAGE> {
    fn default() -> Self {
        Self::new()
    }
}

const fn index(page: Page) -> usize {
    match page {
        Page::A => 0,
        Page::B => 1,
    }
}

impl<const W: usize, const PAGE: usize> TestPages<W, PAGE> {
    /// Two erased pages.
    ///
    /// # Panics
    ///
    /// If `W` isn't a power of two or `PAGE` isn't a whole number of words.
    #[must_use]
    pub fn new() -> Self {
        assert!(W.is_power_of_two() && PAGE % W == 0, "{PAGE}-byte pages of {W}-byte words");
        Self {
            bytes: [vec![0xFF; PAGE], vec![0xFF; PAGE]],
            written: [vec![false; PAGE / W], vec![false; PAGE / W]],
            torn: [vec![false; PAGE / W], vec![false; PAGE / W]],
            budget: None,
            off: false,
            tear: Tear::Bits,
            rng: 0x9E37_79B9_7F4A_7C15,
            fail_torn_reads: false,
            steps: 0,
            erases: [0; 2],
            violations: Vec::new(),
        }
    }

    /// Reads of torn or weakly erased words fail from now on, or not.
    pub fn fail_torn_reads(&mut self, fail: bool) {
        self.fail_torn_reads = fail;
    }

    /// The power goes during the `n`th write or erase from now (1 for the next), leaving it torn
    /// as `tear` says. `seed` varies the random bits of [`Tear::Bits`] and of a weak erase.
    ///
    /// # Panics
    ///
    /// If `n` is 0.
    pub fn cut_at(&mut self, n: usize, tear: Tear, seed: u64) {
        assert!(n >= 1, "steps count from 1");
        self.budget = Some(n - 1);
        self.tear = tear;
        self.rng ^= seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1;
    }

    /// The power back on, with no cut planned.
    pub fn power_on(&mut self) {
        self.off = false;
        self.budget = None;
    }

    /// Writes and erases so far.
    #[must_use]
    pub fn steps(&self) -> usize {
        self.steps
    }

    /// Whole erases of each page so far.
    #[must_use]
    pub fn erases(&self, page: Page) -> usize {
        self.erases[index(page)]
    }

    /// Each second write refused so far, described.
    #[must_use]
    pub fn violations(&self) -> &[String] {
        &self.violations
    }

    /// A page's contents.
    #[must_use]
    pub fn bytes(&self, page: Page) -> &[u8] {
        &self.bytes[index(page)]
    }

    fn random(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn random_byte(&mut self) -> u8 {
        self.random().to_le_bytes()[0]
    }

    /// Counts a step; whether the power goes on it. `Err` if it's off.
    fn step(&mut self) -> Result<bool, TestError> {
        if self.off {
            return Err(TestError::PowerCut);
        }
        self.steps += 1;
        match &mut self.budget {
            Some(0) => {
                self.budget = None;
                self.off = true;
                Ok(true)
            }
            Some(n) => {
                *n -= 1;
                Ok(false)
            }
            None => Ok(false),
        }
    }

    /// The words `offset..offset + len` cover, checked.
    fn words(offset: usize, len: usize) -> Result<core::ops::Range<usize>, TestError> {
        if offset % W != 0 || len % W != 0 {
            return Err(TestError::NotAligned);
        }
        if offset.checked_add(len).is_none_or(|end| end > PAGE) {
            return Err(TestError::OutOfPage);
        }
        Ok(offset / W..(offset + len) / W)
    }

    fn do_read(&self, page: Page, offset: usize, out: &mut [u8]) -> Result<(), TestError> {
        if self.off {
            return Err(TestError::PowerCut);
        }
        let words = Self::words(offset, out.len())?;
        let p = index(page);
        if self.fail_torn_reads {
            if let Some(n) = self.torn[p][words.clone()].iter().position(|t| *t) {
                return Err(TestError::Uncorrectable(page, (words.start + n) * W));
            }
        }
        out.copy_from_slice(&self.bytes[p][offset..offset + out.len()]);
        Ok(())
    }

    fn do_erase(&mut self, page: Page) -> Result<(), TestError> {
        let p = index(page);
        if self.step()? {
            for word in 0..PAGE / W {
                let range = word * W..word * W + W;
                if !self.written[p][word] && self.bytes[p][range.clone()].iter().all(|b| *b == 0xFF) {
                    continue;
                }
                for i in range {
                    // A random half of the bits back to 1.
                    let up = self.random_byte();
                    self.bytes[p][i] |= up;
                }
                self.written[p][word] = true;
                self.torn[p][word] = true;
            }
            return Err(TestError::PowerCut);
        }
        self.erases[p] += 1;
        self.bytes[p].fill(0xFF);
        self.written[p].fill(false);
        self.torn[p].fill(false);
        Ok(())
    }

    fn do_write(&mut self, page: Page, offset: usize, data: &[u8]) -> Result<(), TestError> {
        let words = Self::words(offset, data.len())?;
        let p = index(page);
        let cut = self.step()?;
        let cut_word = if cut && !words.is_empty() { usize::try_from(self.random()).unwrap_or(0) % words.len() } else { usize::MAX };
        for (i, chunk) in data.chunks_exact(W).enumerate() {
            let word = words.start + i;
            if self.written[p][word] {
                self.violations.push(format!("{page:?} word at {:#x} written twice (step {})", word * W, self.steps));
                return Err(TestError::Twice(page, word * W));
            }
            self.written[p][word] = true;
            if i == cut_word {
                let tear = self.tear;
                for (j, src) in chunk.iter().enumerate() {
                    let lands = match tear {
                        Tear::Nothing => 0xFF,
                        Tear::Half => {
                            if j < W.div_ceil(2) {
                                *src
                            } else {
                                0xFF
                            }
                        }
                        Tear::Bits => *src | self.random_byte(),
                        Tear::Whole => *src,
                    };
                    self.bytes[p][word * W + j] &= lands;
                }
                if tear != Tear::Whole {
                    self.torn[p][word] = true;
                }
                return Err(TestError::PowerCut);
            }
            for (j, src) in chunk.iter().enumerate() {
                self.bytes[p][word * W + j] &= *src;
            }
        }
        Ok(())
    }
}

impl<const W: usize, const PAGE: usize> PagePair for TestPages<W, PAGE> {
    type Error = TestError;
    const WRITE_SIZE: usize = W;

    fn page_size(&self) -> usize {
        PAGE
    }

    fn read(&mut self, page: Page, offset: usize, bytes: &mut [u8]) -> Result<(), TestError> {
        self.do_read(page, offset, bytes)
    }

    fn write(&mut self, page: Page, offset: usize, bytes: &[u8]) -> Result<(), TestError> {
        self.do_write(page, offset, bytes)
    }

    fn erase(&mut self, page: Page) -> Result<(), TestError> {
        self.do_erase(page)
    }
}

// The RAM pages answer at once, so their async methods have nothing to await.
#[allow(clippy::unused_async_trait_impl)]
impl<const W: usize, const PAGE: usize> crate::asynch::PagePair for TestPages<W, PAGE> {
    type Error = TestError;
    const WRITE_SIZE: usize = W;

    fn page_size(&self) -> usize {
        PAGE
    }

    async fn read(&mut self, page: Page, offset: usize, bytes: &mut [u8]) -> Result<(), TestError> {
        self.do_read(page, offset, bytes)
    }

    async fn write(&mut self, page: Page, offset: usize, bytes: &[u8]) -> Result<(), TestError> {
        self.do_write(page, offset, bytes)
    }

    async fn erase(&mut self, page: Page) -> Result<(), TestError> {
        self.do_erase(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Pages = TestPages<4, 64>;

    fn read(p: &mut Pages, page: Page, at: usize, n: usize) -> Vec<u8> {
        let mut out = vec![0; n];
        PagePair::read(p, page, at, &mut out).unwrap();
        out
    }

    #[test]
    fn a_word_is_written_once() {
        let mut p = Pages::new();
        PagePair::write(&mut p, Page::A, 0, &[0, 1, 2, 3]).unwrap();
        assert_eq!(PagePair::write(&mut p, Page::A, 0, &[0, 0, 0, 0]), Err(TestError::Twice(Page::A, 0)));
        // Even writing what is there already, or 0xFF.
        assert_eq!(PagePair::write(&mut p, Page::A, 0, &[0, 1, 2, 3]), Err(TestError::Twice(Page::A, 0)));
        assert_eq!(p.violations().len(), 2);
        // The same offset of the other page is another word.
        PagePair::write(&mut p, Page::B, 0, &[7; 4]).unwrap();
        PagePair::erase(&mut p, Page::A).unwrap();
        PagePair::write(&mut p, Page::A, 0, &[9; 4]).unwrap();
        assert_eq!(read(&mut p, Page::A, 0, 4), [9; 4]);
        assert_eq!(read(&mut p, Page::B, 0, 4), [7; 4]);
    }

    #[test]
    fn stays_inside_a_page() {
        let mut p = Pages::new();
        assert_eq!(PagePair::write(&mut p, Page::A, 64, &[0; 4]), Err(TestError::OutOfPage));
        assert_eq!(PagePair::write(&mut p, Page::A, 60, &[0; 8]), Err(TestError::OutOfPage));
        assert_eq!(PagePair::write(&mut p, Page::A, 2, &[0; 4]), Err(TestError::NotAligned));
    }

    /// A write torn so early nothing shows still can't be written again.
    #[test]
    fn a_torn_word_that_reads_erased_is_written() {
        let mut p = Pages::new();
        p.cut_at(1, Tear::Nothing, 0);
        assert_eq!(PagePair::write(&mut p, Page::A, 8, &[0; 4]), Err(TestError::PowerCut));
        assert_eq!(PagePair::write(&mut p, Page::A, 12, &[0; 4]), Err(TestError::PowerCut));
        p.power_on();
        assert_eq!(read(&mut p, Page::A, 8, 4), [0xFF; 4]);
        assert_eq!(PagePair::write(&mut p, Page::A, 8, &[0; 4]), Err(TestError::Twice(Page::A, 8)));
        // The cut came at the first step, so the next word was never started.
        PagePair::write(&mut p, Page::A, 12, &[0; 4]).unwrap();
    }

    #[test]
    fn a_cut_write_lands_the_words_before_the_cut() {
        for seed in 0..20 {
            let mut p = Pages::new();
            p.cut_at(1, Tear::Whole, seed);
            assert_eq!(PagePair::write(&mut p, Page::B, 0, &[0; 16]), Err(TestError::PowerCut));
            p.power_on();
            let got = read(&mut p, Page::B, 0, 16);
            let landed = got.iter().take_while(|b| **b == 0).count();
            assert!(landed % 4 == 0 && landed >= 4, "seed {seed}: {got:?}");
            assert!(got[landed..].iter().all(|b| *b == 0xFF));
        }
    }

    #[test]
    fn a_cut_erase_is_weak() {
        let mut p = Pages::new();
        PagePair::write(&mut p, Page::A, 0, &[0; 64]).unwrap();
        PagePair::write(&mut p, Page::B, 0, &[1; 4]).unwrap();
        p.cut_at(1, Tear::Bits, 7);
        assert_eq!(PagePair::erase(&mut p, Page::A), Err(TestError::PowerCut));
        p.power_on();
        let got = read(&mut p, Page::A, 0, 64);
        assert!(got.iter().any(|b| *b != 0) && got.iter().any(|b| *b != 0xFF), "{got:?}");
        assert!(matches!(PagePair::write(&mut p, Page::A, 0, &[0; 4]), Err(TestError::Twice(Page::A, 0))));
        // The other page was untouched, and a full erase makes the page whole again.
        assert_eq!(read(&mut p, Page::B, 0, 4), [1; 4]);
        PagePair::erase(&mut p, Page::A).unwrap();
        PagePair::write(&mut p, Page::A, 0, &[0; 4]).unwrap();
        assert_eq!((p.erases(Page::A), p.erases(Page::B)), (1, 0));
    }

    #[test]
    fn torn_reads_can_fail() {
        let mut p = Pages::new();
        p.cut_at(1, Tear::Half, 0);
        let _ = PagePair::write(&mut p, Page::A, 4, &[0; 4]);
        p.power_on();
        let mut out = [0; 8];
        assert!(PagePair::read(&mut p, Page::A, 0, &mut out).is_ok());
        p.fail_torn_reads(true);
        assert_eq!(PagePair::read(&mut p, Page::A, 0, &mut out), Err(TestError::Uncorrectable(Page::A, 4)));
        assert!(PagePair::read(&mut p, Page::A, 8, &mut out).is_ok());
    }

    #[test]
    fn power_stays_off_until_turned_on() {
        let mut p = Pages::new();
        p.cut_at(2, Tear::Whole, 0);
        PagePair::write(&mut p, Page::A, 0, &[0; 4]).unwrap();
        assert_eq!(PagePair::write(&mut p, Page::A, 4, &[0; 4]), Err(TestError::PowerCut));
        assert_eq!(PagePair::erase(&mut p, Page::B), Err(TestError::PowerCut));
        let mut out = [0; 4];
        assert_eq!(PagePair::read(&mut p, Page::A, 0, &mut out), Err(TestError::PowerCut));
        assert_eq!(p.steps(), 2);
    }

    #[test]
    fn async_pages_are_the_same_pages() {
        use crate::asynch::PagePair as Async;
        use crate::testing::block_on;
        let mut p = Pages::new();
        block_on(Async::write(&mut p, Page::B, 4, &[5; 4])).unwrap();
        assert_eq!(read(&mut p, Page::B, 4, 4), [5; 4]);
        assert_eq!(block_on(Async::write(&mut p, Page::B, 4, &[5; 4])), Err(TestError::Twice(Page::B, 4)));
        block_on(Async::erase(&mut p, Page::B)).unwrap();
        assert_eq!(p.erases(Page::B), 1);
    }
}
