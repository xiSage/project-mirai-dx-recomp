//! Input settings. Keep the active capture on the page that started it.

use std::collections::BTreeMap;

use egui::{Button, RichText, Slider, Ui};

use super::{widgets::*, BindKind, Binding, InputTab, State};
use crate::lang::{self, Language};
use crate::model::{KeyTable, Model, CIRCLE_ORDER, KEY_ORDER};

pub(super) fn input(
    ui: &mut Ui,
    language: &Language,
    model: &mut Model,
    state: &mut State,
) -> bool {
    let previous = state.input_tab;
    ui.columns(3, |columns| {
        for (ui, (tab, text)) in columns.iter_mut().zip([
            (InputTab::Keyboard, language.tr(lang::TAB_KEYBOARD)),
            (InputTab::Gamepad, language.tr(lang::TAB_GAMEPAD)),
            (InputTab::Motion, language.tr(lang::TAB_MOTION)),
        ]) {
            let response = ui.add_sized(
                [ui.available_width(), 36.0],
                Button::new(text).selected(tab == state.input_tab),
            );
            #[cfg(test)]
            super::record_probe(&format!("tab:{tab:?}"), response.rect);
            if response.clicked() {
                state.input_tab = tab;
            }
        }
    });
    if previous != state.input_tab {
        state.binding = None;
    }
    let s = &mut model.settings;
    let mut changed = false;
    match state.input_tab {
        InputTab::Keyboard => {
            hint(ui, language.tr(lang::KEYBOARD_BINDING_HINT));
            table(ui, language, BindKind::Key(KeyTable::Keys), &s.keys, state);
            table(
                ui,
                language,
                BindKind::Key(KeyTable::Circle),
                &s.circle,
                state,
            );
        }
        InputTab::Gamepad => {
            card(ui, |ui| {
                changed |= toggle(
                    ui,
                    language.tr(lang::GAMEPAD_ENABLED),
                    &mut s.gamepad_enabled,
                );
                let status = if !s.gamepad_enabled {
                    language.tr(lang::GAMEPAD_DISABLED)
                } else if model.gamepad_connected {
                    model
                        .gamepad_name
                        .as_deref()
                        .unwrap_or(language.tr(lang::GAMEPAD_CONNECTED))
                } else {
                    language.tr(lang::GAMEPAD_DISCONNECTED)
                };
                hint(ui, status);
                ui.separator();
                changed |= slider(
                    ui,
                    language.tr(lang::GAMEPAD_DEADZONE),
                    Slider::new(&mut s.gamepad_deadzone, 0.0..=0.5)
                        .step_by(0.01)
                        .fixed_decimals(2),
                );
                changed |= slider(
                    ui,
                    language.tr(lang::GAMEPAD_TRIGGER_THRESHOLD),
                    Slider::new(&mut s.gamepad_trigger_threshold, 0..=32_767),
                );
            });
            hint(ui, language.tr(lang::GAMEPAD_BINDING_HINT));
            ui.add_enabled_ui(s.gamepad_enabled, |ui| {
                table(ui, language, BindKind::Pad, &s.gamepad_buttons, state)
            });
            if !s.gamepad_enabled {
                state.binding = None;
            }
        }
        InputTab::Motion => {
            card(ui, |ui| {
                changed |= toggle(ui, language.tr(lang::MOTION_ENABLED), &mut s.motion_enabled);
                hint(
                    ui,
                    if s.gamepad_enabled {
                        language.tr(lang::MOTION_HINT_AVAILABLE)
                    } else {
                        language.tr(lang::MOTION_HINT_UNAVAILABLE)
                    },
                );
                ui.separator();
                ui.add_enabled_ui(s.motion_enabled && s.gamepad_enabled, |ui| {
                    changed |= slider(
                        ui,
                        language.tr(lang::MOTION_SENSITIVITY),
                        Slider::new(&mut s.motion_sensitivity, 0.1..=3.0)
                            .step_by(0.05)
                            .fixed_decimals(2),
                    );
                    for (axis, invert) in [
                        language.tr(lang::MOTION_INVERT_X),
                        language.tr(lang::MOTION_INVERT_Y),
                        language.tr(lang::MOTION_INVERT_Z),
                    ]
                    .into_iter()
                    .zip(&mut s.motion_invert)
                    {
                        changed |= toggle(ui, axis, invert);
                    }
                });
            });
        }
    }
    changed
}

fn slider(ui: &mut Ui, text: &str, slider: Slider<'_>) -> bool {
    row(ui, text, 245.0, |ui| {
        ui.spacing_mut().slider_width = (ui.available_width() - 84.0).max(48.0);
        ui.add(slider).changed()
    })
}

fn table(
    ui: &mut Ui,
    language: &Language,
    kind: BindKind,
    map: &BTreeMap<String, String>,
    state: &mut State,
) {
    let (id, heading, buttons): (_, _, &[&str]) = match kind {
        BindKind::Key(KeyTable::Keys) => {
            ("keys", language.tr(lang::BIND_CONSOLE_BUTTONS), &KEY_ORDER)
        }
        BindKind::Key(KeyTable::Circle) => (
            "circle",
            language.tr(lang::BIND_CIRCLE_DIRECTIONS),
            &CIRCLE_ORDER,
        ),
        BindKind::Pad => (
            "gamepad-buttons",
            language.tr(lang::BIND_CONSOLE_BUTTONS),
            &KEY_ORDER,
        ),
    };
    ui.push_id(id, |ui| {
        card(ui, |ui| {
            ui.strong(heading);
            let columns = if ui.available_width() >= 450.0 { 2 } else { 1 };
            for row in buttons.chunks(columns) {
                ui.columns(columns, |uis| {
                    for (ui, &name) in uis.iter_mut().zip(row) {
                        let target = match kind {
                            BindKind::Key(table) => Binding::Key {
                                table,
                                button: name.to_owned(),
                            },
                            BindKind::Pad => Binding::Pad(name.to_owned()),
                        };
                        let capturing = state.binding.as_ref() == Some(&target);
                        let bound = map
                            .get(name)
                            .map(String::as_str)
                            .unwrap_or(language.tr(lang::UNBOUND));
                        let label = match name {
                            "up" => language.tr(lang::DIRECTION_UP).to_owned(),
                            "down" => language.tr(lang::DIRECTION_DOWN).to_owned(),
                            "left" => language.tr(lang::DIRECTION_LEFT).to_owned(),
                            "right" => language.tr(lang::DIRECTION_RIGHT).to_owned(),
                            _ => name.to_uppercase(),
                        };
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [62.0, 34.0],
                                egui::Label::new(RichText::new(label).strong()),
                            );
                            let text = if capturing {
                                language.tr(lang::BINDING_WAITING)
                            } else {
                                bound
                            };
                            let button = Button::new(text).truncate().selected(capturing);
                            let response = ui.add_sized([ui.available_width(), 34.0], button);
                            #[cfg(test)]
                            super::record_probe(&format!("bind:{id}:{name}"), response.rect);
                            if response.clicked() {
                                state.binding = (!capturing).then_some(target);
                            }
                            response.on_hover_text(if capturing {
                                language.tr(lang::BINDING_CANCEL_HINT)
                            } else {
                                bound
                            });
                        });
                    }
                });
            }
        })
    });
}
