# flashflip

Small data kept in two pages of NOR flash, safe across a power cut at any point, never writing a flash word twice between erases: a change log, and settings whose live values are the caller's own state in RAM, each blocking and async, `no_std`, with no allocator; the pages' contract (`PagePair`) they're kept in; and the record format. `flashflip-embedded-storage` puts the two pages on any NOR flash that implements `embedded-storage`.

With the `testing` feature it also has two pages of NOR flash in RAM that refuse a second write to any word between erases, as flash with ECC does, and can cut the power at any write or erase, leaving the word it was writing torn in one of several ways. A driver cuts the power at every step of a change, so a store can be tested against each.

See the [repository](https://github.com/aeolionics-rs/flashflip) for the plan.

## Licence

MIT or Apache-2.0, at your option.
