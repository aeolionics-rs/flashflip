// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One implementation for both forms: each store is written once, async, over
//! [`asynch::PagePair`]. Its blocking form runs that over [`Blocking`], which makes blocking pages
//! look async, and polls it to the end with [`run`]: blocking pages never leave a future pending,
//! so it is ready at its first poll.

use core::pin::pin;
use core::task::{Context, Poll, Waker};

use crate::asynch;
use crate::pages::{Page, PagePair};

/// Blocking pages, seen as async ones whose futures are always ready.
pub(crate) struct Blocking<'a, P>(pub(crate) &'a mut P);

// Nothing to await: the blocking call is the whole of each method.
#[allow(clippy::unused_async_trait_impl)]
impl<P: PagePair> asynch::PagePair for Blocking<'_, P> {
    type Error = P::Error;
    const WRITE_SIZE: usize = P::WRITE_SIZE;

    fn page_size(&self) -> usize {
        self.0.page_size()
    }

    async fn read(&mut self, page: Page, offset: usize, bytes: &mut [u8]) -> Result<(), P::Error> {
        self.0.read(page, offset, bytes)
    }

    async fn write(&mut self, page: Page, offset: usize, bytes: &[u8]) -> Result<(), P::Error> {
        self.0.write(page, offset, bytes)
    }

    async fn erase(&mut self, page: Page) -> Result<(), P::Error> {
        self.0.erase(page)
    }
}

/// `future`, which awaits only [`Blocking`] pages, run to its end.
pub(crate) fn run<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
    }
}
