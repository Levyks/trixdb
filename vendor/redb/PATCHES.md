# redb 5.0.1 with smaller files

`src/` is the crates.io release except for the two changes below. The API and
the file format are unchanged, so TrixDB also builds and runs on the published
crate, with larger files.

1. **Fuller leaves** (`tree_store/btree_base.rs`, `tree_store/btree_mutator.rs`).
   Upstream halves a full leaf, except when a key arrives past the end of its
   table. A store keeps every table and index in one `redb` table, so rows and
   index entries that arrive in order do so in the middle of it, and an even
   split strands half of each leaf they leave behind. A leaf is now left full at
   the end of any such run, recognized by a new key that shares a longer prefix
   with the keys before it than with the next one.
2. **Lowest free page first** (`tree_store/page_store/page_manager.rs`,
   `tree_store/page_store/buddy_allocator.rs`). Upstream takes the smallest free
   block that fits. Those are at the end of a file that has just doubled, and one
   page in use there keeps the rest from being trimmed when the file closes, so
   updates left files at twice their size.

Drop this copy once a `redb` release has both. The optional `log` and `uuid`
dependencies are left out.
