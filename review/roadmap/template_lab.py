"""F1 feasibility experiment on f29545a. Changes only an ignored staged copy."""
from pathlib import Path
import re
import sys

here = Path(__file__).resolve().parent
sys.path.insert(0, str(here.parent))
from probes import cargo, stage

if not (here / "01-fixtures.md").is_file():
    sys.exit("This experiment requires the original fixture design. Use the complete tree at a7c570c.")

lab = stage("review-template-")
storage = lab / "crates/trixdb-storage/src"
facade = lab / "crates/trixdb"
doc = (here / "01-fixtures.md").read_text(encoding="utf8")
_, api, example = re.findall(r"```rust\n(.*?)\n```", doc.split("## M1")[0], re.S)


def insert_after(path, needle, addition):
    src = path.read_text(encoding="utf8")
    if src.count(needle) != 1:
        raise RuntimeError(f"Reviewed revision required: {path.name}, {needle}")
    path.write_text(src.replace(needle, needle + addition), encoding="utf8")


insert_after(storage / "lib.rs", "pub use kv::{", "\n    MemoryImage,")
insert_after(storage / "kv.rs", "pub trait OrderedKv: Send + Sync + 'static {", """
    fn memory_image(&self) -> Result<MemoryImage, DbError> {
        Err(DbError::Unsupported("memory templates require InMemoryKv".into()))
    }
""")
insert_after(storage / "kv.rs", "type MemoryPartitions = BTreeMap<PartitionId, SharedMemoryPartition>;", """
#[derive(Clone)]
pub struct MemoryImage(Arc<MemoryPartitions>);
impl MemoryImage {
    pub fn open_storage(&self) -> Result<crate::Storage, DbError> {
        let kv = InMemoryKv { partitions: Arc::new(RwLock::new((*self.0).clone())) };
        crate::Storage::new(Arc::new(kv))
    }
}
""")
insert_after(storage / "kv.rs", "impl OrderedKv for InMemoryKv {", """
    fn memory_image(&self) -> Result<MemoryImage, DbError> {
        let guard = self.partitions.read().unwrap_or_else(|e| e.into_inner());
        Ok(MemoryImage(Arc::new(guard.clone())))
    }
""")
insert_after(storage / "txn.rs", "impl Storage {", """
    pub fn memory_image(&self) -> Result<crate::MemoryImage, DbError> {
        self.inner.kv.memory_image()
    }
""")
with (facade / "src/lib.rs").open("a", encoding="utf8") as f:
    f.write("\n" + api + "\n")
tests = (here / "template_contract.rs").read_text(encoding="utf8")
tests += "\nmod example {\n" + example + "\n}\n"
(facade / "tests/template_contract.rs").write_text(tests, encoding="utf8")
log = cargo(lab, "template", lab, ["test", "--locked", "-p", "trixdb",
                                   "--test", "template_contract"], timeout=600)
print(log.read_text(encoding="utf8", errors="replace").split("Running ")[-1])
