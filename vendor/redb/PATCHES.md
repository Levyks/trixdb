# redb 5.0.1 with fuller leaves

`src/` is the crates.io release except for `tree_store/btree_base.rs` and
`tree_store/btree_mutator.rs`. The API and the file format are unchanged, so
TrixDB also builds and runs on the published crate, with larger files.

Upstream halves a full leaf, except when a key arrives past the end of its
table. A store keeps every table and index in one `redb` table, so rows and
index entries that arrive in order do so in the middle of it, and an even split
strands half of each leaf they leave behind. A leaf is now left full at the end
of any such run, recognized by a new key that shares a longer prefix with the
keys before it than with the next one.

Drop this copy once a `redb` release has the change. The optional `log` and
`uuid` dependencies are left out.
