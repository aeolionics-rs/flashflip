# flashflip: plan

Small data kept in two pages of NOR flash, safe across a power cut at any point. Two pages, because there must be somewhere to keep the data while the other page is erased.

## Scope

In scope:
- **A change log.** A sequence of events appended over time and read back newest first. A reader replays them to decide something; for example, a bootloader working out which image to start.
- **Settings.** A small key-value store that is read at random and changed now and then: a device's address, its configuration records. The live values are kept in RAM, rebuilt at open from the log.

Out of scope: file systems, large key-value stores across many pages, wear levelling over more than two pages, data larger than about half a page.

## What it must survive

1. **A torn write.** A write the power cut short can leave a word in any state:
   - unchanged, reading as erased, while the hardware counts it as written;
   - some of its bits programmed;
   - wholly written.
2. **Write-once words.** On flash with ECC, each word takes one write between erases, and a second write is refused. `embedded-storage`'s `NorFlash::write` forbids a second write on every flash; only `MultiwriteNorFlash` allows one. So "this word reads 0xFF, so it's free" is never safe to assume.
3. **An interrupted erase.** It can leave the page holding any mix of old bits and erased bits. An erase does not run in address order.
4. **A read error.** Reading a torn word may report an uncorrectable ECC error instead of returning data. The record is then taken as invalid, not the whole store.

What a power cut may cost: **at most the change being written.** No window may lose more. In particular:
- open never writes;
- an erase never touches the page holding the newest complete state.

## Crates

One workspace, all `no_std`, MIT OR Apache-2.0.

| Crate | What it holds |
|---|---|
| `flashflip` | The shared API: the two pages, the record format, the traits (`Log`, `Settings`, `State`), the resume policy, the CRC. No `alloc`. Behind its `testing` feature, the test flash and the power-cut driver (see "Tests"). |
| `flashflip-log` | The change log. |
| `flashflip-settings` | `Settings`, on the log. |

Each implementation comes in two forms:
- **blocking**, on `embedded-storage`;
- **async**, on `embedded-storage-async`, so that an erase (some tens of milliseconds) waits without blocking.

The two forms share the record format and the logic that decides where things go. Neither form owns anything the other doesn't.

## The pages

`Pages<A, B>` is two pages, each on its own flash: `A` and `B` are each a `NorFlash` with an offset that starts an erase unit. They may be:
- one controller, two offsets (`A` and `B` the same type, two handles to it, or one shared through a borrow);
- two banks or regions of one part;
- two controllers: internal flash and an external SPI NOR, say.

Rules for the two pages:
- **Size:** the store uses the smaller page's size.
- **Write size:** records are padded to the larger of the two write sizes, so a record written to either page fills whole words of both. Write sizes are powers of two.
- **Which page is current** comes from the records in it, never from where the page is. That keeps the store indifferent to a bank swap that changes where the two pages appear.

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

## Change log (`flashflip-log`)

- `append(data)` adds a record. When the current page is full, the other page is erased and the record goes there. Nothing is copied.
- `newest_first()` yields the records back from the newest, through the current page and then the older one. It stops at the first gap in the sequence numbers. A gap means records an erase cut short; they aren't read.
  - Records are read forward, so newest-first needs either a small stack of record offsets, or a rescan per record. A page holds at most a few hundred records, so a rescan is acceptable on memory-mapped flash. The user chooses with a const generic: how many offsets to keep, 0 to rescan.
- History kept: at least the current page, and up to a page more.
- The log keeps no snapshot. A user that needs a fact to outlive a page appends it again.

## Settings (`flashflip-settings`)

`Settings` is a log plus one rule: **every page starts with a complete snapshot.** A page that is opened, either at a flip or by `EraseFirst`, is filled like this:

1. a data record for every live key (removed keys left out);
2. a commit record;
3. the change that caused the flip.

A page without a commit record is ignored at open, so a cut anywhere in steps 1 and 2 leaves the other page in charge, and it still holds the full state. After the snapshot, a change appends one record: data for a set, remove for a delete.

At open, the state is the newest committed page: its snapshot, then each change after the commit, in order.

A `set` is refused if the snapshot plus the new record would not fit in a page. The live data must fit in one page with room left for changes. That is the "small data" limit, checked on every write rather than discovered at a flip.

The live values are the caller's own state, not a map of the store's:

```rust
pub trait State {
    /// A value read back, at open or after a change: `None` for a removed key.
    fn apply(&mut self, key: u16, value: Option<&[u8]>);
    /// Every live key and its value, for a snapshot.
    fn for_each(&self, f: impl FnMut(u16, &[u8]));
}
```

- `open` replays the committed page into the caller's `S`.
- `set(key, value)` and `remove(key)` append one record, then apply it.
- A flip snapshots from `S`.

The caller keeps its typed struct and its own encoding of each key's value. The store sees bytes.

## Size and RAM

- Target: `flashflip-log` plus `Settings`, both async, in **2 KB or less** on thumbv6m at opt-level "z". A single-record prototype of this design measured 1.5 KB in the same setup.
- Measure it in CI with a build over an extern flash, so a change that grows it shows up.
- RAM: one record buffer (the largest record, rounded up to a word), which can be the caller's, and a few words of cursor.
- No `core::fmt` reachable from the crates' code, including from `unwrap` and `assert`: they return errors instead.

## Tests

The test flash and driver live in `flashflip` behind the `testing` feature (which takes `std`). The implementation crates take `flashflip` with that feature as a dev-dependency. Users can test their own code on the same flash.

The test flash implements `NorFlash` and its async twin:

- **Second writes.** A second write to any word between erases is refused and counted as a violation. A word counts as written once a write starts on it, however it reads afterwards. Every test asserts that no violation happened.
- **Cut writes.** In a cut write, the words before the cut land, the words after it don't, and the cut word is torn one of four ways:
  - **nothing:** it reads erased, but counts as written;
  - **half:** half its bytes land;
  - **bits:** a random half of its zero bits land;
  - **whole:** the word lands.
- **Cut erases.** Random programmed bits go back to 1, and every word that held anything stays unwritable until a full erase.
- **Read errors.** Optionally, a read of a torn or weakly erased word returns an error.
- **Geometries:** write sizes of 2, 4, 8, 16 and 32 bytes; pages of 2 and 4 KB; the two pages on one flash and on two.

The driver makes many changes, enough for several flips and for the sequence numbers to wrap. Before each change it cuts the power at every write and erase, once with each tear, and then checks:
- the store opens;
- it holds the state from before the change, or the state after it;
- it takes the change again;
- no word was written twice.

For the first changes it also cuts a second time, at every step of that recovery. Both resume policies are tested; `Append` runs only against flash models that say they allow it.

Unit tests cover the format: a torn record at every byte, a CRC that fails, serial-number order across the wrap.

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
- **How a HAL's flash read must report an uncorrectable error:** as `Err`, never as a fault. On the PIC32CK, the "dynamic without bus error" ECC mode sets a flag instead of faulting (data sheet DS60001795, section 31.3.12.1.5), so a HAL can check the flag after a read.

## Phases

0. **Repo and API.** The workspace; `flashflip` with `Pages`, the record format, the traits and the `testing` feature, with its own tests; the size measurement; CI (host tests, clippy, cargo-deny, REUSE).
1. **Log.** `flashflip-log`, blocking and async, `EraseFirst`, passing the full power-cut suite at every write size.
2. **Settings.** `Settings`, blocking and async, passing the suite, with the snapshot limit checked on every write.
3. **First release** of the three crates.
4. **Resume policy.** After the bench tests: `Resume::Append`, with read-back checking, for the flash it suits.

## Decisions

- The name is flashflip (2026-12-01).
- Its own repo of separate crates on a shared API crate, with the test flash in the API crate behind a feature.
- Two pages only, small data only.
- One record format and one log under both the change log and settings. Settings snapshot on every page they open.
- Open never writes, and no page holding the newest complete state is ever erased.
- A failed write flips to the other page, and read errors are taken as invalid records.
- The default resume policy is `EraseFirst`; `Append` is opt-in.
- The record format is shaped for one record per flash word on 16- and 32-byte words.
- Public from the start, committing to `main` until the first release, then pull requests.
- 0.0.0 placeholders for the three crates on crates.io.

## Open questions

1. **Low-RAM settings.** A `LowRamSettings` that keeps nothing in RAM, reading by scanning the current page for a key's newest record, and snapshotting by copying each record no later one supersedes. Build it if a user needs it.
2. **CBOR values.** Values stay bytes in the format. A typed layer on top could encode them as CBOR, for self-describing values that keep reading as fields are added. minicbor, the usual `no_std` choice, is licensed BlueOak-1.0.0. Encoding and decoding one settings-like struct with it measured 8.0 KB on thumbv6m at opt-level "z", 2.7 KB of that for skipping unknown fields. Options:
   - leave encoding to the caller;
   - an optional `minicbor` feature for parts with room;
   - a minimal CBOR subset of our own (integers, byte and text strings, arrays, maps).
