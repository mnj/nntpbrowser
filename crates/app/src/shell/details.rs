use super::*;

impl Browser {
    pub(super) fn article_pane(&mut self, ui: &mut egui::Ui, jobs: &[JobRow], now: i64) {
        let post = self
            .open_post
            .and_then(|id| self.posts.iter().find(|p| p.id == id))
            .cloned();
        let Some(post) = post else {
            ui.add_space((ui.available_height() * 0.3).clamp(12.0, 60.0));
            ui.vertical_centered(|ui| {
                ui.label(theme::dim(
                    "Select an article to see its files, metadata and preview.",
                ));
            });
            return;
        };
        theme::card().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), 30.0),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    if primary(ui, "Download this article") {
                        self.download_ids(&[post.id]);
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&post.title)
                                    .family(egui::FontFamily::Name("semibold".into()))
                                    .size(18.0)
                                    .color(theme::TEXT),
                            )
                            .truncate(),
                        )
                        .on_hover_text(&post.title);
                    });
                },
            );
            let (label, color) = status_of(jobs, &post);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let facts = [
                    post.poster.clone(),
                    format!("{} UTC", format_stamp(post.posted_at)),
                    age(post.posted_at, now),
                    format_bytes(post.total_bytes),
                    plural(post.file_count, "file", "files"),
                    parts_label(post.segment_count),
                ];
                for fact in facts.iter().filter(|fact| !fact.is_empty()) {
                    ui.label(theme::dim(fact.as_str()));
                    ui.label(egui::RichText::new("  ·  ").color(theme::FAINT).size(14.0));
                }
                ui.label(egui::RichText::new(label).color(color).size(14.0));
                if post.incomplete {
                    ui.label(egui::RichText::new("  ·  ").color(theme::FAINT).size(14.0));
                    ui.label(egui::RichText::new("missing parts").color(theme::WARN).size(14.0))
                        .on_hover_text("Fewer parts are cached than this article expects. Older headers may contain the rest.");
                }
            });
            ui.add_space(6.0);
            let inner_h = ui.available_height().max(60.0);
            let text_article = !post.has_image
                && !post.has_video
                && (self.article_loading
                    || self.article_error.is_some()
                    || self
                        .article_content
                        .as_ref()
                        .is_some_and(|body| !body.binary));
            if text_article {
                self.article_body(ui, inner_h);
                return;
            }
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), inner_h),
                egui::Layout::left_to_right(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    ui.allocate_ui_with_layout(
                        egui::vec2(210.0, inner_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| self.preview_column(ui, &post),
                    );
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), inner_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| self.detail_column(ui, inner_h),
                    );
                },
            );
        });
    }

    fn article_body(&mut self, ui: &mut egui::Ui, height: f32) {
        if self.article_loading {
            ui.add(
                egui::ProgressBar::new(0.0)
                    .animate(true)
                    .text("Downloading selected article…")
                    .fill(theme::ACCENT)
                    .desired_width(ui.available_width()),
            );
        } else if let Some(error) = &self.article_error {
            ui.label(egui::RichText::new(error).color(theme::WARN));
            if ui.button("Retry article body").clicked() {
                self.article_requested = None;
                if let Some(id) = self.open_post {
                    self.focus_post(id);
                }
            }
        } else if let Some(body) = &self.article_content {
            egui::ScrollArea::vertical()
                .id_salt(("article-body", self.open_post))
                .max_height(height)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add(egui::Label::new(&body.text).selectable(true).wrap());
                });
        }
    }

    pub(super) fn preview_column(&mut self, ui: &mut egui::Ui, post: &PostRow) {
        let key = format!("post:{}", post.id);
        if let Some(path) = self.thumb_paths.get(&post.id).cloned() {
            self.decode_later(key.clone(), path);
        }
        let media_key = format!("full:media:{}", post.id);
        if let Some(path) = self
            .media_paths
            .get(&post.id)
            .cloned()
            .filter(|_| post.has_image)
        {
            self.decode_later_scaled(media_key.clone(), path, 2048);
        }
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(210.0, (ui.available_height() - 38.0).clamp(64.0, 150.0)),
            egui::Sense::click(),
        );
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(8), theme::BG);
        if let Some(tex) = self
            .preview_memory_texture(post.id, true)
            .or_else(|| self.texture(&media_key))
            .or_else(|| self.texture(&key))
        {
            let size = fitted(tex.size_vec2(), rect.size() - egui::vec2(8.0, 8.0));
            let image = egui::Rect::from_center_size(rect.center(), size);
            ui.painter().image(
                tex.id(),
                image,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                glyph(post),
                FontId::new(15.0, egui::FontFamily::Name("semibold".into())),
                theme::FAINT,
            );
        }
        if post.has_image && response.hovered() {
            ui.painter().rect_stroke(
                rect,
                egui::CornerRadius::same(8),
                egui::Stroke::new(1.0, theme::ACCENT),
                egui::StrokeKind::Inside,
            );
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if response.clicked() && post.has_image {
            self.preview_post = Some(post.id);
        }
        if post.has_image && ui.button("Open preview").clicked() {
            self.preview_post = Some(post.id);
        }
        if post.has_video && ui.button("Open video").clicked() {
            if let Some(path) = self.media_paths.get(&post.id) {
                open_system(path);
            } else {
                self.preview_post = Some(post.id);
            }
        }
        if self.media_memory.contains_key(&post.id)
            && !self.media_paths.contains_key(&post.id)
            && ui
                .add_enabled(
                    !self.media_saving.contains(&post.id),
                    egui::Button::new("Save media"),
                )
                .clicked()
        {
            self.save_memory_preview(post.id);
        }
        if self.article_loading || self.media_pending.contains(&post.id) {
            ui.label(theme::dim("Loading selected article…"));
        }
    }

    pub(super) fn detail_column(&mut self, ui: &mut egui::Ui, height: f32) {
        ui.set_max_width(ui.available_width());
        ui.label(
            egui::RichText::new(format!("FILES  {}", self.files.len()))
                .size(11.0)
                .color(theme::FAINT),
        );
        let files = self.files.clone();
        if files.is_empty() {
            ui.label(theme::dim("No files recorded for this article."));
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt("article-files")
            .max_height((height - 22.0).max(40.0))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for file in &files {
                    self.file_line(ui, file);
                }
            });
    }

    pub(super) fn file_line(&mut self, ui: &mut egui::Ui, file: &FileRow) {
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 26.0), egui::Sense::hover());
        ui.painter().hline(
            rect.x_range(),
            rect.bottom(),
            egui::Stroke::new(1.0, theme::DIVIDER),
        );
        let kind = file.kind.as_str();
        let kind_color = match kind {
            "image" | "video" => theme::ACCENT,
            "par2" => theme::WARN,
            "archive" => theme::TEXT,
            _ => theme::DIM,
        };
        let size = format_bytes(file.size);
        let parts = parts_label(file.expected_segments);
        let name_w = (rect.width() - 64.0 - 80.0 - 110.0).max(80.0);
        paint_cells(
            ui,
            rect.left(),
            rect,
            &[
                (64.0, kind, kind_color, false, false),
                (name_w, file.name.as_str(), theme::TEXT, false, false),
                (80.0, size.as_str(), theme::DIM, true, true),
                (110.0, parts.as_str(), theme::DIM, false, true),
            ],
        );
    }
}
