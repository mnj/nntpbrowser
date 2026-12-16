//! Bounded queue reads and batched writes for the download scheduler.
//!
//! A scheduler pass reads only jobs that can still run and only as many
//! pending segments as it can hand to connections. Each scheduled batch and
//! each completed pipeline window is one transaction.

use super::queue::{job_from_row, segment_from_row};
use super::*;
use std::collections::BTreeMap;

/// Catalog effect of one finished segment transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferOutcome {
    /// A stale or interrupted transfer; the segment may be fetched again.
    Requeued,
    Missing,
    Failed,
    /// The payload is on disk. `bounds` holds decoded offsets when the
    /// encoding carries them; `bytes` advances the job's progress.
    Written {
        server_id: Option<i64>,
        bounds: Option<(i64, i64)>,
        bytes: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferResult {
    pub job_id: i64,
    pub segment_id: i64,
    pub outcome: TransferOutcome,
}

impl Catalog {
    /// Jobs the scheduler may still drive, in queue order after `after_id`.
    /// Finished, failed, cancelled and paused history is never read.
    pub fn active_jobs_after(&self, after_id: i64, limit: usize) -> Result<Vec<JobRow>, Error> {
        let conn = self.lock();
        let mut stmt = conn.prepare_cached(ACTIVE_JOBS_SQL)?;
        let rows = stmt.query_map(params![after_id, sql_limit(limit)], job_from_row)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
    }

    /// The next pending segments of a job in `(filename, part)` order.
    pub fn pending_segments(&self, job_id: i64, limit: usize) -> Result<Vec<SegmentRow>, Error> {
        let conn = self.lock();
        let mut stmt = conn.prepare_cached(PENDING_SEGMENTS_SQL)?;
        let rows = stmt.query_map(params![job_id, sql_limit(limit)], segment_from_row)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
    }

    /// Completion test: whether any segment still waits for a transfer.
    pub fn has_pending_segments(&self, job_id: i64) -> Result<bool, Error> {
        self.lock()
            .prepare_cached(HAS_PENDING_SQL)?
            .query_row([job_id], |row| row.get(0))
            .map_err(Error::from)
    }

    pub fn segment_count(&self, job_id: i64) -> Result<usize, Error> {
        let count: i64 = self
            .lock()
            .prepare_cached("SELECT COUNT(*) FROM segment WHERE job_id=?1")?
            .query_row([job_id], |row| row.get(0))?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// Whether `filename` in this job is split across more than one segment.
    pub fn file_has_multiple_segments(&self, job_id: i64, filename: &str) -> Result<bool, Error> {
        let found: i64 = self
            .lock()
            .prepare_cached(
                "SELECT COUNT(*) FROM
                 (SELECT 1 FROM segment WHERE job_id=?1 AND filename=?2 LIMIT 2)",
            )?
            .query_row(params![job_id, filename], |row| row.get(0))?;
        Ok(found > 1)
    }

    /// Make every failed or missing segment of a job fetchable again, in one
    /// commit. Returns the number of segments requeued.
    pub fn retry_unfinished_segments(&self, job_id: i64) -> Result<usize, Error> {
        Ok(self.lock().execute(
            "UPDATE segment SET state='pending'
             WHERE job_id=?1 AND state IN ('failed','missing')",
            [job_id],
        )?)
    }

    /// Bytes of `filename` already written by segments other than `segment_id`.
    pub fn written_file_bytes(
        &self,
        job_id: i64,
        filename: &str,
        segment_id: i64,
    ) -> Result<u64, Error> {
        let conn = self.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT begin, end FROM segment
             WHERE job_id=?1 AND state='written' AND filename=?2 AND id<>?3",
        )?;
        let rows = stmt.query_map(params![job_id, filename, segment_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut total = 0u64;
        for row in rows {
            let (begin, end) = row?;
            total = total.saturating_add(end.saturating_sub(begin).max(0) as u64);
        }
        Ok(total)
    }

    /// Mark the segments of newly issued pipeline windows as in flight and,
    /// when it changes, the job's state. Nothing is marked if any step fails.
    pub fn begin_transfers(
        &self,
        job_id: i64,
        segment_ids: &[i64],
        job_state: Option<&str>,
    ) -> Result<(), Error> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        {
            let mut mark = tx.prepare_cached("UPDATE segment SET state='fetching' WHERE id=?1")?;
            for id in segment_ids {
                mark.execute([id])?;
            }
        }
        if let Some(state) = job_state {
            tx.execute(
                "UPDATE job SET state=?1, error=NULL WHERE id=?2",
                params![state, job_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Record a completed pipeline window atomically: decoded bounds, segment
    /// states and per-job progress. Callers write payload bytes to disk first,
    /// so a segment is never marked written ahead of its data.
    pub fn apply_transfer_results(&self, results: &[TransferResult]) -> Result<(), Error> {
        if results.is_empty() {
            return Ok(());
        }
        let mut progress = BTreeMap::<i64, i64>::new();
        for result in results {
            if let TransferOutcome::Written { bounds, bytes, .. } = &result.outcome {
                if *bytes < 0 || bounds.is_some_and(|(begin, end)| begin < 0 || end < begin) {
                    return Err(Error::Header("invalid decoded segment bounds".into()));
                }
                let total = progress.entry(result.job_id).or_default();
                *total = total.saturating_add(*bytes);
            }
        }
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        {
            let mut set_bounds =
                tx.prepare_cached("UPDATE segment SET begin=?1, end=?2 WHERE id=?3")?;
            let mut set_state = tx.prepare_cached(
                "UPDATE segment SET state=?1, server_id=COALESCE(?2, server_id) WHERE id=?3",
            )?;
            for result in results {
                let (state, server_id) = match &result.outcome {
                    TransferOutcome::Requeued => ("pending", None),
                    TransferOutcome::Missing => ("missing", None),
                    TransferOutcome::Failed => ("failed", None),
                    TransferOutcome::Written {
                        server_id, bounds, ..
                    } => {
                        if let Some((begin, end)) = bounds {
                            set_bounds.execute(params![begin, end, result.segment_id])?;
                        }
                        ("written", *server_id)
                    }
                };
                set_state.execute(params![state, server_id, result.segment_id])?;
            }
            let mut read_progress =
                tx.prepare_cached("SELECT bytes_done, bytes_total FROM job WHERE id=?1")?;
            let mut set_progress =
                tx.prepare_cached("UPDATE job SET bytes_done=?1, bytes_total=?2 WHERE id=?3")?;
            for (job_id, bytes) in progress.into_iter().filter(|(_, bytes)| *bytes > 0) {
                let current: Option<(i64, i64)> = read_progress
                    .query_row([job_id], |row| Ok((row.get(0)?, row.get(1)?)))
                    .optional()?;
                if let Some((done, total)) = current {
                    let done = done.saturating_add(bytes);
                    let total = if done < total {
                        total
                    } else {
                        reestimated_total(&tx, job_id, done)?
                    };
                    set_progress.execute(params![done, total, job_id])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}

/// The header-derived total was unknown or too small. While parts remain
/// unwritten the total stays above `done`, so progress never reads as complete
/// during a transfer. Runs only once the estimate is exhausted.
fn reestimated_total(conn: &Connection, job_id: i64, done: i64) -> Result<i64, Error> {
    let (unwritten, known_bytes, unknown, written): (i64, i64, i64, i64) = conn
        .prepare_cached(
            "SELECT
                COALESCE(SUM(state!='written'), 0),
                COALESCE(SUM(CASE WHEN state!='written' AND end>begin THEN end-begin ELSE 0 END), 0),
                COALESCE(SUM(state!='written' AND end<=begin), 0),
                COALESCE(SUM(state='written'), 0)
             FROM segment WHERE job_id=?1",
        )?
        .query_row([job_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
    if unwritten <= 0 {
        return Ok(done);
    }
    let average = (done / written.max(1)).max(1);
    let remaining = known_bytes.saturating_add(unknown.saturating_mul(average));
    Ok(done.saturating_add(remaining.max(unwritten)))
}

fn sql_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

// The state filter repeats the `job_active` partial-index predicate verbatim;
// SQLite only uses a partial index when the query implies its WHERE clause.
pub(super) const ACTIVE_JOBS_SQL: &str =
    "SELECT id, post_id, name, dest_dir, dest_path, state, bytes_done, bytes_total, error, password
     FROM job
     WHERE state NOT IN ('done','cancelled','failed','paused') AND id>?1
     ORDER BY id LIMIT ?2";

pub(super) const PENDING_SEGMENTS_SQL: &str =
    "SELECT id, job_id, filename, part, message_id, begin, end, article, state, server_id
     FROM segment WHERE job_id=?1 AND state='pending'
     ORDER BY filename, part LIMIT ?2";

pub(super) const HAS_PENDING_SQL: &str =
    "SELECT EXISTS(SELECT 1 FROM segment WHERE job_id=?1 AND state='pending')";
