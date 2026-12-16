//! Merge adjacent range files in two steps. [`CompactionPlan::merge`] reads
//! immutable source files and can run beside other cache work; only
//! [`HeaderStore::install_compaction`] changes the published manifest.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

const STAGING: &str = ".staging";
/// Groups with no more range files than this are left alone.
const FILES: usize = 16;

pub struct CompactionPlan {
    dir: PathBuf,
    staging: PathBuf,
    /// Adjacent spans to join, each with at least two files.
    runs: Vec<Vec<ManifestFile>>,
}

/// Merged files waiting to be installed. Dropping it discards them.
pub struct MergedRanges {
    dir: PathBuf,
    files: Vec<(PathBuf, Vec<ManifestFile>)>,
}

impl Drop for MergedRanges {
    fn drop(&mut self) {
        for (path, _) in &self.files {
            let _ = fs::remove_file(path);
        }
    }
}

impl CompactionPlan {
    /// Write the merged files outside the group directory, so removing the
    /// group meanwhile never races with a new file inside it.
    pub fn merge(self) -> Result<MergedRanges, Error> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        fs::create_dir_all(&self.staging)?;
        set_dir_mode(&self.staging)?;
        let mut merged = MergedRanges {
            dir: self.dir.clone(),
            files: Vec::new(),
        };
        for run in self.runs {
            let path = self.staging.join(format!(
                "{}-{}.osf",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            merged.files.push((path.clone(), run.clone()));
            let (low, high) = span(&run);
            // Keep one decoded input block and one output block in memory.
            let mut writer = OsfWriter::new(&path, low, high, DEFAULT_BLOCK)?;
            for source in &run {
                let mut write_error = None;
                let source = self.dir.join(&source.name);
                let bad = read_osf_range(&source, 0, u64::MAX, &mut |record| {
                    if write_error.is_none() {
                        write_error = writer.push(&record).err();
                    }
                })?;
                if let Some(error) = write_error {
                    return Err(error);
                }
                if !bad.is_empty() {
                    return Err(Error::Header("cannot compact damaged header blocks".into()));
                }
            }
            writer.finish()?;
        }
        Ok(merged)
    }
}

impl HeaderStore {
    /// Remove merged files left behind by an interrupted compaction.
    pub(super) fn clear_staging(&self) {
        let _ = fs::remove_dir_all(self.root.join(STAGING));
    }

    /// What to merge for a group, or `None` while it has few range files.
    pub fn plan_compaction(
        &self,
        server_id: i64,
        group: &str,
    ) -> Result<Option<CompactionPlan>, Error> {
        let dir = self.group_dir(server_id, group)?;
        let manifest = read_manifest(&dir)?;
        if manifest.files.len() <= FILES {
            return Ok(None);
        }
        // Only join adjacent spans. Joining across an unsynced hole would make
        // stored_ranges claim historical headers that were never downloaded.
        let mut runs: Vec<Vec<ManifestFile>> = Vec::new();
        for source in manifest.files {
            match runs.last_mut() {
                Some(run) if source.low <= run[run.len() - 1].high.saturating_add(1) => {
                    run.push(source);
                }
                _ => runs.push(vec![source]),
            }
        }
        runs.retain(|run| run.len() > 1);
        Ok((!runs.is_empty()).then(|| CompactionPlan {
            dir,
            staging: self.root.join(STAGING),
            runs,
        }))
    }

    /// Publish merged files in place of their sources. Files added since the
    /// plan are kept. Returns false, changing nothing, if a source is gone.
    pub fn install_compaction(&self, mut merged: MergedRanges) -> Result<bool, Error> {
        let dir = merged.dir.clone();
        let mut manifest = read_manifest(&dir)?;
        let same = |have: &ManifestFile, want: &ManifestFile| {
            have.name == want.name && have.low == want.low && have.high == want.high
        };
        let intact = merged
            .files
            .iter()
            .flat_map(|(_, run)| run)
            .all(|source| manifest.files.iter().any(|have| same(have, source)));
        if !intact {
            return Ok(false);
        }
        let mut installed = Vec::new();
        let publish = (|| {
            for (path, run) in &merged.files {
                let (low, high) = span(run);
                let name = unique_name(&dir, low, high);
                fs::rename(path, dir.join(&name))?;
                installed.push(dir.join(&name));
                let at = manifest
                    .files
                    .iter()
                    .position(|have| same(have, &run[0]))
                    .unwrap_or(manifest.files.len());
                manifest.files.insert(at, ManifestFile { name, low, high });
                manifest
                    .files
                    .retain(|have| !run.iter().any(|source| same(have, source)));
            }
            write_manifest(&dir, &manifest)
        })();
        if let Err(error) = publish {
            for path in installed {
                let _ = fs::remove_file(path);
            }
            return Err(error);
        }
        for (_, run) in merged.files.drain(..) {
            for source in run {
                let _ = fs::remove_file(dir.join(source.name));
            }
        }
        Ok(true)
    }

    /// Plan, merge and install in one call.
    pub fn compact_if_needed(&self, server_id: i64, group: &str) -> Result<bool, Error> {
        match self.plan_compaction(server_id, group)? {
            Some(plan) => self.install_compaction(plan.merge()?),
            None => Ok(false),
        }
    }
}

fn span(run: &[ManifestFile]) -> (u64, u64) {
    (run[0].low, run[run.len() - 1].high)
}
