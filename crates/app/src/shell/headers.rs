//! Header-fetch controls for the active newsgroup; transfer progress is in the footer.
use super::*;

const HEADER_LIMITS: &[(u64, &str)] = &[
    (10_000, "10,000"),
    (25_000, "25,000"),
    (50_000, "50,000"),
    (100_000, "100,000"),
    (250_000, "250,000"),
    (500_000, "500,000"),
    (1_000_000, "1M"),
    (2_500_000, "2.5M"),
    (5_000_000, "5M"),
    (10_000_000, "10M"),
];

impl Browser {
    /// One primary action whose label states its scope, with the scope and
    /// amount in the attached menu.
    pub(super) fn header_controls(&mut self, ui: &mut egui::Ui) {
        let fetching = self.header_progress.is_some();
        let ready = self.selected_group.is_some() && !self.posts_loading && !fetching;
        let label = match self.header_scope {
            HeaderScope::Latest => format!("Fetch latest {}", limit_label(self.header_limit)),
            HeaderScope::New => "Fetch new headers".into(),
            HeaderScope::All => "Fetch all headers".into(),
        };
        // The enclosing toolbar lays out right to left: menu half first.
        let spacing = std::mem::replace(&mut ui.spacing_mut().item_spacing.x, 1.0);
        let options = ui
            .add_enabled(
                !fetching,
                egui::Button::new("")
                    .fill(theme::ACCENT)
                    .stroke(egui::Stroke::NONE)
                    .corner_radius(egui::CornerRadius {
                        nw: 0,
                        sw: 0,
                        ne: 8,
                        se: 8,
                    })
                    .min_size(egui::vec2(28.0, 32.0)),
            )
            .on_hover_text("Choose which headers to fetch.");
        options.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, !fetching, "Header fetch options")
        });
        chevron(ui.painter(), options.rect.center(), theme::INK);
        ui.spacing_mut().item_spacing.x = spacing;
        let fetch = ui
            .add_enabled(
                ready,
                egui::Button::new(egui::RichText::new(label).size(14.0).color(theme::INK))
                    .fill(theme::ACCENT)
                    .stroke(egui::Stroke::NONE)
                    .corner_radius(egui::CornerRadius {
                        nw: 8,
                        sw: 8,
                        ne: 0,
                        se: 0,
                    })
                    .min_size(egui::vec2(0.0, 32.0)),
            )
            .on_hover_text("Fetch article headers for this group. Ranges already cached are skipped; progress and Cancel appear in the status bar.");
        if fetch.clicked() {
            self.fetch_selected_headers();
        }
        self.preview_open("fetch", &options);
        menu_end(&options, |ui| {
            ui.set_width(290.0);
            ui.label(theme::caption("FETCH ARTICLE HEADERS"));
            for (scope, label, description) in [
                (
                    HeaderScope::Latest,
                    "Latest",
                    "The newest headers, up to the amount below.",
                ),
                (
                    HeaderScope::New,
                    "New since last fetch",
                    "Only articles newer than the cache.",
                ),
                (
                    HeaderScope::All,
                    "All available on server",
                    "Everything the server retains, including older gaps.",
                ),
            ] {
                ui.radio_value(&mut self.header_scope, scope, label)
                    .on_hover_text(description);
            }
            if self.header_scope == HeaderScope::Latest {
                ui.separator();
                ui.label(theme::caption("AMOUNT"));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                    for &(limit, label) in HEADER_LIMITS {
                        ui.selectable_value(&mut self.header_limit, limit, label);
                    }
                });
            }
            ui.separator();
            if ui
                .add_enabled(ready, egui::Button::new("Fetch now"))
                .clicked()
            {
                self.fetch_selected_headers();
                ui.close();
            }
        });
    }
}

fn limit_label(limit: u64) -> String {
    HEADER_LIMITS
        .iter()
        .find_map(|&(have, label)| (have == limit).then_some(label))
        .map(str::to_owned)
        .unwrap_or_else(|| limit.to_string())
}
