//! `Event::Jobs` publication. Every emission re-reads the job table, so byte
//! progress is coalesced while state transitions are published immediately.

use super::{Event, Worker};
use std::cell::Cell;
use std::time::{Duration, Instant};

/// Progress-only changes reach the frontend at roughly 4 Hz.
pub(super) const JOBS_PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct JobFeed {
    progress_pending: Cell<bool>,
    last_emit: Cell<Option<Instant>>,
}

impl Worker {
    /// Publish the job list now. Use for queue changes and state transitions
    /// (queued, fetching, paused, failed, done) the frontend must see promptly.
    pub(super) fn emit_jobs(&self) {
        if let Ok(jobs) = self.catalog.list_jobs() {
            let _ = self.evt.send(Event::Jobs(jobs));
            self.job_feed.progress_pending.set(false);
            self.job_feed.last_emit.set(Some(Instant::now()));
        }
    }

    /// Record a byte-progress change without publishing it yet.
    pub(super) fn note_job_progress(&self) {
        self.job_feed.progress_pending.set(true);
    }

    /// Publish coalesced progress once the interval has elapsed. Called on
    /// every worker pass, so the final progress of a burst is never withheld.
    pub(super) fn flush_job_progress(&self) {
        if self.job_feed.progress_pending.get()
            && self
                .job_feed
                .last_emit
                .get()
                .is_none_or(|last| last.elapsed() >= JOBS_PROGRESS_INTERVAL)
        {
            self.emit_jobs();
        }
    }
}
