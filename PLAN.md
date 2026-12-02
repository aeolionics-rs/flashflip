# flashflip: plan

Small data kept in two pages of NOR flash, safe across a power cut at any point. Two pages, because there must be somewhere to keep the data while the other page is erased.

## Scope

In scope:
- **A change log.** A sequence of events appended over time and read back newest first. A reader replays them to decide something; for example, a bootloader working out which image to start.
- **Settings.** A small key-value store that is read at random and changed now and then: a device's address, its configuration records. The live values are kept in RAM, rebuilt at open from the log.

Out of scope: file systems, large key-value stores across many pages, wear levelling over more than two pages, data larger than about half a page, and pages on two flash controllers.

## What it must survive

1. **A torn write.** A write the power cut short can leave a word in any state:
   - unchanged, reading as erased, while the hardware counts it as written;
   - some of its bits programmed;
   - wholly written.
2. **Write-once words.** On flash with ECC, each word takes one write between erases, and a second write is refused. `embedded-storage`'s `NorFlash::write` forbids a second write on every flash; only `MultiwriteNorFlash` allows one. So "this word reads 0xFF, so it's free" is never safe to assume.
3. **An interrupted erase.** It can leave the page holding any mix of old bits and erased bits. An erase does not run in address order.
4. **A read error.** Reading a torn word may report an uncorrectable ECC error instead of returning data. The record is then taken as invalid, not the whole store. That needs the flash's driver to return the error from `read`, not fault: see "ECC errors on read".

What a power cut may cost: **at most the change being written.** No window may lose more. In particular:
- open never writes;
- an erase never touches the page holding the newest complete state.

## Crates

One workspace, all `no_std`, MIT OR Apache-2.0.

| Crate | What it holds |
|---|---|
| `flashflip` | The pages' contract (`PagePair`, blocking and async), the record format, the caller's `State` trait, the CRC, and the stores themselves as modules: `log` and `settings`. The machinery the two stores share (scanning a page, finding the current one, the cursor, flipping) stays private to the crate. No dependencies and no `alloc`. Behind its `testing` feature, the test pages and the power-cut driver (see "Tests"). |
| `flashflip-embedded-storage` | The bridge to `embedded-storage`: `Pages<F>`, two pages of any `NorFlash` (blocking or async). |

`flashflip` doesn't depend on `embedded-storage`. It speaks in pages and offsets within a page, all `usize`; `embedded-storage`'s `u32` flash offsets beside its `usize` sizes stay in the bridge. A HAL with a flash API of its own can implement `PagePair` directly.

Each store comes in two forms:
- **blocking**, on `PagePair`;
- **async**, on `asynch::PagePair`, so that an erase (some tens of milliseconds) waits without blocking.

The two forms share the record format and the logic that decides where things go. Neither form owns anything the other doesn't.

## The pages

A store keeps its data in a `PagePair`: two pages of one erase unit each, read, written and erased by offset within the page. `flashflip-embedded-storage`'s `Pages<F>` is two offsets within memory managed by one flash controller: `F` is a `NorFlash` (blocking or async). The pages can be anywhere in the flash, apart or adjacent.

- **Reserve the pages for the store.** Nothing in `embedded-storage` or the HALs says a range of flash belongs to one user. Keep everything else off them: shrink the program's region in the linker script, give them a partition of their own in a partition table, or keep other partitions' ranges clear of them.
- **The rest of the flash can stay in use.** `F` can be the flash itself, `&mut` to it while the store lives, or a partition of a flash that other services share (embassy-embedded-hal's `Partition` or `BlockingPartition`), over the whole flash or over a range holding both pages. The store only touches its two pages, and refuses any access past either one's end.
- **A and B are names for the two offsets, nothing more.** Which page is current comes from the records in it, never from where the page is. On parts whose flash panels can swap places (PIC32CK, dual-bank STM32 and others), the pages can appear at each other's addresses after a swap. The store doesn't mind, provided that:
  - the two pages are at the **same offset within each panel**, so that both mappings show the same two physical pages;
  - the panels are **swapped only while no store is open**, at boot, say;
  - whatever rewrites a panel (an updater, say) erases it page by page and leaves the store's page alone.

Out of scope for now: pages on two controllers, or reached through two handles (two banks' region handles, two partitions, internal flash and an external SPI NOR). `PagePair` is public, so a user can implement it for such a layout; a `SplitPages` can come back when there is a need for it.

## Record format

A record is written in one `write` call, and never written to again until its page is erased. Each record is padded to whole flash words, so the next one starts in a fresh word.

| Bytes | Field |
|---|---|
| 0 | kind (high 4 bits: data, remove, commit) and format version (low 4 bits); 0xFF is never written |
| 1–2 | key (u16, little-endian); 0 in a log record unless the user gives one |
| 3–4 | length of the data (u16) |
| 5–6 | sequence number (u16): one more than the record before, compared by serial-number arithmetic, as only a few pages' worth are ever live |
| 7… | data |
| after the data | CRC-32 over everything before it |

The overhead is 11 bytes, so a record takes one flash word when its data fits in the rest:
- 5 bytes on 16-byte words;
- 21 bytes on 32-byte words, enough for a kind byte and a 16-byte ID, the typical boot-log entry.

That is what the format is shaped for. Common write sizes are 8 bytes (most current ST parts with ECC: G0, G4, L4, L5, C0, U0, WB, WL), 16 bytes (ST U5, H5, WBA; Microchip PIC32CM SG00) and 32 bytes (ST H7, WB0; Microchip PIC32CK). Smaller ones are 4 and 2 bytes, on older parts and SPI NOR.

Reading a page goes from its start, record by record:
- **CRC good:** the record is valid, and the next one starts after its padding.
- **CRC bad, or the read fails:** the page's readable records end there. A bad CRC means the length can't be trusted either, so nothing after it is read.

The current page is the one whose newest valid record has the newer sequence number.

## Resuming after a reboot

The question: may the first write after a boot append to a page written before the boot?

Hazard 1 makes this unsafe in general. A record torn so early that nothing shows reads as erased space, and an append would write it again. So the store takes a policy, set by the user for their flash:

- **`Resume::EraseFirst`** (the default, always safe). The first write after open goes to the other page, which is erased first. Settings write their snapshot there first (see "Settings"). The cost: one erase per boot that writes, and a snapshot.
- **`Resume::Append`** (opt-in). Append after the last valid record of the current page, provided the page ends cleanly there. Each write is read back to check it. Safe only on flash where writing a word that reads erased, but was torn, either works or is refused without harming anything else.

Either way, within a session, **a failed write flips to the other page.** Nothing is ever appended after a record that may be torn, because the next open couldn't read past it.

A log written at every boot should use `Append` where the flash allows it. With `EraseFirst`, a reboot loop at one boot a second wears out a 10,000-cycle page in hours. `Append` erases only when a page fills.

Which flash allows `Append` is an open question, settled by bench tests (see "Bench tests").

## Change log (`flashflip::log`)

`ChangeLog<P, N>` works over blocking pages (`append`, `read_newest`) and async ones (`append_async`, `read_newest_async`), from one implementation: the store is written once, async, and its blocking form runs it over the blocking pages, which never leave a future pending. `N` is a buffer through which records are read and written in chunks of whole words, so a record may be longer than it.

- `append(data)` adds a record. The first append after opening erases the page that doesn't hold the newest record and goes there (`EraseFirst`). Later ones follow it in the same page, a cursor in RAM moved on before each write. When the page is full, the other page is erased and the record goes there; nothing is copied.
- A failed write (the flash's error, the power still on) sends the append to the other page, erased first, to try once more with the same record and sequence number. If both fail, the append returns the error and its sequence number isn't used again, since the record may be in flash after all.
- `read_newest(skip, buf)` copies the newest records, after skipping `skip` of them, into a buffer the caller lends, newest first, as many as fit. It returns `Records`, a plain `Iterator` over slices of that buffer, which also says whether older records didn't fit. The reading, async or not, is done before the iteration starts, so the iteration is the same `Iterator` in both forms.
- Reading goes back through the current page and then the older one, and stops at the first break in the sequence numbers: what an interrupted erase leaves is not read. A record found twice in a row (a retried append that had landed after all) is read once. The current page is the one whose last record is newer; on a tie (the same retried record in both), the one with more records.
- Records are read forward, so newest first walks the headers of a page again for each record it reads: a page holds at most a few hundred records, and a read usually stops after a few.
- History kept: at least the current page, and up to a page more. With `EraseFirst`, a session that appends once starts a page, so the history is then a record or two; `Resume::Append` will keep more.
- Nothing assumes the flash is memory-mapped: every read copies through `PagePair::read`, and a read that fails ends a page's records. See "Mapped pages" for the borrowing iterator to come.
- The log keeps no snapshot. A user that needs a fact to outlive a page appends it again.

## Settings (`flashflip::settings`)

`Settings<P, S, N>` works over blocking pages (`set`, `remove`) and async ones (`set_async`, `remove_async`), from one implementation, as the log does. It is a log plus one rule: **every page starts with a complete snapshot.**

- A snapshot is a data record for every key that has a value, then a commit record. A page without a commit record is ignored at open, so a cut anywhere in a snapshot leaves the other page in charge, and it still holds every value.
- At open, the state is the newest committed page's records applied in order: the snapshot, then each change after the commit.
- A change (`set` or `remove`) appends one record, data or remove, after the last in the page. The first change after opening (`EraseFirst`), a change that doesn't fit the page, and one whose write failed go to the other page instead, erased first: a snapshot of the values **with the change made**, then the commit record. A snapshot never has a change after it, so a page holding nothing but its snapshot and commit can always be written.
- A failed write is tried once more that way, on the page without the newest whole snapshot, which may be the one whose snapshot just failed: the page holding the newest whole snapshot is never erased.
- The change is applied to the caller's state once it is in flash, never before; a change that fails leaves the state as it was.
- A change that changes nothing (a value set to what it is, a key removed that has none) writes nothing.

**Small data.** A change is refused (`Error::Full`) if a snapshot of the values with it, and the commit record, would not fit in a page: the limit is checked at every change, not found at a flip. A remove is never refused for that. Leave room in the page for changes, or every change erases one.

**The buffer.** `N` bytes, through which every record is read and written whole, so it holds the largest record: values up to `record::max_data(N, write size)` bytes (53 for `N = 64`). A value longer than that is refused (`Error::DataTooLong`). Opening pages that hold a longer one, written with a larger `N`, or a read that fails during the replay, leaves that value out of the state; the store then refuses every change (`Error::Unread`), so that no snapshot loses it. So `N` holds the largest record any version of the program has written to the pages: a new version may shorten its values or drop keys, but not shrink `N` while a longer record may still be in flash.

The live values are the caller's own state, not a map of the store's:

```rust
pub trait State {
    /// `key`'s value as read back, at open or after a change: `None` once it's removed.
    fn apply(&mut self, key: Key, value: Option<&[u8]>);
    /// The keys that have a value now, for a snapshot.
    fn keys(&self) -> impl Iterator<Item = Key> + '_;
    /// `key`'s value, written into `buf`: its length, or `None` if it has none or `buf` is too short.
    fn value(&self, key: Key, buf: &mut [u8]) -> Option<usize>;
}
```

- `open(pages, state)` replays the committed page into the caller's `state`, which should start with no values: every key it lists goes into the next snapshot.
- `set(key, value)` and `remove(key)` write, then apply.
- The caller keeps its typed struct and its own encoding of each key's value. The store sees bytes, and asks for them one key at a time into its buffer, so a snapshot can be written async.

## Size and RAM

- Target: the log plus `Settings`, both async, in **2 KB or less** on thumbv6m at opt-level "z". A single-record prototype of this design measured 1.5 KB in the same setup.
- Measured after phase 1: `ChangeLog`, async, opened, appended to and read back, about **3.7 KB** in that setup: about 0.9 KB to open (scanning), 0.9 KB to append, 1.2 KB to read back. Over the target: CI's budget is set from the measurements for now, and the code is shrunk after the first release; see open question 3.
- Measured after phase 2: settings, async, opened, set and removed, about **3.1 KB** more: 1.2 KB for a change (the size check, the append and the flip), 0.9 KB to open and replay, and the rest for writing records. With the log and the record entry point, 7.3 KB in all; CI's budget is 8 KB.
- Measure it in CI with a build over an extern flash, so a change that grows it shows up.
- RAM: the store's buffer of `N` bytes (for settings, the largest record), and a few words of cursor.
- No `core::fmt` reachable from the crates' code, including from `unwrap` and `assert`: they return errors instead.

## Tests

The test pages and driver live in `flashflip` behind the `testing` feature (which takes `std`), and the stores' tests use them. Users can test their own code on the same pages.

`TestPages` implements `PagePair` and its async twin:

- **Second writes.** A second write to any word between erases is refused and counted as a violation. A word counts as written once a write starts on it, however it reads afterwards. Every test asserts that no violation happened.
- **Cut writes.** In a cut write, the words before the cut land, the words after it don't, and the cut word is torn one of four ways:
  - **nothing:** it reads erased, but counts as written;
  - **half:** half its bytes land;
  - **bits:** a random half of its zero bits land;
  - **whole:** the word lands.
- **Cut erases.** Random programmed bits go back to 1, and every word that held anything stays unwritable until a full erase.
- **Read errors.** Optionally, a read of a torn or weakly erased word returns an error.
- **Geometries:** write sizes of 2, 4, 8, 16 and 32 bytes; pages of 2 and 4 KB; the two pages adjacent and apart.

The driver makes many changes, enough for several flips and for the sequence numbers to wrap. Before each change it cuts the power at every write and erase, once with each tear, and then checks:
- the store opens;
- it holds the state from before the change, or the state after it;
- it takes the change again;
- no word was written twice.

For the first changes it also cuts a second time, at every step of that recovery. Both resume policies are tested; `Append` runs only against flash models that say they allow it.

Unit tests cover the format: a torn record at every byte, a CRC that fails, serial-number order across the wrap.

## Mapped pages (after the first release)

Where the pages are memory-mapped, records could be read in place instead of copied. `PagePair` would get a method with a default, `fn mapped(&self, page: Page) -> Option<&[u8]>`, returning `None` unless the implementation offers the page as a slice. Where it does, the log also offers `newest_first(&self) -> impl Iterator<Item = &[u8]>`, borrowing records from flash: no buffer and no copy, the same in both forms. The borrow keeps it sound: the slices borrow the pages shared, and writing needs `&mut`.

A read through a slice is a plain load, so it can't report an ECC error; on flash that faults on an uncorrectable error, it faults. So an implementation offers `mapped` only where a torn word can't fault: flash without ECC, or ECC set to flag errors instead of faulting. Adding the method with a default breaks nothing, so it waits until after the first release.

External flash on SPI or QSPI is mapped, if at all, only through the controller's memory-mapped mode, which is suspended while the flash is written or erased, so it offers no slices either.

## ECC errors on read

What happens when a read meets a word a power cut tore, by kind of flash:

- **Internal flash with ECC raises a fault** unless the driver prepares for it:
  - **PIC32CK.** The NVMCTRL's ECC mode (`ECCCTRL.ECCCTL`, loaded at reset from a configuration fuse; data sheet DS60001795, sections 31.3.12 and 11.5.1.9) decides:
    - in "ECC on" and "dynamic", an uncorrectable error is a bus error, which the initiator takes as a bus fault; the word is held in the read buffer tagged as bad, so reading it again faults again (section 31.3.12.2);
    - in "dynamic without bus error", it only sets `INTFLAG.DERR`, which a driver can check after a read;
    - in "no error check", nothing is reported and the read returns the bits as they are.
    The fuse's value after a chip erase, `0x70`, selects "no error check" with the mode left unlocked, so software can change it at run time. What a given board's fuse holds isn't known until read.
  - **STM32 with ECC** (G0, G4, L4, L5, U5, WB and others): an uncorrectable error raises an NMI; on the H7 it is a bus error. embassy-stm32 turns both into `Error::Ecc` on its main branch (commit d796c037c, 2026-11-10, `src/flash/ecc.rs`): an NMI handler that records the error during the driver's reads, and on the H7 reads with bus faults ignored (`FAULTMASK` and `SCB.CCR.BFHFNMIGN`). Its last release, 0.6.0, reads with a plain copy and faults.
  - After an error the failing word may be served again from the flash's read buffer or a cache, without a check. A driver must replace the buffer (read another word) and flush caches before reading on.
- **Internal flash without ECC** (STM32F0, F1, F3, F4): a torn word reads as whatever bits it holds. The record's CRC rejects it.
- **External SPI NOR** mostly has no ECC: a torn word reads as whatever bits it holds, and the controller reports only transport errors. Some newer parts have ECC on chip over small units, reported in status registers rather than in the read itself (unverified, part by part). Either way the record's CRC rejects bad data.

So flashflip asks one thing of a flash driver: **an uncorrectable error on `read` comes back as an error, never as a fault.** For drivers that don't do that yet, it's the driver's job to fix, not the store's; the docs of `PagePair` and of `flashflip-embedded-storage` say so.

## Bench tests (not in CI)

Run as generic examples on real parts: first a PIC32CK, whose flash takes 32-byte writes with ECC, or 8-byte single writes with parity in its dynamic ECC mode; then others.

1. **A torn write, by reset.**
   - Arm a timer to reset the part d µs after a write starts, with d swept across the write's time.
   - On the next boot, read the word and record: the data; whether the read faulted; the controller's ECC status.
   - Write the word again, and record whether the controller refuses the write and what the word reads after.
   - This first shows whether a reset aborts a write in progress at all.
2. **A torn write, by power cut.** As step 1, cutting the supply through a switch d µs after a GPIO edge the part raises as it starts the write.
3. **An interrupted erase.** As steps 1 and 2, cutting a page erase at swept points.

The results decide two things:
- **Which flash may use `Resume::Append`.**
- **How a driver's flash read must report an uncorrectable error** on each part: which ECC mode to use, and what the error looks like (see "ECC errors on read"). On the PIC32CK, also read the boards' ECC fuse first.

## Phases

0. **Repo and API.** The workspace; `flashflip` with `PagePair`, the record format, the traits and the `testing` feature; `flashflip-embedded-storage` with `Pages`; each with its own tests; the size measurement; CI (host tests, clippy, docs, a no_std build, the oldest supported Rust, cargo-deny, REUSE).
1. **Log.** `flashflip::log`, blocking and async, `EraseFirst`, passing the full power-cut suite at every write size.
2. **Settings.** `flashflip::settings`, blocking and async, passing the suite, with the snapshot limit checked on every write.
3. **First release** of `flashflip` and `flashflip-embedded-storage`, before 2026-12-04 11:49 UTC, while the unused `flashflip-log` and `flashflip-settings` placeholders can still be deleted without conditions.
4. **Resume policy.** After the bench tests: `Resume::Append`, with read-back checking, for the flash it suits.
5. **Mapped pages.** `PagePair::mapped`, and the log's borrowing `newest_first` where pages offer it.

## Decisions

- The name is flashflip (2026-12-01).
- Its own repo. The stores are modules of `flashflip`, so what they share stays private (2026-12-01); the bridge to `embedded-storage` is a crate of its own, so its types stay out of the API (2026-12-01). The test pages are in `flashflip` behind a feature.
- Pages are two offsets within memory managed by one flash controller; two controllers are out of scope for now (2026-12-01).
- Two pages only, small data only.
- One record format and one log under both the change log and settings. Settings snapshot on every page they open: the values with the change made, then the commit (2026-12-01).
- Settings read and write each record whole through their buffer, so `N` bounds a value; a store that couldn't read every value at open makes no changes (2026-12-01).
- No traits for the stores: each has one implementation, and a low-RAM store would need another shape of trait anyway. Their methods are inherent, the async ones with an `_async` suffix, as `open_async` has. A trait can come when a second store needs one (2026-12-01).
- Open never writes, and no page holding the newest complete state is ever erased.
- A failed write flips to the other page, and read errors are taken as invalid records.
- The default resume policy is `EraseFirst`; `Append` is opt-in. `Resume` stays out of the API until `Append` exists, and the builder behind `Records` is private (2026-12-01).
- Nothing assumes the flash is memory-mapped: reads copy into a buffer the caller lends, and the log's records come back as an `Iterator` over it, the same blocking and async. Reading mapped pages in place comes after the first release (2026-12-01).
- A flash driver must return an uncorrectable ECC error from `read`, never fault.
- The record format is shaped for one record per flash word on 16- and 32-byte words.
- Public from the start, committing to `main` until the first release, then pull requests.
- 0.0.0 placeholders on crates.io for `flashflip` and `flashflip-embedded-storage`, and for `flashflip-log` and `flashflip-settings`, no longer needed and due to be deleted.

## Open questions

1. **Low-RAM settings.** A `LowRamSettings` that keeps nothing in RAM, reading by scanning the current page for a key's newest record, and snapshotting by copying each record no later one supersedes. Build it if a user needs it.
2. **CBOR values.** Values stay bytes in the format. A typed layer on top could encode them as CBOR, for self-describing values that keep reading as fields are added. minicbor, the usual `no_std` choice, is licensed BlueOak-1.0.0. Encoding and decoding one settings-like struct with it measured 8.0 KB on thumbv6m at opt-level "z", 2.7 KB of that for skipping unknown fields. Options:
   - leave encoding to the caller;
   - an optional `minicbor` feature for parts with room;
   - a minimal CBOR subset of our own (integers, byte and text strings, arrays, maps).
3. **Shrinking `N`, and a version for the values.** A program that wants a smaller `N` than an earlier version wrote with could shrink the records itself, at start-up while memory is to spare:
   - open with the smaller `N`; if a value was left unread, take the pages back, open them with a larger `N` (a second, short-lived store), let the `State` take in the old values in its new form, and write a snapshot of it; then open with the smaller `N` again.
   - Two small additions make that work: `unread()`, saying open left a value out (today only a change's `Error::Unread` says so), and `compact()`, writing a snapshot of the `State` to the other page with no change (today a flip needs a change, and a change that changes nothing writes nothing).
   - The larger `N` must still hold the longest record ever written: this moves that cost from the program's life to its start-up, it doesn't remove it.
   - A version, for a program whose values change meaning rather than length: an associated `State::VERSION` (default 0), written as the commit record's data at every snapshot, with a way to read it before replaying. The commit record is the last of a snapshot, but a scan finds it before the replay starts. A reader that doesn't know about it already skips a commit record's data, so it can come after the first release without a format change. One version per snapshot is enough, since each session's first change writes a new snapshot.
4. **Code size.** The log alone is about 3.7 KB, and settings about 3.1 KB, against a 2 KB target for the two together. Decided: release first with CI's budget set from what is measured, raised again for the settings, and shrink after the release. Places to look: `read_newest` walking the headers again for each record, and the size of the async state machines.
