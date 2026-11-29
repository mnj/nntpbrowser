use super::*;

/// One frame at `time` seconds on the frame clock with `key` pressed.
fn press(ctx: &egui::Context, browser: &mut Browser, time: f64, key: egui::Key) {
    let indexes = (0..browser.posts.len()).collect::<Vec<_>>();
    let output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 600.0),
            )),
            time: Some(time),
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        },
        |ui| browser.articles(ui, &indexes),
    );
    output.drop_without_applying_deltas();
}

fn list() -> (egui::Context, Browser) {
    let mut browser = browser();
    browser.view = BrowseView::Articles;
    browser.posts = (1..=60).map(|id| post(id, 1)).collect();
    browser.selected_group = Some(1);
    let ctx = egui::Context::default();
    theme::install(&ctx);
    (ctx, browser)
}

#[test]
fn arrow_keys_open_articles_and_held_keys_only_move_the_highlight() {
    let (ctx, mut browser) = list();

    press(&ctx, &mut browser, 1.00, egui::Key::ArrowDown);
    assert_eq!(
        browser.open_post,
        Some(1),
        "first press opens the first row"
    );
    assert_eq!(browser.key_cursor, None);

    // Presses inside the hold window are a held key: the highlight moves, but
    // the article (and its network read) waits until the keys settle.
    press(&ctx, &mut browser, 1.05, egui::Key::ArrowDown);
    press(&ctx, &mut browser, 1.10, egui::Key::ArrowDown);
    assert_eq!(browser.key_cursor, Some(3));
    assert_eq!(browser.open_post, Some(1));
    assert_eq!(browser.article_requested, Some(1));

    // Not settled yet: 0.17 s after the last move.
    press(&ctx, &mut browser, 1.27, egui::Key::F20);
    assert_eq!(browser.key_cursor, Some(3));
    assert_eq!(browser.open_post, Some(1));

    press(&ctx, &mut browser, 1.29, egui::Key::F20);
    assert_eq!(browser.key_cursor, None);
    assert_eq!(browser.open_post, Some(3));
    assert_eq!(browser.article_requested, Some(3));
    assert_eq!(browser.anchor, Some(3));

    // A press after the hold window opens immediately again.
    press(&ctx, &mut browser, 2.00, egui::Key::End);
    assert_eq!(browser.open_post, Some(60));
    press(&ctx, &mut browser, 3.00, egui::Key::ArrowDown);
    assert_eq!(browser.open_post, Some(60), "the list does not wrap");
    press(&ctx, &mut browser, 4.00, egui::Key::Home);
    assert_eq!(browser.open_post, Some(1));

    press(&ctx, &mut browser, 5.00, egui::Key::Space);
    assert_eq!(browser.selection, HashSet::from([1]));
    press(&ctx, &mut browser, 6.00, egui::Key::Space);
    assert!(browser.selection.is_empty());
}

#[test]
fn list_keys_are_ignored_while_a_dialog_or_viewer_is_open() {
    let (ctx, mut browser) = list();
    browser.options_open = true;
    press(&ctx, &mut browser, 1.0, egui::Key::ArrowDown);
    assert_eq!(browser.open_post, None);

    browser.options_open = false;
    browser.preview_post = Some(5);
    press(&ctx, &mut browser, 2.0, egui::Key::ArrowDown);
    press(&ctx, &mut browser, 3.0, egui::Key::Space);
    assert_eq!(browser.open_post, None);
    assert!(browser.selection.is_empty());
}

#[test]
fn held_keys_scroll_the_highlight_into_view() {
    let (ctx, mut browser) = list();
    press(&ctx, &mut browser, 1.0, egui::Key::ArrowDown);
    let (_, height) = browser.article_viewport;
    assert!(height > 0.0);
    press(&ctx, &mut browser, 2.0, egui::Key::End);
    // The offset applies on the frame the key arrives; the next frame reports it.
    press(&ctx, &mut browser, 3.0, egui::Key::F20);
    let (offset, height) = browser.article_viewport;
    let pitch = 34.0;
    assert!(
        offset + height >= 59.0 * pitch + 30.0 - 0.5,
        "last row must be inside the viewport: offset {offset}, height {height}"
    );
}
