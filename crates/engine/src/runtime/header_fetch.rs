//! Header fetches run beside every other command.
//!
//! Network replies arrive on spawned tasks. The worker only takes bounded
//! steps here (store received batches, request the next window), so
//! downloads, previews and group changes proceed during a long fetch.

use super::sync::{absorb_post, missing_ranges, record_from_line};
use super::{now_unix, Event, Worker};
use nntp::{GroupStatus, HeaderStrategy, OverviewLine, Pool};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use store::{IncomingPost, MergedRanges, Record};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinSet;

const INITIAL_HEADERS: u64 = 10_000;
/// Article numbers per request. Bounds compressed responses, which are
/// buffered at the wire layer, and the lines queued for one fetch.
const WINDOW: u64 = 20_000;
/// Records per durable batch.
const BATCH: usize = 2000;
/// Groups fetched at once; further requests wait for one to finish.
const MAX_FETCHES: usize = 4;
/// Storage work per worker pass before other work gets its turn.
const STEP_BUDGET: Duration = Duration::from_millis(40);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HeaderScope {
    /// The latest 10,000, only when the group has no cached ranges.
    Initial,
    /// Everything above the stored watermark.
    New,
    /// The newest `n` article numbers, or all retained ones.
    Latest(Option<u64>),
}

#[derive(Default)]
pub(super) struct HeaderFetches {
    waiting: VecDeque<(i64, HeaderScope)>,
    active: Vec<HeaderFetch>,
}

impl HeaderFetches {
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.waiting.is_empty() && self.active.is_empty()
    }

    /// Whether any fetch still owns its server's pool.
    pub(super) fn using_network(&self) -> bool {
        !self.active.is_empty()
    }
}

enum Reply {
    Group(Result<GroupStatus, nntp::Error>),
    Window(Result<HeaderStrategy, nntp::Error>),
    Compacted(Result<MergedRanges, store::Error>),
}

struct HeaderFetch {
    group_id: i64,
    server_id: i64,
    group: String,
    scope: HeaderScope,
    /// Group watermark in the catalog, kept when the server reports no range.
    catalog_watermark: i64,
    pool: Arc<Pool>,
    /// The one request in flight. Dropping it aborts the task, which closes
    /// its socket; unread replies are never reused. A merge that can no longer
    /// be aborted discards its own files.
    task: JoinSet<Reply>,
    /// A finished request whose queued lines are not stored yet.
    reply: Option<Reply>,
    lines: Option<UnboundedReceiver<OverviewLine>>,
    status: Option<GroupStatus>,
    first: u64,
    ranges: VecDeque<(u64, u64)>,
    window: (u64, u64),
    /// `completed` when the current window started.
    window_base: u64,
    received: u64,
    stored: u64,
    completed: u64,
    total: u64,
    records: Vec<Record>,
    posts: HashMap<String, IncomingPost>,
    /// Outcome to report once the stored ranges are compacted.
    summary: String,
}

enum Step {
    /// Nothing to do until the network answers.
    Waiting,
    /// Progress was made and more work is ready.
    Ready,
    Finished(Result<(), String>),
}

impl HeaderFetch {
    fn progress(&self) -> Event {
        Event::HeaderProgress {
            group_id: self.group_id,
            received: self.received,
            stored: self.stored,
            completed: self.completed,
            total: self.total,
            first: self.first,
            last: self.status.as_ref().map_or(0, |status| status.high),
        }
    }

    /// Request the next window, or return false when every range is done.
    fn request_window(&mut self) -> bool {
        let Some((first, last)) = self.ranges.pop_front() else {
            return false;
        };
        let end = first.saturating_add(WINDOW - 1).min(last);
        if end < last {
            self.ranges.push_front((end + 1, last));
        }
        self.window = (first, end);
        self.window_base = self.completed;
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        self.lines = Some(receiver);
        let pool = self.pool.clone();
        let group = self.group.clone();
        self.task.spawn(async move {
            Reply::Window(
                pool.fetch_group_overview(&group, first, end, move |line| {
                    let _ = sender.send(line);
                })
                .await,
            )
        });
        true
    }

    fn absorb(&mut self, line: &OverviewLine) {
        let (first, last) = self.window;
        if line.article < first || line.article > last {
            return;
        }
        self.completed = self.completed.max(
            self.window_base
                .saturating_add(line.article - first + 1)
                .min(self.total),
        );
        self.received += 1;
        let record = record_from_line(line);
        absorb_post(&mut self.posts, &record);
        self.records.push(record);
    }
}

impl Worker {
    pub(super) fn request_headers(&mut self, group_id: i64, scope: HeaderScope) {
        if scope == HeaderScope::Latest(Some(0)) {
            self.headers_finished(
                group_id,
                Err("choose at least one article to fetch".to_string()),
            );
            return;
        }
        let fetches = &self.header_fetches;
        let covered = fetches
            .waiting
            .iter()
            .any(|&(id, waiting)| id == group_id && (waiting == scope))
            || (scope == HeaderScope::Initial
                && (fetches
                    .active
                    .iter()
                    .any(|fetch| fetch.group_id == group_id)
                    || fetches.waiting.iter().any(|&(id, _)| id == group_id)));
        if !covered {
            self.header_fetches.waiting.push_back((group_id, scope));
        }
    }

    /// Stop a running or waiting fetch. Stored batches stay; records that have
    /// not reached a durable batch are dropped, so no unfinished range is ever
    /// recorded as cached.
    pub(super) fn cancel_header_fetch(&mut self, group_id: i64) {
        let fetches = &mut self.header_fetches;
        let waiting = fetches.waiting.len();
        fetches.waiting.retain(|&(id, _)| id != group_id);
        let mut cancelled = fetches.waiting.len() != waiting;
        if let Some(index) = fetches
            .active
            .iter()
            .position(|fetch| fetch.group_id == group_id)
        {
            let fetch = fetches.active.swap_remove(index);
            let _ = self.evt.send(fetch.progress());
            self.emit_groups(fetch.server_id);
            cancelled = true;
        }
        if cancelled {
            let _ = self.evt.send(Event::HeaderFetchCancelled { group_id });
        }
    }

    pub(super) fn cancel_server_header_fetches(&mut self, server_id: i64) {
        for group in self.catalog.list_groups(server_id).unwrap_or_default() {
            self.cancel_header_fetch(group.id);
        }
    }

    /// Continue a server's fetches through its new connection settings.
    /// Ranges already stored are skipped when they start again.
    pub(super) fn restart_server_header_fetches(&mut self, server_id: i64) {
        let fetches = &mut self.header_fetches;
        let (stopped, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut fetches.active)
            .into_iter()
            .partition(|fetch| fetch.server_id == server_id);
        fetches.active = kept;
        for fetch in stopped {
            fetches.waiting.push_front((fetch.group_id, fetch.scope));
        }
    }

    /// Advance every fetch by one bounded step. Returns true when more work is
    /// ready without waiting for the network.
    pub(super) async fn drive_headers(&mut self) -> bool {
        let mut ready = self.start_header_fetches().await;
        // No command is handled while the fetches are detached here.
        for mut fetch in std::mem::take(&mut self.header_fetches.active) {
            match self.step_header_fetch(&mut fetch) {
                Step::Waiting => self.header_fetches.active.push(fetch),
                Step::Ready => {
                    ready = true;
                    self.header_fetches.active.push(fetch);
                }
                Step::Finished(result) => {
                    ready = true;
                    self.headers_finished(fetch.group_id, result);
                }
            }
        }
        ready
    }

    fn headers_finished(&self, group_id: i64, result: Result<(), String>) {
        let error = result.err();
        if let Some(error) = &error {
            self.notice(error.clone());
        }
        let _ = self
            .evt
            .send(Event::HeaderFetchFinished { group_id, error });
    }

    async fn start_header_fetches(&mut self) -> bool {
        let mut started = false;
        let mut index = 0;
        while self.header_fetches.active.len() < MAX_FETCHES {
            let fetches = &mut self.header_fetches;
            let Some(&(group_id, scope)) = fetches.waiting.get(index) else {
                break;
            };
            if fetches
                .active
                .iter()
                .any(|fetch| fetch.group_id == group_id)
                || !self.header_slot_free(group_id)
            {
                index += 1;
                continue;
            }
            self.header_fetches.waiting.remove(index);
            started = true;
            match self.start_header_fetch(group_id, scope).await {
                Ok(Some(fetch)) => self.header_fetches.active.push(fetch),
                Ok(None) => {}
                Err(error) => self.headers_finished(group_id, Err(error)),
            }
        }
        started
    }

    /// Header fetches leave one of a server's connections to other requests.
    /// With a single connection they alternate window by window instead.
    fn header_slot_free(&self, group_id: i64) -> bool {
        let Some((server, _)) = self.find_group(group_id) else {
            return true;
        };
        let limit = (server.max_connections - 1).max(1) as usize;
        let active = &self.header_fetches.active;
        active
            .iter()
            .filter(|fetch| fetch.server_id == server.id)
            .count()
            < limit
    }

    async fn start_header_fetch(
        &mut self,
        group_id: i64,
        mut scope: HeaderScope,
    ) -> Result<Option<HeaderFetch>, String> {
        if scope == HeaderScope::Initial {
            if !self.needs_initial_headers(group_id)? {
                return Ok(None);
            }
            scope = HeaderScope::Latest(Some(INITIAL_HEADERS));
            // Publish activity before connecting/authenticating/GROUP. The
            // actual retained range becomes known from the server's reply.
            let _ = self.evt.send(Event::HeaderProgress {
                group_id,
                received: 0,
                stored: 0,
                completed: 0,
                total: 0,
                first: 0,
                last: 0,
            });
        }
        self.headers
            .recover_catalog(&self.catalog)
            .map_err(|err| format!("recover headers: {err}"))?;
        let (server, group) = self.find_group(group_id).ok_or("group is not subscribed")?;
        self.ensure_pool(&server).await;
        let pool = self.pools.get(&server.id).cloned().expect("server pool");
        let mut task = JoinSet::new();
        let (status_pool, name) = (pool.clone(), group.name.clone());
        task.spawn(async move { Reply::Group(status_pool.group(&name).await) });
        Ok(Some(HeaderFetch {
            group_id,
            server_id: server.id,
            group: group.name,
            scope,
            catalog_watermark: group.watermark,
            pool,
            task,
            reply: None,
            lines: None,
            status: None,
            first: 0,
            ranges: VecDeque::new(),
            window: (0, 0),
            window_base: 0,
            received: 0,
            stored: 0,
            completed: 0,
            total: 0,
            records: Vec::with_capacity(BATCH),
            posts: HashMap::new(),
            summary: String::new(),
        }))
    }

    fn needs_initial_headers(&self, group_id: i64) -> Result<bool, String> {
        let group = self
            .catalog
            .group_by_id(group_id)
            .map_err(|error| format!("initial headers: {error}"))?
            .filter(|group| group.subscribed)
            .ok_or("initial headers: group is not subscribed")?;
        let ranges = self
            .headers
            .stored_ranges(group.server_id, &group.name)
            .map_err(|error| format!("initial header ranges: {error}"))?;
        Ok(ranges.is_empty())
    }

    fn step_header_fetch(&self, fetch: &mut HeaderFetch) -> Step {
        // Take the reply before draining: its lines were all sent first.
        if fetch.reply.is_none() {
            match fetch.task.try_join_next() {
                Some(Ok(reply)) => fetch.reply = Some(reply),
                Some(Err(error)) => {
                    return Step::Finished(Err(format!("header worker: {error}")));
                }
                None => {}
            }
        }
        match self.store_queued_lines(fetch) {
            Ok(true) => return Step::Ready,
            Ok(false) => {}
            Err(error) => return self.fail_header_fetch(fetch, error),
        }
        match fetch.reply.take() {
            None => Step::Waiting,
            Some(Reply::Group(Ok(status))) => self.plan_header_fetch(fetch, status),
            Some(Reply::Group(Err(error))) => Step::Finished(Err(format!("group: {error}"))),
            Some(Reply::Window(result)) => self.finish_window(fetch, result),
            Some(Reply::Compacted(merged)) => {
                let installed = merged.and_then(|merged| self.headers.install_compaction(merged));
                self.compacted(fetch, installed.map(|_| ()))
            }
        }
    }

    /// Store lines that have arrived. Returns true when the time budget ran
    /// out before the queue did.
    fn store_queued_lines(&self, fetch: &mut HeaderFetch) -> Result<bool, String> {
        let Some(mut lines) = fetch.lines.take() else {
            return Ok(false);
        };
        let started = Instant::now();
        let mut taken = 0usize;
        let mut more = false;
        while let Ok(line) = lines.try_recv() {
            fetch.absorb(&line);
            taken += 1;
            if fetch.records.len() >= BATCH {
                self.store_header_batch(fetch)?;
            }
            if taken.is_multiple_of(250) && started.elapsed() >= STEP_BUDGET {
                more = true;
                break;
            }
        }
        if taken > 0 {
            let _ = self.evt.send(fetch.progress());
        }
        fetch.lines = Some(lines);
        Ok(more)
    }

    fn store_header_batch(&self, fetch: &mut HeaderFetch) -> Result<(), String> {
        let count = fetch.records.len() as u64;
        self.flush_sync(
            fetch.server_id,
            &fetch.group,
            fetch.group_id,
            &mut fetch.records,
            &mut fetch.posts,
        )
        .map_err(|error| format!("sync write: {error}"))?;
        fetch.stored += count;
        Ok(())
    }

    /// Turn the server's article range into the uncached ranges to request.
    fn plan_header_fetch(&self, fetch: &mut HeaderFetch, status: GroupStatus) -> Step {
        let (low, high) = (status.low, status.high);
        fetch.status = Some(status);
        // GROUP's count is only an estimate. Providers may return zero while
        // still exposing a populated low/high article range.
        if high < low || high == 0 {
            self.set_header_marks(fetch, fetch.catalog_watermark);
            self.notice(format!("{} is empty", fetch.group));
            self.publish_header_group(fetch);
            return Step::Finished(Ok(()));
        }
        let watermark = match self.headers.watermark(fetch.server_id, &fetch.group) {
            Ok(mark) => mark,
            Err(error) => return Step::Finished(Err(format!("watermark: {error}"))),
        };
        fetch.first = match fetch.scope {
            HeaderScope::New => low.max(watermark.saturating_add(1)),
            HeaderScope::Latest(Some(count)) => {
                high.saturating_sub(count.saturating_sub(1)).max(low)
            }
            HeaderScope::Latest(None) | HeaderScope::Initial => low,
        };
        let ranges = match self.headers.stored_ranges(fetch.server_id, &fetch.group) {
            Ok(stored) => missing_ranges(fetch.first, high, &stored),
            Err(error) => return Step::Finished(Err(format!("header ranges: {error}"))),
        };
        fetch.total = ranges.iter().fold(0u64, |total, &(first, last)| {
            total.saturating_add(last.saturating_sub(first).saturating_add(1))
        });
        fetch.ranges = ranges.into();
        let _ = self.evt.send(fetch.progress());
        if fetch.request_window() {
            return Step::Ready;
        }
        self.set_header_marks(fetch, watermark as i64);
        self.publish_header_group(fetch);
        fetch.summary = format!("{} is up to date", fetch.group);
        self.compact_headers(fetch)
    }

    fn finish_window(
        &self,
        fetch: &mut HeaderFetch,
        result: Result<HeaderStrategy, nntp::Error>,
    ) -> Step {
        fetch.lines = None;
        // A partial response remains useful. Persist the trailing records
        // before reporting a failure so the next fetch can resume.
        if let Err(error) = self.store_header_batch(fetch) {
            return self.fail_header_fetch(fetch, error);
        }
        match result {
            Ok(_) | Err(nntp::Error::Missing) => {
                let (first, last) = fetch.window;
                fetch.completed = fetch
                    .window_base
                    .saturating_add(last - first + 1)
                    .min(fetch.total);
                let _ = self.evt.send(fetch.progress());
                if let Ok(strategy) = result {
                    let _ = self
                        .catalog
                        .set_header_compression(fetch.server_id, strategy.as_str());
                }
            }
            Err(error) => {
                let error = format!("overview: {error}");
                return self.fail_header_fetch(fetch, error);
            }
        }
        if fetch.request_window() {
            Step::Ready
        } else {
            self.publish_header_result(fetch);
            let strategy = self
                .server(fetch.server_id)
                .map(|server| server.header_compression)
                .unwrap_or_default();
            fetch.summary = format!(
                "synced {} articles from {} via {strategy}",
                fetch.stored, fetch.group
            );
            self.compact_headers(fetch)
        }
    }

    /// Keep what was stored before the failure, then report it.
    fn fail_header_fetch(&self, fetch: &HeaderFetch, error: String) -> Step {
        self.publish_header_result(fetch);
        Step::Finished(Err(error))
    }

    /// Record the marks and publish the group after its last request.
    fn publish_header_result(&self, fetch: &HeaderFetch) {
        let _ = self.evt.send(fetch.progress());
        let watermark = self
            .headers
            .watermark(fetch.server_id, &fetch.group)
            .map_or(fetch.catalog_watermark, |mark| mark as i64);
        self.set_header_marks(fetch, watermark);
        self.publish_header_group(fetch);
    }

    /// Compact once, after all durable batch journals have cleared. Doing this
    /// per batch repeatedly recompresses the growing prefix. The merge rewrites
    /// every stored block, so it runs off the worker.
    fn compact_headers(&self, fetch: &mut HeaderFetch) -> Step {
        match self.headers.plan_compaction(fetch.server_id, &fetch.group) {
            Ok(Some(plan)) => {
                fetch
                    .task
                    .spawn_blocking(move || Reply::Compacted(plan.merge()));
                Step::Waiting
            }
            Ok(None) => self.compacted(fetch, Ok(())),
            Err(error) => self.compacted(fetch, Err(error)),
        }
    }

    fn compacted(&self, fetch: &HeaderFetch, result: Result<(), store::Error>) -> Step {
        if let Err(error) = result {
            return Step::Finished(Err(format!("headers saved but compaction failed: {error}")));
        }
        self.notice(fetch.summary.clone());
        Step::Finished(Ok(()))
    }

    fn set_header_marks(&self, fetch: &HeaderFetch, watermark: i64) {
        if let Some(status) = &fetch.status {
            let _ = self.catalog.set_group_marks(
                fetch.group_id,
                status.low as i64,
                status.high as i64,
                watermark,
                Some(now_unix()),
            );
        }
    }

    fn publish_header_group(&self, fetch: &HeaderFetch) {
        self.emit_groups(fetch.server_id);
        self.load_posts(fetch.group_id, None, "");
    }

    /// Drive requested fetches to completion the way the worker loop does.
    #[cfg(test)]
    pub(super) async fn settle_headers(&mut self) {
        loop {
            self.poll_controls();
            let ready = self.drive_headers().await;
            if self.header_fetches.is_empty() {
                return;
            }
            self.drive_previews().await;
            if !ready {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    #[cfg(test)]
    pub(super) async fn fetch_headers(&mut self, group_id: i64, limit: Option<u64>) {
        self.request_headers(group_id, HeaderScope::Latest(limit));
        self.settle_headers().await;
    }
}
