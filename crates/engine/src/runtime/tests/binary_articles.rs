//! Encoded attachments are never written to the article-body cache.
use super::*;

const UU: &[u8] = b"begin 644 photo.jpg\r\n#0V%T\r\n`\r\nend\r\n";

async fn binary_server(hits: std::sync::Arc<AtomicUsize>) -> std::net::SocketAddr {
    serve(move |mut sock| {
        let hits = hits.clone();
        async move {
            write_all(&mut sock, b"201 ready\r\n").await;
            assert_eq!(read_line(&mut sock).await, "CAPABILITIES");
            write_all(&mut sock, b"101 caps\r\nOVER\r\n.\r\n").await;
            loop {
                let command = read_line(&mut sock).await;
                if command.is_empty() {
                    break;
                }
                hits.fetch_add(1, Ordering::SeqCst);
                if command == "BODY <photo.jpg-1@test>" {
                    write_multiline(&mut sock, UU).await;
                } else {
                    assert_eq!(command, "BODY <clip.mp4-1@test>");
                    let (encoded, _) =
                        yenc_simd::encode_article(b"video bytes", "clip.mp4", 1, 1, 0, 11);
                    write_multiline(&mut sock, &encoded).await;
                }
            }
        }
    })
    .await
}

fn binary_replies(events: &mut UnboundedReceiver<Event>, pid: i64) -> usize {
    std::iter::from_fn(|| events.try_recv().ok())
        .filter(|event| {
            matches!(event, Event::ArticleContent { post_id, binary: true, text }
                if *post_id == pid && text.contains("binary attachment"))
        })
        .count()
}

#[tokio::test]
async fn binary_selection_writes_no_cache_file_and_is_not_refetched() {
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let addr = binary_server(hits.clone()).await;
    let (mut worker, mut events) = fixture_worker();
    let sid = worker
        .catalog
        .insert_server(&fixture_server(addr.port()))
        .unwrap();
    for (name, title) in [("photo.jpg", "Photo"), ("clip.mp4", "Clip")] {
        let before = hits.load(Ordering::SeqCst);
        let pid = media::add_media_post(&mut worker, sid, title, &[(name, 10, 1)]);
        worker.read_article(pid).await;
        worker.read_article(pid).await;
        assert_eq!(hits.load(Ordering::SeqCst), before + 1);
        assert_eq!(binary_replies(&mut events, pid), 2);
        assert!(!worker.data_dir.join("article-bodies").exists());

        // Removed articles are forgotten: their catalog IDs can be reused.
        worker.purge_group_previews(&HashSet::from([pid]));
        worker.read_article(pid).await;
        assert_eq!(hits.load(Ordering::SeqCst), before + 2);
        assert!(!worker.data_dir.join("article-bodies").exists());
        let _ = binary_replies(&mut events, pid);
    }
}

#[tokio::test]
async fn previously_cached_binary_bodies_are_removed_on_read_without_network() {
    let (mut worker, mut events) = fixture_worker();
    // No listener: any network use would fail the read.
    let sid = worker.catalog.insert_server(&fixture_server(1)).unwrap();
    let pid = media::add_media_post(&mut worker, sid, "Photo", &[("photo.jpg", 10, 1)]);
    let id = "photo.jpg-1@test";
    let legacy = worker.article_cache_path(pid, id);

    worker.store_article_body(pid, id, UU).unwrap();
    assert!(legacy.with_extension("body.zst").exists());
    worker.read_article(pid).await;
    assert_eq!(binary_replies(&mut events, pid), 1);

    // A legacy uncompressed body is removed too, not migrated to zstd.
    worker.binary_articles.clear();
    std::fs::write(legacy.with_extension("message-id"), id).unwrap();
    std::fs::write(&legacy, UU).unwrap();
    worker.read_article(pid).await;
    assert_eq!(binary_replies(&mut events, pid), 1);

    assert_eq!(
        std::fs::read_dir(worker.data_dir.join("article-bodies"))
            .unwrap()
            .count(),
        0
    );
}
