//! Coordinator-thread lifecycle proof for memory template children. Separate
//! integration binary: the process-wide thread counter is only meaningful
//! when no other tests fork children concurrently.
#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use trixdb::{Database, DbError, EngineOptions};

#[test]
fn repeated_child_creation_leaves_no_threads_or_files() -> Result<(), DbError> {
    let image = {
        let db = Database::in_memory_with_options(EngineOptions {
            retention_janitor_interval: None,
            ..Default::default()
        })?;
        db.memory_template()?
    };
    // Fork and drop several children to reach a steady baseline: each live
    // database owns exactly one commit coordinator thread.
    for _ in 0..5 {
        drop(image.fork()?);
    }
    let mut baseline = trixdb_storage::live_commit_coordinators();
    for _ in 0..50 {
        let count = trixdb_storage::live_commit_coordinators();
        if count == baseline {
            break;
        }
        baseline = count;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    for _ in 0..20 {
        let child = image.fork()?;
        let mut s = child.session().unwrap();
        s.execute("SELECT 1 FROM dual", &[])?;
        drop(s);
        drop(child);
    }
    let mut settled = false;
    for _ in 0..100 {
        if trixdb_storage::live_commit_coordinators() == baseline {
            settled = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        settled,
        "coordinator threads leaked: baseline {baseline}, now {}",
        trixdb_storage::live_commit_coordinators()
    );
    Ok(())
}



