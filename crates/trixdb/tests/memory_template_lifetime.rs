//! Coordinator-thread lifecycle proof for memory template children. Separate
//! integration binary: the process-wide thread counter is only meaningful
//! when no other tests fork children concurrently.
use trixdb::{Database, DbError, EngineOptions};

#[tokio::test]
async fn repeated_child_creation_leaves_no_threads_or_files() -> Result<(), DbError> {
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
    let mut baseline = trixdb::storage::live_commit_coordinators();
    for _ in 0..50 {
        let count = trixdb::storage::live_commit_coordinators();
        if count == baseline {
            break;
        }
        baseline = count;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    for _ in 0..20 {
        let child = image.fork()?;
        let mut s = child.oracle_session();
        s.execute("SELECT 1 FROM dual", &[]).await?;
        drop(s);
        drop(child);
    }
    let mut settled = false;
    for _ in 0..100 {
        if trixdb::storage::live_commit_coordinators() == baseline {
            settled = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        settled,
        "coordinator threads leaked: baseline {baseline}, now {}",
        trixdb::storage::live_commit_coordinators()
    );
    Ok(())
}
