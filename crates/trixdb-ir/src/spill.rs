//! Spill configuration value shared by the IR, executor and engine.

use std::path::PathBuf;

/// How one spill-enabled statement uses private files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpillPolicy {
    /// Root directory under which each statement creates a private directory.
    pub directory: PathBuf,
    /// Maximum bytes in one run file, including record framing.
    pub max_file_bytes: u64,
    /// Maximum bytes across all live spill files of one statement.
    pub max_total_bytes: u64,
    /// Maximum live spill files of one statement.
    pub max_files: usize,
    /// Maximum runs merged at once (bounded fan-in).
    pub merge_fan_in: usize,
}

impl SpillPolicy {
    /// Defaults: 64 MiB per run, 1 GiB per statement, 256 live files and
    /// fan-in 16, rooted at `directory`.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            max_file_bytes: 64 * 1024 * 1024,
            max_total_bytes: 1024 * 1024 * 1024,
            max_files: 256,
            merge_fan_in: 16,
        }
    }

    /// Reject policies that cannot make progress.
    pub fn validate(&self) -> Result<(), String> {
        if self.directory.as_os_str().is_empty() {
            return Err("spill directory must not be empty".into());
        }
        if self.max_file_bytes == 0 {
            return Err("spill max_file_bytes must be nonzero".into());
        }
        if self.max_total_bytes == 0 {
            return Err("spill max_total_bytes must be nonzero".into());
        }
        if self.max_files == 0 {
            return Err("spill max_files must be nonzero".into());
        }
        if self.merge_fan_in < 2 {
            return Err("spill merge_fan_in must be at least 2".into());
        }
        Ok(())
    }
}
