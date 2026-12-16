//! A header fetch never holds up other commands.
use super::*;
use tokio::io::AsyncReadExt;

async fn greet(sock: &mut tokio::net::TcpStream) -> String {
    write_all(sock, b"201 ready\r\n").await;
    assert_eq!(read_line(sock).await, "CAPABILITIES");
    write_all(sock, b"101 caps\r\nOVER\r\n.\r\n").await;
    read_line(sock).await
}

async fn overview(sock: &mut tokio::net::TcpStream, name: &str, first: u64, last: u64) {
    let mut response = String::from("224 overview\r\n");
    for article in first..=last {
        response.push_str(&format!("{article}\tArticle {article}\tPoster\tTue, 10 Mar 2026 12:00:00 +0000\t<{article}@{name}>\t\t10\t1\r\n"));
    }
    response.push_str(".\r\n");
    write_all(sock, response.as_bytes()).await;
}

/// Serves `alt.fast` headers and every body, and never answers `alt.slow`.
async fn slow_and_fast_server() -> std::net::SocketAddr {
    serve(|mut sock| async move {
        let mut line = greet(&mut sock).await;
        let mut group = String::new();
        loop {
            if let Some(name) = line.strip_prefix("GROUP ") {
                group = name.to_owned();
                write_all(&mut sock, format!("211 10 1 10 {name}\r\n").as_bytes()).await;
            } else if line == "LIST OVERVIEW.FMT" {
                write_all(&mut sock, b"500 unsupported\r\n").await;
            } else if line.starts_with("OVER ") && group == "alt.slow" {
                let _ = sock.read(&mut [0; 64]).await;
                return;
            } else if line.starts_with("OVER ") {
                overview(&mut sock, &group, 1, 10).await;
            } else if line.starts_with("BODY ") {
                write_all(&mut sock, b"222 body\r\nhello\r\n.\r\n").await;
            }
            let mut raw = Vec::new();
            loop {
                let mut byte = [0];
                match sock.read(&mut byte).await {
                    Ok(1) if byte[0] == b'\n' => break,
                    Ok(1) if byte[0] == b'\r' => {}
                    Ok(1) => raw.push(byte[0]),
                    _ => return,
                }
            }
            line = String::from_utf8(raw).unwrap();
        }
    })
    .await
}

fn stored_ids(worker: &Worker, server_id: i64, group: &str) -> Vec<String> {
    let mut ids = Vec::new();
    worker
        .headers
        .for_each(server_id, group, |record| ids.push(record.message_id))
        .unwrap();
    ids
}

/// Run the worker's own loop body until `done`, as `run_worker` does.
async fn run_until(worker: &mut Worker, what: &str, mut done: impl FnMut(&mut Worker) -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !done(worker) {
            while let Some(command) = worker.deferred.pop_front() {
                worker.on_command(command).await;
            }
            while let Ok(command) = worker.cmd_rx.try_recv() {
                worker.on_command(command).await;
            }
            let headers = worker.drive_headers().await;
            if !(worker.drive_one().await || headers) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("blocked by the header fetch: {what}"));
}

#[tokio::test]
async fn other_groups_articles_downloads_and_unsubscribe_proceed_during_a_stalled_fetch() {
    let addr = slow_and_fast_server().await;
    let (mut worker, mut events) = fixture_worker();
    let mut server = fixture_server(addr.port());
    server.max_connections = 4;
    let sid = worker.catalog.insert_server(&server).unwrap();
    worker.catalog.set_header_compression(sid, "plain").unwrap();
    let slow = worker.catalog.subscribe(sid, "alt.slow").unwrap();
    let fast = worker.catalog.subscribe(sid, "alt.fast").unwrap();
    let spare = worker.catalog.subscribe(sid, "alt.spare").unwrap();
    let (commands, receiver) = crossbeam_channel::unbounded();
    worker.cmd_rx = receiver;

    commands
        .send(Command::FetchHeaders {
            group_id: slow,
            limit: None,
        })
        .unwrap();
    run_until(&mut worker, "start", |worker| {
        worker
            .pools
            .get(&sid)
            .is_some_and(|pool| pool.active_connections() == 1 && pool.traffic().sent > 40)
    })
    .await;

    // Another group's headers, stored under that group only.
    commands.send(Command::EnsureGroupHeaders(fast)).unwrap();
    run_until(&mut worker, "second group", |worker| {
        worker.catalog.post_count(fast).unwrap() == 10
    })
    .await;
    assert_eq!(worker.catalog.post_count(slow).unwrap(), 0);
    let post = worker.catalog.page_posts(fast, None, 1, None).unwrap()[0].clone();
    assert!(stored_ids(&worker, sid, "alt.fast")
        .iter()
        .all(|id| id.contains("@alt.fast")));

    // Reading and downloading articles.
    commands.send(Command::ReadArticle(post.id)).unwrap();
    run_until(&mut worker, "article", |_| {
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, Event::ArticleContent { .. }))
    })
    .await;
    commands
        .send(Command::QueuePost { post_id: post.id })
        .unwrap();
    run_until(&mut worker, "download", |worker| {
        worker
            .catalog
            .list_jobs()
            .unwrap()
            .first()
            .is_some_and(|job| job.bytes_done > 0 || job.state == "done" || job.state == "failed")
    })
    .await;

    // Unsubscribing an unrelated group, then the fetching one itself.
    for (name, group) in [("alt.spare", spare), ("alt.slow", slow)] {
        commands
            .send(Command::Unsubscribe {
                server_id: sid,
                name: name.into(),
            })
            .unwrap();
        run_until(&mut worker, "unsubscribe", |worker| {
            worker.catalog.group_by_id(group).unwrap().is_none()
        })
        .await;
        assert_eq!(worker.header_fetches.is_empty(), group == slow);
    }
    let events = std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
    let cancelled = events.iter().position(
        |event| matches!(event, Event::HeaderFetchCancelled { group_id } if *group_id == slow),
    );
    let removed = events.iter().position(
        |event| matches!(event, Event::GroupUnsubscribed { group_id, .. } if *group_id == slow),
    );
    assert!(cancelled.is_some() && cancelled < removed);
}

#[tokio::test]
async fn parallel_fetches_on_one_server_never_mix_groups() {
    let addr = serve(|mut sock| async move {
        let mut line = greet(&mut sock).await;
        let mut group = String::new();
        loop {
            if let Some(name) = line.strip_prefix("GROUP ") {
                group = name.to_owned();
                write_all(
                    &mut sock,
                    format!("211 20005 1 20005 {name}\r\n").as_bytes(),
                )
                .await;
            } else if line == "LIST OVERVIEW.FMT" {
                write_all(&mut sock, b"500 unsupported\r\n").await;
            } else if let Some(range) = line.strip_prefix("OVER ") {
                // Sparse ranges: one article each, named after the group the
                // connection really has selected.
                let first = range.split('-').next().unwrap().parse().unwrap();
                overview(&mut sock, &group, first, first).await;
            }
            line = read_line_within(&mut sock, Duration::from_secs(10)).await;
        }
    })
    .await;
    let (mut worker, _events) = fixture_worker();
    let mut server = fixture_server(addr.port());
    server.max_connections = 3;
    let sid = worker.catalog.insert_server(&server).unwrap();
    worker.catalog.set_header_compression(sid, "plain").unwrap();
    let a = worker.catalog.subscribe(sid, "alt.a").unwrap();
    let b = worker.catalog.subscribe(sid, "alt.b").unwrap();
    worker.request_headers(a, HeaderScope::Latest(None));
    worker.request_headers(b, HeaderScope::Latest(None));
    worker.settle_headers().await;
    for (group, name) in [(a, "alt.a"), (b, "alt.b")] {
        assert_eq!(worker.catalog.post_count(group).unwrap(), 2);
        let ids = stored_ids(&worker, sid, name);
        assert_eq!(ids.len(), 2);
        assert!(
            ids.iter().all(|id| id.contains(&format!("@{name}"))),
            "{ids:?}"
        );
    }
}
