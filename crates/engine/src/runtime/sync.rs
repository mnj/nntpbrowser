//! Cached article paging and durable header batches.

use super::{Event, Worker};
use std::collections::HashMap;
use store::{parse_overview_date, parse_subject, IncomingFile, IncomingPost, Record};

impl Worker {
    pub(super) fn load_posts_in_date_range(
        &self,
        group_id: i64,
        after: Option<(i64, i64)>,
        search: &str,
        from: Option<i64>,
        until: Option<i64>,
    ) {
        let fail = |error: String| {
            self.notice(error.clone());
            let _ = self.evt.send(Event::PostsDateFailed {
                group_id,
                after,
                search: search.to_owned(),
                from,
                until,
                error,
            });
        };
        if matches!((from, until), (Some(from), Some(until)) if from > until) {
            fail("posts: start date must be before or equal to end date".into());
            return;
        }
        if self.catalog.group_by_id(group_id).ok().flatten().is_none() {
            fail("posts: group was not found".into());
            return;
        }
        match self.catalog.page_posts_date_range(
            group_id,
            after,
            80,
            (!search.is_empty()).then_some(search),
            from,
            until,
        ) {
            Ok(posts) => {
                let jobs = self.catalog.list_jobs().unwrap_or_default();
                for post in &posts {
                    self.emit_cached_media_from_jobs(post.id, &jobs);
                }
                let _ = self.evt.send(Event::PostsDatePage {
                    group_id,
                    after,
                    search: search.to_owned(),
                    from,
                    until,
                    posts,
                });
            }
            Err(error) => fail(format!("posts: {error}")),
        }
    }

    pub(super) fn load_posts(&self, group_id: i64, after: Option<(i64, i64)>, search: &str) {
        if self.catalog.group_by_id(group_id).ok().flatten().is_none() {
            self.posts_failed(group_id, after, search, "posts: group was not found".into());
            return;
        }
        let search = if search.is_empty() {
            None
        } else {
            Some(search)
        };
        match self.catalog.page_posts(group_id, after, 80, search) {
            Ok(posts) => {
                let jobs = self.catalog.list_jobs().unwrap_or_default();
                for post in &posts {
                    self.emit_cached_media_from_jobs(post.id, &jobs);
                }
                let _ = self.evt.send(Event::PostsPage {
                    group_id,
                    search: search.unwrap_or_default().to_owned(),
                    after,
                    posts,
                });
            }
            Err(err) => self.posts_failed(
                group_id,
                after,
                search.unwrap_or_default(),
                format!("posts: {err}"),
            ),
        }
    }

    fn posts_failed(&self, group_id: i64, after: Option<(i64, i64)>, search: &str, error: String) {
        self.notice(error.clone());
        let _ = self.evt.send(Event::PostsFailed {
            group_id,
            search: search.to_owned(),
            after,
            error,
        });
    }

    pub(super) fn flush_sync(
        &self,
        server_id: i64,
        group: &str,
        group_id: i64,
        records: &mut Vec<Record>,
        posts: &mut HashMap<String, IncomingPost>,
    ) -> Result<(), String> {
        if !records.is_empty() {
            let batch: Vec<IncomingPost> = posts.values().cloned().collect();
            self.headers
                .append_catalog_batch(&self.catalog, server_id, group_id, group, records, &batch)
                .map_err(|err| err.to_string())?;
            records.clear();
            posts.clear();
        }
        Ok(())
    }
}

pub(super) fn missing_ranges(first: u64, last: u64, stored: &[(u64, u64)]) -> Vec<(u64, u64)> {
    if first > last {
        return Vec::new();
    }
    let mut cursor = first;
    let mut missing = Vec::new();
    for &(low, high) in stored {
        if high < cursor {
            continue;
        }
        if low > last {
            break;
        }
        if low > cursor {
            missing.push((cursor, low - 1));
        }
        if high >= last {
            return missing;
        }
        cursor = cursor.max(high + 1);
    }
    if cursor <= last {
        missing.push((cursor, last));
    }
    missing
}

pub(super) fn record_from_line(line: &nntp::OverviewLine) -> Record {
    let date_unix = parse_overview_date(&line.date).unwrap_or(0);
    Record {
        article: line.article,
        date_unix,
        date_raw: if date_unix == 0 && !line.date.is_empty() {
            Some(line.date.clone())
        } else {
            None
        },
        bytes: line.bytes,
        lines: u32::try_from(line.lines).unwrap_or(u32::MAX),
        message_id: line.message_id.clone(),
        subject: line.subject.clone(),
        from: line.from.clone(),
    }
}

pub(super) fn absorb_post(posts: &mut HashMap<String, IncomingPost>, record: &Record) {
    let parsed = parse_subject(&record.subject, &record.from);
    let filename = parsed
        .filename
        .clone()
        .unwrap_or_else(|| parsed.title.clone());
    let expected = i64::from(parsed.total.unwrap_or(0));
    let entry = posts
        .entry(parsed.group_key.clone())
        .or_insert_with(|| IncomingPost {
            group_key: parsed.group_key.clone(),
            title: parsed.title.clone(),
            poster: record.from.clone(),
            posted_at: record.date_unix,
            files: Vec::new(),
        });
    if record.date_unix > entry.posted_at {
        entry.posted_at = record.date_unix;
    }
    entry.title = parsed.title;
    if let Some(file) = entry.files.iter_mut().find(|file| file.name == filename) {
        file.size = file
            .size
            .saturating_add(i64::try_from(record.bytes).unwrap_or(i64::MAX));
        file.expected_segments = file.expected_segments.max(expected);
        file.kind = parsed.kind;
    } else {
        entry.files.push(IncomingFile {
            name: filename,
            size: i64::try_from(record.bytes).unwrap_or(i64::MAX),
            expected_segments: expected,
            kind: parsed.kind,
        });
    }
}
