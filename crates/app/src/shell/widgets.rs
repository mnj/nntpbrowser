use super::*;

pub(super) fn server_from_form(form: &Form) -> Option<NewServer> {
    let port = form.port.trim().parse::<u16>().ok()?;
    if form.name.trim().is_empty() || form.host.trim().is_empty() {
        return None;
    }
    Some(NewServer {
        name: form.name.trim().to_string(),
        host: form.host.trim().to_string(),
        port,
        tls: form.tls,
        starttls: form.starttls,
        username: blank(&form.username),
        password: blank(&form.password),
        priority: form.priority.trim().parse().unwrap_or(1),
        max_connections: form.connections.trim().parse::<i64>().unwrap_or(8).max(1),
        pipeline_depth: form.pipeline.trim().parse::<i64>().unwrap_or(8).max(1),
        fill: form.fill,
    })
}

pub(super) fn form_from(server: &ServerRow) -> Form {
    Form {
        name: server.name.clone(),
        host: server.host.clone(),
        port: server.port.to_string(),
        tls: server.tls,
        starttls: server.starttls,
        username: server.username.clone().unwrap_or_default(),
        password: server.password.clone().unwrap_or_default(),
        priority: server.priority.to_string(),
        connections: server.max_connections.to_string(),
        pipeline: server.pipeline_depth.to_string(),
        fill: server.fill,
        enabled: server.enabled,
    }
}

pub(super) fn blank(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

pub(super) fn dense(ui: &mut egui::Ui) {
    ui.spacing_mut().item_spacing = egui::vec2(8.0, 4.0);
    ui.spacing_mut().button_padding = egui::vec2(10.0, 5.0);
}

pub(super) fn nav_tab(ui: &mut egui::Ui, label: &str, selected: bool) -> bool {
    let response = ui.add(
        egui::Button::new(egui::RichText::new(label).size(16.0).color(if selected {
            theme::TEXT
        } else {
            theme::DIM
        }))
        .fill(if selected {
            theme::RAISED
        } else {
            Color32::TRANSPARENT
        })
        .stroke(egui::Stroke::NONE)
        .min_size(egui::vec2(82.0, 38.0)),
    );
    if selected {
        ui.painter().hline(
            response.rect.x_range().shrink(12.0),
            response.rect.bottom() - 2.0,
            egui::Stroke::new(2.0, theme::ACCENT),
        );
    }
    response.clicked()
}

pub(super) fn segment(ui: &mut egui::Ui, label: &str, on: bool) -> bool {
    let text = if on {
        egui::RichText::new(label).color(theme::INK).size(14.0)
    } else {
        egui::RichText::new(label).color(theme::TEXT).size(14.0)
    };
    let fill = if on { theme::ACCENT } else { theme::RAISED };
    ui.add(
        egui::Button::new(text)
            .fill(fill)
            .corner_radius(egui::CornerRadius::same(8))
            .min_size(egui::vec2(0.0, 28.0)),
    )
    .clicked()
}

pub(super) fn primary(ui: &mut egui::Ui, label: &str) -> bool {
    ui.add(primary_button(label)).clicked()
}

/// The single emphasised action of a row. Disabled states dim through egui.
pub(super) fn primary_button(label: &str) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(label)
            .family(egui::FontFamily::Name("semibold".into()))
            .color(theme::INK)
            .size(14.0),
    )
    .fill(theme::ACCENT)
    .stroke(egui::Stroke::NONE)
}

pub(super) fn glyph(post: &PostRow) -> &'static str {
    if post.has_image {
        "IMG"
    } else if post.has_video {
        "VIDEO"
    } else if post.has_par2 {
        "PAR"
    } else {
        "FILE"
    }
}

pub(super) fn status_of(jobs: &[JobRow], post: &PostRow) -> (&'static str, Color32) {
    if let Some(job) = jobs.iter().rev().find(|job| job.post_id == Some(post.id)) {
        return (state_label(&job.state), state_color(&job.state));
    }
    if post.incomplete {
        ("partial", theme::WARN)
    } else {
        ("new", theme::ACCENT)
    }
}

pub(super) fn state_label(state: &str) -> &'static str {
    match state {
        "queued" => "queued",
        "fetching" => "fetching",
        "decoding" => "decoding",
        "repair" => "repair",
        "extract" => "extract",
        "paused" => "paused",
        "failed" => "failed",
        "done" => "done",
        "cancelled" => "cancelled",
        _ => "queued",
    }
}

pub(super) fn state_color(state: &str) -> Color32 {
    match state {
        "failed" | "cancelled" => theme::DANGER,
        "paused" | "repair" | "extract" | "recovery_headers" | "recovery_fetching" => theme::WARN,
        "done" => theme::ACCENT,
        _ => theme::DIM,
    }
}

pub(super) fn is_active(state: &str) -> bool {
    matches!(
        state,
        "queued"
            | "fetching"
            | "decoding"
            | "repair"
            | "extract"
            | "recovery_headers"
            | "recovery_fetching"
    )
}

pub(super) fn trim(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub(super) fn fitted(size: egui::Vec2, max: egui::Vec2) -> egui::Vec2 {
    if size.x <= 0.0 || size.y <= 0.0 {
        return max;
    }
    let scale = (max.x / size.x).min(max.y / size.y).min(1.0);
    size * scale
}

pub(super) fn columns_for(width: f32) -> Columns {
    let wide = width >= 800.0;
    let medium = width >= 640.0;
    // Fixed columns fit their widest value at the table font sizes; the title
    // takes the remainder.
    let date = 124.0;
    let size = 76.0;
    let files = if medium { 50.0 } else { 38.0 };
    let parts = if medium { 58.0 } else { 44.0 };
    let gap = if width >= 760.0 { 14.0 } else { 6.0 };
    // The title is worth more than a clipped poster address in narrow panes.
    let poster = if wide {
        132.0
    } else if width >= 760.0 {
        96.0
    } else {
        0.0
    };
    let status = 88.0;
    let title = (width - date - size - files - parts - gap - poster - status - 40.0).max(40.0);
    Columns {
        date,
        title,
        size,
        files,
        parts,
        gap,
        poster,
        status,
    }
}

/// A coloured dot plus label keeps the status column scannable without
/// colouring whole rows.
pub(super) fn paint_status(ui: &egui::Ui, rect: egui::Rect, label: &str, color: Color32) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let dot = egui::pos2(rect.left() + CELL_PAD + 3.0, rect.center().y + 0.5);
    ui.painter().circle_filled(dot, 3.0, color);
    let text = egui::Rect::from_min_max(
        egui::pos2(dot.x + 9.0, rect.top()),
        egui::pos2(rect.right() - 2.0, rect.bottom()),
    );
    let text_color = if color == theme::ACCENT {
        theme::DIM
    } else {
        color
    };
    paint_elided(
        ui,
        text,
        label,
        text_color,
        FontId::proportional(13.0),
        egui::Align::Min,
    );
}

pub(super) fn parts_label(segments: i64) -> String {
    match segments {
        count if count <= 0 => "parts unknown".into(),
        count => plural(count, "part", "parts"),
    }
}

/// One table cell: width, text, colour, monospace, right-aligned.
pub(super) type Cell<'a> = (f32, &'a str, Color32, bool, bool);

pub(super) fn paint_cells(ui: &egui::Ui, mut x: f32, rect: egui::Rect, cells: &[Cell<'_>]) {
    for (width, text, color, mono, right) in cells {
        if *width <= 0.0 {
            continue;
        }
        let cell =
            egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(*width, rect.height()));
        let font = if *mono {
            FontId::monospace(12.5)
        } else {
            FontId::proportional(13.5)
        };
        let align = if *right {
            egui::Align::Max
        } else {
            egui::Align::Min
        };
        paint_elided(
            ui,
            cell.shrink2(egui::vec2(CELL_PAD, 0.0)),
            text,
            *color,
            font,
            align,
        );
        x += *width;
    }
}

pub(super) const CELL_PAD: f32 = 6.0;

/// Paint one line inside `rect`, ending in an ellipsis when it does not fit.
/// Widths come from the real glyph metrics, so narrow columns never cut a
/// value that would have fitted. egui caches the laid-out galley per job.
pub(super) fn paint_elided(
    ui: &egui::Ui,
    rect: egui::Rect,
    text: &str,
    color: Color32,
    font: FontId,
    align: egui::Align,
) -> f32 {
    if rect.width() < 1.0 || text.is_empty() || !ui.is_rect_visible(rect) {
        return 0.0;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width());
    let galley = ui.painter().layout_job(job);
    let size = galley.size();
    let x = match align {
        egui::Align::Min => rect.left(),
        egui::Align::Center => rect.center().x - size.x / 2.0,
        egui::Align::Max => rect.right() - size.x,
    };
    ui.painter().with_clip_rect(rect).galley(
        egui::pos2(x, rect.center().y - size.y / 2.0),
        galley,
        color,
    );
    size.x
}

pub(super) fn clip_text(ui: &egui::Ui, rect: egui::Rect, text: &str, color: Color32, font: FontId) {
    paint_elided(
        ui,
        rect.shrink2(egui::vec2(4.0, 0.0)),
        text,
        color,
        font,
        egui::Align::Min,
    );
}

/// Single-line input with the same height and corner radius as buttons.
pub(super) fn text_field<'a>(text: &'a mut String, hint: &str) -> egui::TextEdit<'a> {
    egui::TextEdit::singleline(text)
        .hint_text(egui::RichText::new(hint).color(theme::FAINT))
        .margin(egui::Margin::symmetric(10, 6))
}

/// Small rounded label for states and counts.
pub(super) fn pill(
    ui: &egui::Ui,
    anchor: egui::Pos2,
    align: egui::Align2,
    text: &str,
    fg: Color32,
) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(11.5), fg);
    let size = galley.size() + egui::vec2(14.0, 6.0);
    let rect = align.anchor_size(anchor, size);
    ui.painter().rect_filled(
        rect,
        egui::CornerRadius::same(9),
        theme::BG.gamma_multiply(0.82),
    );
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, fg);
}

/// Centred explanation for a pane with nothing to show yet.
pub(super) fn empty_state(ui: &mut egui::Ui, title: &str, body: &str) {
    ui.add_space((ui.available_height() * 0.22).clamp(16.0, 120.0));
    ui.vertical_centered(|ui| {
        ui.label(
            egui::RichText::new(title)
                .family(egui::FontFamily::Name("semibold".into()))
                .size(18.0)
                .color(theme::TEXT),
        );
        ui.add_space(2.0);
        ui.scope(|ui| {
            ui.set_max_width(ui.available_width().min(460.0));
            ui.label(theme::dim(body));
        });
        ui.add_space(6.0);
    });
}

/// "1 file" / "3 files" without the caller repeating the branch.
pub(super) fn plural(count: i64, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

pub(super) fn paint_check(ui: &egui::Ui, rect: egui::Rect, on: bool, hover: bool) {
    let stroke = if on || hover {
        theme::ACCENT
    } else {
        theme::HAIRLINE
    };
    ui.painter().rect_stroke(
        rect,
        egui::CornerRadius::same(4),
        egui::Stroke::new(1.0, stroke),
        egui::StrokeKind::Inside,
    );
    if on {
        ui.painter()
            .rect_filled(rect.shrink(4.0), egui::CornerRadius::same(2), theme::ACCENT);
    }
}

pub(super) fn open_system(path: &Path) {
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

/// Toolbar control that opens a menu: a quiet button with a painted chevron.
/// `active` marks a control whose value differs from its default.
pub(super) fn chip(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let response = ui.add(
        egui::Button::new(
            egui::RichText::new(format!("{label}     "))
                .size(14.0)
                .color(if active { theme::ACCENT } else { theme::TEXT }),
        )
        .fill(theme::RAISED)
        .stroke(egui::Stroke::new(
            1.0,
            if active {
                theme::ACCENT.gamma_multiply(0.6)
            } else {
                theme::HAIRLINE
            },
        ))
        .corner_radius(8)
        .min_size(egui::vec2(0.0, 32.0)),
    );
    chevron(
        ui.painter(),
        egui::pos2(response.rect.right() - 14.0, response.rect.center().y),
        if active { theme::ACCENT } else { theme::DIM },
    );
    response
}

pub(super) fn chevron(painter: &egui::Painter, center: egui::Pos2, color: Color32) {
    painter.line(
        vec![
            center + egui::vec2(-3.5, -1.5),
            center + egui::vec2(0.0, 2.0),
            center + egui::vec2(3.5, -1.5),
        ],
        egui::Stroke::new(1.5, color),
    );
}

/// Square "more actions" button with three painted dots.
pub(super) fn more_button(ui: &mut egui::Ui, hint: &str) -> egui::Response {
    let response = ui
        .add(
            egui::Button::new("")
                .fill(theme::RAISED)
                .stroke(egui::Stroke::new(1.0, theme::HAIRLINE))
                .corner_radius(8)
                .min_size(egui::vec2(32.0, 32.0)),
        )
        .on_hover_text(hint);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, hint));
    for dx in [-5.0, 0.0, 5.0] {
        ui.painter().circle_filled(
            response.rect.center() + egui::vec2(dx, 0.0),
            1.6,
            if response.hovered() {
                theme::TEXT
            } else {
                theme::DIM
            },
        );
    }
    response
}

/// A menu anchored to `response` that stays open while its controls are used.
pub(super) fn menu<R>(
    response: &egui::Response,
    content: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<R> {
    menu_aligned(response, egui::RectAlign::BOTTOM_START, content)
}

/// Like [`menu`], opening leftwards from a control at the right edge.
pub(super) fn menu_end<R>(
    response: &egui::Response,
    content: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<R> {
    menu_aligned(response, egui::RectAlign::BOTTOM_END, content)
}

fn menu_aligned<R>(
    response: &egui::Response,
    align: egui::RectAlign,
    content: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<R> {
    egui::Popup::menu(response)
        .align(align)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
            ui.spacing_mut().button_padding = egui::vec2(10.0, 5.0);
            content(ui)
        })
        .map(|inner| inner.inner)
}

/// Text-only action for secondary commands inside dense rows.
pub(super) fn link(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(label).size(14.0).color(theme::ACCENT)).frame(false),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

impl Browser {
    /// Keeps a named menu open in `ui-preview` fixtures; a no-op in the app.
    pub(super) fn preview_open(&self, name: &str, response: &egui::Response) {
        #[cfg(feature = "ui-preview")]
        if self.preview_menu == Some(name) {
            egui::Popup::open_id(&response.ctx, egui::Popup::default_response_id(response));
        }
        #[cfg(not(feature = "ui-preview"))]
        let _ = (name, response, self.preview_menu);
    }
}
