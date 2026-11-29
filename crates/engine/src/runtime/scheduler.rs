//! Concurrent FIFO pipeline windows; only this worker mutates files/catalog.
//!
//! A pass costs what it can schedule: it pages through runnable jobs only,
//! stops once every connection has a window, and reads no more pending
//! segments than those windows can carry.

use super::Worker;
use nntp::Pool;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::{sync::Arc, time::Duration};
use store::JobRow;

mod apply;
mod fetch;

pub(super) use fetch::WindowResult;
use fetch::{fetch_window, Transfer};

/// Runnable jobs read per catalog query while capacity remains.
const JOB_PAGE: usize = 32;
/// Estimated encoded bytes one pipeline window may hold.
const WINDOW_BUDGET: usize = 8 * 1024 * 1024;
/// Concurrent transfers allowed for legacy size-limited media jobs.
const MEDIA_FLIGHTS: usize = 4;
const PASS_INTERVAL: Duration = Duration::from_millis(40);

/// Scheduler bookkeeping that outlives a pass.
#[derive(Default)]
pub(super) struct Schedule {
    /// Jobs to test for completion even while every connection is busy: their
    /// last in-flight transfer settled, or they were resumed.
    pub(super) settled: BTreeSet<i64>,
    /// Segment totals for the window-size estimate of jobs being fetched.
    segment_totals: HashMap<i64, usize>,
}

#[derive(Default)]
struct Pass {
    worked: bool,
    /// A job row changed state; publish the queue without waiting.
    announce: bool,
    /// A finalization awaited and polled controls; later snapshots may be old.
    stale: bool,
    visited: HashSet<i64>,
}

fn runnable(state: &str) -> bool {
    !matches!(state, "done" | "cancelled" | "failed" | "paused")
}

fn unsafe_filename(name: &str) -> bool {
    name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\', ':'])
}

impl Worker {
    pub(super) async fn drive_downloads(&mut self) -> bool {
        self.poll_controls();
        self.flush_job_progress();
        let (pools, capacity) = self.transfer_pools().await;
        let mut pass = Pass::default();
        // Manual downloads run before size-limited media jobs of any age.
        let mut media = Vec::new();
        let mut cursor = i64::MIN;
        'queue: while self.transfers.len() < capacity {
            let Ok(page) = self.catalog.active_jobs_after(cursor, JOB_PAGE) else {
                break;
            };
            let Some(last) = page.last() else {
                break;
            };
            cursor = last.id;
            let more = page.len() == JOB_PAGE;
            for job in page {
                if self.media_job_limit(&job).is_some() {
                    media.push(job);
                    continue;
                }
                if self.transfers.len() >= capacity {
                    break 'queue;
                }
                self.schedule_job(job, &pools, capacity, &mut pass).await;
            }
            if !more {
                break;
            }
        }
        for job in media {
            if self.transfers.len() >= capacity {
                break;
            }
            self.schedule_job(job, &pools, capacity, &mut pass).await;
        }
        self.finish_settled(&mut pass).await;
        if pass.announce {
            self.emit_jobs();
        }
        if self.transfers.is_empty() {
            return pass.worked;
        }
        let mut completed = tokio::select! {
            result = self.transfers.join_next() => result,
            _ = tokio::time::sleep(PASS_INTERVAL) => return true,
        };
        self.poll_controls();
        // Apply every window that is already finished, one transaction each.
        while let Some(result) = completed {
            match result {
                Ok(window) => self.apply_window(window.0),
                Err(error) => {
                    self.abort_transfers(&error.to_string());
                    break;
                }
            }
            completed = self.transfers.try_join_next();
        }
        true
    }

    /// After a restart any runnable job may already be fully transferred.
    /// Test each once so finalization does not wait behind earlier downloads.
    pub(super) fn check_runnable_jobs_for_completion(&mut self) {
        let mut cursor = i64::MIN;
        while let Ok(page) = self.catalog.active_jobs_after(cursor, JOB_PAGE) {
            let Some(last) = page.last() else {
                break;
            };
            cursor = last.id;
            self.schedule.settled.extend(page.iter().map(|job| job.id));
            if page.len() < JOB_PAGE {
                break;
            }
        }
    }

    async fn transfer_pools(&mut self) -> (Vec<Arc<Pool>>, usize) {
        let mut servers = self.catalog.list_servers().unwrap_or_default();
        servers.retain(|server| server.enabled);
        servers.sort_by_key(|server| (server.fill, server.priority));
        for server in &servers {
            self.ensure_pool(server).await;
        }
        let capacity = servers
            .iter()
            .fold(0usize, |sum, server| {
                sum.saturating_add(server.max_connections.clamp(1, 128) as usize)
            })
            .clamp(1, 64);
        let pools = servers
            .iter()
            .filter_map(|server| self.pools.get(&server.id).cloned())
            .collect();
        (pools, capacity)
    }

    /// Issue as many windows as free connections allow for one job, or
    /// finalize it when nothing is pending or in flight.
    async fn schedule_job(
        &mut self,
        job: JobRow,
        pools: &[Arc<Pool>],
        capacity: usize,
        pass: &mut Pass,
    ) {
        let job = if pass.stale {
            match self.catalog.job_by_id(job.id) {
                Ok(Some(current)) if runnable(&current.state) => current,
                _ => return,
            }
        } else {
            job
        };
        pass.visited.insert(job.id);
        if let Err(error) = self.initialize_recovery(&job) {
            self.fail_job(job.id, error);
            return;
        }
        let media_limit = self.media_job_limit(&job);
        let available = capacity.saturating_sub(self.transfers.len());
        let max_depth = if media_limit.is_some() {
            1
        } else {
            let total = match self.segment_total(&job) {
                Ok(total) => total,
                Err(error) => {
                    self.fail_job(job.id, error);
                    return;
                }
            };
            let estimate = if job.bytes_total > 0 {
                (job.bytes_total as usize).div_ceil(total.max(1)).max(1)
            } else {
                1024 * 1024
            };
            let configured = pools.first().map(|pool| pool.pipeline_depth()).unwrap_or(1);
            configured.min((WINDOW_BUDGET / estimate).max(1)).max(1)
        };
        let mut wanted = available.saturating_mul(max_depth);
        if media_limit.is_some() {
            wanted = wanted.min(MEDIA_FLIGHTS.saturating_sub(self.media_flights()));
        }
        let has_flights = self.in_flight.values().any(|(id, _)| *id == job.id);
        // Stale replies for a reused row ID may still be in flight; read enough
        // rows that skipping them cannot hide schedulable work.
        let fetch = wanted.max(1).saturating_add(self.in_flight.len());
        let mut pending = match self.catalog.pending_segments(job.id, fetch) {
            Ok(pending) => pending,
            Err(error) => {
                self.fail_job(job.id, error.to_string());
                return;
            }
        };
        pending.retain(|part| !self.in_flight.contains_key(&part.id));
        if pending.is_empty() {
            if !has_flights {
                self.complete_job(&job, pass).await;
            }
            return;
        }
        pending.truncate(wanted);
        if pending.is_empty() {
            return;
        }
        if pending.iter().any(|part| unsafe_filename(&part.filename)) {
            self.fail_job(job.id, "download filename is invalid".into());
            return;
        }
        // Small queues spread across connections before windows deepen.
        let depth = max_depth.min(pending.len().div_ceil(available)).max(1);
        let generation = *self.transfer_generation.get(&job.id).unwrap_or(&0);
        let limit = media_limit
            .map(|cap| (cap * 2 + 65_536) as usize)
            .unwrap_or(usize::MAX);
        let mut windows = Vec::new();
        let mut ids = Vec::with_capacity(pending.len());
        let mut pending = pending.into_iter().peekable();
        while pending.peek().is_some() && windows.len() < available {
            let window = pending
                .by_ref()
                .take(depth)
                .map(|segment| {
                    let cached = media_limit.and(job.post_id).and_then(|post_id| {
                        self.cached_article_body(post_id, &segment.message_id, limit)
                    });
                    ids.push(segment.id);
                    Transfer {
                        segment,
                        generation,
                        limit,
                        cached,
                    }
                })
                .collect::<Vec<_>>();
            windows.push(window);
        }
        let state = if job.state == "recovery_fetching" {
            "recovery_fetching"
        } else {
            "fetching"
        };
        let changed = job.state != state || job.error.is_some();
        // One commit marks every window issued to this job in this pass.
        if self
            .catalog
            .begin_transfers(job.id, &ids, changed.then_some(state))
            .is_err()
        {
            return;
        }
        for id in ids {
            self.in_flight.insert(id, (job.id, generation));
        }
        for window in windows {
            self.transfers.spawn(fetch_window(pools.to_vec(), window));
        }
        pass.worked = true;
        pass.announce |= changed;
    }

    /// Verify, repair and publish a job with nothing left to transfer.
    async fn complete_job(&mut self, job: &JobRow, pass: &mut Pass) {
        // Recovery may add segments; the next fetch phase recounts them.
        self.schedule.segment_totals.remove(&job.id);
        let parts = match self.catalog.segments_for_job(job.id) {
            Ok(parts) => parts,
            Err(error) => {
                self.fail_job(job.id, error.to_string());
                return;
            }
        };
        if parts.iter().any(|part| unsafe_filename(&part.filename)) {
            self.fail_job(job.id, "download filename is invalid".into());
            return;
        }
        // Boxed: this large future is reachable from three await points.
        Box::pin(self.finish_job(job, &parts)).await;
        pass.worked = true;
        pass.announce = true;
        pass.stale = true;
    }

    /// Finalize drained jobs the queue scan did not reach because every
    /// connection was busy with earlier jobs.
    async fn finish_settled(&mut self, pass: &mut Pass) {
        for id in std::mem::take(&mut self.schedule.settled) {
            if pass.visited.contains(&id) || self.in_flight.values().any(|(job, _)| *job == id) {
                continue;
            }
            let Some(job) = self.catalog.job_by_id(id).ok().flatten() else {
                continue;
            };
            if !runnable(&job.state) {
                continue;
            }
            if let Err(error) = self.initialize_recovery(&job) {
                self.fail_job(id, error);
                continue;
            }
            match self.catalog.has_pending_segments(id) {
                Ok(false) => self.complete_job(&job, pass).await,
                // Pending work waits its turn in the queue scan.
                Ok(true) => {}
                Err(error) => self.fail_job(id, error.to_string()),
            }
        }
    }

    /// Segment count behind the window-size estimate. A job keeps its count
    /// while it stays in a fetching state; any other state recounts, which
    /// covers new, resumed and recovered jobs and reused row IDs.
    fn segment_total(&mut self, job: &JobRow) -> Result<usize, String> {
        if matches!(job.state.as_str(), "fetching" | "recovery_fetching") {
            if let Some(total) = self.schedule.segment_totals.get(&job.id) {
                return Ok(*total);
            }
        }
        let total = self
            .catalog
            .segment_count(job.id)
            .map_err(|error| error.to_string())?;
        if self.schedule.segment_totals.len() >= 1024 {
            self.schedule.segment_totals.clear();
        }
        self.schedule.segment_totals.insert(job.id, total);
        Ok(total)
    }

    fn media_flights(&self) -> usize {
        let mut media = HashMap::new();
        self.in_flight
            .values()
            .filter(|(id, _)| {
                *media.entry(*id).or_insert_with(|| {
                    self.catalog
                        .job_by_id(*id)
                        .ok()
                        .flatten()
                        .is_some_and(|job| self.media_job_limit(&job).is_some())
                })
            })
            .count()
    }

    /// A window task died. Requeue everything in flight and fail its jobs.
    fn abort_transfers(&mut self, error: &str) {
        let flights = std::mem::take(&mut self.in_flight);
        self.transfers.abort_all();
        let mut jobs = BTreeSet::new();
        let requeued = flights
            .into_iter()
            .map(|(segment_id, (job_id, _))| {
                jobs.insert(job_id);
                store::TransferResult {
                    job_id,
                    segment_id,
                    outcome: store::TransferOutcome::Requeued,
                }
            })
            .collect::<Vec<_>>();
        let _ = self.catalog.apply_transfer_results(&requeued);
        for job in jobs {
            self.fail_job(job, format!("download worker: {error}"));
        }
    }
}
