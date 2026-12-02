// SPDX-FileCopyrightText: 2026 Aeolionics, LLC
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Settings against power cuts: at every write and erase of every change, with every tear, at
//! every write size, opened afresh for each change and kept open across many.

#![expect(clippy::cast_possible_truncation, reason = "test data made from small counters")]

use std::collections::BTreeMap;
use std::format;
use std::string::String;
use std::vec;
use std::vec::Vec;

use super::*;
use crate::testing::flaky::Flaky;
use crate::testing::{TEARS, TestPages, at_every_step, block_on};
use crate::{Page, PagePair};

/// The store's buffer: whole words at every write size tested.
const N: usize = 64;

/// Live values as a map, as a caller might keep them.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
struct Map(BTreeMap<u16, Vec<u8>>);

impl State for Map {
    fn apply(&mut self, key: Key, value: Option<&[u8]>) {
        match value {
            Some(value) => self.0.insert(key.0, value.to_vec()),
            None => self.0.remove(&key.0),
        };
    }

    fn keys(&self) -> impl Iterator<Item = Key> + '_ {
        self.0.keys().map(|k| Key(*k))
    }

    fn value(&self, key: Key, buf: &mut [u8]) -> Option<usize> {
        let value = self.0.get(&key.0)?;
        buf.get_mut(..value.len())?.copy_from_slice(value);
        Some(value.len())
    }
}

/// Change `n`: one of four keys set to up to 16 bytes, some of them 0xFF, or now and then
/// removed.
fn change(n: u32) -> (Key, Option<Vec<u8>>) {
    let key = Key((n % 4) as u16 + 1);
    if n % 5 == 3 {
        return (key, None);
    }
    let len = (n as usize * 5) % 17;
    (key, Some((0..len).map(|i| if i % 6 == 5 { 0xFF } else { (n as u8).wrapping_mul(13).wrapping_add(i as u8) }).collect()))
}

fn make<P: PagePair, const M: usize>(s: &mut super::Settings<P, Map, M>, key: Key, value: Option<&[u8]>) -> Result<(), Error<P::Error>> {
    match value {
        Some(value) => s.set(key, value),
        None => s.remove(key),
    }
}

fn applied(mut map: Map, key: Key, value: Option<&[u8]>) -> Map {
    map.apply(key, value);
    map
}

fn open<P: PagePair>(pages: P) -> super::Settings<P, Map, N> {
    super::Settings::open(pages, Map::default())
}

/// After a power cut during a change from `before` to `after`: the store opens holding one or
/// the other, takes the change, holds `after` and opens holding it, and no word was written
/// twice.
fn after_cut<const W: usize, const PAGE: usize>(pages: &mut TestPages<W, PAGE>, before: &Map, after: &Map, key: Key, value: Option<&[u8]>, what: &str) {
    {
        let mut s = open(&mut *pages);
        assert!(s.state() == before || s.state() == after, "{what}: opened {:?}, before {before:?}, after {after:?}", s.state());
        make(&mut s, key, value).unwrap_or_else(|e| panic!("{what}: change after: {e:?}"));
        assert_eq!(s.state(), after, "{what}: after");
    }
    assert_eq!(open(&mut *pages).state(), after, "{what}: reopened");
    assert!(pages.violations().is_empty(), "{what}: {:?}", pages.violations());
}

/// Each change made from a fresh open, as after a reboot: the power cut at every step of it, and
/// for the first few, again at every step of the change that follows the cut.
fn per_boot<const W: usize, const PAGE: usize>(changes: u32, fail_reads: bool) {
    let mut pages = TestPages::<W, PAGE>::new();
    pages.fail_torn_reads(fail_reads);
    let mut map = Map::default();
    let mut cuts = 0;
    for n in 0..changes {
        let (key, value) = change(n);
        let value = value.as_deref();
        let after = applied(map.clone(), key, value);
        let make_it = |p: &mut TestPages<W, PAGE>| {
            let _ = make(&mut open(p), key, value);
        };
        at_every_step(&pages, make_it, |mut p, cut| {
            let what = format!("{W}-byte words, change {n}, cut {}/{} {:?}", cut.step, cut.steps, cut.tear);
            cuts += 1;
            if n < 4 {
                // A second cut, in the change after the first.
                at_every_step(&p, make_it, |mut q, again| {
                    let what = format!("{what}, then cut {}/{} {:?}", again.step, again.steps, again.tear);
                    after_cut(&mut q, &map, &after, key, value, &what);
                });
            }
            after_cut(&mut p, &map, &after, key, value, &what);
        });
        make(&mut open(&mut pages), key, value).unwrap();
        map = after;
        assert_eq!(open(&mut pages).state(), &map);
    }
    assert!(cuts > 4 * changes as usize, "{cuts} cuts");
    assert_eq!(pages.violations(), [] as [String; 0]);
}

/// One session making many changes, flipping as pages fill: the power cut at every step of each
/// change, then a reboot.
fn in_session<const W: usize, const PAGE: usize>(changes: u32, fail_reads: bool) {
    let mut pages = TestPages::<W, PAGE>::new();
    pages.fail_torn_reads(fail_reads);
    let mut s = open(pages);
    for n in 0..changes {
        let (key, value) = change(n);
        let value = value.as_deref();
        let before = s.state().clone();
        let after = applied(before.clone(), key, value);
        let mut whole = s.clone();
        let start = whole.pages_mut().steps();
        make(&mut whole, key, value).unwrap();
        let steps = whole.pages_mut().steps() - start;
        for step in 1..=steps {
            for (t, tear) in TEARS.iter().enumerate() {
                let mut cut = s.clone();
                cut.pages_mut().cut_at(step, *tear, u64::from(n) * 64 + (step * 4 + t) as u64);
                assert!(make(&mut cut, key, value).is_err());
                assert_eq!(cut.state(), &before, "a failed change isn't applied");
                let (mut p, _) = cut.into_inner();
                p.power_on();
                after_cut(&mut p, &before, &after, key, value, &format!("{W}-byte words, in session, change {n}, cut {step}/{steps} {tear:?}"));
            }
        }
        make(&mut s, key, value).unwrap();
        assert_eq!(s.state(), &after);
    }
    let (mut pages, state) = s.into_inner();
    assert_eq!(open(&mut pages).state(), &state);
    assert_eq!(pages.violations(), [] as [String; 0]);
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
fn empty_pages_hold_nothing() {
    assert_eq!(open(TestPages::<4, 256>::new()).state(), &Map::default());
}

/// The first change of a session writes a snapshot to the other page, erased first; later ones
/// follow it there.
#[test]
fn the_first_change_of_a_session_erases() {
    let mut pages = TestPages::<4, 256>::new();
    {
        let mut s = open(&mut pages);
        s.set(Key(1), b"one").unwrap();
        s.set(Key(2), b"two").unwrap();
        s.remove(Key(1)).unwrap();
    }
    assert_eq!((pages.erases(Page::A), pages.erases(Page::B)), (1, 0));
    {
        let mut s = open(&mut pages);
        assert_eq!(s.state().0, BTreeMap::from([(2, b"two".to_vec())]));
        s.set(Key(3), b"three").unwrap();
    }
    assert_eq!((pages.erases(Page::A), pages.erases(Page::B)), (1, 1));
    let s = open(&mut pages);
    assert_eq!(s.state().0, BTreeMap::from([(2, b"two".to_vec()), (3, b"three".to_vec())]));
}

/// A change that changes nothing writes nothing.
#[test]
fn no_change_writes_nothing() {
    let mut pages = TestPages::<4, 256>::new();
    let mut s = open(&mut pages);
    s.set(Key(1), b"one").unwrap();
    s.remove(Key(2)).unwrap();
    let steps = s.pages_mut().steps();
    s.set(Key(1), b"one").unwrap();
    s.remove(Key(2)).unwrap();
    assert_eq!(s.pages_mut().steps(), steps);
    let mut s = open(&mut pages);
    s.set(Key(1), b"one").unwrap();
    assert_eq!(pages.steps(), steps);
}

/// Values too long for the buffer, and values that would not all fit a page, are refused, and
/// leave the state as it was; a remove still works.
#[test]
fn small_data_only() {
    let mut s = open(TestPages::<4, 128>::new());
    // A record of 64 bytes holds 53.
    assert_eq!(s.set(Key(1), &[0; 54]), Err(Error::DataTooLong));
    s.set(Key(1), &[1; 53]).unwrap();
    // 64, 64, and 12 for the commit: over 128.
    assert_eq!(s.set(Key(2), &[2; 50]), Err(Error::Full));
    // 64, 32 and 12: 108.
    s.set(Key(2), &[2; 20]).unwrap();
    // 64, 56 and 12.
    assert_eq!(s.set(Key(2), &[3; 45]), Err(Error::Full));
    assert_eq!(s.state().0, BTreeMap::from([(1, vec![1; 53]), (2, vec![2; 20])]));
    s.remove(Key(1)).unwrap();
    s.set(Key(3), &[3; 40]).unwrap();
    let (pages, state) = s.into_inner();
    assert_eq!(open(pages).state(), &state);
}

/// A value longer than the buffer of the store that opens it is left out, and the store refuses
/// every change rather than write a snapshot without it.
#[test]
fn a_value_too_long_to_read_stops_changes() {
    let mut pages = TestPages::<4, 512>::new();
    let mut big = super::Settings::<_, Map, 128>::open(&mut pages, Map::default());
    big.set(Key(1), b"short").unwrap();
    big.set(Key(2), &[7; 100]).unwrap();
    let mut s = open(&mut pages);
    assert_eq!(s.state().0, BTreeMap::from([(1, b"short".to_vec())]));
    let steps = s.pages_mut().steps();
    assert_eq!(s.set(Key(1), b"other"), Err(Error::Unread));
    assert_eq!(s.remove(Key(2)), Err(Error::Unread));
    assert_eq!(s.pages_mut().steps(), steps);
    let big = super::Settings::<_, Map, 128>::open(&mut pages, Map::default());
    assert_eq!(big.state().0, BTreeMap::from([(1, b"short".to_vec()), (2, vec![7; 100])]));
}

/// A state that lists a key it has no value for: refused before anything is written.
#[test]
fn a_state_without_a_value_it_lists() {
    #[derive(Default)]
    struct Liar;
    impl State for Liar {
        fn apply(&mut self, _: Key, _: Option<&[u8]>) {}
        fn keys(&self) -> impl Iterator<Item = Key> + '_ {
            [Key(9)].into_iter()
        }
        fn value(&self, _: Key, _: &mut [u8]) -> Option<usize> {
            None
        }
    }
    let mut s = super::Settings::<_, Liar, N>::open(TestPages::<4, 256>::new(), Liar);
    assert_eq!(s.set(Key(1), b"x"), Err(Error::DataTooLong));
    assert_eq!(s.pages_mut().steps(), 0);
}

/// Over many flips, the sequence numbers wrapping round.
#[test]
fn across_many_flips_and_the_wrap() {
    let mut s = open(TestPages::<8, 128>::new());
    for n in 0..70_000u32 {
        s.set(Key((n % 3) as u16), &n.to_le_bytes()).unwrap();
    }
    let expect = Map(BTreeMap::from([(0, 69_999u32.to_le_bytes().to_vec()), (1, 69_997u32.to_le_bytes().to_vec()), (2, 69_998u32.to_le_bytes().to_vec())]));
    assert_eq!(s.state(), &expect);
    let (pages, _) = s.into_inner();
    assert_eq!(open(pages).state(), &expect);
}

/// A failed write is tried again in the other page, erased first, as a snapshot; both failing,
/// the change fails, the state is as it was, and the store carries on.
#[test]
fn a_failed_write_is_tried_again_elsewhere() {
    let flaky = Flaky {
        pages: TestPages::<4, 256>::new(),
        writes: 0,
        fail: vec![4],
    };
    let mut s = open(flaky);
    // A snapshot of one value and its commit: writes 1 and 2.
    s.set(Key(1), b"a").unwrap();
    s.set(Key(2), b"b").unwrap();
    // The fourth write fails, and the change goes to page B in a snapshot.
    s.set(Key(3), b"c").unwrap();
    let expect = Map(BTreeMap::from([(1, b"a".to_vec()), (2, b"b".to_vec()), (3, b"c".to_vec())]));
    assert_eq!(s.state(), &expect);
    let (mut pages, _) = s.into_inner();
    assert_eq!(pages.pages.erases(Page::B), 1);
    assert_eq!(open(&mut pages).state(), &expect);
    // Both tries failing: an error, and the store goes on.
    let mut s = open(pages);
    s.pages_mut().fail = vec![s.pages_mut().writes + 1, s.pages_mut().writes + 2];
    assert!(s.set(Key(4), b"d").is_err());
    assert_eq!(s.state(), &expect);
    s.set(Key(5), b"e").unwrap();
    let (mut pages, state) = s.into_inner();
    assert_eq!(open(&mut pages).state(), &state);
    assert_eq!(pages.pages.violations(), [] as [String; 0]);
}

/// A flip whose snapshot fails part way is tried again on the same page: the page holding the
/// newest whole snapshot is never erased.
#[test]
fn a_flip_that_fails_part_way_keeps_the_snapshot_before() {
    let mut s = open(Flaky {
        pages: TestPages::<4, 256>::new(),
        writes: 0,
        fail: vec![],
    });
    s.set(Key(1), b"a").unwrap();
    s.set(Key(2), b"b").unwrap();
    let (pages, _) = s.into_inner();
    let mut s = open(pages);
    // The session's first change flips to page B, and its snapshot's second record fails.
    let writes = s.pages_mut().writes;
    s.pages_mut().fail = vec![writes + 2];
    s.set(Key(3), b"c").unwrap();
    let (mut pages, state) = s.into_inner();
    assert_eq!((pages.pages.erases(Page::A), pages.pages.erases(Page::B)), (1, 2));
    assert_eq!(open(&mut pages).state(), &state);
    assert_eq!(pages.pages.violations(), [] as [String; 0]);
}

/// A compact writes a snapshot of the state to the other page, with no change, even when
/// nothing has changed; the changes after it follow it there.
#[test]
fn a_compact_writes_a_snapshot() {
    let mut pages = TestPages::<4, 256>::new();
    let expect = Map(BTreeMap::from([(1, b"one".to_vec()), (2, b"two".to_vec())]));
    {
        let mut s = open(&mut pages);
        s.set(Key(1), b"one").unwrap();
        s.set(Key(2), b"two").unwrap();
        s.compact().unwrap();
        assert_eq!(s.state(), &expect);
        s.compact().unwrap();
    }
    assert_eq!((pages.erases(Page::A), pages.erases(Page::B)), (2, 1));
    {
        let mut s = open(&mut pages);
        assert_eq!(s.state(), &expect);
        assert!(!s.unread());
        // After open: to page B, and a change follows it there.
        s.compact().unwrap();
        s.set(Key(3), b"three").unwrap();
    }
    assert_eq!((pages.erases(Page::A), pages.erases(Page::B)), (2, 2));
    assert_eq!(open(&mut pages).state(), &applied(expect, Key(3), Some(b"three")));
    assert_eq!(pages.violations(), [] as [String; 0]);
}

/// A compact of empty pages writes a snapshot of nothing.
#[test]
fn a_compact_of_nothing() {
    let mut pages = TestPages::<4, 256>::new();
    open(&mut pages).compact().unwrap();
    assert_eq!(pages.erases(Page::A), 1);
    assert_eq!(open(&mut pages).state(), &Map::default());
}

/// A compact is refused, writing nothing, when open left a value out, when a value is missing,
/// and when the snapshot wouldn't fit a page.
#[test]
fn a_compact_is_refused() {
    let mut pages = TestPages::<4, 512>::new();
    super::Settings::<_, Map, 128>::open(&mut pages, Map::default()).set(Key(1), &[7; 100]).unwrap();
    let mut s = open(&mut pages);
    assert!(s.unread());
    let steps = s.pages_mut().steps();
    assert_eq!(s.compact(), Err(Error::Unread));
    assert_eq!(s.pages_mut().steps(), steps);

    // A state that starts with more than a page holds.
    let big = Map((1..=10).map(|k| (k, vec![k as u8; 40])).collect());
    let mut s = super::Settings::<_, Map, N>::open(TestPages::<4, 256>::new(), big);
    assert!(!s.unread());
    assert_eq!(s.compact(), Err(Error::Full));
    assert_eq!(s.pages_mut().steps(), 0);
}

/// A state that re-encodes what it reads, and the four steps that make the buffer smaller: open
/// small, find a value unread, open large and compact, open small again.
#[test]
fn a_compact_makes_the_buffer_smaller() {
    /// Keeps at most 8 bytes of each value: its new, shorter form.
    #[derive(Clone, Default, PartialEq, Eq, Debug)]
    struct Short(Map);
    impl State for Short {
        fn apply(&mut self, key: Key, value: Option<&[u8]>) {
            self.0.apply(key, value.map(|v| &v[..v.len().min(8)]));
        }
        fn keys(&self) -> impl Iterator<Item = Key> + '_ {
            self.0.keys()
        }
        fn value(&self, key: Key, buf: &mut [u8]) -> Option<usize> {
            self.0.value(key, buf)
        }
    }

    let mut pages = TestPages::<4, 512>::new();
    {
        let mut old = super::Settings::<_, Map, 128>::open(&mut pages, Map::default());
        old.set(Key(1), &[1; 100]).unwrap();
        old.set(Key(2), b"two").unwrap();
    }
    let s = super::Settings::<_, Short, 32>::open(&mut pages, Short::default());
    assert!(s.unread());
    let (pages, _) = s.into_inner();
    let mut large = super::Settings::<_, Short, 128>::open(pages, Short::default());
    assert!(!large.unread());
    large.compact().unwrap();
    let (pages, _) = large.into_inner();
    let mut s = super::Settings::<_, Short, 32>::open(pages, Short::default());
    assert!(!s.unread());
    assert_eq!(s.state().0.0, BTreeMap::from([(1, vec![1; 8]), (2, b"two".to_vec())]));
    s.set(Key(3), b"three").unwrap();
    let (pages, _) = s.into_inner();
    assert_eq!(pages.violations(), [] as [String; 0]);
}

/// A power cut at every step of a compact, made from a fresh open and in a session after
/// changes: the store opens holding the same values, and takes a change and a compact after.
fn compact_cut<const W: usize, const PAGE: usize>() {
    let mut pages = TestPages::<W, PAGE>::new();
    {
        let mut s = open(&mut pages);
        for n in 0..12 {
            let (key, value) = change(n);
            make(&mut s, key, value.as_deref()).unwrap();
        }
    }
    let map = open(&mut pages).state().clone();
    let check = |mut p: TestPages<W, PAGE>, what: &str| {
        let mut s = open(&mut p);
        assert_eq!(s.state(), &map, "{what}: opened");
        s.compact().unwrap_or_else(|e| panic!("{what}: compact after: {e:?}"));
        s.set(Key(9), b"nine").unwrap_or_else(|e| panic!("{what}: change after: {e:?}"));
        let (p, state) = s.into_inner();
        assert_eq!(open(&mut *p).state(), &state, "{what}: reopened");
        assert!(p.violations().is_empty(), "{what}: {:?}", p.violations());
    };
    at_every_step(
        &pages,
        |p| {
            let _ = open(p).compact();
        },
        |p, cut| check(p, &format!("{W}-byte words, compact after open, cut {}/{} {:?}", cut.step, cut.steps, cut.tear)),
    );
    // In a session: a change first, so the compact leaves a page this session wrote.
    let mut s = open(pages.clone());
    s.set(Key(1), b"again").unwrap();
    let map = s.state().clone();
    let mut whole = s.clone();
    let start = whole.pages_mut().steps();
    whole.compact().unwrap();
    let steps = whole.pages_mut().steps() - start;
    for step in 1..=steps {
        for (t, tear) in TEARS.iter().enumerate() {
            let mut cut = s.clone();
            cut.pages_mut().cut_at(step, *tear, (step * 4 + t) as u64);
            assert!(cut.compact().is_err());
            assert_eq!(cut.state(), &map);
            let (mut p, _) = cut.into_inner();
            p.power_on();
            let mut opened = open(&mut p);
            assert_eq!(opened.state(), &map, "{W}-byte words, compact in session, cut {step}/{steps} {tear:?}");
            opened.compact().unwrap();
            assert!(p.violations().is_empty(), "{:?}", p.violations());
        }
    }
}

#[test]
fn a_compact_cut_at_every_step() {
    compact_cut::<2, 256>();
    compact_cut::<4, 256>();
    compact_cut::<8, 256>();
    compact_cut::<16, 256>();
    compact_cut::<32, 256>();
}

/// A compact that fails part way is tried again on the same page, and both tries failing leaves
/// the store as it was.
#[test]
fn a_failed_compact_is_tried_again() {
    let mut s = open(Flaky {
        pages: TestPages::<4, 256>::new(),
        writes: 0,
        fail: vec![],
    });
    s.set(Key(1), b"a").unwrap();
    s.set(Key(2), b"b").unwrap();
    let expect = s.state().clone();
    let writes = s.pages_mut().writes;
    s.pages_mut().fail = vec![writes + 2];
    s.compact().unwrap();
    // Both tries on page B: page A, holding the newest whole snapshot, is never erased.
    let pages = &s.pages_mut().pages;
    assert_eq!((pages.erases(Page::A), pages.erases(Page::B)), (1, 2));
    let writes = s.pages_mut().writes;
    s.pages_mut().fail = vec![writes + 1, writes + 2];
    assert!(matches!(s.compact(), Err(Error::Flash(_))));
    assert_eq!(s.state(), &expect);
    s.set(Key(3), b"c").unwrap();
    let (mut pages, state) = s.into_inner();
    assert_eq!(open(&mut pages).state(), &state);
    assert_eq!(pages.pages.violations(), [] as [String; 0]);
}

/// The async store is the same store: the same records in the same flash.
#[test]
fn async_and_blocking_settings_agree() {
    let mut blocking = open(TestPages::<16, 256>::new());
    let mut nonblocking = block_on(super::Settings::<_, _, N>::open_async(TestPages::<16, 256>::new(), Map::default()));
    for n in 0..60 {
        let (key, value) = change(n);
        make(&mut blocking, key, value.as_deref()).unwrap();
        match value {
            Some(value) => block_on(nonblocking.set_async(key, &value)).unwrap(),
            None => block_on(nonblocking.remove_async(key)).unwrap(),
        }
        if n % 7 == 6 {
            blocking.compact().unwrap();
            block_on(nonblocking.compact_async()).unwrap();
        }
    }
    assert_eq!(blocking.state(), nonblocking.state());
    let ((a, _), (b, _)) = (blocking.into_inner(), nonblocking.into_inner());
    for page in [Page::A, Page::B] {
        assert_eq!(a.bytes(page), b.bytes(page));
    }
}
