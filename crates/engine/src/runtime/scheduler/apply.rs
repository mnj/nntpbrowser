//! Completed pipeline windows: payload bytes reach disk first, then the whole
//! window's catalog effects commit in one transaction.

use super::fetch::TransferReply;
use crate::decode;
use crate::runtime::Worker;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use store::{JobRow, SegmentRow, TransferOutcome, TransferResult};

fn record(
    batch: &mut Vec<TransferResult>,
    job: &JobRow,
    segment: &SegmentRow,
    outcome: TransferOutcome,
) {
    batch.push(TransferResult {
        job_id: job.id,
        segment_id: segment.id,
        outcome,
    });
}

impl Worker {
    pub(super) fn apply_window(&mut self, replies: Vec<TransferReply>) {
        let mut batch = Vec::with_capacity(replies.len());
        let mut jobs = HashMap::<i64, Option<JobRow>>::new();
        let mut touched = BTreeSet::new();
        for reply in replies {
            let job_id = reply.segment.job_id;
            self.in_flight.remove(&reply.segment.id);
            touched.insert(job_id);
            let job = jobs
                .entry(job_id)
                .or_insert_with(|| self.catalog.job_by_id(job_id).ok().flatten());
            let Some(job) = job else {
                continue;
            };
            if self.settle_reply(job, reply, &mut batch) {
                // The job row changed; later replies must see its new state.
                jobs.remove(&job_id);
            }
        }
        self.commit_window(&mut batch);
        for job in touched {
            if !self.in_flight.values().any(|(id, _)| *id == job) {
                self.schedule.settled.insert(job);
            }
        }
    }

    /// Decode and store one reply, queueing its catalog effect. Returns true
    /// when the job row itself was changed.
    fn settle_reply(
        &self,
        job: &JobRow,
        reply: TransferReply,
        batch: &mut Vec<TransferResult>,
    ) -> bool {
        let segment = reply.segment;
        if self.transfer_generation.get(&job.id).copied().unwrap_or(0) != reply.generation
            || matches!(job.state.as_str(), "cancelled" | "paused" | "failed")
        {
            record(batch, job, &segment, TransferOutcome::Requeued);
            return false;
        }
        let media = self.media_job_limit(job).is_some();
        if let Ok((server, bytes)) = &reply.result {
            if decode::is_uuencode_fragment(bytes)
                && self
                    .catalog
                    .file_has_multiple_segments(job.id, &segment.filename)
                    .unwrap_or(false)
            {
                match self.stage_uu_segment(job, &segment, bytes) {
                    Ok(()) => record(
                        batch,
                        job,
                        &segment,
                        TransferOutcome::Written {
                            server_id: Some(*server),
                            bounds: None,
                            bytes: 0,
                        },
                    ),
                    Err(error) => {
                        record(batch, job, &segment, TransferOutcome::Failed);
                        self.notice(format!("download failed: {}: {error}", segment.filename));
                    }
                }
                return false;
            }
        }
        let decoded = match reply.result {
            Ok((server, bytes)) => decode::decode_body(&bytes)
                .map(|part| (server, part))
                .map_err(|error| error.to_string()),
            Err(nntp::Error::Missing) => {
                record(batch, job, &segment, TransferOutcome::Missing);
                if media {
                    self.fail_job(job.id, "media article is missing".into());
                }
                return media;
            }
            Err(error) => Err(error.to_string()),
        };
        match decoded
            .and_then(|(server, part)| self.write_transfer(job, &segment, server, &part, batch))
        {
            Ok(outcome) => {
                record(batch, job, &segment, outcome);
                false
            }
            Err(error) => {
                record(batch, job, &segment, TransferOutcome::Failed);
                if media {
                    self.fail_job(job.id, error);
                } else {
                    self.notice(format!("download failed: {}: {error}", segment.filename));
                }
                media
            }
        }
    }

    fn write_transfer(
        &self,
        job: &JobRow,
        segment: &SegmentRow,
        server: i64,
        part: &decode::Part,
        batch: &mut Vec<TransferResult>,
    ) -> Result<TransferOutcome, String> {
        if let Some(cap) = self.media_job_limit(job) {
            // Validation totals the parts already recorded for this file.
            self.commit_window(batch);
            self.validate_media_part(job, segment, part, cap)?;
        }
        let end = part
            .begin
            .checked_add(part.data.len() as u64)
            .ok_or("part offset overflow")?;
        let begin = i64::try_from(part.begin).map_err(|_| "part offset exceeds catalog range")?;
        let end = i64::try_from(end).map_err(|_| "part offset exceeds catalog range")?;
        decode::write_part(&Path::new(&job.dest_dir).join(&segment.filename), part)
            .map_err(|error| error.to_string())?;
        Ok(TransferOutcome::Written {
            server_id: (server != 0).then_some(server),
            bounds: Some((begin, end)),
            bytes: end - begin,
        })
    }

    /// Commit the queued effects of a window. A crash before this commit
    /// leaves the segments `fetching`; startup requeues them, and rewriting
    /// the same decoded range is idempotent.
    fn commit_window(&self, batch: &mut Vec<TransferResult>) {
        if batch.is_empty() {
            return;
        }
        let results = std::mem::take(batch);
        match self.catalog.apply_transfer_results(&results) {
            Ok(()) => self.note_job_progress(),
            Err(error) => self.window_commit_failed(&results, &error.to_string()),
        }
    }

    /// The window could not be recorded together. Leave no segment in flight:
    /// unrecorded payloads become failed parts that Resume fetches again.
    fn window_commit_failed(&self, results: &[TransferResult], error: &str) {
        let mut jobs = BTreeSet::new();
        for result in results {
            let state = match result.outcome {
                TransferOutcome::Requeued => "pending",
                TransferOutcome::Missing => "missing",
                TransferOutcome::Failed | TransferOutcome::Written { .. } => "failed",
            };
            let _ = self
                .catalog
                .set_segment_state(result.segment_id, state, None);
            if matches!(result.outcome, TransferOutcome::Written { .. }) {
                jobs.insert(result.job_id);
            }
        }
        for id in jobs {
            let media = self
                .catalog
                .job_by_id(id)
                .ok()
                .flatten()
                .is_some_and(|job| self.media_job_limit(&job).is_some());
            if media {
                self.fail_job(id, error.to_owned());
            } else {
                self.notice(format!(
                    "download failed: job {id}: could not record received parts: {error}"
                ));
            }
        }
        self.emit_jobs();
    }
}
