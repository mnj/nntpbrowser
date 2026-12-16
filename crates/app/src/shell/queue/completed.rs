use super::*;
use state::DownloadsState;

const ROW: f32 = 54.0;

impl Browser {
    /// A virtualized table of finished downloads with the selected download's
    /// files underneath, mirroring the Articles list/detail split.
    pub(super) fn completed_downloads(
        &mut self,
        ui: &mut egui::Ui,
        jobs: &[JobRow],
        state: &mut DownloadsState,
    ) {
        let missing = self.library.missing.clone();
        let missing_total = self
            .jobs
            .iter()
            .filter(|job| job.state == "done" && missing.contains(&job.id))
            .count();
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 30.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().button_padding = egui::vec2(10.0, 3.0);
                let noun = if jobs.len() == 1 { "download" } else { "downloads" };
                ui.label(theme::dim(format!("{} completed {noun}", jobs.len())))
                    .on_hover_text("Saved files stay on disk until you delete them.");
                if missing_total > 0 {
                    ui.label(
                        egui::RichText::new(format!("· {missing_total} with a missing folder"))
                            .size(14.0)
                            .color(theme::WARN),
                    );
                    if ui
                        .button("Remove missing from list")
                        .on_hover_text("Removes every finished entry whose folder no longer exists. No files are deleted.")
                        .clicked()
                    {
                        self.handle.send(Command::PruneMissingDownloads);
                    }
                }
                if self.library.loading() {
                    ui.spinner();
                } else if link(ui, "Rescan")
                    .on_hover_text("Check the download folders again after changing files outside the app.")
                    .clicked()
                {
                    self.library.request(&self.jobs, true);
                }
            },
        );
        ui.add_space(4.0);
        if jobs.is_empty() {
            ui.add_space(28.0);
            ui.label(theme::heading(if state.search.is_empty() {
                "No saved downloads yet"
            } else {
                "No matching downloads"
            }));
            ui.label(theme::dim(
                "Completed downloads and media you explicitly save appear here.",
            ));
            return;
        }
        if !jobs.iter().any(|job| Some(job.id) == state.selected) {
            state.selected = jobs.first().map(|job| job.id);
        }
        let items = self.library.items.clone();
        let images = self.library.images.clone();
        let selected = jobs.iter().find(|job| Some(job.id) == state.selected);
        let files = selected.map_or_else(Vec::new, |job| {
            items
                .iter()
                .enumerate()
                .filter(|(_, item)| item.job_id == job.id)
                .map(|(index, _)| index)
                .collect::<Vec<_>>()
        });
        let available = ui.available_height();
        let pane = if files.is_empty() {
            0.0
        } else {
            (available * 0.5).clamp(150.0, 300.0)
        };
        egui::ScrollArea::vertical()
            .id_salt("completed-downloads")
            .max_height((available - pane - 8.0).max(ROW))
            .auto_shrink([false, false])
            .show_rows(ui, ROW, jobs.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for job in &jobs[range] {
                    let count = items.iter().filter(|item| item.job_id == job.id).count();
                    self.completed_row(ui, job, state, missing.contains(&job.id), count);
                }
            });
        if let Some(job) = selected.filter(|_| !files.is_empty()) {
            ui.add_space(8.0);
            theme::card().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(theme::caption(format!("FILES  ({})", files.len())));
                    ui.add(egui::Label::new(theme::dim(&job.name)).truncate());
                });
                let cols = grid_columns(ui.available_width(), 170.0);
                let rows = files.len().div_ceil(cols);
                let width = (ui.available_width() / cols as f32).max(140.0) - 8.0;
                egui::ScrollArea::vertical()
                    .id_salt(("saved-files", job.id))
                    .auto_shrink([false, false])
                    .show_rows(ui, 210.0, rows, |ui, range| {
                        for row in range {
                            ui.horizontal(|ui| {
                                for col in 0..cols {
                                    if let Some(&index) = files.get(row * cols + col) {
                                        self.lib_tile(ui, &items[index], index, &images, width);
                                    }
                                }
                            });
                        }
                    });
            });
        }
        if let Some(slot) = self.overlay {
            self.overlay_ui(ui, &items, &images, slot);
        }
    }

    fn completed_row(
        &mut self,
        ui: &mut egui::Ui,
        job: &JobRow,
        state: &mut DownloadsState,
        missing: bool,
        files: usize,
    ) {
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW), egui::Sense::click());
        let selected = state.selected == Some(job.id);
        if selected || response.hovered() {
            ui.painter().rect_filled(
                rect,
                egui::CornerRadius::same(6),
                if selected {
                    theme::SELECT
                } else {
                    theme::HOVER
                },
            );
        }
        ui.painter().hline(
            rect.x_range(),
            rect.bottom(),
            egui::Stroke::new(1.0, theme::HAIRLINE),
        );
        if response.clicked() {
            state.selected = Some(job.id);
        }
        let inner = rect.shrink2(egui::vec2(12.0, 6.0));
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
            |ui| {
                ui.push_id(("completed", job.id), |ui| {
                    self.download_actions(ui, job, state, missing);
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&job.name).size(15.0).color(theme::TEXT),
                            )
                            .truncate(),
                        );
                        let detail = if missing {
                            egui::RichText::new(format!("Folder missing · {}", job.dest_dir))
                                .size(13.0)
                                .color(theme::WARN)
                        } else {
                            egui::RichText::new(format!(
                                "{} · {} · {}",
                                format_bytes(job.bytes_done),
                                match files {
                                    1 => "1 file".into(),
                                    count => format!("{count} files"),
                                },
                                job.dest_dir
                            ))
                            .size(13.0)
                            .color(theme::DIM)
                        };
                        ui.add(egui::Label::new(detail).truncate())
                            .on_hover_text(&job.dest_dir);
                    });
                });
            },
        );
    }
}
