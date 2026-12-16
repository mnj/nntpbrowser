use super::*;

#[test]
fn header_cancellation_keeps_active_search_and_does_not_record_an_error() {
    let mut browser = browser();
    browser.groups = vec![group(1, 1)];
    browser.pick_group(1, 1);
    browser.view = BrowseView::Gallery;
    browser.search = "landscape".into();
    browser.reload_posts();
    let query = browser.post_request.clone();
    browser.fetch_selected_headers();
    browser.header_tasks.get_mut(&1).unwrap().cancelling = true;
    browser.on_event(Event::HeaderFetchCancelled { group_id: 2 });
    assert!(browser.header_tasks[&1].cancelling);
    browser.on_event(Event::HeaderFetchCancelled { group_id: 1 });
    assert!(browser.header_tasks.is_empty());
    assert!(browser.post_request == query && browser.posts_loading);
    assert!(browser.error_history.is_empty() && browser.error_count == 0);
    assert!(browser.notice.contains("Cached headers kept"));
}

#[test]
fn header_task_stays_cancellable_after_switching_groups() {
    let mut browser = browser();
    browser.groups = vec![group(1, 1), group(2, 1)];
    browser.pick_group(1, 1);
    browser.fetch_selected_headers();
    browser.pick_group(2, 1);
    let next_group_query = browser.post_request.clone();
    assert_eq!(browser.shown_header_task(), Some(1));
    // The other group's fetch does not lock this one's.
    assert!(!browser.fetching_headers());
    browser.fetch_selected_headers();
    assert!(browser.fetching_headers());
    assert_eq!(browser.shown_header_task(), Some(2));
    browser.on_event(Event::HeaderProgress {
        group_id: 1,
        received: 5000,
        stored: 4000,
        first: 1,
        last: 10_000,
        completed: 5000,
        total: 10_000,
    });
    assert_eq!(browser.header_tasks[&1].stored, 4000);
    browser.header_tasks.get_mut(&1).unwrap().cancelling = true;
    browser.on_event(Event::HeaderFetchCancelled { group_id: 1 });
    assert_eq!(
        browser.header_tasks.keys().copied().collect::<Vec<_>>(),
        [2]
    );
    assert!(browser.post_request == next_group_query && browser.posts_loading);
    assert_eq!(browser.selected_group, Some(2));
    assert_eq!(browser.error_count, 0);
}

#[test]
fn cached_articles_stay_pageable_and_searchable_during_a_header_fetch() {
    let mut browser = browser();
    browser.groups = vec![group(1, 1)];
    browser.pick_group(1, 1);
    let request = browser.post_request.clone().unwrap();
    browser.on_event(Event::PostsPage {
        group_id: 1,
        search: request.search,
        after: None,
        posts: (1..=80).map(|id| post(id, 1)).collect(),
    });
    browser.fetch_selected_headers();
    assert!(browser.fetching_headers() && !browser.posts_loading);
    browser.load_more();
    assert!(browser.posts_loading && browser.append_posts);
    browser.search = "sunset".into();
    browser.reload_posts();
    assert_eq!(browser.post_request.as_ref().unwrap().search, "sunset");
    assert!(browser.fetching_headers());
}
