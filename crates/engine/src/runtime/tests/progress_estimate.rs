//! Job totals never equal bytes done while parts are still outstanding.
use super::*;
use crate::decode::Part;

fn job(worker: &Worker, name: &str, sizes: &[i64]) -> i64 {
    let mut begin = 0;
    let segments: Vec<NewSegment> = sizes
        .iter()
        .enumerate()
        .map(|(index, size)| {
            let segment = NewSegment {
                filename: "payload.bin".into(),
                part: index as i64 + 1,
                message_id: format!("{name}-{index}@test"),
                begin,
                end: begin + size,
                article: None,
            };
            begin += size;
            segment
        })
        .collect();
    worker
        .catalog
        .create_job(None, name, &worker.downloads.join(name), None, &segments)
        .unwrap()
}

/// Write `actual` bytes for every part, returning (done, total) after each.
fn write_all_parts(worker: &Worker, id: i64, actual: usize) -> Vec<(i64, i64)> {
    let segments = worker.catalog.segments_for_job(id).unwrap();
    let mut seen = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        let job = worker.catalog.job_by_id(id).unwrap().unwrap();
        let part = Part {
            filename: Some("payload.bin".into()),
            begin: (index * actual) as u64,
            file_size: None,
            data: vec![7; actual],
            crc32: 0,
        };
        worker.write_transfer(&job, segment, 1, &part).unwrap();
        let job = worker.catalog.job_by_id(id).unwrap().unwrap();
        seen.push((job.bytes_done, job.bytes_total));
    }
    seen
}

#[tokio::test]
async fn unknown_segment_sizes_keep_total_above_done_until_the_last_part() {
    let (worker, _events) = fixture_worker();
    let id = job(&worker, "unknown", &[0, 0, 0, 0]);
    assert_eq!(
        worker.catalog.job_by_id(id).unwrap().unwrap().bytes_total,
        0
    );
    let seen = write_all_parts(&worker, id, 100);
    // Remaining parts are estimated at the average written size.
    assert_eq!(seen, [(100, 400), (200, 400), (300, 400), (400, 400)]);
}

#[tokio::test]
async fn underestimated_total_grows_instead_of_reading_complete() {
    let (worker, _events) = fixture_worker();
    let id = job(&worker, "small", &[10, 10, 10, 10]);
    let seen = write_all_parts(&worker, id, 100);
    // Known header sizes are kept for the parts still outstanding.
    assert_eq!(seen, [(100, 130), (200, 220), (300, 310), (400, 400)]);
    for (done, total) in &seen[..3] {
        assert!(done < total);
    }
}

#[tokio::test]
async fn accurate_total_is_left_alone_and_other_unwritten_states_still_count() {
    let (worker, _events) = fixture_worker();
    let id = job(&worker, "exact", &[100, 100, 100]);
    let segments = worker.catalog.segments_for_job(id).unwrap();
    worker
        .catalog
        .set_segment_state(segments[2].id, "missing", None)
        .unwrap();
    let estimate = worker.catalog.job_remaining_estimate(id).unwrap();
    assert_eq!(
        (estimate.unwritten, estimate.unwritten_known_bytes),
        (3, 300)
    );
    for (index, segment) in segments[..2].iter().enumerate() {
        let job = worker.catalog.job_by_id(id).unwrap().unwrap();
        let part = Part {
            filename: None,
            begin: index as u64 * 150,
            file_size: None,
            data: vec![1; 150],
            crc32: 0,
        };
        worker.write_transfer(&job, segment, 1, &part).unwrap();
    }
    // 300 bytes are written but one part is unresolved: not yet complete.
    let job = worker.catalog.job_by_id(id).unwrap().unwrap();
    assert_eq!((job.bytes_done, job.bytes_total), (300, 400));
}
