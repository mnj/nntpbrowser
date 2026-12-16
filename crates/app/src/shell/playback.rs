//! Play a video preview inside its Gallery tile. Frames are decoded from the
//! in-memory bytes by a background ffmpeg pipe; nothing is written to disk and
//! only one tile plays at a time. Sound plays through a windowless ffplay.
use super::*;
use engine::thumbs::{VideoStream, STREAM_FPS};

pub(super) struct Playing {
    pub(super) post_id: i64,
    stream: VideoStream,
    texture: Option<TextureHandle>,
}

impl Browser {
    /// True when this article's in-memory preview is a video.
    pub(super) fn playable(&self, id: i64) -> bool {
        self.media_memory
            .get(&id)
            .is_some_and(|preview| engine::classify(&preview.name) == engine::FileKind::Video)
    }

    pub(super) fn is_playing(&self, id: i64) -> bool {
        self.playing
            .as_ref()
            .is_some_and(|playing| playing.post_id == id)
    }

    pub(super) fn toggle_playback(&mut self, id: i64, size: egui::Vec2) {
        self.start_playback(id, size, true);
    }

    pub(super) fn start_playback(&mut self, id: i64, size: egui::Vec2, sound: bool) {
        if self.is_playing(id) {
            self.playing = None;
            return;
        }
        // Dropping the previous stream stops its decoder first.
        self.playing = None;
        let Some(bytes) = self
            .media_memory
            .get(&id)
            .map(|preview| preview.bytes.clone())
        else {
            return;
        };
        match VideoStream::start(bytes, size.x.round() as u32, size.y.round() as u32, sound) {
            Ok(stream) => {
                self.playing = Some(Playing {
                    post_id: id,
                    stream,
                    texture: None,
                });
            }
            Err(error) => {
                self.notice = format!("video playback unavailable: {error}");
            }
        }
    }

    pub(super) fn stop_playback(&mut self, id: i64) {
        if self.is_playing(id) {
            self.playing = None;
        }
    }

    /// The current frame for a playing tile; ends playback after the last one.
    pub(super) fn playback_frame(&mut self, ctx: &egui::Context, id: i64) -> Option<TextureHandle> {
        let playing = self
            .playing
            .as_mut()
            .filter(|playing| playing.post_id == id)?;
        if let Some(frame) = playing.stream.latest() {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [frame.width as usize, frame.height as usize],
                &frame.rgba,
            );
            match &mut playing.texture {
                Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
                None => {
                    playing.texture = Some(ctx.load_texture(
                        "video-playback",
                        image,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
        } else if playing.stream.finished() {
            self.playing = None;
            return None;
        }
        ctx.request_repaint_after(Duration::from_millis(1000 / u64::from(STREAM_FPS)));
        self.playing.as_ref()?.texture.clone()
    }
}

/// Click area of a tile's play/stop control, separate from its painting so the
/// tile can register it above its own click area.
pub(super) fn play_response(
    ui: &egui::Ui,
    center: egui::Pos2,
    id: i64,
    playing: bool,
) -> egui::Response {
    let rect = egui::Rect::from_center_size(center, egui::vec2(34.0, 34.0));
    let response = ui
        .interact(rect, ui.id().with(("play", id)), egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(if playing {
            "Stop"
        } else {
            "Play this preview here, with sound. It stays in memory."
        });
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            true,
            if playing { "Stop video" } else { "Play video" },
        )
    });
    response
}

/// Round play/stop control painted over a tile.
pub(super) fn paint_play_button(
    painter: &egui::Painter,
    center: egui::Pos2,
    playing: bool,
    hovered: bool,
) {
    painter.circle_filled(
        center,
        17.0,
        Color32::from_black_alpha(if hovered { 220 } else { 170 }),
    );
    painter.circle_stroke(
        center,
        17.0,
        egui::Stroke::new(1.0, Color32::from_white_alpha(90)),
    );
    if playing {
        painter.rect_filled(
            egui::Rect::from_center_size(center, egui::vec2(11.0, 11.0)),
            2,
            Color32::WHITE,
        );
    } else {
        painter.add(egui::Shape::convex_polygon(
            vec![
                center + egui::vec2(-4.5, -7.0),
                center + egui::vec2(7.5, 0.0),
                center + egui::vec2(-4.5, 7.0),
            ],
            Color32::WHITE,
            egui::Stroke::NONE,
        ));
    }
}
