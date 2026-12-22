# redb 5.0.1 with smaller files and range estimates

`src/` is the crates.io release except for the three changes below. The file
format is unchanged and TrixDB does without the one new method where it is
missing, so it also builds and runs on the published crate, with larger files
and, until statistics are gathered, worse join plans over large tables.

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
   updates left files at up to twice the size they needed.
3. **Range estimates** (`table.rs`, `ReadOnlyTable::estimate_range`, and
   `tree_store/btree.rs`, `rank`). New: about how many entries lie between two
   keys, from the position of each in the tree, for the planner. Upstream only
   knows the size of a whole table, and a store keeps everything in one.

Drop this copy once a `redb` release has them all. The optional `log` and `uuid`
dependencies are left out.
