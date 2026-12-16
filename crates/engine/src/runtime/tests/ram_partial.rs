//! The beginning of a video larger than the preview limit, held only in RAM.
use super::media::add_media_post;
use super::*;
use std::sync::Arc;

async fn settle(worker: &mut Worker) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        worker.drive_previews().await;
        if worker.preview_pending.is_empty() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "preview did not finish"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn large_video_previews_only_its_leading_parts_in_ram_and_cannot_be_saved() {
    let requested = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = requested.clone();
    let addr = serve(move |mut sock| {
        let seen = seen.clone();
        async move {
            write_all(&mut sock, b"201 ready\r\n").await;
            assert_eq!(read_line(&mut sock).await, "CAPABILITIES");
            write_all(&mut sock, b"101 caps\r\n.\r\n").await;
            loop {
                let line = read_line(&mut sock).await;
                if line.is_empty() {
                    break;
                }
                let part: u32 = line
                    .trim_start_matches("BODY <clip.mkv-")
                    .trim_end_matches("@test>")
                    .parse()
                    .unwrap();
                seen.lock().unwrap().push(part);
                let data = vec![b'0' + part as u8; 4];
                let (encoded, _) = yenc_simd::encode_article(
                    &data,
                    "clip.mkv",
                    part,
                    10,
                    u64::from(part - 1) * 4,
                    40,
                );
                write_multiline(&mut sock, &encoded).await;
            }
        }
    })
    .await;
    let (mut worker, mut events) = fixture_worker();
    let mut server = fixture_server(addr.port());
    server.max_connections = 1;
    let sid = worker.catalog.insert_server(&server).unwrap();
    // Forty bytes in ten parts, with a ten-byte preview limit.
    let pid = add_media_post(&mut worker, sid, "Clip", &[("clip.mkv", 40, 10)]);

    worker.preview_media(pid, 10, 0);
    settle(&mut worker).await;
    assert!(std::iter::from_fn(|| events.try_recv().ok())
        .any(|event| matches!(event, Event::PreviewMediaFailed { .. })));
    assert!(requested.lock().unwrap().is_empty());

    worker.preview_media_with(pid, 10, 0, true);
    settle(&mut worker).await;
    let ready = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            Event::PreviewMediaReady {
                bytes,
                partial,
                name,
                ..
            } => Some((bytes, partial, name)),
            Event::PreviewMediaFailed { error, .. } => panic!("{error}"),
            _ => None,
        })
        .unwrap();
    assert!(ready.1);
    assert_eq!(ready.2, "clip.mkv");
    // Two four-byte parts fit below ten bytes; the other eight are untouched.
    assert_eq!(&*ready.0, b"11112222");
    let mut parts = requested.lock().unwrap().clone();
    parts.sort_unstable();
    assert_eq!(parts, vec![1, 2]);
    assert!(worker.catalog.list_jobs().unwrap().is_empty());
    assert!(!worker.downloads.exists());
    for name in ["media-cache", "article-bodies", "thumbs"] {
        assert!(!worker.data_dir.join(name).exists());
    }

    worker.save_preview_media(pid, 0);
    let refused = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            Event::MediaSaveFailed { error, .. } => Some(error),
            Event::MediaSaved { .. } => panic!("a partial video was saved"),
            _ => None,
        })
        .unwrap();
    assert!(refused.contains("beginning"), "{refused}");
    assert!(!worker.downloads.exists());
    drop(ready);
}
