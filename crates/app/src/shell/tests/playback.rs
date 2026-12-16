use super::*;

fn sample_video() -> Option<Vec<u8>> {
    // ffmpeg is an optional helper; without it playback reports unavailable.
    let output = std::process::Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=96x64:rate=10:duration=1",
            "-c:v",
            "mjpeg",
            "-f",
            "matroska",
            "pipe:1",
        ])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    (output.status.success() && !output.stdout.is_empty()).then_some(output.stdout)
}

#[test]
fn a_partial_video_preview_plays_in_its_tile_from_memory_and_is_never_savable() {
    let mut browser = browser();
    browser.store_memory_preview(1, "photo.jpg".into(), Arc::from(&b"image"[..]), false);
    assert!(!browser.playable(1));
    let Some(video) = sample_video() else {
        return;
    };
    // Only the leading two thirds arrived: playback simply ends early.
    let prefix: Arc<[u8]> = Arc::from(&video[..video.len() * 2 / 3]);
    browser.store_memory_preview(2, "clip.mkv".into(), prefix, true);
    assert!(browser.playable(2) && browser.media_memory[&2].partial);
    browser.save_memory_preview(2);
    assert!(
        browser.media_saving.is_empty(),
        "a partial video was offered for saving"
    );

    let ctx = egui::Context::default();
    browser.start_playback(2, egui::vec2(96.0, 64.0), false);
    assert!(browser.is_playing(2));
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut shown = false;
    while browser.is_playing(2) {
        shown |= browser.playback_frame(&ctx, 2).is_some();
        assert!(Instant::now() < deadline, "playback did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(shown, "no frame was displayed");

    // Stop, and eviction of the bytes, both end a running stream.
    browser.start_playback(2, egui::vec2(96.0, 64.0), false);
    browser.start_playback(2, egui::vec2(96.0, 64.0), false);
    assert!(!browser.is_playing(2));
    browser.start_playback(2, egui::vec2(96.0, 64.0), false);
    browser.evict_memory_preview(2);
    assert!(browser.playing.is_none());
    assert!(!browser.handle.data_dir().join("thumbs").exists());
}
