//! The download path stays proportional to schedulable work.

use super::*;
use crate::nzb::{Nzb, NzbFile, NzbSegment};
use std::sync::Arc;

fn part(filename: &str, part: i64, size: i64) -> NewSegment {
    NewSegment {
        filename: filename.into(),
        part,
        message_id: format!("{filename}-{part}@test"),
        begin: (part - 1) * size,
        end: part * size,
        article: None,
    }
}

/// Answers `BODY <name-part@test>` with `size` bytes of yEnc for that part,
/// after an optional delay or a per-file gate.
async fn body_server(
    size: usize,
    totals: &'static [(&'static str, u32)],
    delay: Duration,
    gates: Vec<(&'static str, Arc<tokio::sync::Notify>)>,
) -> std::net::SocketAddr {
    serve(move |mut sock| {
        let gates = gates.clone();
        async move {
            write_all(&mut sock, b"201 ready\r\n").await;
            assert_eq!(read_line(&mut sock).await, "CAPABILITIES");
            write_all(&mut sock, b"101 caps\r\nOVER\r\nPIPELINING\r\n.\r\n").await;
            loop {
                let command = read_line(&mut sock).await;
                let Some((name, number)) = command
                    .strip_prefix("BODY <")
                    .and_then(|text| text.strip_suffix("@test>"))
                    .and_then(|text| text.rsplit_once('-'))
                else {
                    break;
                };
                let number = number.parse::<u32>().unwrap();
                let total = totals.iter().find(|(file, _)| *file == name).unwrap().1;
                if let Some((_, release)) = gates.iter().find(|(gated, _)| *gated == name) {
                    release.notified().await;
                }
                tokio::time::sleep(delay).await;
                let data = vec![b'a' + (number % 26) as u8; size];
                let (encoded, _) = yenc_simd::encode_article(
                    &data,
                    name,
                    number,
                    total,
                    (number as u64 - 1) * size as u64,
                    total as u64 * size as u64,
                );
                write_multiline(&mut sock, &encoded).await;
            }
        }
    })
    .await
}

#[test]
fn nzb_offsets_accumulate_per_file_in_linear_time() {
    const PARTS: u32 = 20_000;
    let file = |index: u32, name: &str| NzbFile {
        subject: format!("Big [{index}/3] - \"{name}\" yEnc (1/{PARTS})"),
        poster: "poster".into(),
        date: 0,
        groups: vec!["alt.test".into()],
        segments: (1..=PARTS)
            .map(|number| NzbSegment {
                bytes: 700_000 + u64::from(number % 7),
                number,
                message_id: format!("{name}-{index}-{number}@test"),
            })
            .collect(),
    };
    // The third entry repeats the first filename: its offsets continue.
    let parsed = Nzb {
        files: vec![file(1, "a.bin"), file(2, "b.bin"), file(3, "a.bin")],
        password: None,
    };
    let started = std::time::Instant::now();
    let (segments, expected) = crate::runtime::queue::nzb_segments(&parsed);
    let elapsed = started.elapsed();
    assert_eq!(segments.len(), 3 * PARTS as usize);
    assert_eq!(expected["a.bin"], i64::from(PARTS));
    let mut ends = HashMap::<&str, i64>::new();
    for (segment, source) in segments
        .iter()
        .zip(parsed.files.iter().flat_map(|file| &file.segments))
    {
        let end = ends.entry(segment.filename.as_str()).or_insert(0);
        assert_eq!(segment.begin, *end, "{}", segment.message_id);
        assert_eq!(segment.end - segment.begin, source.bytes as i64);
        assert_eq!(segment.part, i64::from(source.number));
        *end = segment.end;
    }
    assert_eq!(ends["a.bin"], segments.last().unwrap().end);
    assert!(ends["a.bin"] > 2 * ends["b.bin"] - 2 * i64::from(PARTS));
    // Rescanning earlier segments for every offset took many seconds here.
    assert!(
        elapsed < Duration::from_secs(3),
        "offset assignment took {elapsed:?}"
    );
}

#[tokio::test]
async fn job_progress_events_are_coalesced_while_transitions_stay_prompt() {
    const PARTS: i64 = 48;
    static TOTALS: &[(&str, u32)] = &[("slow.bin", PARTS as u32)];
    let addr = body_server(4, TOTALS, Duration::from_millis(20), Vec::new()).await;
    let (mut worker, mut events) = fixture_worker();
    let mut server = fixture_server(addr.port());
    server.max_connections = 1;
    server.pipeline_depth = 1;
    worker.catalog.insert_server(&server).unwrap();
    let dest = worker.downloads.join("slow");
    let parts = (1..=PARTS)
        .map(|number| part("slow.bin", number, 4))
        .collect::<Vec<_>>();
    let id = worker
        .catalog
        .create_job(None, "Slow", &dest, None, &parts)
        .unwrap();
    let mut seen = Vec::<(String, i64)>::new();
    let started = std::time::Instant::now();
    let mut last_bytes = 0;
    loop {
        worker.drive_one().await;
        while let Ok(event) = events.try_recv() {
            if let Event::Jobs(jobs) = event {
                let job = jobs.iter().find(|job| job.id == id).unwrap();
                seen.push((job.state.clone(), job.bytes_done));
            }
        }
        let job = worker.catalog.job_by_id(id).unwrap().unwrap();
        if job.state == "done" {
            break;
        }
        // Coalescing delays events, never the catalog itself.
        assert!(job.bytes_done >= last_bytes);
        last_bytes = job.bytes_done;
        assert!(started.elapsed() < Duration::from_secs(20), "{job:?}");
    }
    let elapsed = started.elapsed();
    // One connection, one article per window: 48 sequential 20 ms replies.
    assert!(elapsed >= Duration::from_millis(900), "{elapsed:?}");
    // The transition into fetching is published before any byte arrives.
    assert_eq!(seen.first(), Some(&("fetching".to_string(), 0)));
    assert_eq!(seen.last(), Some(&("done".to_string(), PARTS * 4)));
    let progress = seen
        .iter()
        .filter(|(state, bytes)| state == "fetching" && *bytes > 0)
        .collect::<Vec<_>>();
    assert!(!progress.is_empty(), "{seen:?}");
    // Byte progress never runs backwards or past the total. Reaching the total
    // while still "fetching" is legitimate: the progress timer can publish the
    // last window just before the job leaves that state.
    assert!(
        seen.windows(2).all(|pair| pair[0].1 <= pair[1].1),
        "{seen:?}"
    );
    assert!(
        progress.iter().all(|(_, bytes)| *bytes <= PARTS * 4),
        "{seen:?}"
    );
    // Progress is paced by the 250 ms interval, not by the 48 completed parts.
    let allowed = 2 + elapsed.as_millis() as usize / 250;
    assert!(progress.len() <= allowed, "{elapsed:?}: {seen:?}");
    assert!(seen.len() <= allowed + 4, "{elapsed:?}: {seen:?}");
    assert_eq!(
        std::fs::metadata(dest.join("slow.bin")).unwrap().len(),
        PARTS as u64 * 4
    );
}

#[tokio::test]
async fn terminal_and_control_transitions_are_published_immediately() {
    let (mut worker, mut events) = fixture_worker();
    let id = worker
        .catalog
        .create_job(
            None,
            "Controls",
            &worker.downloads.join("controls"),
            None,
            &[part("c.bin", 1, 4)],
        )
        .unwrap();
    let mut state_after = |worker: &mut Worker, act: &dyn Fn(&mut Worker)| {
        act(worker);
        let mut states = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let Event::Jobs(jobs) = event {
                states.push(jobs[0].state.clone());
            }
        }
        states
    };
    // Back-to-back transitions inside one progress interval are all delivered.
    assert_eq!(state_after(&mut worker, &|w| w.pause(id)), ["paused"]);
    assert_eq!(state_after(&mut worker, &|w| w.resume(id)), ["queued"]);
    assert_eq!(state_after(&mut worker, &|w| w.cancel(id)), ["cancelled"]);
    assert_eq!(
        state_after(&mut worker, &|w| w.fail_job(id, "boom".into())),
        ["failed"]
    );
    // Pending progress is withheld inside the interval and flushed after it.
    worker.note_job_progress();
    assert!(state_after(&mut worker, &|w| w.flush_job_progress()).is_empty());
    std::thread::sleep(crate::runtime::job_events::JOBS_PROGRESS_INTERVAL);
    assert_eq!(
        state_after(&mut worker, &|w| w.flush_job_progress()),
        ["failed"]
    );
    assert!(state_after(&mut worker, &|w| w.flush_job_progress()).is_empty());
}

#[tokio::test]
async fn a_pass_issues_only_what_free_connections_can_carry() {
    const PARTS: i64 = 200;
    static TOTALS: &[(&str, u32)] = &[("wide.bin", PARTS as u32)];
    let release = Arc::new(tokio::sync::Notify::new());
    let addr = body_server(
        4,
        TOTALS,
        Duration::ZERO,
        vec![("wide.bin", release.clone())],
    )
    .await;
    let (mut worker, _events) = fixture_worker();
    let mut server = fixture_server(addr.port());
    server.max_connections = 2;
    server.pipeline_depth = 3;
    worker.catalog.insert_server(&server).unwrap();
    for index in 0..40 {
        let done = worker
            .catalog
            .create_job(
                None,
                "history",
                &worker.downloads.join(format!("history-{index}")),
                None,
                &[part(&format!("old{index}.bin"), 1, 4)],
            )
            .unwrap();
        worker.catalog.set_job_state(done, "done", None).unwrap();
    }
    let parts = (1..=PARTS)
        .map(|number| part("wide.bin", number, 4))
        .collect::<Vec<_>>();
    let id = worker
        .catalog
        .create_job(None, "Wide", &worker.downloads.join("wide"), None, &parts)
        .unwrap();
    let waiting = worker
        .catalog
        .create_job(
            None,
            "Waiting",
            &worker.downloads.join("waiting"),
            None,
            &[part("later.bin", 1, 4)],
        )
        .unwrap();
    assert!(worker.drive_one().await);
    // Two connections, three pipelined articles each, in (filename, part) order.
    let fetching = worker
        .catalog
        .segments_for_job(id)
        .unwrap()
        .into_iter()
        .filter(|segment| segment.state == "fetching")
        .map(|segment| segment.part)
        .collect::<Vec<_>>();
    assert_eq!(fetching, [1, 2, 3, 4, 5, 6]);
    assert_eq!(worker.in_flight.len(), 6);
    assert_eq!(worker.transfers.len(), 2);
    // A further pass with every connection busy changes nothing, and the job
    // behind it is neither scheduled nor touched.
    assert!(worker.drive_one().await);
    assert_eq!(worker.in_flight.len(), 6);
    assert_eq!(
        worker.catalog.job_by_id(waiting).unwrap().unwrap().state,
        "queued"
    );
    assert_eq!(
        worker.catalog.segments_for_job(waiting).unwrap()[0].state,
        "pending"
    );
    worker.cancel(id);
    worker.cancel(waiting);
    release.notify_waiters();
}

#[tokio::test]
async fn a_drained_job_is_finalized_while_an_earlier_job_holds_every_connection() {
    static TOTALS: &[(&str, u32)] = &[("first.bin", 3), ("second.bin", 1)];
    let (hold_first, hold_second) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    let addr = body_server(
        4,
        TOTALS,
        Duration::ZERO,
        vec![
            ("first.bin", hold_first.clone()),
            ("second.bin", hold_second.clone()),
        ],
    )
    .await;
    let (mut worker, _events) = fixture_worker();
    let mut server = fixture_server(addr.port());
    server.max_connections = 1;
    server.pipeline_depth = 1;
    worker.catalog.insert_server(&server).unwrap();
    let first = worker
        .catalog
        .create_job(
            None,
            "First",
            &worker.downloads.join("first"),
            None,
            &(1..=3)
                .map(|number| part("first.bin", number, 4))
                .collect::<Vec<_>>(),
        )
        .unwrap();
    let second_dir = worker.downloads.join("second");
    let second = worker
        .catalog
        .create_job(
            None,
            "Second",
            &second_dir,
            None,
            &[part("second.bin", 1, 4)],
        )
        .unwrap();
    // The later job gets the only connection while the earlier one is paused.
    worker.pause(first);
    assert!(worker.drive_one().await);
    assert_eq!(
        worker.in_flight.values().collect::<Vec<_>>(),
        [&(second, 0)]
    );
    // The earlier job is runnable again before the later job's reply lands,
    // so it claims the freed connection and blocks on its own reply.
    worker.resume(first);
    hold_second.notify_one();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while worker.catalog.job_by_id(second).unwrap().unwrap().state != "done" {
        worker.drive_one().await;
        assert!(
            std::time::Instant::now() < deadline,
            "second job was not finalized: {:?}",
            worker.catalog.job_by_id(second).unwrap()
        );
    }
    assert_eq!(
        std::fs::read(second_dir.join("second.bin")).unwrap(),
        b"bbbb"
    );
    let first_job = worker.catalog.job_by_id(first).unwrap().unwrap();
    assert_eq!(
        (first_job.state.as_str(), first_job.bytes_done),
        ("fetching", 0)
    );
    assert_eq!(worker.in_flight.len(), 1);
    assert!(worker.catalog.has_pending_segments(first).unwrap());
    worker.cancel(first);
    hold_first.notify_waiters();
}

#[tokio::test]
async fn startup_finalizes_transferred_jobs_queued_behind_a_busy_download() {
    static TOTALS: &[(&str, u32)] = &[("busy.bin", 3)];
    let hold = Arc::new(tokio::sync::Notify::new());
    let addr = body_server(4, TOTALS, Duration::ZERO, vec![("busy.bin", hold.clone())]).await;
    let (mut worker, _events) = fixture_worker();
    let mut server = fixture_server(addr.port());
    server.max_connections = 1;
    server.pipeline_depth = 1;
    worker.catalog.insert_server(&server).unwrap();
    let busy = worker
        .catalog
        .create_job(
            None,
            "Busy",
            &worker.downloads.join("busy"),
            None,
            &(1..=3)
                .map(|number| part("busy.bin", number, 4))
                .collect::<Vec<_>>(),
        )
        .unwrap();
    // Interrupted after its transfers: nothing pending, never finalized.
    let drained = worker
        .catalog
        .create_job(
            None,
            "Drained",
            &worker.downloads.join("drained"),
            None,
            &[part("gone.bin", 1, 4)],
        )
        .unwrap();
    let gone = worker.catalog.segments_for_job(drained).unwrap()[0].id;
    worker
        .catalog
        .set_segment_state(gone, "missing", None)
        .unwrap();
    worker.check_runnable_jobs_for_completion();
    assert!(worker.drive_one().await);
    assert_eq!(
        worker.catalog.job_by_id(drained).unwrap().unwrap().state,
        "failed"
    );
    assert_eq!(
        worker.catalog.job_by_id(busy).unwrap().unwrap().state,
        "fetching"
    );
    assert_eq!(worker.in_flight.len(), 1);
    worker.cancel(busy);
    hold.notify_waiters();
}
