//! Settings that do not capture raw input.

use egui::{vec2, Align2, Button, ComboBox, FontId, Rect, RichText, StrokeKind, Ui};

use super::{widgets::*, State};
use crate::lang::{self, Language};
use crate::model::{Action, Filter, Layout, Mode, Model, Scale, Settings};

fn combo<'a, T: Copy + PartialEq>(
    ui: &mut Ui,
    id: &str,
    value: &mut T,
    all: &[T],
    label: impl Fn(T) -> &'a str,
) -> bool {
    let response = ComboBox::from_id_salt(id)
        .width(ui.available_width())
        .selected_text(label(*value))
        .show_ui(ui, |ui| {
            let mut changed = false;
            for &v in all {
                let response = ui.selectable_value(value, v, label(v));
                #[cfg(test)]
                super::record_probe(&format!("combo:{id}:{}", label(v)), response.rect);
                changed |= response.changed();
            }
            changed
        });
    #[cfg(test)]
    super::record_probe(&format!("combo:{id}"), response.response.rect);
    response.inner.unwrap_or(false)
}

pub(super) fn window(
    ui: &mut Ui,
    language: &Language,
    settings: &mut Settings,
    short: bool,
) -> bool {
    let mut changed = false;
    card(ui, |ui| {
        changed |= row(ui, language.tr(lang::WINDOW_MODE), 166.0, |ui| {
            combo(ui, "Screens", &mut settings.mode, &Mode::ALL, |mode| {
                mode.label(language)
            })
        });
        if settings.mode == Mode::Single {
            if !short {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.strong(language.tr(lang::SCREEN_LAYOUT));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(language.tr(lang::LEGEND_BOTTOM))
                                .small()
                                .color(ROSE),
                        );
                        ui.label(
                            RichText::new(language.tr(lang::LEGEND_TOP))
                                .small()
                                .color(MINT),
                        );
                    });
                });
            }
            let columns = if ui.available_width() >= 532.0 {
                6
            } else if ui.available_width() >= 248.0 {
                3
            } else {
                2
            };
            for layouts in Layout::ALL.chunks(columns) {
                ui.columns(columns, |uis| {
                    for (ui, &layout) in uis.iter_mut().zip(layouts) {
                        if tile(ui, language, layout, settings.layout == layout, short)
                            && settings.layout != layout
                        {
                            settings.layout = layout;
                            changed = true;
                        }
                    }
                });
            }
        } else {
            hint(ui, language.tr(lang::DUAL_MODE_HINT));
        }
    });
    card(ui, |ui| {
        changed |= row(ui, language.tr(lang::WINDOW_SCALE), 166.0, |ui| {
            combo(ui, "Scale", &mut settings.scale, &Scale::ALL, |scale| {
                scale.label(language)
            })
        });
        ui.separator();
        changed |= row(ui, language.tr(lang::SCALE_FILTER), 166.0, |ui| {
            combo(ui, "Filter", &mut settings.filter, &Filter::ALL, |filter| {
                filter.label(language)
            })
        });
        ui.separator();
        changed |= toggle(ui, language.tr(lang::FULLSCREEN), &mut settings.fullscreen);
        changed |= toggle(
            ui,
            language.tr(lang::ALWAYS_ON_TOP),
            &mut settings.always_on_top,
        );
    });
    changed
}

/// Screen sizes in units of 40 native pixels. Insets leave a visible gap between screens.
fn tile(ui: &mut Ui, language: &Language, layout: Layout, active: bool, short: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), if short { 62.0 } else { 90.0 }),
        egui::Sense::click(),
    );
    #[cfg(test)]
    super::record_probe(&format!("layout:{layout:?}"), rect);
    let label = layout.label(language);
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), active, label)
    });
    let p = ui.painter();
    let lit = response.hovered() || response.has_focus();
    p.rect_filled(rect, 9.0, if active { SELECTED } else { PAGE });
    p.rect_stroke(
        rect,
        9.0,
        (
            if active { 1.6 } else { 1.0 },
            if active || lit { MINT } else { LINE },
        ),
        StrokeKind::Inside,
    );
    let c = rect.center_top() + vec2(0.0, if short { 21.0 } else { 32.0 });
    let unit = ((rect.width() - 16.0) / 18.0).clamp(1.0, if short { 2.65 } else { 4.0 });
    let screen = |x, y, w, h, color| {
        let r = Rect::from_center_size(c + vec2(x, y) * unit, vec2(w, h) * unit).shrink(1.2);
        p.rect_filled(r, 2.5, color);
    };
    match layout {
        Layout::Stacked => {
            screen(0.0, -3.0, 10.0, 6.0, MINT);
            screen(0.0, 3.0, 8.0, 6.0, ROSE);
        }
        Layout::SideBySide => {
            screen(-4.0, 0.0, 10.0, 6.0, MINT);
            screen(5.0, 0.0, 8.0, 6.0, ROSE);
        }
        Layout::LargeTop => {
            screen(-2.0, 0.0, 10.0, 6.0, MINT);
            screen(5.0, 1.5, 4.0, 3.0, ROSE);
        }
        Layout::LargeBottom => {
            screen(-4.0, -1.5, 4.0, 3.0, MINT);
            screen(2.0, 0.0, 8.0, 6.0, ROSE);
        }
        Layout::TopOnly => screen(0.0, 0.0, 10.0, 6.0, MINT),
        Layout::BottomOnly => screen(0.0, 0.0, 8.0, 6.0, ROSE),
    }
    p.text(
        rect.center_bottom() - vec2(0.0, if short { 14.0 } else { 19.0 }),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(14.0),
        if active || lit {
            MINT
        } else {
            ui.visuals().text_color()
        },
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

fn steps(ui: &mut Ui, value: &mut u32, suffix: &str) -> bool {
    let mut changed = false;
    let count = if ui.available_width() >= 420.0 { 8 } else { 4 };
    for numbers in [1, 2, 3, 4, 5, 6, 7, 8].chunks(count) {
        ui.columns(count, |uis| {
            for (ui, &n) in uis.iter_mut().zip(numbers) {
                let response = ui.add_sized(
                    [ui.available_width(), 36.0],
                    Button::new(format!("{n}{suffix}")).selected(*value == n),
                );
                if response.clicked() && *value != n {
                    *value = n;
                    changed = true;
                }
            }
        });
    }
    changed
}

pub(super) fn video(ui: &mut Ui, language: &Language, settings: &mut Settings) -> bool {
    let mut changed = false;
    let supported = Settings::supported_target_fps(settings.target_fps);
    if supported != settings.target_fps {
        settings.target_fps = supported;
        changed = true;
    }
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.strong(language.tr(lang::RENDER_SCALE));
            ui.label(
                RichText::new(language.tr(lang::RESTART_REQUIRED))
                    .color(ROSE)
                    .small(),
            );
        });
        changed |= steps(ui, &mut settings.render_scale, "×");
        let n = settings.render_scale;
        let top_w = (400 * n).to_string();
        let top_h = (240 * n).to_string();
        let bottom_w = (320 * n).to_string();
        let bottom_h = (240 * n).to_string();
        ui.label(
            RichText::new(language.format(
                lang::RENDER_SCALE_SIZES,
                &[
                    ("top_w", &top_w),
                    ("top_h", &top_h),
                    ("bottom_w", &bottom_w),
                    ("bottom_h", &bottom_h),
                ],
            ))
            .color(MINT),
        );
        hint(ui, language.tr(lang::RENDER_SCALE_HINT));
    });
    card(ui, |ui| {
        changed |= toggle(
            ui,
            language.tr(lang::VARIABLE_FPS),
            &mut settings.variable_fps,
        );
        if settings.variable_fps {
            ui.separator();
            changed |= row(ui, language.tr(lang::TARGET_FPS), 166.0, |ui| {
                combo(
                    ui,
                    "TargetFps",
                    &mut settings.target_fps,
                    &Settings::TARGET_FPS_CHOICES,
                    |fps| fps_label(fps, language),
                )
            });
        }
        hint(ui, language.tr(lang::VARIABLE_FPS_HINT));
    });
    card(ui, |ui| {
        changed |= toggle(
            ui,
            language.tr(lang::SHOW_DEBUG_OVERLAY),
            &mut settings.debug_overlay,
        );
        hint(ui, language.tr(lang::DEBUG_OVERLAY_HINT));
    });
    changed
}

fn fps_label(fps: u32, language: &Language) -> &str {
    language.tr(match Settings::supported_target_fps(fps) {
        60 => lang::FPS_60,
        90 => lang::FPS_90,
        _ => lang::FPS_120,
    })
}

pub(super) fn audio(
    ui: &mut Ui,
    language: &Language,
    model: &mut Model,
    state: &mut State,
    actions: &mut Vec<Action>,
) -> bool {
    let Model {
        settings,
        audio_devices,
        ..
    } = model;
    let mut changed = false;
    card(ui, |ui| {
        let mut percent = settings.audio_volume * 100.0;
        ui.horizontal(|ui| {
            ui.strong(language.tr(lang::OUTPUT_VOLUME));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("{percent:.0}%"))
                        .monospace()
                        .color(MINT),
                );
            });
        });
        ui.spacing_mut().slider_width = ui.available_width();
        let volume = ui.add(
            egui::Slider::new(&mut percent, 0.0..=100.0)
                .show_value(false)
                .fixed_decimals(0),
        );
        #[cfg(test)]
        super::record_probe("volume", volume.rect);
        if volume.changed() {
            settings.audio_volume = percent / 100.0;
            changed = true;
        }
        changed |= toggle(ui, language.tr(lang::MUTE), &mut settings.audio_mute);
    });
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.strong(language.tr(lang::OUTPUT_DEVICE));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(language.tr(lang::REFRESH_LIST)).clicked() {
                    actions.push(Action::RefreshDevices);
                }
            });
        });
        if audio_devices.is_none() && !actions.contains(&Action::RefreshDevices) {
            actions.push(Action::RefreshDevices);
        }
        let devices = match &audio_devices {
            Some(Ok(names)) => names.as_slice(),
            Some(Err(err)) => {
                hint(
                    ui,
                    language.format(lang::DEVICE_READ_FAILED, &[("err", err)]),
                );
                &[]
            }
            None => &[],
        };
        let device = &mut settings.audio_device;
        let selected = if device.is_empty() {
            language.tr(lang::SYSTEM_DEFAULT)
        } else {
            device.as_str()
        };
        let selected_device = ComboBox::from_id_salt("outputs")
            .width(ui.available_width())
            .truncate()
            .selected_text(selected)
            .show_ui(ui, |ui| {
                let mut picked = ui
                    .selectable_value(device, String::new(), language.tr(lang::SYSTEM_DEFAULT))
                    .changed();
                for name in devices {
                    picked |= ui.selectable_value(device, name.clone(), name).changed();
                }
                picked
            });
        // A name must match exactly. Don't restart the output stream for every keystroke.
        if selected_device.inner == Some(true) {
            state.device_draft = None;
            changed = true;
        }
        let mut draft = state.device_draft.take().unwrap_or_else(|| device.clone());
        let edit = ui.add(
            egui::TextEdit::singleline(&mut draft)
                .margin(egui::Margin::symmetric(9, 7))
                .desired_width(ui.available_width())
                .hint_text(language.tr(lang::DEVICE_PLACEHOLDER)),
        );
        #[cfg(test)]
        super::record_probe("audio-device", edit.rect);
        if draft != *device {
            state.device_draft = Some(draft);
            state.saved = None;
            ui.horizontal(|ui| {
                if primary(ui, language.tr(lang::APPLY_DEVICE)).clicked()
                    || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                {
                    changed |= state.apply_device(settings);
                }
                if ui.button(language.tr(lang::CANCEL)).clicked()
                    || ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    state.device_draft = None;
                }
            });
        } else if !device.is_empty()
            && matches!(&audio_devices, Some(Ok(_)))
            && !devices.contains(device)
        {
            ui.label(RichText::new(language.tr(lang::DEVICE_NOT_FOUND)).color(ROSE));
        }
    });
    card(ui, |ui| {
        ui.strong(language.tr(lang::AUDIO_BUFFER));
        changed |= steps(ui, &mut settings.audio_buffer_frames, "");
        hint(ui, language.tr(lang::AUDIO_BUFFER_HINT));
    });
    changed
}

pub(super) fn about(ui: &mut Ui, language: &Language, model: &mut Model) -> bool {
    let Model {
        settings,
        about,
        language: resolved,
        language_choices,
        diagnostics,
        ..
    } = model;
    let mut changed = false;
    card(ui, |ui| {
        ui.strong(language.tr(lang::LANGUAGE_TITLE));
        let follow = language.format(lang::LANGUAGE_FOLLOW_SYSTEM, &[("name", resolved.name())]);
        let selected = if settings.language.is_empty() {
            follow.clone()
        } else {
            resolved.name().to_owned()
        };
        let response = ComboBox::from_id_salt("Language")
            .width(ui.available_width())
            .selected_text(selected)
            .show_ui(ui, |ui| {
                let auto = ui.selectable_value(&mut settings.language, String::new(), &follow);
                #[cfg(test)]
                super::record_probe("combo:Language:", auto.rect);
                let mut picked = auto.changed();
                for choice in language_choices.iter() {
                    let option = ui.selectable_value(
                        &mut settings.language,
                        choice.code.clone(),
                        &choice.name,
                    );
                    #[cfg(test)]
                    super::record_probe(&format!("combo:Language:{}", choice.code), option.rect);
                    picked |= option.changed();
                }
                picked
            });
        #[cfg(test)]
        super::record_probe("combo:Language", response.response.rect);
        if response.inner.unwrap_or(false) {
            changed = true;
        }
        ui.separator();
        ui.strong(language.tr(lang::LANGUAGE_FILES_HEADING));
        let files_path = if about.languages_path.is_empty() {
            language.tr(lang::CONFIG_NONE)
        } else {
            about.languages_path.as_str()
        };
        ui.add(egui::Label::new(RichText::new(files_path).monospace()).wrap());
        let copy = ui.button(language.tr(lang::COPY_PATH));
        #[cfg(test)]
        super::record_probe("copy-language-path", copy.rect);
        if copy.clicked() {
            ui.ctx().copy_text(about.languages_path.clone());
        }
        hint(ui, language.tr(lang::LANGUAGE_FILES_HINT));
    });
    card(ui, |ui| {
        ui.strong(format!("Project Mirai DX    v{}", about.version));
        hint(
            ui,
            language.format(lang::ABOUT_BACKEND, &[("name", &about.backend)]),
        );
        hint(
            ui,
            language.format(lang::ABOUT_FONT, &[("name", &about.font)]),
        );
        let name_key = match diagnostics.window_name.as_str() {
            "top" => lang::WINDOW_TOP,
            "bottom" => lang::WINDOW_BOTTOM,
            "both" => lang::WINDOW_BOTH,
            _ => lang::WINDOW_UNKNOWN,
        };
        let width = diagnostics.window[0].to_string();
        let height = diagnostics.window[1].to_string();
        let ppp = format!("{:.2}×", diagnostics.ppp);
        hint(
            ui,
            language.format(
                lang::ABOUT_WINDOW,
                &[
                    ("name", language.tr(name_key)),
                    ("width", &width),
                    ("height", &height),
                    ("ppp", &ppp),
                ],
            ),
        );
        let input = if diagnostics.ime {
            lang::IME_COMPOSING
        } else if diagnostics.text_input {
            lang::TEXT_INPUT_ON
        } else {
            lang::TEXT_INPUT_OFF
        };
        hint(ui, language.tr(input));
    });
    card(ui, |ui| {
        ui.strong(language.tr(lang::CONFIG_FILE));
        let config_path = if about.config_path.is_empty() {
            language.tr(lang::CONFIG_NONE)
        } else {
            about.config_path.as_str()
        };
        ui.add(egui::Label::new(RichText::new(config_path).monospace()).wrap());
        let copy = ui.button(language.tr(lang::COPY_PATH));
        #[cfg(test)]
        super::record_probe("copy-path", copy.rect);
        if copy.clicked() {
            ui.ctx().copy_text(about.config_path.clone());
        }
    });
    card(ui, |ui| {
        ui.strong(language.tr(lang::SHORTCUTS_HEADING));
        hint(ui, language.tr(lang::SHORTCUTS_LINE1));
        hint(ui, language.tr(lang::SHORTCUTS_LINE2));
    });
    changed
}
