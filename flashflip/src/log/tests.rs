// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The change log against power cuts: at every write and erase of every append, with every tear,
//! at every write size, opened afresh for each append and kept open across many.

#![expect(clippy::cast_possible_truncation, reason = "test data made from small counters")]

use std::format;
use std::string::String;
use std::vec;
use std::vec::Vec;

use super::*;
use crate::testing::{TEARS, TestError, TestPages, at_every_step, block_on};
use crate::{Log, Page, PagePair};

/// The log's buffer: whole words at every write size tested.
const N: usize = 64;

/// Record `n`: its number, then up to 39 bytes, some of them 0xFF.
fn record(n: u32) -> Vec<u8> {
    let mut r = n.to_le_bytes().to_vec();
    let len = (n as usize * 7) % 40;
    r.extend((0..len).map(|i| if i % 5 == 4 { 0xFF } else { (n as u8).wrapping_mul(31).wrapping_add(i as u8) }));
    r
}

/// Every record the log reads back, newest first.
fn newest<P: PagePair>(log: &mut ChangeLog<P, N>) -> Vec<Vec<u8>> {
    let mut buf = vec![0; 16 * 1024];
    let records = log.read_newest(0, &mut buf).unwrap_or_else(|_| panic!("reads"));
    assert!(!records.more());
    records.map(<[u8]>::to_vec).collect()
}

/// Whether `read` (newest first) is what a log holding `history` (oldest first) may read back,
/// with `extra` appended or not: the newest records, in order, none missing between, at least one.
fn check(read: &[Vec<u8>], history: &[Vec<u8>], extra: &[u8]) -> Result<(), String> {
    let with: Vec<Vec<u8>> = history.iter().cloned().chain([extra.to_vec()]).collect();
    let oldest_first: Vec<Vec<u8>> = read.iter().rev().cloned().collect();
    if history.is_empty() && read.is_empty() {
        return Ok(());
    }
    if read.is_empty() {
        return Err(String::from("nothing read back"));
    }
    if history.ends_with(&oldest_first) || with.ends_with(&oldest_first) {
        Ok(())
    } else {
        Err(format!("read back {} records, newest {:?}; {} appended", read.len(), &read[0][..4], history.len()))
    }
}

/// After a power cut during the append of `r`: the log opens, reads back `history` with or
/// without `r`, takes `r`, and no word was written twice.
fn after_cut<const W: usize, const PAGE: usize>(pages: &mut TestPages<W, PAGE>, history: &[Vec<u8>], r: &[u8], what: &str) {
    {
        let mut log = ChangeLog::<_, N>::open(&mut *pages);
        check(&newest(&mut log), history, r).unwrap_or_else(|e| panic!("{what}: {e}"));
        log.append(r).unwrap_or_else(|e| panic!("{what}: append after: {e:?}"));
        assert_eq!(newest(&mut log).first().map(Vec::as_slice), Some(r), "{what}: newest after");
    }
    assert!(pages.violations().is_empty(), "{what}: {:?}", pages.violations());
}

/// Each append made from a fresh open, as after a reboot: the power cut at every step of it, and
/// for the first few, again at every step of the append that follows the cut.
fn per_boot<const W: usize, const PAGE: usize>(changes: u32, fail_reads: bool) {
    let mut pages = TestPages::<W, PAGE>::new();
    pages.fail_torn_reads(fail_reads);
    let mut history: Vec<Vec<u8>> = Vec::new();
    let mut cuts = 0;
    for n in 0..changes {
        let r = record(n);
        let append = |p: &mut TestPages<W, PAGE>| {
            let _ = ChangeLog::<_, N>::open(p).append(&r);
        };
        at_every_step(&pages, append, |mut p, cut| {
            let what = format!("{W}-byte words, append {n}, cut {}/{} {:?}", cut.step, cut.steps, cut.tear);
            cuts += 1;
            if n < 4 {
                // A second cut, in the append after the first.
                let mut with_first = history.clone();
                let read = newest(&mut ChangeLog::<_, N>::open(&mut p));
                if read.first() == Some(&r) {
                    with_first.push(r.clone());
                }
                at_every_step(&p, append, |mut q, again| {
                    let what = format!("{what}, then cut {}/{} {:?}", again.step, again.steps, again.tear);
                    after_cut(&mut q, &with_first, &r, &what);
                });
            }
            after_cut(&mut p, &history, &r, &what);
        });
        ChangeLog::<_, N>::open(&mut pages).append(&r).unwrap();
        history.push(r);
        let read = newest(&mut ChangeLog::<_, N>::open(&mut pages));
        check(&read, &history, &[]).unwrap();
        assert_eq!(read.first(), history.last());
    }
    assert!(cuts > 4 * changes as usize, "{cuts} cuts");
    assert_eq!(pages.violations(), [] as [String; 0]);
}

/// One session appending many records, flipping as pages fill: the power cut at every step of
/// each append, then a reboot.
fn in_session<const W: usize, const PAGE: usize>(changes: u32, fail_reads: bool) {
    let mut pages = TestPages::<W, PAGE>::new();
    pages.fail_torn_reads(fail_reads);
    let mut log = ChangeLog::<_, N>::open(pages);
    let mut history: Vec<Vec<u8>> = Vec::new();
    for n in 0..changes {
        let r = record(n);
        let mut whole = log.clone();
        let start = whole.pages_mut().steps();
        whole.append(&r).unwrap();
        let steps = whole.pages_mut().steps() - start;
        for step in 1..=steps {
            for (t, tear) in TEARS.iter().enumerate() {
                let mut cut = log.clone();
                cut.pages_mut().cut_at(step, *tear, u64::from(n) * 64 + (step * 4 + t) as u64);
                assert!(cut.append(&r).is_err());
                let mut p = cut.into_inner();
                p.power_on();
                after_cut(&mut p, &history, &r, &format!("{W}-byte words, in session, append {n}, cut {step}/{steps} {tear:?}"));
            }
        }
        log.append(&r).unwrap();
        history.push(r);
        let read = newest(&mut log);
        check(&read, &history, &[]).unwrap();
        // At least the current page: everything since the last flip.
        assert!(read.len() >= 2 || n == 0);
    }
    assert_eq!(log.pages_mut().violations(), [] as [String; 0]);
}

#[test]
fn per_boot_at_every_write_size() {
    for fail_reads in [false, true] {
        per_boot::<2, 256>(30, fail_reads);
        per_boot::<4, 256>(30, fail_reads);
        per_boot::<8, 256>(30, fail_reads);
        per_boot::<16, 256>(30, fail_reads);
        per_boot::<32, 256>(30, fail_reads);
    }
}

#[test]
fn per_boot_on_f0_pages() {
    per_boot::<2, 2048>(12, false);
}

#[test]
fn in_session_at_every_write_size() {
    for fail_reads in [false, true] {
        in_session::<2, 256>(60, fail_reads);
        in_session::<4, 256>(60, fail_reads);
        in_session::<8, 256>(60, fail_reads);
        in_session::<16, 256>(60, fail_reads);
        in_session::<32, 256>(60, fail_reads);
    }
}

#[test]
fn an_empty_log_reads_nothing() {
    let mut log = ChangeLog::<_, N>::open(TestPages::<4, 256>::new());
    assert_eq!(newest(&mut log), [] as [Vec<u8>; 0]);
}

/// The first append of a session erases the other page; later ones follow it there.
#[test]
fn the_first_append_of_a_session_erases() {
    let mut pages = TestPages::<4, 256>::new();
    {
        let mut log = ChangeLog::<_, N>::open(&mut pages);
        log.append(b"one").unwrap();
        log.append(b"two").unwrap();
    }
    assert_eq!((pages.erases(Page::A), pages.erases(Page::B)), (1, 0));
    {
        let mut log = ChangeLog::<_, N>::open(&mut pages);
        log.append(b"three").unwrap();
        let read = newest(&mut log);
        let expect: [&[u8]; 3] = [b"three", b"two", b"one"];
        assert_eq!(read, expect);
    }
    assert_eq!((pages.erases(Page::A), pages.erases(Page::B)), (1, 1));
}

/// Records too big for a page are refused; empty ones are records.
#[test]
fn record_sizes() {
    let mut log = ChangeLog::<_, N>::open(TestPages::<4, 64>::new());
    assert_eq!(log.append(&[0; 54]), Err(Error::DataTooLong));
    log.append(&[7; 53]).unwrap();
    log.append(b"").unwrap();
    assert_eq!(newest(&mut log), [vec![], vec![7; 53]]);
}

/// Reading back into a small buffer, and on from where it stopped.
#[test]
fn reads_in_parts() {
    let mut log = ChangeLog::<_, N>::open(TestPages::<4, 512>::new());
    for n in 0..10u8 {
        log.append(&[n; 3]).unwrap();
    }
    let mut buf = [0; 12];
    let records = log.read_newest(0, &mut buf).unwrap();
    assert!(records.more());
    assert_eq!(records.collect::<Vec<_>>(), [&[9; 3][..], &[8; 3]]);
    let records = log.read_newest(2, &mut buf).unwrap();
    assert_eq!(records.collect::<Vec<_>>(), [&[7; 3][..], &[6; 3]]);
    let records = log.read_newest(9, &mut buf).unwrap();
    assert!(!records.more());
    assert_eq!(records.collect::<Vec<_>>(), [&[0; 3][..]]);
}

/// Over many flips, the sequence numbers wrapping round: the newest records read back in order.
#[test]
fn across_many_flips_and_the_wrap() {
    let mut log = ChangeLog::<_, N>::open(TestPages::<8, 128>::new());
    for n in 0..70_000u32 {
        log.append(&n.to_le_bytes()).unwrap();
    }
    let read = newest(&mut log);
    assert!(read.len() >= 8, "{}", read.len());
    for (i, r) in read.iter().enumerate() {
        assert_eq!(r.as_slice(), (69_999 - i as u32).to_le_bytes());
    }
}

/// Pages that fail the writes they're told to, with the power still on.
#[derive(Clone)]
struct Flaky<P> {
    pages: P,
    writes: usize,
    fail: Vec<usize>,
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

/// A failed write is tried again in the other page, erased first; both failing, the append
/// fails, and the log carries on.
#[test]
fn a_failed_write_is_tried_again_elsewhere() {
    let flaky = Flaky {
        pages: TestPages::<4, 256>::new(),
        writes: 0,
        fail: vec![3],
    };
    let mut log = ChangeLog::<_, N>::open(flaky);
    log.append(b"a").unwrap();
    log.append(b"b").unwrap();
    // The third write fails, and is tried again in page B.
    log.append(b"c").unwrap();
    assert_eq!(newest(&mut log), [b"c".to_vec(), b"b".to_vec(), b"a".to_vec()]);
    let mut pages = log.into_inner();
    assert_eq!(pages.pages.erases(Page::B), 1);
    // Both tries failing: an error, and the log goes on.
    pages.fail = vec![pages.writes + 1, pages.writes + 2];
    let mut log = ChangeLog::<_, N>::open(pages);
    assert!(log.append(b"d").is_err());
    log.append(b"e").unwrap();
    assert_eq!(newest(&mut log).first().map(Vec::as_slice), Some(&b"e"[..]));
    let pages = log.into_inner();
    assert_eq!(pages.pages.violations(), [] as [String; 0]);
}

/// The async log is the same log: the same records in the same flash.
#[test]
fn async_and_blocking_logs_agree() {
    use crate::asynch::Log as AsyncLog;
    let mut blocking = ChangeLog::<_, N>::open(TestPages::<16, 256>::new());
    let mut nonblocking = block_on(ChangeLog::<_, N>::open_async(TestPages::<16, 256>::new()));
    for n in 0..40 {
        let r = record(n);
        Log::append(&mut blocking, &r).unwrap();
        block_on(AsyncLog::append(&mut nonblocking, &r)).unwrap();
    }
    let mut buf = [0; 4096];
    let read: Vec<Vec<u8>> = block_on(AsyncLog::read_newest(&mut nonblocking, 0, &mut buf)).unwrap().map(<[u8]>::to_vec).collect();
    assert_eq!(read, newest(&mut blocking));
    let (a, b) = (blocking.into_inner(), nonblocking.into_inner());
    for page in [Page::A, Page::B] {
        assert_eq!(a.bytes(page), b.bytes(page));
    }
}
