# flashflip

Small data kept in two pages of NOR flash, safe across a power cut at any point, never writing a flash word twice between erases.

- **`flashflip`**: the stores and what they share.
  - A change log: records appended over time and read back newest first.
  - Settings: a small key-value store whose live values are the caller's own state in RAM.
  - `PagePair`, the two pages a store keeps its data in; the record format; and, with the `testing` feature, two pages of RAM flash that refuse a second write to a word and can cut the power at any write or erase.
- **`flashflip-embedded-storage`**: the two pages on any NOR flash that implements `embedded-storage` or `embedded-storage-async`.

Every store comes blocking and async, `no_std`, with no allocator. `flashflip` itself has no dependencies.

## What it survives

- A write the power cut short, leaving a word in any state, including one that reads as erased although the flash counts it as written.
- Flash that refuses a second write to a word between erases, as flash with ECC does.
- An erase the power cut short, leaving any mix of old and erased bits.
- A read that fails, as one of a torn word may with ECC.

A power cut costs at most the change being written.

## Status

0.1.0 is the first release: the change log and settings, with resuming after a reboot always on a freshly erased page. What comes next, and why the design is as it is, is in [PLAN.md](PLAN.md).

## Licence

MIT or Apache-2.0, at your option.
