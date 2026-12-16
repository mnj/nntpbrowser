use super::*;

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
                "Use Fetch headers above to load this group.",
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

    /// One toolbar row plus a fixed-height summary strip. Rarely changed
    /// options live in menus so the article list keeps the vertical space.
    pub(super) fn feed_bar(&mut self, ui: &mut egui::Ui) {
        dense(ui);
        let gallery = self.view == BrowseView::Gallery;
        ui.scope(|ui| {
            ui.spacing_mut().interact_size.y = 32.0;
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.more_menu(ui);
                    self.header_controls(ui);
                    if gallery {
                        self.view_menu(ui);
                        self.dates_menu(ui);
                    }
                    self.filter_menu(ui);
                    let size = egui::vec2(ui.available_width(), 32.0);
                    ui.allocate_ui_with_layout(
                        size,
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| self.search_box(ui),
                    );
                });
            });
        });
        ui.add_space(2.0);
        self.summary_strip(ui);
        ui.add_space(2.0);
    }

    fn search_box(&mut self, ui: &mut egui::Ui) {
        let clear = if self.search.is_empty() { 0.0 } else { 30.0 };
        let edit = ui.add(
            text_field(&mut self.search, "Search this group…")
                .desired_width((ui.available_width() - clear - 20.0).max(60.0)),
        );
        if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.reload_posts();
        }
        if !self.search.is_empty() && ui.small_button("×").on_hover_text("Clear search").clicked()
        {
            self.search.clear();
            self.reload_posts();
        }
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
        let response = chip(ui, filter_name, self.filter != FeedFilter::All)
            .on_hover_text("Choose which cached articles are listed.");
        menu(&response, |ui| {
            ui.label(theme::caption("SHOW"));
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

    fn dates_menu(&mut self, ui: &mut egui::Ui) {
        let label = self.gallery_dates.label();
        let response = chip(ui, label.as_deref().unwrap_or("Any date"), label.is_some())
            .on_hover_text(
                "Limit Gallery to a posting-date range. The whole cached group is searched.",
            );
        let now = Self::now_unix();
        self.preview_open("dates", &response);
        if menu(&response, |ui| self.gallery_dates.menu(ui, now)) == Some(true) {
            self.reload_posts();
        }
    }

    fn view_menu(&mut self, ui: &mut egui::Ui) {
        let response = chip(ui, "View", false).on_hover_text("Tile size and automatic previews.");
        self.preview_open("view", &response);
        menu(&response, |ui| {
            ui.set_width(270.0);
            ui.label(theme::caption("TILE SIZE"));
            let mut tile_width = self.preferences_applied.gallery_tile_width;
            let slider = ui
                .scope(|ui| {
                    ui.spacing_mut().slider_width = 262.0;
                    ui.add(
                        egui::Slider::new(&mut tile_width, 140.0..=360.0)
                            .show_value(false)
                            .step_by(10.0),
                    )
                })
                .inner;
            if slider.changed() {
                self.set_gallery_tile_width(tile_width, false);
            }
            if slider.drag_stopped() || (slider.changed() && !slider.dragged()) {
                self.set_gallery_tile_width(tile_width, true);
            }
            ui.separator();
            ui.checkbox(&mut self.gallery_auto, "Load previews while scrolling");
            ui.label(theme::dim(format!(
                "Visible media under {} MiB loads into a {} MiB memory cache. Nothing is written to disk until you save.",
                self.preferences_applied.preview_limit_mib,
                self.preferences_applied.preview_cache_mib
            )));
        });
    }

    fn more_menu(&mut self, ui: &mut egui::Ui) {
        let response = more_button(ui, "More actions");
        let shown = self.filtered_posts();
        self.preview_open("more", &response);
        menu_end(&response, |ui| {
            // One fixed width: wrapped text must not outgrow the measured popup.
            ui.set_width(280.0);
            ui.label(theme::caption("SELECTION"));
            if ui
                .add_enabled(!shown.is_empty(), egui::Button::new("Select all shown"))
                .clicked()
            {
                for index in shown.iter() {
                    self.selection.insert(self.posts[*index].id);
                }
                ui.close();
            }
            if ui
                .add_enabled(
                    !self.selection.is_empty(),
                    egui::Button::new("Clear selection"),
                )
                .clicked()
            {
                self.selection.clear();
                ui.close();
            }
            ui.separator();
            ui.label(theme::caption("DOWNLOAD WITHOUT SELECTING"));
            ui.label(theme::dim(
                "Every cached article in this group matching the search, including ones not listed yet.",
            ));
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut self.download_limit)
                        .range(1..=u64::MAX)
                        .prefix("Newest "),
                );
                if ui.button("Download").clicked() {
                    self.queue_group(Some(self.download_limit));
                    ui.close();
                }
            });
            if ui.button("Download all cached matches").clicked() {
                self.queue_group(None);
                ui.close();
            }
        });
    }

    /// Counts and selection actions. The strip keeps one height so ticking the
    /// first article never moves the list under the pointer.
    fn summary_strip(&mut self, ui: &mut egui::Ui) {
        let shown = self.filtered_posts().len();
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 28.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().button_padding = egui::vec2(10.0, 3.0);
                if self.selection.is_empty() {
                    let noun = if shown == 1 { "article" } else { "articles" };
                    ui.label(theme::dim(format!("{shown} cached {noun}")))
                        .on_hover_text("Articles listed from your local header cache. This is not the server's total article count.");
                } else {
                    ui.label(
                        egui::RichText::new(format!("{} selected", self.selection.len()))
                            .size(14.0)
                            .color(theme::ACCENT),
                    );
                    if primary(ui, "Download selected") {
                        self.download_basket();
                    }
                    if link(ui, "Clear").clicked() {
                        self.selection.clear();
                    }
                    ui.label(theme::dim(format!("· {shown} listed")));
                }
                if self.posts_loading && self.header_progress.is_none() {
                    ui.spinner();
                    ui.label(theme::dim("Loading cached articles…"));
                } else if self.posts_full && link(ui, "Load more").on_hover_text("List more articles from the local cache.").clicked() {
                    self.load_more();
                }
            },
        );
    }
}
