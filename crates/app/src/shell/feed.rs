use super::*;

/// Height shared by the feed bar's buttons, menus and search field.
const CONTROL_HEIGHT: f32 = 32.0;

impl Browser {
    pub(super) fn browse(&mut self, ui: &mut egui::Ui) {
        if self.servers.is_empty() {
            empty_state(
                ui,
                "Add a news server",
                "Connect to a Usenet provider, then choose the newsgroups you want to browse.",
            );
            ui.vertical_centered(|ui| {
                if primary(ui, "Add a server") {
                    self.begin_new_server();
                }
            });
            return;
        }
        if self.selected_group.is_none() {
            empty_state(
                ui,
                "Choose a newsgroup",
                "Pick a subscribed group in the sidebar, or use Subscribe to find groups on a server. Articles lists a group with the selected article underneath; Gallery shows its media as tiles.",
            );
            return;
        }
        self.feed_bar(ui);
        if self.view == BrowseView::Gallery && self.gallery_bar(ui) {
            self.reload_posts();
        }
        let posts = self.filtered_posts();
        match self.view {
            BrowseView::Articles => self.articles(ui, &posts),
            BrowseView::Gallery => self.gallery(ui, &posts),
        }
    }

    /// Shared empty/loading explanation for the Articles and Gallery panes.
    pub(super) fn empty_feed(&mut self, ui: &mut egui::Ui) {
        let searching = !self.search.is_empty();
        let (title, body) = if self.header_progress.is_some() {
            (
                "Fetching article headers…",
                "Articles appear here as soon as the first batch is cached.",
            )
        } else if self.posts_loading {
            (
                "Loading articles…",
                "Reading this group’s local header cache.",
            )
        } else if self.posts.is_empty() && searching {
            (
                "No matches",
                "No cached article in this group matches your search.",
            )
        } else if self.posts.is_empty() {
            (
                "No cached articles yet",
                "Choose a range above and press Get article headers.",
            )
        } else if self.posts_full {
            (
                "Nothing in this filter yet",
                "None of the loaded articles match. Older cached articles may.",
            )
        } else {
            (
                "Nothing in this filter",
                "Try All articles, or fetch older headers.",
            )
        };
        empty_state(ui, title, body);
        ui.vertical_centered(|ui| {
            if searching && self.posts.is_empty() && !self.posts_loading {
                if ui.button("Clear search").clicked() {
                    self.search.clear();
                    self.reload_posts();
                }
            } else if self.posts_full
                && ui
                    .add_enabled(
                        !self.posts_loading,
                        egui::Button::new("Show more cached articles"),
                    )
                    .clicked()
            {
                self.load_more();
            }
        });
    }

    pub(super) fn feed_bar(&mut self, ui: &mut egui::Ui) {
        dense(ui);
        ui.spacing_mut().interact_size.y = CONTROL_HEIGHT;
        // Trailing actions are laid out first, so the search field takes
        // whatever width remains at every window size.
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), CONTROL_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let selected = self.selection.len();
                if selected > 0
                    && ui
                        .button("Clear")
                        .on_hover_text("Clear the article selection")
                        .clicked()
                {
                    self.selection.clear();
                }
                let label = if selected == 0 {
                    "Download selected".to_owned()
                } else {
                    format!("Download selected ({selected})")
                };
                if ui
                    .add_enabled(selected > 0, primary_button(&label))
                    .on_hover_text(
                        "Download files from the articles you checked in the list or gallery.",
                    )
                    .on_disabled_hover_text(
                        "Tick articles in the list or gallery to download them together.",
                    )
                    .clicked()
                {
                    self.download_basket();
                }
                self.download_range_menu(ui);
                self.filter_menu(ui);
                if !self.search.is_empty() && ui.button("×").on_hover_text("Clear search").clicked()
                {
                    self.search.clear();
                    self.reload_posts();
                }
                let edit = ui.add(
                    text_field(&mut self.search, "Search articles in this group…")
                        .desired_width(f32::INFINITY),
                );
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.reload_posts();
                }
            },
        );
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            self.header_controls(ui);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.posts_full
                    && ui
                        .add_enabled(!self.posts_loading, egui::Button::new("Show more"))
                        .on_hover_text("Load the next page of cached articles for this group.")
                        .clicked()
                {
                    self.load_more();
                }
                let shown = self.filtered_posts().len();
                let loaded = self.posts.len();
                let text = if shown == loaded {
                    format!("{shown} shown")
                } else {
                    format!("{shown} of {loaded} shown")
                };
                ui.add(egui::Label::new(theme::dim(text)).truncate())
                    .on_hover_text("Cached articles currently displayed from your local header cache. This is not the server's total article count.");
            });
        });
        ui.add_space(2.0);
        let (line, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 2.0), egui::Sense::hover());
        ui.painter().hline(
            line.x_range(),
            line.center().y,
            egui::Stroke::new(1.0, theme::HAIRLINE),
        );
        if self.posts_loading && self.header_progress.is_none() {
            // Activity runs along the divider, so the list below never shifts.
            let t = (ui.input(|input| input.time) * 0.8).fract() as f32;
            let width = line.width() * 0.22;
            let left = line.left() + (line.width() + width) * t - width;
            ui.painter().with_clip_rect(line).rect_filled(
                egui::Rect::from_min_size(egui::pos2(left, line.top()), egui::vec2(width, 2.0)),
                1.0,
                theme::ACCENT,
            );
            ui.ctx().request_repaint();
        }
    }

    fn download_range_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Download range", |ui| {
            ui.set_max_width(320.0);
            ui.label("Download files from cached articles");
            ui.label(theme::dim("All file types in this group's cache matching your search, including articles not shown."));
            ui.add(
                egui::DragValue::new(&mut self.download_limit)
                    .range(1..=u64::MAX)
                    .prefix("Newest "),
            );
            if ui.button("Download newest N articles").clicked() {
                self.queue_group(Some(self.download_limit));
                ui.close();
            }
            if ui.button("Download all cached matches").clicked() {
                self.queue_group(None);
                ui.close();
            }
        });
    }

    fn filter_menu(&mut self, ui: &mut egui::Ui) {
        let filter_name = match self.filter {
            FeedFilter::All => "All articles",
            FeedFilter::Images => "Images",
            FeedFilter::Media => "Images and videos",
            FeedFilter::Sets => "Several files",
            FeedFilter::Repair => "Repair files",
            FeedFilter::Partial => "Missing parts",
        };
        ui.menu_button(format!("Filter: {filter_name}"), |ui| {
            for (filter, label, description) in [
                (FeedFilter::All, "All articles", "Show every cached article."),
                (FeedFilter::Media, "Images and videos", "Articles containing images or videos."),
                (FeedFilter::Images, "Images", "Articles containing image files."),
                (FeedFilter::Sets, "Several files", "Articles containing more than one file."),
                (FeedFilter::Repair, "Repair files (PAR2)", "Articles containing PAR2 data used to repair damaged or missing file parts."),
                (FeedFilter::Partial, "Missing file parts", "Articles whose files have fewer cached parts than expected. Older headers may contain the missing parts."),
            ] {
                if ui
                    .selectable_label(self.filter == filter, label)
                    .on_hover_text(description)
                    .clicked()
                {
                    self.filter = filter;
                    self.feed_dirty = true;
                    ui.close();
                }
            }
        });
    }
}
