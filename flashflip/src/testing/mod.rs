// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Testing a store against power cuts, on the host (feature `testing`, which needs `std`).
//!
//! - [`TestPages`]: two pages of NOR flash in RAM that refuse a second write to any word between
//!   erases, as flash with ECC does, and can cut the power at any write or erase, tearing it.
//! - [`at_every_step`]: a change made once with the power cut at each of its writes and erases,
//!   with each kind of [`Tear`], handing each result to a check.
//! - [`block_on`]: an async store's future run to its end (the RAM flash never waits).

#[cfg(test)]
pub(crate) mod flaky;
mod pages;

use core::pin::pin;
use core::task::{Context, Poll, Waker};

pub use pages::{TEARS, Tear, TestError, TestPages};

/// `future` run to its end: the RAM flash never waits, so this only polls.
pub fn block_on<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
    }
}

/// Where the power was cut.
#[derive(Clone, Copy, Debug)]
pub struct Cut {
    /// The write or erase cut short: 1 for the change's first.
    pub step: usize,
    /// The writes and erases the change makes uncut.
    pub steps: usize,
    pub tear: Tear,
}

/// Makes `change` on copies of `pages`: once uncut, to count its writes and erases; then once for
/// each of those with the power cut there, with each [`Tear`]. Each cut copy, its power back on,
/// goes to `check` with where it was cut.
///
/// `change` should do what the store does from opening: a reboot comes between the cut and
/// `check`, so `check` should open the store afresh. To cut the power again during the recovery,
/// call this again from `check`.
pub fn at_every_step<const W: usize, const PAGE: usize>(pages: &TestPages<W, PAGE>, mut change: impl FnMut(&mut TestPages<W, PAGE>), mut check: impl FnMut(TestPages<W, PAGE>, Cut)) {
    let mut whole = pages.clone();
    let start = whole.steps();
    change(&mut whole);
    let steps = whole.steps() - start;
    for step in 1..=steps {
        for (n, tear) in TEARS.iter().enumerate() {
            let mut cut = pages.clone();
            cut.cut_at(step, *tear, (step * TEARS.len() + n) as u64);
            change(&mut cut);
            cut.power_on();
            check(cut, Cut { step, steps, tear: *tear });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::vec::Vec;

    use super::*;
    use crate::{Page, PagePair};

    type Pages = TestPages<4, 64>;

    /// A naive store: appends a 4-byte value at the first word of page A that reads erased.
    fn naive_append(p: &mut Pages, value: [u8; 4]) {
        let mut word = [0; 4];
        for at in (0..64).step_by(4) {
            if p.read(Page::A, at, &mut word).is_err() {
                return;
            }
            if word == [0xFF; 4] {
                let _ = p.write(Page::A, at, &value);
                return;
            }
        }
    }

    /// The driver cuts at every step with every tear, and so catches a store that appends over
    /// a write torn so early that it reads erased.
    #[test]
    fn cuts_every_step_and_catches_a_rewrite() {
        let mut pages = Pages::new();
        naive_append(&mut pages, [1; 4]);
        let mut seen = Vec::new();
        at_every_step(
            &pages,
            |p| naive_append(p, [2; 4]),
            |mut p, cut| {
                naive_append(&mut p, [2; 4]);
                seen.push((cut.step, cut.steps, cut.tear, p.violations().len()));
            },
        );
        assert_eq!(seen.iter().map(|s| s.2).collect::<Vec<_>>(), TEARS);
        assert!(seen.iter().all(|s| s.0 == 1 && s.1 == 1));
        // Only the tear that leaves nothing showing makes the naive store write a word twice.
        let violated: Vec<Tear> = seen.iter().filter(|s| s.3 > 0).map(|s| s.2).collect();
        assert_eq!(violated, [Tear::Nothing]);
    }
}
