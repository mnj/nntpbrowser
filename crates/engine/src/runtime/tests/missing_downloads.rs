//! History entries whose output folder was removed outside the app.
use super::*;

fn job(worker: &Worker, dest: &Path, name: &str, state: &str) -> i64 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = worker
        .catalog
        .create_job(
            None,
            name,
            dest,
            None,
            &[NewSegment {
                filename: "article.bin".into(),
                part: 1,
                message_id: format!("missing-{}@test", NEXT.fetch_add(1, Ordering::Relaxed)),
                begin: 0,
                end: 4,
                article: None,
            }],
        )
        .unwrap();
    worker.catalog.set_job_state(id, state, None).unwrap();
    id
}

fn deleted(events: &mut UnboundedReceiver<Event>, id: i64) {
    assert!(matches!(
        events.try_recv().unwrap(),
        Event::DownloadDeleted { job_id, remove_files: true } if job_id == id
    ));
    assert!(matches!(events.try_recv().unwrap(), Event::Jobs(_)));
}

#[tokio::test]
async fn missing_saved_media_folder_without_article_link_is_removed() {
    let (mut worker, mut events) = fixture_worker();
    std::fs::create_dir_all(&worker.downloads).unwrap();
    // Unsubscribing nulls post_id; the folder name no longer matches the job name.
    let folder = worker
        .downloads
        .join("saved-media-268635-1792329873906445932");
    let id = job(&worker, &folder, "Photo 1.jpg", "done");
    worker.delete_download(id, true);
    deleted(&mut events, id);
    assert!(worker.catalog.job_by_id(id).unwrap().is_none());

    // The same folder shape is recognized as dedicated when it still exists.
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("Photo 1.jpg"), b"image").unwrap();
    let id = job(&worker, &folder, "Photo 1.jpg", "done");
    worker.delete_download(id, true);
    deleted(&mut events, id);
    assert!(!folder.exists());
}

#[tokio::test]
async fn jobs_sharing_a_missing_folder_are_removed_but_an_existing_one_is_refused() {
    let (mut worker, mut events) = fixture_worker();
    std::fs::create_dir_all(&worker.downloads).unwrap();
    let folder = worker.downloads.join("Description-265637");
    let first = job(&worker, &folder, "Description", "done");
    let second = job(&worker, &folder, "Description again", "done");
    worker.delete_download(first, true);
    deleted(&mut events, first);
    worker.delete_download(second, true);
    deleted(&mut events, second);
    assert!(worker.catalog.list_jobs().unwrap().is_empty());

    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("keep.bin"), b"keep").unwrap();
    let first = job(&worker, &folder, "Description", "done");
    let _second = job(&worker, &folder, "Description again", "done");
    worker.delete_download(first, true);
    match events.try_recv().unwrap() {
        Event::DownloadDeleteFailed { job_id, error } => {
            assert_eq!(job_id, first);
            assert!(error.contains("another download"));
        }
        event => panic!("unexpected event: {event:?}"),
    }
    assert_eq!(std::fs::read(folder.join("keep.bin")).unwrap(), b"keep");
    assert!(worker.catalog.job_by_id(first).unwrap().is_some());
}

#[tokio::test]
async fn prune_removes_only_finished_jobs_whose_folder_is_missing() {
    let (mut worker, mut events) = fixture_worker();
    std::fs::create_dir_all(&worker.downloads).unwrap();
    let present = worker.downloads.join("Present-1");
    std::fs::create_dir_all(&present).unwrap();
    std::fs::write(present.join("keep.bin"), b"keep").unwrap();
    let gone = worker.downloads.join("Gone-2");
    let kept = job(&worker, &present, "Present", "done");
    let mut finished = Vec::new();
    for state in ["done", "failed", "cancelled"] {
        finished.push(job(&worker, &gone, state, state));
    }
    let mut unfinished = Vec::new();
    for state in ["queued", "fetching", "paused", "repair"] {
        unfinished.push(job(&worker, &gone, state, state));
    }
    worker.paused.insert(finished[0]);
    worker.on_command(Command::PruneMissingDownloads).await;
    assert!(matches!(
        events.try_recv().unwrap(),
        Event::DownloadsPruned { removed: 3 }
    ));
    let mut expected = vec![kept];
    expected.extend(&unfinished);
    match events.try_recv().unwrap() {
        Event::Jobs(jobs) => {
            assert_eq!(jobs.iter().map(|job| job.id).collect::<Vec<_>>(), expected)
        }
        event => panic!("unexpected event: {event:?}"),
    }
    for id in &finished {
        assert!(worker.catalog.segments_for_job(*id).unwrap().is_empty());
        assert_eq!(worker.transfer_generation[id], 1);
    }
    assert!(!worker.paused.contains(&finished[0]));
    assert_eq!(std::fs::read(present.join("keep.bin")).unwrap(), b"keep");

    worker.on_command(Command::PruneMissingDownloads).await;
    assert!(matches!(
        events.try_recv().unwrap(),
        Event::DownloadsPruned { removed: 0 }
    ));
}
