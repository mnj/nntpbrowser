use super::*;

mod active;
mod completed;
mod icons;
mod progress;
mod state;
pub(super) use progress::{AggregateProgress, JobProgress};
use state::{DownloadsState, DownloadsTab};

fn download_title(ui: &mut egui::Ui, name: &str, width: f32) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 24.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.add(egui::Label::new(egui::RichText::new(name).size(17.0)).truncate())
                .on_hover_text(name);
        },
    );
}

impl Browser {
    pub(super) fn queue_screen(&mut self, ui: &mut egui::Ui) {
        let id = egui::Id::new("downloads-state");
        let mut state = ui
            .ctx()
            .data_mut(|data| data.get_temp::<DownloadsState>(id))
            .unwrap_or_default();
        dense(ui);
        ui.scope(|ui| {
            ui.spacing_mut().interact_size.y = 32.0;
            ui.horizontal(|ui| {
                ui.label(theme::heading("Downloads"));
                ui.add_space(8.0);
                let pending = self.jobs.iter().filter(|job| job.state != "done").count();
                let completed = self.jobs.len() - pending;
                for (tab, label, count) in [
                    (DownloadsTab::Active, "Transfers", pending),
                    (DownloadsTab::Completed, "Completed", completed),
                ] {
                    if segment(ui, &format!("{label}  {count}"), state.tab == tab) {
                        state.tab = tab;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let picking = self.nzb_pick.is_some();
                    if ui
                        .add_enabled(!picking, egui::Button::new("Import NZB…"))
                        .on_hover_text("Choose an .nzb file to download. Repair (PAR2) files are fetched automatically only when parts are missing.")
                        .clicked()
                    {
                        self.choose_nzb();
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut state.search)
                            .hint_text("Search downloads…")
                            .margin(egui::Margin::symmetric(10, 7))
                            .desired_width((ui.available_width() - 28.0).clamp(80.0, 260.0)),
                    );
                });
            });
        });
        ui.add_space(8.0);
        if std::mem::take(&mut self.show_transfers) {
            state.tab = DownloadsTab::Active;
        }
        if self.nzb_path_open {
            theme::card().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(theme::dim("NZB path"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.nzb_path)
                            .hint_text("/path/to/file.nzb")
                            .desired_width((ui.available_width() - 190.0).max(80.0)),
                    );
                    if primary(ui, "Import") {
                        self.import_typed_nzb();
                    }
                    if ui.button("Cancel").clicked() {
                        self.nzb_path_open = false;
                    }
                });
            });
            ui.add_space(8.0);
        }
        let query = state.search.to_lowercase();
        let jobs = self
            .jobs
            .iter()
            .filter(|job| state.tab.includes(job) && job.name.to_lowercase().contains(&query))
            .cloned()
            .collect::<Vec<_>>();
        match state.tab {
            DownloadsTab::Active => self.active_downloads(ui, &jobs, &mut state),
            DownloadsTab::Completed => self.completed_downloads(ui, &jobs, &mut state),
        }
        self.download_delete_dialog(ui.ctx(), &mut state);
        ui.ctx().data_mut(|data| data.insert_temp(id, state));
    }
}

#[cfg(feature = "ui-preview")]
pub(super) fn preview_completed(ctx: &egui::Context, delete: Option<(JobRow, usize)>) {
    let mut state = DownloadsState {
        tab: DownloadsTab::Completed,
        ..Default::default()
    };
    state.delete = delete.map(|(job, file_count)| state::DeleteRequest {
        job,
        file_count,
        scanning: false,
    });
    ctx.data_mut(|data| data.insert_temp(egui::Id::new("downloads-state"), state));
}
