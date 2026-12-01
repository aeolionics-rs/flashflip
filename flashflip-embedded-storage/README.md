# flashflip-embedded-storage

flashflip's two pages on any NOR flash that implements `embedded-storage` (blocking) or `embedded-storage-async`: `Pages`, two pages at two offsets within memory managed by one flash controller.

The crate docs say where to put the pages: reserved for the store, at the same offset in each panel on parts whose panels can swap, and through `&mut` or a partition when other services use the rest of the flash.

See the [repository](https://github.com/aeolionics-rs/flashflip) for flashflip itself.

## Licence

MIT or Apache-2.0, at your option.
