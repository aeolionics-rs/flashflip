// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pages that fail chosen writes with the power still on, for the stores' own tests.

use std::vec::Vec;

use super::TestError;
use crate::{Page, PagePair};

/// Pages that fail the writes they're told to, with the power still on.
#[derive(Clone)]
pub(crate) struct Flaky<P> {
    pub(crate) pages: P,
    /// The writes made so far.
    pub(crate) writes: usize,
    /// The writes to fail, counting from 1.
    pub(crate) fail: Vec<usize>,
}

impl<P: PagePair<Error = TestError>> PagePair for Flaky<P> {
    type Error = TestError;
    const WRITE_SIZE: usize = P::WRITE_SIZE;
    fn page_size(&self) -> usize {
        self.pages.page_size()
    }
    fn read(&mut self, page: Page, offset: usize, bytes: &mut [u8]) -> Result<(), TestError> {
        self.pages.read(page, offset, bytes)
    }
    fn write(&mut self, page: Page, offset: usize, bytes: &[u8]) -> Result<(), TestError> {
        self.writes += 1;
        if self.fail.contains(&self.writes) {
            // As a write the flash refused part way: the first word lands, and fails.
            let w = P::WRITE_SIZE;
            self.pages.write(page, offset, &bytes[..w])?;
            return Err(TestError::NotAligned);
        }
        self.pages.write(page, offset, bytes)
    }
    fn erase(&mut self, page: Page) -> Result<(), TestError> {
        self.pages.erase(page)
    }
}
