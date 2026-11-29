use super::*;

pub(super) mod dates;

const TILE_GAP: f32 = 8.0;
const TILE_RADIUS: u8 = 10;
const CAPTION_PAD: f32 = 9.0;
const CAPTION_GAP: f32 = 3.0;
/// Thumbnails fill their frame when cropping keeps at least this share of the
/// image; panoramas and tall scans are letterboxed instead of losing content.
const COVER_MIN_KEPT: f32 = 0.7;

pub(super) struct GridGeometry {
    pub(super) columns: usize,
    pub(super) tile_width: f32,
    pub(super) tile_height: f32,
    pub(super) image_height: f32,
    pub(super) row_height: f32,
    title_height: f32,
    meta_height: f32,
}

impl GridGeometry {
    pub(super) fn new(ui: &egui::Ui, preferred_width: f32) -> Self {
        let available = ui.available_width().max(1.0);
        // Round to the nearest requested density. Flooring would stretch a
        // single "large" card across almost twice its requested width.
        let columns = (available / preferred_width).round().max(1.0) as usize;
        let tile_width =
            ((available - TILE_GAP * (columns - 1) as f32) / columns as f32).clamp(1.0, 360.0);
        let image_height = (tile_width * 2.0 / 3.0).round();
        let (title_height, meta_height) = ui.fonts_mut(|fonts| {
            (
                fonts.row_height(&FontId::proportional(14.0)),
                fonts.row_height(&FontId::proportional(12.5)),
            )
        });
        // Tiles are allocated at exactly this size, so the virtual row pitch
        // and the painted cards cannot drift apart at any tile width.
        let tile_height =
            (image_height + CAPTION_PAD * 2.0 + title_height + CAPTION_GAP + meta_height).ceil();
        Self {
            columns,
            tile_width,
            tile_height,
            image_height,
            row_height: tile_height + TILE_GAP,
            title_height,
            meta_height,
        }
    }
}

/// Where a thumbnail goes inside its frame, and which part of it is sampled.
pub(super) fn thumb_placement(size: egui::Vec2, frame: egui::Rect) -> (egui::Rect, egui::Rect) {
    let whole = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    if size.x <= 0.0 || size.y <= 0.0 || frame.width() <= 0.0 || frame.height() <= 0.0 {
        return (frame, whole);
    }
    let image = size.x / size.y;
    let target = frame.width() / frame.height();
    let kept = (image / target).min(target / image);
    if kept < COVER_MIN_KEPT {
        let fitted = fitted(size, frame.size());
        return (egui::Rect::from_center_size(frame.center(), fitted), whole);
    }
    let uv = if image > target {
        egui::Rect::from_min_max(
            egui::pos2((1.0 - kept) / 2.0, 0.0),
            egui::pos2((1.0 + kept) / 2.0, 1.0),
        )
    } else {
        egui::Rect::from_min_max(
            egui::pos2(0.0, (1.0 - kept) / 2.0),
            egui::pos2(1.0, (1.0 + kept) / 2.0),
        )
    };
    (frame, uv)
}

impl Browser {
    /// Date filter and Gallery options in one row. Returns whether the date
    /// bounds changed and the cached group must be queried again.
    pub(super) fn gallery_bar(&mut self, ui: &mut egui::Ui) -> bool {
        let before = self.gallery_dates.bounds();
        let now = Self::now_unix();
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            dense(ui);
            ui.spacing_mut().interact_size.y = 30.0;
            self.gallery_dates.preset_controls(ui, now);
            ui.add_space(6.0);
            ui.checkbox(&mut self.gallery_auto, format!("Preview media under {} MiB", self.preferences_applied.preview_limit_mib))
                .on_hover_text(format!("Load visible images and videos into a temporary {} MiB memory cache. Nothing is written to disk; use Save in the viewer to keep a file.", self.preferences_applied.preview_cache_mib));
            ui.add_space(6.0);
            ui.label(theme::dim("Tile size"));
            let mut tile_width = self.preferences_applied.gallery_tile_width;
            let response = ui.scope(|ui| {
                ui.spacing_mut().slider_width = 110.0;
                ui.add(egui::Slider::new(&mut tile_width, 140.0..=360.0)
                    .show_value(false).step_by(10.0))
            }).inner.on_hover_text("Resize thumbnails from compact to large.");
            if response.changed() {
                self.set_gallery_tile_width(tile_width, false);
            }
            if response.drag_stopped() || (response.changed() && !response.dragged()) {
                self.set_gallery_tile_width(tile_width, true);
            }
            let posts = self.filtered_posts();
            if ui
                .add_enabled(!posts.is_empty(), egui::Button::new("Select shown"))
                .on_hover_text("Tick every article currently shown in the Gallery.")
                .clicked()
            {
                for index in posts.iter() {
                    self.selection.insert(self.posts[*index].id);
                }
            }
        });
        self.gallery_dates.custom_controls(ui);
        before != self.gallery_dates.bounds()
    }

    pub(super) fn gallery(&mut self, ui: &mut egui::Ui, posts: &[usize]) {
        if posts.is_empty() {
            if self.preview_post.is_none() {
                self.request_media(&[]);
            }
            self.empty_feed(ui);
            return;
        }
        // Borrowed for the frame instead of cloned; nothing below reads `self.jobs`.
        let jobs = std::mem::take(&mut self.jobs);
        let now = Self::now_unix();
        let ids: Vec<i64> = posts.iter().map(|i| self.posts[*i].id).collect();
        let geometry = GridGeometry::new(ui, self.preferences_applied.gallery_tile_width);
        let cols = geometry.columns;
        let rows = posts.len().div_ceil(cols);
        let mut visible = Vec::new();
        let mut near_end = false;
        ui.add_space(4.0);
        // The row pitch below is exact; inherited spacing must not widen it.
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical()
            .id_salt("gallery")
            .auto_shrink([false, false])
            .show_rows(ui, geometry.row_height, rows, |ui, range| {
                if range.end + 1 >= rows {
                    near_end = true;
                }
                for row in range {
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), geometry.row_height),
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = TILE_GAP;
                            ui.set_min_height(geometry.row_height);
                            for col in 0..cols {
                                if let Some(index) = posts.get(row * cols + col) {
                                    let post = self.posts[*index].clone();
                                    let rect = self.tile(ui, &post, &ids, &jobs, &geometry, now);
                                    if ui.is_rect_visible(rect)
                                        && (post.has_image || post.has_video)
                                    {
                                        visible.push(post.id);
                                    }
                                }
                            }
                        },
                    );
                }
            });
        self.jobs = jobs;
        if near_end {
            self.load_more();
        }
        // The open viewer owns request priority until it closes.
        if self.preview_post.is_none() {
            if self.gallery_auto {
                // A viewport larger than the RAM budget must not refetch its
                // evicted tiles every frame; scrolling away permits a later retry.
                self.media_evicted.retain(|id| visible.contains(id));
                self.request_media(&visible);
            } else {
                self.request_media(&[]);
            }
        }
    }

    pub(super) fn tile(
        &mut self,
        ui: &mut egui::Ui,
        post: &PostRow,
        ids: &[i64],
        jobs: &[JobRow],
        geometry: &GridGeometry,
        now: i64,
    ) -> egui::Rect {
        let key = format!("post:{}", post.id);
        if let Some(path) = self.thumb_paths.get(&post.id).cloned() {
            self.decode_later(key.clone(), path);
        }
        let texture = self
            .preview_memory_texture(post.id, false)
            .or_else(|| self.texture(&key));
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(geometry.tile_width, geometry.tile_height),
            egui::Sense::click(),
        );
        let check_rect =
            egui::Rect::from_min_size(rect.min + egui::vec2(8.0, 8.0), egui::vec2(20.0, 20.0));
        let check = ui.interact(
            check_rect.expand(4.0),
            ui.id().with(("tile-check", post.id)),
            egui::Sense::click(),
        );
        let open = self.open_post == Some(post.id);
        let checked = self.selection.contains(&post.id);
        if ui.is_rect_visible(rect) {
            let hovered = response.hovered() || check.hovered();
            let radius = egui::CornerRadius::same(TILE_RADIUS);
            let top = egui::CornerRadius {
                nw: TILE_RADIUS,
                ne: TILE_RADIUS,
                sw: 0,
                se: 0,
            };
            let painter = ui.painter();
            painter.rect_filled(rect, radius, theme::SURFACE);
            let image = egui::Rect::from_min_size(
                rect.min,
                egui::vec2(rect.width(), geometry.image_height),
            );
            painter.rect_filled(image, top, theme::BG);
            if let Some(tex) = &texture {
                let (placed, uv) = thumb_placement(tex.size_vec2(), image);
                let corners = if placed == image {
                    top
                } else {
                    egui::CornerRadius::ZERO
                };
                painter.add(
                    egui::epaint::RectShape::filled(placed, corners, Color32::WHITE)
                        .with_texture(tex.id(), uv),
                );
                if post.has_video {
                    paint_play(painter, image.center());
                }
            } else {
                painter.text(
                    image.center(),
                    egui::Align2::CENTER_CENTER,
                    glyph(post),
                    FontId::new(13.0, egui::FontFamily::Name("semibold".into())),
                    theme::FAINT,
                );
            }

            let job = jobs.iter().rev().find(|job| job.post_id == Some(post.id));
            let bar = egui::Rect::from_min_max(
                egui::pos2(image.left(), image.bottom() - 3.0),
                image.right_bottom(),
            );
            let mut badge = None;
            if let Some(job) = job.filter(|job| is_active(&job.state)) {
                let progress = queue::JobProgress::new(job);
                paint_bar(ui, bar, progress.fraction, progress.animate, progress.color);
                badge = Some((progress.stage, progress.color));
            } else if self.media_pending.contains(&post.id) {
                let (received, total) = self
                    .media_progress
                    .get(&post.id)
                    .copied()
                    .unwrap_or_default();
                let fraction = if total > 0 {
                    received as f32 / total as f32
                } else {
                    0.0
                };
                paint_bar(ui, bar, fraction, total == 0, theme::ACCENT);
            } else if let Some(job) = job {
                badge = Some((state_label(&job.state), state_color(&job.state)));
            } else if self.media_paths.contains_key(&post.id) {
                badge = Some(("saved", theme::ACCENT));
            } else if post.incomplete {
                badge = Some(("partial", theme::WARN));
            }
            if let Some((label, color)) = badge {
                pill(
                    ui,
                    image.right_top() + egui::vec2(-8.0, 8.0),
                    egui::Align2::RIGHT_TOP,
                    label,
                    color,
                );
            }
            // Unticked boxes appear on hover or once a selection exists, so a
            // wall of thumbnails is not covered in empty controls.
            if checked || hovered || !self.selection.is_empty() {
                paint_tile_check(ui, check_rect, checked, check.hovered());
            }

            let text_left = rect.left() + CAPTION_PAD + 1.0;
            let text_width = (rect.width() - (CAPTION_PAD + 1.0) * 2.0).max(1.0);
            let title_rect = egui::Rect::from_min_size(
                egui::pos2(text_left, image.bottom() + CAPTION_PAD),
                egui::vec2(text_width, geometry.title_height),
            );
            paint_elided(
                ui,
                title_rect,
                &post.title,
                theme::TEXT,
                FontId::proportional(14.0),
                egui::Align::Min,
            );
            let mut meta = format!(
                "{} · {}",
                format_bytes(post.total_bytes),
                age(post.posted_at, now)
            );
            if post.segment_count != 1 {
                meta.push_str(" · ");
                meta.push_str(&parts_label(post.segment_count));
            }
            let meta_rect = egui::Rect::from_min_size(
                egui::pos2(text_left, title_rect.bottom() + CAPTION_GAP),
                egui::vec2(text_width, geometry.meta_height),
            );
            paint_elided(
                ui,
                meta_rect,
                &meta,
                theme::DIM,
                FontId::proportional(12.5),
                egui::Align::Min,
            );

            let (width, color) = if open {
                (2.0, theme::ACCENT)
            } else if checked {
                (1.0, theme::ACCENT.gamma_multiply(0.7))
            } else if hovered {
                (1.0, theme::FAINT)
            } else {
                (1.0, theme::HAIRLINE)
            };
            ui.painter().rect_stroke(
                rect,
                radius,
                egui::Stroke::new(width, color),
                egui::StrokeKind::Inside,
            );
        }

        if check.clicked() {
            self.toggle_selected(post.id);
        } else if response.double_clicked() {
            self.focus_post(post.id);
            if post.has_image || post.has_video {
                self.preview_post = Some(post.id);
            }
        } else if response.clicked() {
            let mods = ui.input(|input| input.modifiers);
            if mods.shift {
                self.select_range(ids, post.id);
            } else if mods.command || mods.ctrl {
                self.toggle_selected(post.id);
                self.focus_post(post.id);
            } else {
                self.anchor = Some(post.id);
                self.focus_post(post.id);
            }
        }
        let (status, _) = status_of(jobs, post);
        response.on_hover_text(format!(
            "{}\n{}\n{} UTC · {} · {} · {} · {status}\nDouble-click to view. Saving is explicit.",
            post.title,
            post.poster,
            format_stamp(post.posted_at),
            format_bytes(post.total_bytes),
            plural(post.file_count, "file", "files"),
            parts_label(post.segment_count),
        ));
        rect
    }
}

fn paint_bar(ui: &egui::Ui, rect: egui::Rect, fraction: f32, indeterminate: bool, color: Color32) {
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 0.0, theme::BG.gamma_multiply(0.75));
    if indeterminate {
        let t = (ui.input(|input| input.time) * 0.8).fract() as f32;
        let width = rect.width() * 0.3;
        let left = rect.left() + (rect.width() + width) * t - width;
        painter.rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(left, rect.top()),
                egui::vec2(width, rect.height()),
            ),
            0.0,
            color,
        );
        ui.ctx().request_repaint();
    } else {
        let mut fill = rect;
        fill.set_width(rect.width() * fraction.clamp(0.0, 1.0));
        painter.rect_filled(fill, 0.0, color);
    }
}

fn paint_play(painter: &egui::Painter, center: egui::Pos2) {
    painter.circle_filled(center, 17.0, theme::BG.gamma_multiply(0.72));
    painter.add(egui::Shape::convex_polygon(
        vec![
            center + egui::vec2(-5.0, -8.0),
            center + egui::vec2(9.0, 0.0),
            center + egui::vec2(-5.0, 8.0),
        ],
        theme::TEXT,
        egui::Stroke::NONE,
    ));
}

/// Selection box drawn over the thumbnail, readable on any image.
fn paint_tile_check(ui: &egui::Ui, rect: egui::Rect, on: bool, hovered: bool) {
    let painter = ui.painter();
    let radius = egui::CornerRadius::same(6);
    if on {
        painter.rect_filled(rect, radius, theme::ACCENT);
        painter.add(egui::Shape::line(
            vec![
                rect.center() + egui::vec2(-4.5, 0.5),
                rect.center() + egui::vec2(-1.5, 3.5),
                rect.center() + egui::vec2(4.5, -3.5),
            ],
            egui::Stroke::new(2.0, theme::INK),
        ));
    } else {
        painter.rect_filled(
            rect,
            radius,
            theme::BG.gamma_multiply(if hovered { 0.85 } else { 0.55 }),
        );
        painter.rect_stroke(
            rect,
            radius,
            egui::Stroke::new(
                1.5,
                if hovered {
                    theme::TEXT
                } else {
                    theme::TEXT.gamma_multiply(0.55)
                },
            ),
            egui::StrokeKind::Inside,
        );
    }
}
