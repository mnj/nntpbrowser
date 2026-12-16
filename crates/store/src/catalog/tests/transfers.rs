use super::*;

fn segment(filename: &str, part: i64) -> NewSegment {
    NewSegment {
        filename: filename.into(),
        part,
        message_id: format!("{filename}-{part}@test"),
        begin: 0,
        end: 0,
        article: None,
    }
}

fn plan(catalog: &Catalog, sql: &str, args: impl rusqlite::Params) -> String {
    let conn = catalog.lock();
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let rows = stmt
        .query_map(args, |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    rows.join("\n")
}

#[test]
fn scheduler_queries_use_their_indexes_without_sorting() {
    let path = temp_db();
    let catalog = Catalog::open(&path).unwrap();
    let pending = plan(
        &catalog,
        super::super::transfers::PENDING_SEGMENTS_SQL,
        params![1, 8],
    );
    assert!(
        pending.contains("USING INDEX segment_job_state (job_id=? AND state=?)"),
        "{pending}"
    );
    assert!(!pending.contains("TEMP B-TREE"), "{pending}");
    let exists = plan(
        &catalog,
        super::super::transfers::HAS_PENDING_SQL,
        params![1],
    );
    assert!(
        exists.contains("INDEX segment_job_state (job_id=? AND state=?)"),
        "{exists}"
    );
    let active = plan(
        &catalog,
        super::super::transfers::ACTIVE_JOBS_SQL,
        params![0, 8],
    );
    assert!(active.contains("USING INDEX job_active"), "{active}");
    assert!(!active.contains("TEMP B-TREE"), "{active}");
    drop(catalog);
    let _ = fs::remove_file(path);
}

#[test]
fn version_three_catalog_gains_scheduler_indexes_and_keeps_its_queue() {
    let path = temp_db();
    let catalog = Catalog::open(&path).unwrap();
    let id = catalog
        .create_job(
            None,
            "legacy",
            Path::new("downloads"),
            None,
            &[segment("a.bin", 1), segment("a.bin", 2)],
        )
        .unwrap();
    let first = catalog.segments_for_job(id).unwrap()[0].id;
    catalog.set_segment_state(first, "written", None).unwrap();
    drop(catalog);
    let old = Connection::open(&path).unwrap();
    old.execute_batch("DROP INDEX segment_job_state; DROP INDEX job_active;")
        .unwrap();
    old.execute("PRAGMA user_version=3", []).unwrap();
    drop(old);

    let catalog = Catalog::open(&path).unwrap();
    let (version, indexes): (i64, i64) = {
        let conn = catalog.lock();
        (
            conn.query_row("PRAGMA user_version", [], |row| row.get(0))
                .unwrap(),
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type='index' AND name IN ('segment_job_state','job_active')",
                [],
                |row| row.get(0),
            )
            .unwrap(),
        )
    };
    assert_eq!((version, indexes), (4, 2));
    let parts = catalog.segments_for_job(id).unwrap();
    assert_eq!(
        parts
            .iter()
            .map(|part| part.state.as_str())
            .collect::<Vec<_>>(),
        ["written", "pending"]
    );
    assert_eq!(catalog.pending_segments(id, 8).unwrap(), parts[1..]);
    drop(catalog);

    // A catalog written by a newer release is refused rather than guessed at.
    let newer = Connection::open(&path).unwrap();
    newer.execute("PRAGMA user_version=5", []).unwrap();
    drop(newer);
    assert!(Catalog::open(&path).is_err());
    let _ = fs::remove_file(path);
}

#[test]
fn catalog_commits_stay_fully_synchronous() {
    // The header-publication journal is removed only after its catalog commit;
    // that ordering needs commits that survive power loss (synchronous=FULL).
    let path = temp_db();
    let catalog = Catalog::open(&path).unwrap();
    let level: i64 = catalog
        .lock()
        .query_row("PRAGMA synchronous", [], |row| row.get(0))
        .unwrap();
    assert_eq!(level, 2);
    drop(catalog);
    let _ = fs::remove_file(path);
}

#[test]
fn active_jobs_skip_history_and_page_in_queue_order() {
    let path = temp_db();
    let catalog = Catalog::open(&path).unwrap();
    let mut ids = Vec::new();
    for (index, state) in [
        "done",
        "queued",
        "paused",
        "fetching",
        "failed",
        "cancelled",
        "recovery_fetching",
        "repair",
    ]
    .into_iter()
    .enumerate()
    {
        let id = catalog
            .create_job(
                None,
                state,
                Path::new("downloads"),
                None,
                &[segment(&format!("{index}.bin"), 1)],
            )
            .unwrap();
        catalog.set_job_state(id, state, None).unwrap();
        ids.push(id);
    }
    let states = |jobs: Vec<JobRow>| jobs.into_iter().map(|job| job.state).collect::<Vec<_>>();
    assert_eq!(
        states(catalog.active_jobs_after(0, 2).unwrap()),
        ["queued", "fetching"]
    );
    assert_eq!(
        states(catalog.active_jobs_after(ids[3], 8).unwrap()),
        ["recovery_fetching", "repair"]
    );
    assert!(catalog.active_jobs_after(ids[7], 8).unwrap().is_empty());
    drop(catalog);
    let _ = fs::remove_file(path);
}

#[test]
fn pending_segments_are_bounded_ordered_and_exclude_other_states() {
    let path = temp_db();
    let catalog = Catalog::open(&path).unwrap();
    // Inserted out of order: the scheduler must still see (filename, part).
    let id = catalog
        .create_job(
            None,
            "ordered",
            Path::new("downloads"),
            None,
            &[
                segment("b.bin", 2),
                segment("a.bin", 3),
                segment("b.bin", 1),
                segment("a.bin", 1),
                segment("a.bin", 2),
            ],
        )
        .unwrap();
    let other = catalog
        .create_job(
            None,
            "other",
            Path::new("downloads"),
            None,
            &[segment("z.bin", 1)],
        )
        .unwrap();
    let names = |parts: Vec<SegmentRow>| {
        parts
            .into_iter()
            .map(|part| format!("{}:{}", part.filename, part.part))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(catalog.pending_segments(id, 3).unwrap()),
        ["a.bin:1", "a.bin:2", "a.bin:3"]
    );
    assert_eq!(catalog.segment_count(id).unwrap(), 5);
    let all = catalog.segments_for_job(id).unwrap();
    assert!(catalog.file_has_multiple_segments(id, "a.bin").unwrap());
    assert!(!catalog.file_has_multiple_segments(other, "z.bin").unwrap());

    catalog
        .begin_transfers(id, &[all[0].id, all[1].id], Some("fetching"))
        .unwrap();
    assert_eq!(catalog.job_by_id(id).unwrap().unwrap().state, "fetching");
    assert_eq!(
        names(catalog.pending_segments(id, 16).unwrap()),
        ["a.bin:3", "b.bin:1", "b.bin:2"]
    );
    assert!(catalog.has_pending_segments(id).unwrap());
    let rest = catalog
        .pending_segments(id, 16)
        .unwrap()
        .into_iter()
        .map(|part| part.id)
        .collect::<Vec<_>>();
    catalog.begin_transfers(id, &rest, None).unwrap();
    assert!(!catalog.has_pending_segments(id).unwrap());
    assert!(catalog.has_pending_segments(other).unwrap());
    drop(catalog);
    let _ = fs::remove_file(path);
}

#[test]
fn a_window_of_results_commits_states_bounds_and_progress_together() {
    let path = temp_db();
    let catalog = Catalog::open(&path).unwrap();
    let id = catalog
        .create_job(
            None,
            "window",
            Path::new("downloads"),
            None,
            &(1..=5)
                .map(|part| segment("w.bin", part))
                .collect::<Vec<_>>(),
        )
        .unwrap();
    catalog.set_job_progress(id, 0, 25).unwrap();
    let parts = catalog.segments_for_job(id).unwrap();
    let ids = parts.iter().map(|part| part.id).collect::<Vec<_>>();
    catalog.begin_transfers(id, &ids, Some("fetching")).unwrap();
    let result = |index: usize, outcome| TransferResult {
        job_id: id,
        segment_id: ids[index],
        outcome,
    };
    let written = |server_id, begin, end| TransferOutcome::Written {
        server_id,
        bounds: Some((begin, end)),
        bytes: end - begin,
    };
    catalog
        .apply_transfer_results(&[
            result(0, written(Some(7), 0, 10)),
            result(1, written(None, 10, 30)),
            result(2, TransferOutcome::Missing),
            result(3, TransferOutcome::Failed),
            result(4, TransferOutcome::Requeued),
        ])
        .unwrap();
    let parts = catalog.segments_for_job(id).unwrap();
    assert_eq!(
        parts
            .iter()
            .map(|part| (part.state.as_str(), part.begin, part.end, part.server_id))
            .collect::<Vec<_>>(),
        [
            ("written", 0, 10, Some(7)),
            ("written", 10, 30, None),
            ("missing", 0, 0, None),
            ("failed", 0, 0, None),
            ("pending", 0, 0, None),
        ]
    );
    // Progress accumulates, and the three unresolved parts keep the total
    // above what was received (estimated at the average written size).
    let job = catalog.job_by_id(id).unwrap().unwrap();
    assert_eq!((job.bytes_done, job.bytes_total), (30, 75));

    // An invalid member rejects the whole window; nothing is half-applied.
    let before = catalog.segments_for_job(id).unwrap();
    assert!(catalog
        .apply_transfer_results(&[
            result(4, written(None, 30, 40)),
            result(3, written(None, 9, 3)),
        ])
        .is_err());
    assert_eq!(catalog.segments_for_job(id).unwrap(), before);
    assert_eq!(catalog.job_by_id(id).unwrap().unwrap().bytes_done, 30);
    assert_eq!(catalog.written_file_bytes(id, "w.bin", ids[0]).unwrap(), 20);
    // Resume requeues failed and missing parts together, leaving the rest.
    assert_eq!(catalog.retry_unfinished_segments(id).unwrap(), 2);
    assert_eq!(
        catalog
            .segments_for_job(id)
            .unwrap()
            .iter()
            .map(|part| part.state.as_str())
            .collect::<Vec<_>>(),
        ["written", "written", "pending", "pending", "pending"]
    );
    drop(catalog);
    let _ = fs::remove_file(path);
}
