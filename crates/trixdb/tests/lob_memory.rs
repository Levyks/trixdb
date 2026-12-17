//! The memory a reader of large stored values needs: the value it is on and a
//! bounded read-ahead, whatever the table holds. Measured over the memory
//! backend, whose stored values are live before the read: a file adds its page
//! cache, which has a limit of its own.

use std::alloc::{GlobalAlloc, Layout, System};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};

use trixdb::{CursorCell, Database, FetchLimits, SessionConfig, Value};

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is forwarded unchanged to the system allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MIB: usize = 1 << 20;
const ROWS: usize = 24;
const VALUE: usize = 4 * MIB;

/// Bytes allocated at the peak of `run` above those live before it.
fn peak(run: impl FnOnce()) -> usize {
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    run();
    PEAK.load(Ordering::Relaxed) - before
}

/// One test, so that nothing else allocates while it measures.
#[test]
fn reading_large_values_keeps_one_row_in_memory() {
    let body = |row: usize| -> Vec<u8> { (0..VALUE).map(|at| (at * 31 + row) as u8).collect() };
    let db = Database::in_memory().unwrap();
    let mut s = db.session_with(SessionConfig::mysql()).unwrap();
    s.execute(
        "CREATE TABLE l (id INT PRIMARY KEY, grp INT, b LONGBLOB)",
        &[],
    )
    .unwrap();
    s.execute("CREATE INDEX l_grp ON l (grp)", &[]).unwrap();
    for row in 0..ROWS {
        let binds = [Value::Int64(row as i64), Value::Bytes(body(row))];
        s.execute("INSERT INTO l VALUES (?, 1, ?)", &binds).unwrap();
    }
    for sql in [
        "SELECT b FROM l WHERE id >= 0",
        "SELECT b FROM l WHERE grp = 1",
        "SELECT b FROM l WHERE id >= 0 ORDER BY id DESC",
    ] {
        let descending = sql.ends_with("DESC");
        let used = peak(|| {
            let mut cursor = s.query(sql, &[]).unwrap();
            let limits = FetchLimits::new(NonZeroUsize::new(512).unwrap(), 64 * 1024);
            let mut seen = 0;
            loop {
                let batch = cursor.fetch_with_lobs(limits, 4096).unwrap();
                for cells in &batch.rows {
                    let CursorCell::Lob { id, length, .. } = cells[0] else {
                        panic!("{sql}: the value should be a handle");
                    };
                    assert_eq!(length as usize, VALUE);
                    let row = if descending { ROWS - 1 - seen } else { seen };
                    let mut at = 0;
                    while at < length {
                        let part = cursor.read_lob(id, at, 64 * 1024).unwrap();
                        assert_eq!(part[0], (at as usize * 31 + row) as u8);
                        at += part.len() as u64;
                    }
                    seen += 1;
                }
                if batch.eof {
                    break;
                }
            }
            assert_eq!(seen, ROWS);
        });
        // The row being read, the one read ahead and the one the previous
        // batch still owned.
        assert!(
            used < 3 * VALUE + 2 * MIB,
            "{sql}: {} MiB for a table of {} MiB",
            used / MIB,
            ROWS * VALUE / MIB
        );
    }
    // A single value costs itself once.
    let used = peak(|| {
        let mut cursor = s.query("SELECT b FROM l WHERE id + 0 = 3", &[]).unwrap();
        let limits = FetchLimits::new(NonZeroUsize::MIN, 1024);
        cursor.fetch_with_lobs(limits, 4096).unwrap();
    });
    assert!(used < 2 * VALUE, "{} MiB", used / MIB);
}
