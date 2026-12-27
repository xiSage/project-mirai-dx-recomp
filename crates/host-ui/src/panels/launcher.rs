//! The host supplies pixels and launch state; no file or window access here.

use egui::{
    vec2, Align2, Button, Color32, ColorImage, FontId, Frame, Image, Label, Rect, RichText,
    ScrollArea, StrokeKind, TextureHandle, TextureOptions, Ui, UiBuilder,
};

use super::widgets::*;
use crate::{lang, Action, Language, Launcher};

#[derive(Default)]
pub(crate) struct Artwork {
    icon: Picture,
    scene: Picture,
}

#[derive(Default)]
struct Picture {
    texture: Option<TextureHandle>,
    size: [usize; 2],
    pixels: Vec<u8>,
}

impl Picture {
    fn update(&mut self, ui: &Ui, name: &str, size: [usize; 2], pixels: &[u8]) {
        if pixels.is_empty() || pixels.len() != size[0] * size[1] * 4 {
            *self = Self::default();
        } else if self.size != size || self.pixels != pixels {
            if self.size != size {
                self.texture = None;
                self.size = size;
            }
            let image = ColorImage::from_rgba_unmultiplied(size, pixels);
            let options = TextureOptions::LINEAR;
            if let Some(texture) = &mut self.texture {
                // Keep the presenter's allocation for the next preview frame.
                texture.set_partial([0, 0], image, options);
            } else {
                self.texture = Some(ui.ctx().load_texture(name, image, options));
            }
            self.pixels.clear();
            self.pixels.extend_from_slice(pixels);
        }
    }
}

struct Layout {
    compact: bool,
    wide: bool,
    pad: f32,
    width: f32,
    controls: f32,
    buttons_h: f32,
    header_h: f32,
    preview_w: f32,
}

fn layout(w: f32, h: f32) -> Layout {
    let compact = h < 410.0;
    let wide = w >= 720.0 && !compact;
    let pad = if compact {
        8.0
    } else if wide {
        28.0
    } else {
        16.0
    };
    let margin = if wide { pad * 1.8 } else { pad };
    let width = (w - 2.0 * margin).clamp(1.0, if wide { 1060.0 } else { 460.0 });
    let controls = if wide {
        (width * 0.365).max(280.0)
    } else {
        width
    };
    let buttons_h = if compact { 168.0 } else { 266.0 };
    let header_h = if compact { 44.0 } else { 78.0 };
    let preview_w = if wide {
        (width - controls - pad).min((h - header_h - 2.0 * pad) / 0.6)
    } else {
        ((h - buttons_h - header_h - 3.0 * pad) / 0.6).clamp(0.0, width)
    };
    let preview_w = if preview_w < 90.0 { 0.0 } else { preview_w };
    let width = if wide {
        preview_w + controls + pad
    } else {
        width
    };
    Layout {
        compact,
        wide,
        pad,
        width,
        controls,
        buttons_h,
        header_h,
        preview_w,
    }
}

impl Launcher {
    /// Round up in small steps so dragging an edge doesn't recreate the GPU
    /// texture every pixel. Supersample small previews for smoother silhouettes.
    pub fn preview_size([w, h]: [u32; 2], ppp: f32) -> Option<[usize; 2]> {
        let width = layout(w as f32 / ppp, h as f32 / ppp).preview_w * ppp;
        if width <= 0.0 {
            return None;
        }
        let steps = ((width * 1.5 / 100.0).ceil() as usize).clamp(4, 16);
        Some([steps * 100, steps * 60])
    }
}

pub(crate) fn draw(
    root: &mut Ui,
    launch: &Launcher,
    language: &Language,
    art: &mut Artwork,
    actions: &mut Vec<Action>,
) {
    style(root.style_mut());
    art.icon.update(root, "game-icon", [48, 48], &launch.icon);
    art.scene
        .update(root, "preview", launch.scene_size, &launch.scene);
    egui::CentralPanel::default()
        .frame(Frame::NONE.fill(NAV))
        .show(root, |ui| {
            let Layout {
                compact,
                wide,
                pad,
                width,
                controls,
                buttons_h,
                header_h,
                preview_w,
            } = layout(ui.available_width(), ui.available_height());
            let preview_h = preview_w * 0.6;
            let body_h = if wide {
                preview_h.max(buttons_h)
            } else {
                buttons_h + preview_h + if preview_h > 0.0 { pad } else { 0.0 }
            };
            let size = vec2(width, header_h + body_h);
            let panel = Rect::from_center_size(ui.max_rect().center(), size);
            let top = panel.top().max(pad);
            let x = panel.left();
            let y = top + header_h;
            let p = ui.painter();
            if wide {
                let card = panel.expand(pad * 0.75);
                p.rect_filled(card, 22.0, PAGE);
                p.rect_stroke(card, 22.0, (1.0, LINE), StrokeKind::Inside);
            }
            let time = ui.input(|i| i.time) as f32;
            let icon_size = if compact { 32.0 } else { 48.0 };
            let icon = Rect::from_min_size(egui::pos2(x, top), vec2(icon_size, icon_size));
            if let Some(texture) = &art.icon.texture {
                Image::new(texture).corner_radius(9).paint_at(ui, icon);
            } else {
                p.rect_filled(icon, 9.0, SELECTED);
                bars(ui, icon, 5, time);
            }
            p.text(
                icon.right_center() + vec2(12.0, 0.0),
                Align2::LEFT_CENTER,
                "Project Mirai DX",
                FontId::proportional(if compact || width < 360.0 { 22.0 } else { 30.0 }),
                Color32::WHITE,
            );
            if width > 380.0 {
                bars(
                    ui,
                    Rect::from_center_size(
                        egui::pos2(panel.right() - 40.0, icon.center().y),
                        vec2(80.0, 40.0),
                    ),
                    13,
                    time,
                );
            }
            if preview_h > 0.0 {
                let center = if wide {
                    egui::pos2(x + preview_w * 0.5, y + body_h * 0.5)
                } else {
                    egui::pos2(panel.center().x, y + preview_h * 0.5)
                };
                let preview = Rect::from_center_size(center, vec2(preview_w, preview_h));
                if let Some(texture) = &art.scene.texture {
                    Image::new(texture).corner_radius(14).paint_at(ui, preview);
                } else {
                    p.rect_filled(preview, 14.0, CARD);
                    bars(ui, preview.shrink2(preview.size() * 0.18), 35, time);
                }
                p.rect_stroke(preview, 14.0, (1.0, LINE), StrokeKind::Inside);
            }
            let start = egui::pos2(
                panel.right() - controls,
                y + if wide {
                    (body_h - if launch.error.is_some() { 250.0 } else { 220.0 }).max(0.0) * 0.5
                } else {
                    body_h - buttons_h
                },
            );
            let area = Rect::from_min_size(
                start,
                vec2(controls, (ui.max_rect().bottom() - start.y).max(1.0)),
            );
            ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .min_scrolled_height(1.0)
                    .show(ui, |ui| {
                        controls_ui(ui, launch, language, actions, compact);
                    });
            });
        });
}

fn bars(ui: &Ui, area: Rect, count: usize, time: f32) {
    let step = area.width() / count as f32;
    for i in 0..count {
        let phase = i as f32 * 0.7;
        let h = area.height()
            * (0.32 + 0.19 * (phase + time * 2.0).sin() + 0.1 * (phase * 2.7 - time).cos());
        let center = area.left_center() + vec2(step * (i as f32 + 0.5), 0.0);
        let bar = Rect::from_center_size(center, vec2(step * 0.56, h));
        ui.painter()
            .rect_filled(bar, 3.0, if i < count * 2 / 3 { MINT } else { ROSE });
    }
}

fn controls_ui(
    ui: &mut Ui,
    launch: &Launcher,
    language: &Language,
    actions: &mut Vec<Action>,
    compact: bool,
) {
    let (status, color) = if launch.quitting {
        (lang::LAUNCH_QUITTING, ROSE)
    } else if launch.busy {
        (lang::LAUNCH_BUSY, MINT)
    } else if launch.ready {
        (lang::LAUNCH_READY, MINT)
    } else {
        (lang::LAUNCH_MISSING, ROSE)
    };
    let height = if compact { 29.0 } else { 46.0 };
    if compact {
        ui.spacing_mut().button_padding.y = 3.0;
    }
    ui.spacing_mut().item_spacing.y = if compact { 3.0 } else { 10.0 };
    ui.spacing_mut().interact_size.y = height;
    ui.add(Label::new(RichText::new(language.tr(status)).strong().color(color)).truncate());
    if !launch.path.is_empty() {
        let name = launch
            .path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&launch.path);
        ui.add(
            Label::new(RichText::new(name).small().weak())
                .truncate()
                .show_tooltip_when_elided(false),
        )
        .on_hover_text(&launch.path);
    }
    if let Some(error) = &launch.error {
        ui.add(
            Label::new(
                RichText::new(error.lines().next().unwrap_or_default())
                    .small()
                    .color(ROSE),
            )
            .truncate()
            .show_tooltip_when_elided(false),
        )
        .on_hover_text(error);
    }
    if !compact {
        ui.add_space(4.0);
    }
    let w = ui.available_width();
    if launch.quitting {
        ui.disable();
    }
    let ready = launch.ready && !launch.busy && !launch.quitting;
    for (key, action, enabled, primary) in [
        (lang::LAUNCH_START, Action::StartGame, ready, ready),
        (
            lang::LAUNCH_SELECT,
            Action::SelectAndRecompile,
            !launch.busy,
            !launch.ready && !launch.busy && !launch.quitting,
        ),
    ] {
        let mut text = RichText::new(language.tr(key)).strong();
        if primary {
            text = text.color(NAV);
        }
        let mut button = Button::new(text).min_size(vec2(w, height));
        if primary {
            button = button.fill(MINT);
        }
        let response = ui.add_enabled(enabled, button);
        #[cfg(test)]
        super::record_probe(key, response.rect);
        if response.clicked() {
            actions.push(action);
        }
    }
    ui.horizontal(|ui| {
        let half = (w - ui.spacing().item_spacing.x) * 0.5;
        for (key, action) in [
            (lang::LAUNCH_SETTINGS, Action::OpenSettings),
            (lang::QUIT, Action::Quit),
        ] {
            let response = ui.add_sized([half, height], Button::new(language.tr(key)));
            #[cfg(test)]
            super::record_probe(key, response.rect);
            if response.clicked() {
                actions.push(action);
            }
        }
    });
}
