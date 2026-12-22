# redb 2.6.4 with TrixDB's page policy

`src/` is the crates.io release except for the places below. None
changes the file format: either version reads the other's files.

1. **Leaf splits** (`tree_store/btree_base.rs`, `LeafBuilder::split_point`).
   Upstream halves every full leaf. Rows and index entries mostly arrive in key
   order, and a halved leaf that receives no more keys stays half empty, so
   stores were nearly twice the size of their data. A leaf now splits where the
   new key went in when the key ends the leaf, starts it, or ends its cluster.
   Between byte string keys the separator is the shortest that sorts between
   the pages, not a copy of the last key.
2. **File growth** (`tree_store/page_store/page_manager.rs`, `grow`). Upstream
   doubles the file until it reaches 4 GiB. Past 8 MiB it now grows by an
   eighth.

3. **Range estimates** (`table.rs`, `ReadOnlyTable::estimate_range`). New: the
   approximate number of entries between two keys from the position of each in
   the tree, for the planner.

`python.rs` and the optional `log` dependency are left out.
