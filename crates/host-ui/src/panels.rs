//! Settings navigation and the two overlays that can replace it.

mod bindings;
pub(crate) mod launcher;
mod pages;
mod widgets;

use egui::{Align, Color32, Frame, Layout, Margin, RichText, ScrollArea};

use crate::input::Captured;
use crate::lang::{self, Language};
use crate::model::{Action, Hud, KeyTable, Model, Settings, SettingsGroup};
use widgets::*;

const MODAL_WIDTH: f32 = 480.0;
const ESCAPE_SCANCODE: u32 = 41;

/// Which section of the page is showing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Section {
    /// how the screens are shown
    #[default]
    Window,
    /// render scale, variable frame rate and debug info.
    Video,
    /// keyboard, gamepad and motion
    Input,
    /// device, volume and mute
    Audio,
    /// version, paths and fonts
    About,
}

impl Section {
    /// every section, in the order the navigation shows them
    pub(crate) const ALL: [Section; 5] = [
        Section::Window,
        Section::Video,
        Section::Input,
        Section::Audio,
        Section::About,
    ];

    /// the section's navigation label
    pub(crate) fn title(self, language: &Language) -> &str {
        language.tr(match self {
            Section::Window => lang::NAV_WINDOW,
            Section::Video => lang::NAV_VIDEO,
            Section::Input => lang::NAV_INPUT,
            Section::Audio => lang::NAV_AUDIO,
            Section::About => lang::NAV_ABOUT,
        })
    }

    fn heading(self, language: &Language) -> &str {
        language.tr(match self {
            Section::Window => lang::HEADING_WINDOW,
            Section::Video => lang::HEADING_VIDEO,
            Section::Input => lang::HEADING_INPUT,
            Section::Audio => lang::HEADING_AUDIO,
            Section::About => lang::HEADING_ABOUT,
        })
    }

    /// A stable identifier for widget state; labels change with the language.
    fn key(self) -> &'static str {
        match self {
            Section::Window => "window",
            Section::Video => "video",
            Section::Input => "input",
            Section::Audio => "audio",
            Section::About => "about",
        }
    }
}

/// Each input method has its own controls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum InputTab {
    /// the keyboard's two tables
    #[default]
    Keyboard,
    /// the gamepad's table
    Gamepad,
    Motion,
}

/// What the page remembers between frames.
#[derive(Default)]
pub(crate) struct State {
    pub(crate) artwork: launcher::Artwork,
    /// the section the user chose
    pub(crate) section: Section,
    /// the Input section's tab
    pub(crate) input_tab: InputTab,
    /// the console button waiting for a key or a gamepad button
    pub(crate) binding: Option<Binding>,
    /// the text in the name box, while the host is asking for one
    pub(crate) typing: Option<TypingDraft>,
    pub(crate) confirming: bool,
    pub(crate) saved: Option<bool>,
    pub(crate) device_draft: Option<String>,
}

impl State {
    pub(crate) fn apply_device(&mut self, settings: &mut Settings) -> bool {
        let Some(draft) = self.device_draft.take() else {
            return false;
        };
        if draft.trim() == settings.audio_device {
            return false;
        }
        settings.audio_device = draft.trim().to_owned();
        true
    }

    pub(crate) fn cancel_pending(&mut self) {
        self.binding = None;
        self.confirming = false;
        self.device_draft = None;
    }
}

/// The console button a capture is waiting for, and what it takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Binding {
    /// a key for `button` in `table`, by SDL scancode
    Key { table: KeyTable, button: String },
    /// a gamepad button, by SDL button name
    Pad(String),
}

/// What a binding table's rows wait for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BindKind {
    /// a key in one of the keyboard's tables
    Key(KeyTable),
    /// a gamepad button
    Pad,
}

/// The name box's text and whether it still has to take the keyboard focus.
#[derive(Clone, Debug)]
pub(crate) struct TypingDraft {
    pub(crate) text: String,
    /// focus the box on its first frame
    pub(crate) focus: bool,
}

pub(crate) fn draw(
    root: &mut egui::Ui,
    model: &mut Model,
    state: &mut State,
    captured: &Captured,
    actions: &mut Vec<Action>,
    changed: &mut Option<SettingsGroup>,
    close: &mut bool,
) {
    style(root.style_mut());
    let language = model.language.clone();
    let wide = root.available_width() >= 760.0 && root.available_height() >= 410.0;
    if state.confirming {
        confirm_reset(root, &language, state, model, actions);
        return;
    }
    capture_binding(state, captured, actions);
    let previous = state.section;
    if wide {
        egui::Panel::left("settings-sidebar")
            .exact_size(192.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                Frame::NONE
                    .fill(NAV)
                    .inner_margin(Margin::symmetric(14, 22)),
            )
            .show(root, |ui| {
                brand(ui, &language);
                ui.add_space(23.0);
                for section in Section::ALL {
                    nav_item(
                        ui,
                        &language,
                        section,
                        &mut state.section,
                        ui.available_width(),
                        true,
                    );
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.small(RichText::new(language.tr(lang::SIDEBAR_SAVE_HINT)).weak());
                    if ui.available_height() > 42.0 {
                        let [w, h] = model.diagnostics.window;
                        if w > 0 {
                            ui.small(
                                RichText::new(format!(
                                    "{w} × {h}   ·   {:.2}×",
                                    model.diagnostics.ppp
                                ))
                                .weak(),
                            );
                        }
                    }
                });
            });
    } else {
        egui::Panel::top("settings-tabs")
            .exact_size(46.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::NONE.fill(NAV).inner_margin(Margin::symmetric(8, 6)))
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    let width = (ui.available_width() - 12.0) / 5.0;
                    for section in Section::ALL {
                        nav_item(ui, &language, section, &mut state.section, width, false);
                    }
                });
            });
    }
    if state.section != previous {
        state.binding = None;
        if state.section == Section::Audio {
            actions.push(Action::RefreshDevices);
        }
    }

    let short = root.available_height() < 360.0;
    let pad = if wide { 24 } else { 10 };
    let stacked = root.available_width() - 2.0 * (pad as f32) < 670.0;
    egui::Panel::bottom("settings-actions")
        .exact_size(if stacked {
            76.0
        } else if short {
            46.0
        } else {
            62.0
        })
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::NONE.fill(NAV).inner_margin(Margin::symmetric(
            pad,
            if short || stacked { 6 } else { 14 },
        )))
        .show(root, |ui| {
            centered(ui, |ui| {
                footer(ui, &language, state, actions, close, model.in_game)
            })
        });
    egui::CentralPanel::default()
        .frame(
            Frame::NONE
                .fill(PAGE)
                .inner_margin(Margin::symmetric(pad, 0)),
        )
        .show(root, |ui| {
            ScrollArea::vertical()
                .id_salt(state.section.key())
                .min_scrolled_height(1.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    centered(ui, |ui| {
                        ui.add_space(if short { 8.0 } else { 22.0 });
                        if !short {
                            ui.heading(state.section.heading(&language));
                            ui.add_space(6.0);
                        }
                        let (edited, group) = match state.section {
                            Section::Window => (
                                pages::window(ui, &language, &mut model.settings, short),
                                SettingsGroup::Window,
                            ),
                            Section::Video => (
                                pages::video(ui, &language, &mut model.settings),
                                SettingsGroup::Video,
                            ),
                            Section::Input => (
                                bindings::input(ui, &language, model, state),
                                SettingsGroup::Input,
                            ),
                            Section::Audio => (
                                pages::audio(ui, &language, model, state, actions),
                                SettingsGroup::Audio,
                            ),
                            Section::About => {
                                (pages::about(ui, &language, model), SettingsGroup::Language)
                            }
                        };
                        if edited {
                            *changed = Some(group);
                            state.saved = None;
                        }
                        ui.add_space(16.0);
                    })
                });
        });
}

fn footer(
    ui: &mut egui::Ui,
    language: &Language,
    state: &mut State,
    actions: &mut Vec<Action>,
    close: &mut bool,
    in_game: bool,
) {
    let stacked = ui.available_width() < 670.0;
    let narrow = ui.available_width() < 880.0;
    if stacked {
        ui.spacing_mut().button_padding = egui::vec2(4.0, 3.0);
        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
        ui.spacing_mut().interact_size.y = 30.0;
        ui.style_mut()
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(12.0));
        ui.horizontal(|ui| session_buttons(ui, language, actions, in_game));
    }
    ui.horizontal(|ui| {
        let reset = ui.button(
            RichText::new(language.tr(if narrow {
                lang::FOOTER_RESET_NARROW
            } else {
                lang::FOOTER_RESET_WIDE
            }))
            .color(ROSE),
        );
        #[cfg(test)]
        record_probe("reset", reset.rect);
        if reset.clicked() {
            state.binding = None;
            state.confirming = true;
        }
        if !stacked {
            session_buttons(ui, language, actions, in_game);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let done = primary(
                ui,
                if state.saved == Some(false) {
                    language.tr(lang::FOOTER_DONE_UNSAVED)
                } else if narrow {
                    language.tr(lang::FOOTER_DONE_NARROW)
                } else {
                    language.tr(lang::FOOTER_DONE_WIDE)
                },
            );
            #[cfg(test)]
            record_probe("done", done.rect);
            if done.clicked() {
                *close = true;
            }
            let caption = match state.saved {
                Some(true) => language.tr(lang::FOOTER_SAVED),
                Some(false) if narrow => language.tr(lang::FOOTER_RETRY_NARROW),
                Some(false) => language.tr(lang::FOOTER_RETRY_WIDE),
                None if narrow => language.tr(lang::FOOTER_SAVE_NARROW),
                None => language.tr(lang::FOOTER_SAVE_WIDE),
            };
            let save = ui.button(caption);
            #[cfg(test)]
            record_probe("save", save.rect);
            if save.clicked() {
                actions.push(Action::Save);
            }
            if state.saved == Some(false) && ui.available_width() < 160.0 {
                save.on_hover_text(language.tr(lang::FOOTER_SAVE_FAILED));
            } else if state.saved == Some(false) {
                ui.label(
                    RichText::new(language.tr(lang::FOOTER_SAVE_FAILED))
                        .small()
                        .color(ROSE),
                );
            } else if ui.available_width() > 175.0 {
                if state.binding.is_some() {
                    ui.label(RichText::new(language.tr(lang::FOOTER_WAITING_INPUT)).color(MINT));
                } else if state.device_draft.is_some() {
                    ui.label(RichText::new(language.tr(lang::FOOTER_DEVICE_PENDING)).color(MINT));
                }
            }
        });
    });
}

fn session_buttons(
    ui: &mut egui::Ui,
    language: &Language,
    actions: &mut Vec<Action>,
    in_game: bool,
) {
    if in_game {
        let back = ui.button(RichText::new(language.tr(lang::RETURN_TO_LAUNCHER)).color(MINT));
        #[cfg(test)]
        record_probe("settings-return", back.rect);
        if back.clicked() {
            actions.push(Action::ReturnToLauncher);
        }
    }
    let quit = ui.button(RichText::new(language.tr(lang::QUIT)).color(ROSE));
    #[cfg(test)]
    record_probe("settings-quit", quit.rect);
    if quit.clicked() {
        actions.push(Action::Quit);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Exit {
    Quit,
    Launcher,
}

pub(crate) fn confirm_exit(root: &mut egui::Ui, model: &Model, exit: Exit) -> Option<bool> {
    let language = &model.language;
    let width = (root.max_rect().width() - 56.0).clamp(1.0, 380.0);
    let (question, action, color) = match exit {
        Exit::Quit => (lang::QUIT_QUESTION, lang::QUIT, ROSE),
        Exit::Launcher => (lang::RETURN_QUESTION, lang::RETURN_TO_LAUNCHER, MINT),
    };
    let response = egui::Modal::new(egui::Id::unique("exit-game"))
        .frame(
            Frame::NONE
                .fill(CARD)
                .stroke(egui::Stroke::new(1.0, LINE))
                .corner_radius(14)
                .inner_margin(16),
        )
        .show(root.ctx(), |ui| {
            style(ui.style_mut());
            ui.set_width(width);
            ui.label(
                RichText::new(language.tr(question))
                    .strong()
                    .size(if width < 310.0 { 18.0 } else { 21.0 }),
            );
            hint(
                ui,
                language.tr(if model.in_game {
                    lang::UNSAVED_PROGRESS
                } else {
                    lang::QUIT_HINT
                }),
            );
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                if width < 310.0 {
                    ui.spacing_mut().button_padding.x = 5.0;
                }
                let cancel = ui.button(language.tr(lang::CANCEL));
                #[cfg(test)]
                record_probe("exit-cancel", cancel.rect);
                if cancel.clicked() {
                    return Some(false);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let confirm = ui.add(
                        egui::Button::new(RichText::new(language.tr(action)).color(NAV).strong())
                            .fill(color),
                    );
                    #[cfg(test)]
                    record_probe("exit-confirm", confirm.rect);
                    confirm.clicked().then_some(true)
                })
                .inner
            })
            .inner
        });
    if response.should_close() || root.input(|i| i.key_pressed(egui::Key::Escape)) {
        Some(false)
    } else {
        response.inner
    }
}

fn confirm_reset(
    root: &mut egui::Ui,
    language: &Language,
    state: &mut State,
    model: &mut Model,
    actions: &mut Vec<Action>,
) {
    egui::CentralPanel::default()
        .frame(Frame::NONE.fill(PAGE))
        .show(root, |ui| {
            ui.add_space(((ui.available_height() - 190.0) / 2.0).max(4.0));
            ui.vertical_centered(|ui| {
                ui.set_width((ui.available_width() - 16.0).clamp(1.0, 420.0));
                card(ui, |ui| {
                    ui.heading(language.tr(lang::RESET_CONFIRM_TITLE));
                    hint(ui, language.tr(lang::RESET_CONFIRM_HINT));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_space(((ui.available_width() - 144.0) / 2.0).max(0.0));
                        if ui.button(language.tr(lang::CANCEL)).clicked()
                            || ui.input(|i| i.key_pressed(egui::Key::Escape))
                        {
                            state.confirming = false;
                        }
                        let confirm = ui.add(
                            egui::Button::new(
                                RichText::new(language.tr(lang::RESET_CONFIRM_ACTION)).color(NAV),
                            )
                            .fill(ROSE),
                        );
                        #[cfg(test)]
                        record_probe("confirm-reset", confirm.rect);
                        if confirm.clicked() {
                            state.cancel_pending();
                            model.settings = Settings::default();
                            actions.push(Action::Reset);
                        }
                    });
                });
            });
        });
}

/// Turn this frame's key or gamepad press, if any, into a binding.
fn capture_binding(state: &mut State, captured: &Captured, actions: &mut Vec<Action>) {
    let Some(binding) = state.binding.clone() else {
        return;
    };
    for scancode in &captured.keys {
        if *scancode == ESCAPE_SCANCODE {
            state.binding = None;
            return;
        }
        if let Binding::Key { table, button } = &binding {
            actions.push(Action::BindKey {
                table: *table,
                button: button.clone(),
                scancode: *scancode,
            });
            state.binding = None;
            return;
        }
    }
    if let Binding::Pad(button) = &binding {
        if let Some(name) = captured.buttons.first() {
            actions.push(Action::BindPad {
                button: button.clone(),
                name: name.clone(),
            });
            state.binding = None;
        }
    }
}

/// Draw the name box the host asked for, over everything else.
pub(crate) fn typing_modal(
    root: &mut egui::Ui,
    model: &mut Model,
    state: &mut State,
    actions: &mut Vec<Action>,
) {
    let Some((initial, limit)) = model
        .typing
        .as_ref()
        .map(|typing| (&typing.initial, typing.limit))
    else {
        return;
    };
    let language = model.language.clone();
    let mut draft = state.typing.take().unwrap_or_else(|| TypingDraft {
        text: initial.clone(),
        focus: true,
    });
    clamp_name(&mut draft.text, limit);
    let mut finished: Option<Action> = None;
    root.painter()
        .rect_filled(root.max_rect(), 0.0, Color32::from_black_alpha(200));
    let center = root.max_rect().center();
    egui::Area::new(egui::Id::unique("host-ui-typing"))
        .fixed_pos(center - egui::vec2(MODAL_WIDTH / 2.0, 90.0))
        .order(egui::Order::Foreground)
        .show(root.ctx(), |ui| {
            Frame::NONE
                .fill(Color32::from_rgb(36, 39, 47))
                .stroke(egui::Stroke::new(1.0, Color32::from_rgb(72, 79, 94)))
                .corner_radius(12.0)
                .inner_margin(Margin::same(22))
                .show(ui, |ui| {
                    ui.set_width(MODAL_WIDTH);
                    ui.heading(language.tr(lang::NAME_TITLE));
                    ui.label(RichText::new(language.tr(lang::NAME_HINT)).weak());
                    ui.add_space(12.0);
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut draft.text)
                            .id(egui::Id::unique("host-ui-typing-text"))
                            .font(egui::FontId::proportional(20.0))
                            .margin(egui::Margin::symmetric(12, 9))
                            .desired_width(ui.available_width())
                            .hint_text(language.tr(lang::NAME_PLACEHOLDER)),
                    );
                    #[cfg(test)]
                    {
                        record_probe("typing_box", response.rect);
                    }
                    // ask for the caret ourselves: the box is the one placable thing in the
                    // modal, and it must show as typeable the moment the pointer is over it
                    let over_box = ui
                        .ctx()
                        .input(|input| input.pointer.hover_pos())
                        .is_some_and(|pos| response.rect.contains(pos));
                    if over_box {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
                    }
                    if draft.focus {
                        response.request_focus();
                        draft.focus = false;
                    }
                    clamp_name(&mut draft.text, limit);
                    let count = draft.text.encode_utf16().count();
                    // An empty name makes the game recreate its save data on the next launch.
                    // The first naming step cannot be skipped by cancelling.
                    let can_submit = !draft.text.trim().is_empty();
                    let can_cancel = !initial.trim().is_empty();
                    ui.add_space(6.0);
                    let hint = if can_submit {
                        String::new()
                    } else {
                        format!(" · {}", language.tr(lang::NAME_EMPTY))
                    };
                    ui.label(RichText::new(format!("{count} / {limit}{hint}")).weak());
                    // says at once whether typing can work at all, instead of leaving the box
                    // silently deaf
                    if !model.diagnostics.text_input {
                        ui.label(
                            RichText::new(language.tr(lang::NAME_NO_TEXT_INPUT))
                                .small()
                                .color(Color32::from_rgb(230, 170, 120)),
                        );
                    }
                    ui.add_space(14.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_enabled_ui(can_submit, |ui| {
                            if ui
                                .add_sized(
                                    [96.0, 34.0],
                                    egui::Button::new(language.tr(lang::CONFIRM)),
                                )
                                .clicked()
                            {
                                finished = Some(Action::TypingSubmit(draft.text.clone()));
                            }
                        });
                        if can_cancel
                            && ui
                                .add_sized(
                                    [96.0, 34.0],
                                    egui::Button::new(language.tr(lang::CANCEL)),
                                )
                                .clicked()
                        {
                            finished = Some(Action::TypingCancel);
                        }
                    });
                    let entered = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let escaped = ui.input(|i| i.key_pressed(egui::Key::Escape));
                    if finished.is_none() && entered && can_submit {
                        finished = Some(Action::TypingSubmit(draft.text.clone()));
                    }
                    if finished.is_none() && escaped && can_cancel {
                        finished = Some(Action::TypingCancel);
                    }
                    if finished.is_none() && (entered || escaped) {
                        response.request_focus();
                    }
                });
        });
    match finished {
        Some(action) => {
            actions.push(action);
            model.typing = None;
            state.typing = None;
        }
        None => state.typing = Some(draft),
    }
}

/// The game counts in UTF-16 code units, so truncation must not split a character in half.
fn clamp_name(text: &mut String, limit: usize) {
    if limit == 0 {
        return;
    }
    let mut units = 0;
    for (at, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > limit {
            text.truncate(at);
            break;
        }
    }
}

/// Draw the numbers the debug overlay shows, in the top-left corner.
pub(crate) fn hud(root: &mut egui::Ui, hud: &Hud) {
    // painted straight onto the root layer: an Area would hide its first frame while it measures
    let lines = [
        format!("fps {:.1}", hud.fps),
        format!("pad 0x{:04X}", hud.pad),
        match hud.touch {
            Some((x, y)) => format!("touch {x},{y}"),
            None => "touch —".to_owned(),
        },
    ];
    let font = egui::FontId::monospace(13.0);
    let color = Color32::from_rgb(206, 224, 206);
    let galleys: Vec<_> = lines
        .into_iter()
        .map(|line| root.painter().layout_no_wrap(line, font.clone(), color))
        .collect();
    let line_gap = 2.0;
    let width = galleys
        .iter()
        .map(|galley| galley.size().x)
        .fold(0.0f32, f32::max);
    let height = galleys.iter().map(|galley| galley.size().y).sum::<f32>()
        + line_gap * galleys.len().saturating_sub(1) as f32;
    let padding = egui::vec2(10.0, 7.0);
    let rect = egui::Rect::from_min_size(
        egui::pos2(12.0, 10.0),
        egui::vec2(width, height) + padding * 2.0,
    );
    root.painter()
        .rect_filled(rect, 6.0, Color32::from_black_alpha(170));
    let mut y = rect.min.y + padding.y;
    for galley in galleys {
        let line_height = galley.size().y;
        root.painter()
            .galley(egui::pos2(rect.min.x + padding.x, y), galley, color);
        y += line_height + line_gap;
    }
}

/// Record a widget's rectangle so a headless test can click it.
#[cfg(test)]
pub(crate) fn record_probe(name: &str, rect: egui::Rect) {
    probe::record(name, rect);
}

/// A rectangle recorded in an earlier frame, for a headless click.
#[cfg(test)]
pub(crate) fn probe_rect(name: &str) -> Option<egui::Rect> {
    probe::get(name)
}

#[cfg(test)]
mod probe {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use egui::Rect;

    thread_local! {
        static RECTS: RefCell<BTreeMap<String, Rect>> =
            const { RefCell::new(BTreeMap::new()) };
    }

    pub(crate) fn record(name: &str, rect: Rect) {
        RECTS.with(|rects| {
            rects.borrow_mut().insert(name.to_owned(), rect);
        });
    }

    pub(crate) fn get(name: &str) -> Option<Rect> {
        RECTS.with(|rects| rects.borrow().get(name).copied())
    }
}
