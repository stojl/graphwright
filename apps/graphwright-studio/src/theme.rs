use crate::document::Change;
use eframe::egui::{Color32, Context, Stroke, Theme, Visuals};

pub const PAGE: Color32 = Color32::from_rgb(19, 24, 31);
pub const SURFACE: Color32 = Color32::from_rgb(27, 35, 44);
pub const RAISED: Color32 = Color32::from_rgb(38, 48, 60);
pub const LINE: Color32 = Color32::from_rgb(70, 85, 100);
pub const TEXT: Color32 = Color32::from_rgb(226, 233, 239);
pub const MUTED: Color32 = Color32::from_rgb(159, 177, 190);
/// Selection, and the model's own inputs.
pub const ACCENT: Color32 = Color32::from_rgb(122, 224, 193);
/// What feeds the selection.
pub const UPSTREAM: Color32 = Color32::from_rgb(110, 178, 255);
/// What the selection leads to.
pub const DOWNSTREAM: Color32 = Color32::from_rgb(214, 150, 255);
pub const CHANGED: Color32 = Color32::from_rgb(255, 196, 92);
/// Lines in charts, for the run on display and for its baseline.
pub const SERIES: Color32 = Color32::from_rgb(57, 135, 229);
pub const CONTEXT: Color32 = Color32::from_rgb(159, 177, 190);
pub const FAILED: Color32 = Color32::from_rgb(255, 124, 118);

pub fn apply(ctx: &Context) {
    ctx.set_theme(Theme::Dark);
    let mut visuals = Visuals::dark();
    visuals.panel_fill = SURFACE;
    visuals.window_fill = SURFACE;
    visuals.extreme_bg_color = PAGE;
    visuals.override_text_color = Some(TEXT);
    visuals.weak_text_color = Some(MUTED);
    visuals.hyperlink_color = UPSTREAM;
    visuals.selection.bg_fill = Color32::from_rgb(38, 84, 77);
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    ctx.set_visuals_of(Theme::Dark, visuals);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing.y = 5.0;
        style.spacing.button_padding = [8.0, 4.0].into();
    });
}

pub fn change(change: Change) -> Color32 {
    match change {
        Change::Failed | Change::Blocked | Change::NotSet => FAILED,
        Change::OneSided | Change::Unknown => MUTED,
        _ => CHANGED,
    }
}
