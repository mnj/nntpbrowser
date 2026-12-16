use super::*;

const ROW_HEIGHT: f32 = 30.0;

impl Browser {
    pub(super) fn articles(&mut self, ui: &mut egui::Ui, posts: &[usize]) {
        if posts.is_empty() {
            self.empty_feed(ui);
            return;
        }
        // Borrowed for the frame instead of cloned; nothing below reads `self.jobs`.
        let jobs = std::mem::take(&mut self.jobs);
        let now = Self::now_unix();
        let ids: Vec<i64> = posts.iter().map(|i| self.posts[*i].id).collect();
        let available = ui.available_height();
        let splitter = 8.0;
        let pane_min = 184.0;
        let table_h = (available * self.article_split)
            .clamp(140.0, (available - pane_min - splitter).max(140.0));
        self.column_header(ui, &ids);
        let pitch = ROW_HEIGHT + ui.spacing().item_spacing.y;
        let reveal = self.article_keys(ui, &ids);
        let mut near_end = false;
        let mut area = egui::ScrollArea::vertical()
            .id_salt("articles")
            .max_height((table_h - 28.0).max(80.0))
            .auto_shrink([false, false]);
        if let Some(row) = reveal {
            // Keep the keyboard row inside the viewport without recentring.
            let (offset, height) = self.article_viewport;
            let top = row as f32 * pitch;
            if top < offset {
                area = area.vertical_scroll_offset(top);
            } else if top + ROW_HEIGHT > offset + height {
                area = area.vertical_scroll_offset(top + ROW_HEIGHT - height);
            }
        }
        let output = area.show_rows(ui, ROW_HEIGHT, posts.len(), |ui, range| {
            if range.end + 2 >= posts.len() {
                near_end = true;
            }
            for index in range {
                let post = self.posts[posts[index]].clone();
                self.article_row(ui, &post, &ids, &jobs);
            }
        });
        self.article_viewport = (output.state.offset.y, output.inner_rect.height());
        if near_end {
            self.load_more();
        }

        let (split_rect, split) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), splitter),
            egui::Sense::click_and_drag(),
        );
        let line = if split.hovered() || split.dragged() {
            theme::ACCENT
        } else {
            theme::HAIRLINE
        };
        ui.painter().hline(
            split_rect.x_range(),
            split_rect.center().y,
            egui::Stroke::new(1.0, line),
        );
        if split.dragged() {
            let next = self.article_split + split.drag_delta().y / available.max(1.0);
            self.article_split = next.clamp(0.28, 0.78);
        }
        if split.double_clicked() {
            self.article_split = 0.56;
        }
        self.article_pane(ui, &jobs, now);
        self.jobs = jobs;
    }

    /// Arrow, Page and Home/End keys move through the list; Space ticks the
    /// current article. Returns the row that must be scrolled into view.
    ///
    /// Opening an article reads its body from the server, so a held key only
    /// moves the highlight and the article opens once the keys settle.
    fn article_keys(&mut self, ui: &egui::Ui, ids: &[i64]) -> Option<usize> {
        // Seconds on the frame clock, so the timing is exact under test and
        // unaffected by how long a frame takes to draw.
        const SETTLE: f64 = 0.18;
        const HELD: f64 = 0.25;
        let now = ui.input(|input| input.time);
        if let (Some(id), Some(at)) = (self.key_cursor, self.key_moved_at) {
            if now - at >= SETTLE {
                self.anchor = Some(id);
                self.focus_post(id);
            } else {
                ui.ctx()
                    .request_repaint_after(Duration::from_secs_f64(SETTLE - (now - at)));
            }
        }
        let blocked = self.options_open
            || self.groups_open
            || self.group_layouts_open
            || self.errors_open
            || self.preview_post.is_some()
            || self.overlay.is_some()
            || egui::Popup::is_any_open(ui.ctx())
            || ui.memory(|memory| memory.focused().is_some());
        if blocked || ids.is_empty() {
            return None;
        }
        let page = ((self.article_viewport.1 / (ROW_HEIGHT + ui.spacing().item_spacing.y))
            as usize)
            .max(2)
            - 1;
        let current = self
            .key_cursor
            .or(self.open_post)
            .and_then(|id| ids.iter().position(|other| *other == id));
        let last = ids.len() - 1;
        let (target, toggle) = ui.input(|input| {
            if input.modifiers.any() {
                return (None, false);
            }
            let pressed = |key| input.key_pressed(key);
            let target = if pressed(egui::Key::ArrowDown) {
                Some(current.map_or(0, |row| (row + 1).min(last)))
            } else if pressed(egui::Key::ArrowUp) {
                Some(current.map_or(0, |row| row.saturating_sub(1)))
            } else if pressed(egui::Key::PageDown) {
                Some(current.map_or(0, |row| (row + page).min(last)))
            } else if pressed(egui::Key::PageUp) {
                Some(current.map_or(0, |row| row.saturating_sub(page)))
            } else if pressed(egui::Key::Home) {
                Some(0)
            } else if pressed(egui::Key::End) {
                Some(last)
            } else {
                None
            };
            (target, pressed(egui::Key::Space))
        });
        if toggle {
            if let Some(row) = current {
                self.toggle_selected(ids[row]);
            }
        }
        let row = target.filter(|row| Some(*row) != current)?;
        let held = self.key_moved_at.is_some_and(|at| now - at < HELD);
        self.key_moved_at = Some(now);
        if held {
            self.key_cursor = Some(ids[row]);
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(SETTLE));
        } else {
            self.anchor = Some(ids[row]);
            self.focus_post(ids[row]);
        }
        Some(row)
    }

    pub(super) fn column_header(&mut self, ui: &mut egui::Ui, ids: &[i64]) {
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 28.0), egui::Sense::hover());
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(6), theme::SURFACE);
        let box_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 8.0, rect.center().y - 8.0),
            egui::vec2(16.0, 16.0),
        );
        let all_on = !ids.is_empty() && ids.iter().all(|id| self.selection.contains(id));
        let toggle = ui.interact(
            box_rect,
            egui::Id::new("article-select-all"),
            egui::Sense::click(),
        );
        if toggle.clicked() {
            if all_on {
                for id in ids {
                    self.selection.remove(id);
                }
            } else {
                for id in ids {
                    self.selection.insert(*id);
                }
            }
        }
        paint_check(ui, box_rect, all_on, toggle.hovered());
        let cols = columns_for(rect.width());
        let dim = theme::DIM;
        paint_cells(
            ui,
            rect.left() + 32.0,
            rect,
            &[
                (cols.date, "Date", dim, false, false),
                (cols.title, "Title", dim, false, false),
                (cols.size, "Size", dim, false, true),
                (cols.files, "Files", dim, false, true),
                (cols.parts, "Parts", dim, false, true),
                (cols.gap, "", dim, false, false),
                (cols.poster, "Poster", dim, false, false),
                (cols.status, "Status", dim, false, false),
            ],
        );
        toggle.on_hover_text("Select the articles loaded in this window");
    }

    pub(super) fn article_row(
        &mut self,
        ui: &mut egui::Ui,
        post: &PostRow,
        ids: &[i64],
        jobs: &[JobRow],
    ) {
        ui.push_id(post.id, |ui| {
            let width = ui.available_width();
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(width, ROW_HEIGHT), egui::Sense::click());
            let selected = self.key_cursor.or(self.open_post) == Some(post.id);
            let checked = self.selection.contains(&post.id);
            if ui.is_rect_visible(rect) {
                let bg = if selected {
                    theme::SELECT
                } else if response.hovered() {
                    theme::HOVER
                } else {
                    Color32::TRANSPARENT
                };
                if bg != Color32::TRANSPARENT {
                    ui.painter()
                        .rect_filled(rect, egui::CornerRadius::same(0), bg);
                }
                ui.painter().hline(
                    rect.x_range(),
                    rect.bottom(),
                    egui::Stroke::new(1.0, theme::DIVIDER),
                );
                if checked {
                    ui.painter().rect_filled(
                        egui::Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height())),
                        egui::CornerRadius::same(0),
                        theme::ACCENT,
                    );
                }
                let box_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.left() + 8.0, rect.center().y - 8.0),
                    egui::vec2(16.0, 16.0),
                );
                let box_resp = ui.interact(box_rect, ui.id().with("tick"), egui::Sense::click());
                paint_check(ui, box_rect, checked, box_resp.hovered());
                let (label, color) = status_of(jobs, post);
                let date = format_stamp(post.posted_at);
                let size = format_bytes(post.total_bytes);
                let files = post.file_count.to_string();
                let parts = if post.segment_count > 0 {
                    post.segment_count.to_string()
                } else {
                    "?".into()
                };
                let cols = columns_for(rect.width());
                let title = if selected {
                    theme::TEXT
                } else {
                    theme::TEXT.gamma_multiply(0.92)
                };
                paint_cells(
                    ui,
                    rect.left() + 32.0,
                    rect,
                    &[
                        (cols.date, date.as_str(), theme::DIM, false, false),
                        (cols.title, post.title.as_str(), title, false, false),
                        (cols.size, size.as_str(), theme::TEXT, true, true),
                        (cols.files, files.as_str(), theme::DIM, true, true),
                        (cols.parts, parts.as_str(), theme::DIM, true, true),
                        (cols.gap, "", theme::DIM, false, false),
                        (cols.poster, post.poster.as_str(), theme::DIM, false, false),
                    ],
                );
                let status_rect = egui::Rect::from_min_max(
                    egui::pos2(rect.right() - 8.0 - cols.status, rect.top()),
                    egui::pos2(rect.right() - 8.0, rect.bottom()),
                );
                paint_status(ui, status_rect, label, color);
                let box_clicked = box_resp.clicked();
                let clicked = response.clicked();
                let double = response.double_clicked();
                if box_clicked {
                    self.toggle_selected(post.id);
                } else if double {
                    self.focus_post(post.id);
                    self.download_ids(&[post.id]);
                } else if clicked {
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
            }
            response.clone().on_hover_text(format!(
                "{}\n{}\n{} UTC · {} · {} · {}",
                post.title,
                post.poster,
                format_stamp(post.posted_at),
                format_bytes(post.total_bytes),
                plural(post.file_count, "file", "files"),
                parts_label(post.segment_count)
            ));
            let post_id = post.id;
            let title = post.title.clone();
            response.context_menu(|ui| {
                if ui.button("Download").clicked() {
                    self.download_ids(&[post_id]);
                    ui.close();
                }
                if ui.button("Copy title").clicked() {
                    ui.ctx().copy_text(title);
                    ui.close();
                }
            });
        });
    }
}
