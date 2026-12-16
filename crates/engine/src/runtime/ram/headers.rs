//! Resolve only the current requested files with one streamed scan per group.
use super::{Identity, PreviewIntent, PreviewRequest, MAX_PREVIEW};
use crate::runtime::Worker;
use std::collections::{HashMap, HashSet};
use store::{FileKind, FileRow, GroupRow, NewSegment, PostRow, ServerRow};

struct Seed {
    server: ServerRow,
    group: GroupRow,
    post: PostRow,
    file: FileRow,
    generation: u64,
    cap: u64,
    segments: Vec<NewSegment>,
    header_name: Option<String>,
    error: Option<String>,
    /// The file is a video too large to preview whole: fetch its beginning.
    partial: bool,
}

impl Worker {
    pub(super) fn prepare_preview(
        &self,
        post_id: i64,
        max_bytes: u64,
        generation: u64,
    ) -> Result<PreviewRequest, String> {
        self.prepare_preview_batch(vec![PreviewIntent {
            post_id,
            max_bytes,
            generation,
            partial_video: false,
        }])
        .pop()
        .unwrap()
        .1
    }

    pub(super) fn prepare_preview_batch(
        &self,
        intents: Vec<PreviewIntent>,
    ) -> Vec<(i64, Result<PreviewRequest, String>)> {
        let mut seeds = intents
            .into_iter()
            .map(|intent| (intent.post_id, self.preview_seed(intent)))
            .collect::<Vec<_>>();
        let mut groups: HashMap<(i64, String), Vec<usize>> = HashMap::new();
        for (index, (_, seed)) in seeds.iter().enumerate() {
            if let Ok(seed) = seed {
                groups
                    .entry((seed.server.id, seed.group.name.clone()))
                    .or_default()
                    .push(index);
            }
        }
        for ((server_id, group), indices) in groups {
            let mut wanted: HashMap<(String, String), usize> = HashMap::new();
            for &index in &indices {
                let seed = seeds[index].1.as_ref().unwrap();
                wanted.insert((seed.post.group_key.clone(), seed.file.name.clone()), index);
            }
            let scanned = self.headers.for_each(server_id, &group, |record| {
                let modern = store::parse_subject(&record.subject, &record.from);
                let legacy = store::parse_subject_legacy(&record.subject, &record.from);
                let mut matched = HashSet::new();
                for parsed in [&modern, &legacy] {
                    let Some(name) = &parsed.filename else {
                        continue;
                    };
                    let Some(&index) = wanted.get(&(parsed.group_key.clone(), name.clone())) else {
                        continue;
                    };
                    if !matched.insert(index) {
                        continue;
                    }
                    let seed = seeds[index].1.as_mut().unwrap();
                    if seed.segments.len() >= 4096 {
                        seed.error = Some("media has too many parts for a bounded preview".into());
                        continue;
                    }
                    seed.header_name.get_or_insert_with(|| {
                        modern
                            .filename
                            .clone()
                            .unwrap_or_else(|| seed.file.name.clone())
                    });
                    seed.segments.push(NewSegment {
                        filename: seed.file.name.clone(),
                        part: modern.part.unwrap_or(1) as i64,
                        message_id: record.message_id.clone(),
                        begin: 0,
                        end: 0,
                        article: i64::try_from(record.article).ok(),
                    });
                }
            });
            let error = match scanned {
                Ok(damaged) if damaged.is_empty() => None,
                Ok(_) => Some("stored media headers contain damaged blocks".into()),
                Err(error) => Some(error.to_string()),
            };
            if let Some(error) = error {
                for index in indices {
                    if let Ok(seed) = &mut seeds[index].1 {
                        seed.error = Some(error.clone());
                    }
                }
            }
        }
        seeds
            .into_iter()
            .map(|(id, seed)| (id, seed.and_then(Seed::finish)))
            .collect()
    }

    fn preview_seed(&self, intent: PreviewIntent) -> Result<Seed, String> {
        let cap = intent.max_bytes.min(MAX_PREVIEW);
        let (server, group, post) = self
            .find_post(intent.post_id)
            .ok_or("article was not found")?;
        let files = self
            .catalog
            .files_for_post(intent.post_id)
            .map_err(|error| error.to_string())?;
        let whole = files
            .iter()
            .filter(|file| {
                matches!(file.kind, FileKind::Image | FileKind::Video)
                    && file.size > 0
                    && (file.size as u64) < cap
            })
            .min_by_key(|file| (file.kind != FileKind::Image, file.id))
            .cloned();
        // A larger video can still show its opening: containers that keep
        // their index at the front decode from a prefix.
        let partial = whole.is_none() && intent.partial_video;
        let file = whole
            .or_else(|| {
                files
                    .into_iter()
                    .filter(|file| partial && file.kind == FileKind::Video)
                    .min_by_key(|file| file.id)
            })
            .ok_or("no image or video with a known size below the preview limit")?;
        Ok(Seed {
            server,
            group,
            post,
            file,
            generation: intent.generation,
            cap,
            segments: Vec::new(),
            header_name: None,
            error: None,
            partial,
        })
    }
}

impl Seed {
    fn finish(mut self) -> Result<PreviewRequest, String> {
        if let Some(error) = self.error {
            return Err(error);
        }
        self.segments.sort_by_key(|segment| segment.part);
        self.segments.dedup_by(|a, b| a.part == b.part);
        let mut size = self.file.size as u64;
        if self.partial {
            let leading = self
                .segments
                .iter()
                .enumerate()
                .take_while(|(index, segment)| segment.part == *index as i64 + 1)
                .count();
            let (wanted, estimate) = leading_parts(
                self.cap,
                self.file.size.max(0) as u64,
                self.file.expected_segments.max(0) as u64,
            );
            self.segments.truncate(leading.min(wanted));
            if self.segments.is_empty() {
                return Err("the first part of this video is not in the cached headers".into());
            }
            size = estimate
                .saturating_mul(self.segments.len() as u64)
                .clamp(1, self.cap);
        } else if self.segments.len() as i64 != self.file.expected_segments.max(1)
            || !self
                .segments
                .iter()
                .enumerate()
                .all(|(index, segment)| segment.part == index as i64 + 1)
        {
            return Err("media headers are incomplete; fetch more headers first".into());
        }
        let identity = Identity {
            host: self.server.host,
            port: self.server.port,
            tls: self.server.tls,
            starttls: self.server.starttls,
            group: self.group.name,
            key: self.post.group_key,
            name: self.header_name.unwrap_or(self.file.name),
            parts: self
                .segments
                .iter()
                .map(|segment| (segment.part, segment.message_id.clone()))
                .collect(),
        };
        Ok(PreviewRequest {
            post_id: self.post.id,
            generation: self.generation,
            cap: self.cap,
            size,
            identity,
            segments: self.segments,
            partial: self.partial,
        })
    }
}

/// How many leading parts fit below `cap`, and the estimated decoded bytes of
/// one part. Without a known size, assume common article sizes of up to 1 MiB.
fn leading_parts(cap: u64, size: u64, expected: u64) -> (usize, u64) {
    const MIB: u64 = 1024 * 1024;
    if size > 0 && expected > 0 {
        let per_part = size.div_ceil(expected).max(1);
        ((cap / per_part).clamp(1, 64) as usize, per_part)
    } else {
        ((cap / MIB).clamp(1, 8) as usize, MIB)
    }
}

#[cfg(test)]
mod tests {
    use super::leading_parts;

    #[test]
    fn leading_parts_stay_below_the_limit_and_always_include_the_first() {
        const MIB: u64 = 1024 * 1024;
        // 100 MiB in 200 parts: sixteen half-MiB parts fit an 8 MiB limit.
        assert_eq!(leading_parts(8 * MIB, 100 * MIB, 200), (16, MIB / 2));
        // One part larger than the limit is still requested; fetch rejects it.
        assert_eq!(leading_parts(MIB, 100 * MIB, 10).0, 1);
        assert_eq!(leading_parts(8 * MIB, 0, 0), (8, MIB));
        assert_eq!(leading_parts(MIB / 2, 0, 5).0, 1);
        assert_eq!(leading_parts(10 * MIB, 20 * MIB, 100_000).0, 64);
    }
}
