//! Shared visual language for settings only. The HUD and name prompt keep their own style.

use egui::{
    pos2, vec2, Align, Align2, Button, Color32, FontId, Frame, Layout, Margin, Rect, Response,
    RichText, Stroke, StrokeKind, Ui,
};

use super::Section;
use crate::lang::{self, Language};

pub(super) const PAGE: Color32 = Color32::from_rgb(17, 23, 35);
pub(super) const NAV: Color32 = Color32::from_rgb(12, 18, 29);
pub(super) const CARD: Color32 = Color32::from_rgb(26, 35, 51);
pub(super) const LINE: Color32 = Color32::from_rgb(47, 61, 81);
pub(super) const MINT: Color32 = Color32::from_rgb(93, 226, 208);
pub(super) const ROSE: Color32 = Color32::from_rgb(255, 158, 187);
pub(super) const SELECTED: Color32 = Color32::from_rgb(25, 66, 73);
const TEXT: Color32 = Color32::from_rgb(235, 242, 251);
const MUTED: Color32 = Color32::from_rgb(168, 184, 206);
const HOVER: Color32 = Color32::from_rgb(46, 62, 83);

pub(super) fn style(style: &mut egui::Style) {
    style.spacing.item_spacing = vec2(8.0, 9.0);
    style.spacing.button_padding = vec2(11.0, 6.0);
    style.spacing.interact_size.y = 34.0;
    let v = &mut style.visuals;
    v.weak_text_color = Some(MUTED);
    v.window_fill = CARD;
    v.extreme_bg_color = PAGE;
    v.selection.bg_fill = SELECTED;
    v.selection.stroke = Stroke::new(1.5, MINT);
    v.interact_cursor = Some(egui::CursorIcon::PointingHand);
    v.slider_trailing_fill = true;
    v.widgets.noninteractive.fg_stroke.color = TEXT;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    for (widget, fill, edge) in [
        (
            &mut v.widgets.inactive,
            Color32::from_rgb(37, 49, 69),
            Color32::from_rgb(59, 76, 99),
        ),
        (&mut v.widgets.hovered, HOVER, MUTED),
        (&mut v.widgets.active, SELECTED, MINT),
        (&mut v.widgets.open, SELECTED, MINT),
    ] {
        widget.weak_bg_fill = fill;
        widget.bg_fill = fill;
        widget.bg_stroke = Stroke::new(1.0, edge);
        widget.fg_stroke.color = TEXT;
        widget.corner_radius = 7.into();
        widget.expansion = 0.0;
    }
}

pub(super) fn centered(ui: &mut Ui, content: impl FnOnce(&mut Ui)) {
    let width = ui.available_width().min(940.0);
    ui.horizontal_top(|ui| {
        ui.add_space((ui.available_width() - width) * 0.5);
        ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), content);
    });
}

pub(super) fn card(ui: &mut Ui, content: impl FnOnce(&mut Ui)) {
    let pad = if ui.available_width() < 450.0 { 12 } else { 18 };
    Frame::NONE
        .fill(CARD)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(13.0)
        .inner_margin(Margin::same(pad))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui);
        });
}

pub(super) fn hint(ui: &mut Ui, text: impl Into<String>) {
    ui.add(egui::Label::new(RichText::new(text).size(14.0).weak()).wrap());
}

pub(super) fn primary(ui: &mut Ui, text: &str) -> Response {
    ui.add(Button::new(RichText::new(text).color(NAV).strong()).fill(MINT))
}

/// In a narrow single-screen window the control gets a full line of its own.
pub(super) fn row<R>(
    ui: &mut Ui,
    label: &str,
    width: f32,
    control: impl FnOnce(&mut Ui) -> R,
) -> R {
    let available = ui.available_width();
    if available < width + 116.0 {
        ui.label(label);
        return control(ui);
    }
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add_space((ui.available_width() - width).max(0.0));
        ui.allocate_ui_with_layout(
            vec2(width, 34.0),
            Layout::left_to_right(Align::Center),
            control,
        )
        .inner
    })
    .inner
}

pub(super) fn toggle(ui: &mut Ui, label: &str, value: &mut bool) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 34.0), egui::Sense::click());
    #[cfg(test)]
    super::record_probe(&format!("toggle:{label}"), rect);
    if response.clicked() {
        *value = !*value;
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *value, label)
    });
    let track = Rect::from_center_size(rect.right_center() - vec2(21.0, 0.0), vec2(40.0, 22.0));
    let p = ui.painter();
    let lit = response.hovered() || response.has_focus();
    p.text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(15.5),
        if lit { MINT } else { TEXT },
    );
    p.rect_filled(
        track,
        11.0,
        if *value {
            MINT
        } else {
            Color32::from_rgb(77, 94, 117)
        },
    );
    if lit {
        p.rect_stroke(track.expand(2.0), 13.0, (1.0, MINT), StrokeKind::Inside);
    }
    let t = ui.ctx().animate_bool(response.id, *value);
    p.circle_filled(
        track.center() + vec2(18.0 * t - 9.0, 0.0),
        8.0,
        if *value { NAV } else { TEXT },
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

pub(super) fn brand(ui: &mut Ui, language: &Language) {
    ui.horizontal(|ui| {
        let (area, _) = ui.allocate_exact_size(vec2(32.0, 38.0), egui::Sense::hover());
        let c = area.center();
        ui.painter().rect_filled(
            Rect::from_center_size(c + vec2(-2.0, -7.0), vec2(28.0, 15.0)),
            4.0,
            MINT,
        );
        ui.painter().rect_filled(
            Rect::from_center_size(c + vec2(5.0, 9.0), vec2(22.0, 12.0)),
            4.0,
            ROSE,
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(RichText::new("Project Mirai DX").strong().size(16.0));
            ui.label(
                RichText::new(language.tr(lang::BRAND_SUBTITLE))
                    .weak()
                    .size(14.0),
            );
        });
    });
}

pub(super) fn nav_item(
    ui: &mut Ui,
    language: &Language,
    section: Section,
    current: &mut Section,
    width: f32,
    sidebar: bool,
) {
    let (rect, response) = ui.allocate_exact_size(
        vec2(width, if sidebar { 44.0 } else { 34.0 }),
        egui::Sense::click(),
    );
    #[cfg(test)]
    super::record_probe(&format!("nav:{section:?}"), rect);
    if response.clicked() {
        *current = section;
    }
    let active = section == *current;
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::Tab,
            ui.is_enabled(),
            active,
            section.heading(language),
        )
    });
    let hover = response.hovered() || response.has_focus();
    let p = ui.painter();
    let color = if active {
        MINT
    } else if hover {
        TEXT
    } else {
        MUTED
    };
    if active || hover {
        p.rect_filled(rect, 9.0, if active { SELECTED } else { HOVER });
    }
    if response.has_focus() {
        p.rect_stroke(rect, 9.0, (1.0, MINT), StrokeKind::Inside);
    }
    let (anchor, align) = if sidebar {
        let center = rect.left_center() + vec2(24.0, 0.0);
        icon(p, section, center, color);
        (center + vec2(22.0, 0.0), Align2::LEFT_CENTER)
    } else {
        (rect.center(), Align2::CENTER_CENTER)
    };
    p.text(
        anchor,
        align,
        section.title(language),
        FontId::proportional(if sidebar { 16.0 } else { 14.0 }),
        color,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand);
}

fn icon(p: &egui::Painter, section: Section, c: egui::Pos2, color: Color32) {
    let stroke = Stroke::new(1.6, color);
    let line = |x, y, a, b| p.line_segment([c + vec2(x, y), c + vec2(a, b)], stroke);
    let box_at = |x, y, w, h, r| {
        p.rect_stroke(
            Rect::from_center_size(pos2(c.x + x, c.y + y), vec2(w, h)),
            r,
            stroke,
            StrokeKind::Middle,
        )
    };
    match section {
        Section::Window => {
            box_at(0.0, 0.0, 18.0, 15.0, 2.5);
            line(-9.0, -3.0, 9.0, -3.0);
            line(-2.0, -3.0, -2.0, 7.0);
        }
        Section::Video => {
            box_at(0.0, -2.0, 18.0, 13.0, 2.5);
            line(0.0, 5.0, 0.0, 8.0);
            line(-5.0, 8.0, 5.0, 8.0);
        }
        Section::Input => {
            box_at(0.0, 0.0, 20.0, 14.0, 5.0);
            line(-7.0, 0.0, -2.0, 0.0);
            line(-4.5, -2.5, -4.5, 2.5);
            for x in [3.0, 6.0] {
                p.circle_filled(c + vec2(x, 4.5 - x), 1.3, color);
            }
        }
        Section::Audio => {
            for (x, h) in [(-8.0, 2.0), (-4.0, 5.0), (0.0, 9.0), (4.0, 4.0), (8.0, 6.0)] {
                line(x, -h, x, h);
            }
        }
        Section::About => {
            p.circle_stroke(c, 9.0, stroke);
            p.circle_filled(c - vec2(0.0, 4.0), 1.2, color);
            line(0.0, -1.0, 0.0, 5.0);
        }
    }
}
