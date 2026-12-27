//! The egui context and the per-frame loop: input in, neutral frame and actions out.

use std::sync::Arc;

use egui::Context;

use crate::frame::OverlayFrame;
use crate::input::{raw_input, Captured, FrameInput};
use crate::model::{Action, ImeArea, Model, Output, PostCommand, SettingsGroup};
use crate::panels;
use crate::render::{self, TextureMap};

/// The settings interface.
///
/// It owns an egui context, so the host keeps one for as long as the host runs. Nothing here
/// touches the window system or the GPU.
pub struct Ui {
    ctx: Context,
    state: panels::State,
    open: bool,
    close_requested: bool,
    exit: Option<panels::Exit>,
    pointer: Option<egui::Pos2>,
    focused: bool,
    textures: TextureMap,
}

impl Default for Ui {
    fn default() -> Ui {
        Ui::new()
    }
}

impl Ui {
    /// A closed interface with egui's own fonts plus the system's, for the characters they lack.
    pub fn new() -> Ui {
        Ui {
            ctx: Self::context(),
            state: panels::State::default(),
            open: false,
            close_requested: false,
            exit: None,
            pointer: None,
            focused: true,
            textures: TextureMap::new(),
        }
    }

    /// A fresh context after the host rebuilt its windows. The presenters the interface draws
    /// on are new and hold no textures, and egui hands its whole atlas over only on a context's
    /// first frame; the page's own state (the open section, a rebind in progress) is kept.
    pub fn reset_context(&mut self) {
        self.ctx = Self::context();
        self.textures = TextureMap::new();
        self.state.artwork = Default::default();
        self.pointer = None;
        // egui's keyboard focus lived in the context just dropped: the name box asks for it again
        // on the next frame, so moving the page to another window does not leave it deaf
        if let Some(typing) = self.state.typing.as_mut() {
            typing.focus = true;
        }
    }

    /// The context every interface runs on: dark, with one text size scale and the system's
    /// fonts behind egui's own so a Japanese name has glyphs to draw.
    fn context() -> Context {
        let ctx = Context::default();
        ctx.set_theme(egui::Theme::Dark);
        ctx.add_font_provider(Arc::new(
            egui_system_font_provider::SystemFontProvider::new(),
        ));
        ctx.all_styles_mut(|style| {
            style.spacing.item_spacing = egui::Vec2::new(10.0, 8.0);
            style.spacing.button_padding = egui::Vec2::new(14.0, 7.0);
            style.spacing.interact_size.y = 30.0;
            style.text_styles = [
                (
                    egui::TextStyle::Heading,
                    egui::FontId::new(24.0, egui::FontFamily::Proportional),
                ),
                (
                    egui::TextStyle::Body,
                    egui::FontId::new(15.5, egui::FontFamily::Proportional),
                ),
                (
                    egui::TextStyle::Button,
                    egui::FontId::new(15.0, egui::FontFamily::Proportional),
                ),
                (
                    egui::TextStyle::Small,
                    egui::FontId::new(13.0, egui::FontFamily::Proportional),
                ),
                (
                    egui::TextStyle::Monospace,
                    egui::FontId::new(14.0, egui::FontFamily::Monospace),
                ),
            ]
            .into();
            // egui's own weak gray is too dim at the sizes this page uses
            style.visuals.weak_text_color = Some(egui::Color32::from_rgb(163, 169, 181));
        });
        ctx
    }

    /// Whether the interface is showing; the host paints it only while this is true.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Only report a successful save after the host has written the file.
    pub fn report_save(&mut self, saved: bool) {
        self.state.saved = if saved && (!self.open || self.state.device_draft.is_some()) {
            None
        } else {
            Some(saved)
        };
    }

    /// Route a gamepad close through the same commit path as the Done button.
    pub fn request_close(&mut self) {
        self.close_requested = true;
    }

    /// A window close or Ctrl+Q must go through the same confirmation as the button.
    pub fn request_quit(&mut self) {
        self.exit = Some(panels::Exit::Quit);
        self.state.binding = None;
        self.state.confirming = false;
        self.close_requested = false;
    }

    fn settings_closed(&mut self) {
        self.state.cancel_pending();
        self.state.saved = None;
        self.close_requested = false;
    }

    /// Draw one frame and report what the user asked for.
    pub fn frame(&mut self, input: FrameInput<'_>, model: &mut Model) -> Output {
        // the name box is the host's request, not a page of the settings interface: it draws
        // whether the page is open or not
        self.open = model.open || model.typing.is_some() || model.launcher.is_some();
        self.open |= self.exit.is_some();
        let draw_hud = model.hud.is_some() && !self.open;
        if model.launcher.is_none() {
            self.state.artwork = Default::default();
        } else {
            self.settings_closed();
        }
        if !self.open && !draw_hud {
            self.state.typing = None;
            self.settings_closed();
            return Output::default();
        }
        if model.typing.is_none() {
            self.state.typing = None;
        } else {
            // the modal owns the frame: no capture is left half-done behind it
            self.state.cancel_pending();
        }
        let ppp = if input.ppp > 0.0 { input.ppp } else { 1.0 };
        let mut raw = raw_input(&input, &mut self.pointer, &mut self.focused);
        let captured = Captured::from_events(input.events);
        let capturing = self.state.binding.is_some();
        let confirming = self.state.confirming;
        if capturing {
            // A captured Enter or Space must not activate a focused widget as well.
            raw.events
                .retain(|event| !matches!(event, egui::Event::Key { pressed: true, .. }));
        }
        // read before egui's pass starts: an Escape press surrenders a text box's focus as the
        // pass begins, and the page must still know that the text box had claimed the key
        let text_edit_focused = self.ctx.text_edit_focused();
        let mut actions = Vec::new();
        let mut changed = None;
        let mut close =
            std::mem::take(&mut self.close_requested) && model.open && model.typing.is_none();
        let mut state = std::mem::take(&mut self.state);
        let mut decision = None;
        let full = self.ctx.run_ui(raw, |ui| {
            if let Some(exit) = self.exit {
                close = false;
                if let Some(draft) = state.typing.as_mut() {
                    draft.focus = true;
                }
                decision = panels::confirm_exit(ui, model, exit);
                return;
            }
            if let Some(launcher) = &model.launcher {
                if model.typing.is_none() {
                    panels::launcher::draw(
                        ui,
                        launcher,
                        &model.language,
                        &mut state.artwork,
                        &mut actions,
                    );
                }
            } else if model.open && model.typing.is_none() {
                panels::draw(
                    ui,
                    model,
                    &mut state,
                    &captured,
                    &mut actions,
                    &mut changed,
                    &mut close,
                );
                if !capturing {
                    // Escape closes the page only when no popup or text box has laid claim to
                    // it; F10 always closes. The body has run, so a popup drawn this frame is
                    // already counted.
                    let f10 = ui.input(|i| i.key_pressed(egui::Key::F10));
                    let escape = !confirming
                        && !text_edit_focused
                        && !ui.ctx().any_popup_open()
                        && ui.input(|i| i.key_pressed(egui::Key::Escape));
                    if f10 || escape {
                        close = true;
                    }
                }
            }
            if model.typing.is_some() {
                panels::typing_modal(ui, model, &mut state, &mut actions);
            }
            if draw_hud {
                if let Some(hud) = &model.hud {
                    panels::hud(ui, hud);
                }
            }
        });
        self.state = state;
        if let Some(confirmed) = decision {
            let exit = self.exit.take().unwrap();
            if confirmed {
                actions.push(match exit {
                    panels::Exit::Quit => Action::Quit,
                    panels::Exit::Launcher => Action::ReturnToLauncher,
                });
            }
        } else if actions.contains(&Action::Quit) || actions.contains(&Action::ReturnToLauncher) {
            self.request_quit();
            if actions.contains(&Action::ReturnToLauncher) {
                self.exit = Some(panels::Exit::Launcher);
            }
            close = false;
            actions.clear();
        }
        if (close || actions.contains(&Action::Save) || decision == Some(true))
            && self.state.apply_device(&mut model.settings)
        {
            changed = Some(SettingsGroup::Audio);
        }
        if let Some(group) = changed {
            actions.insert(0, Action::Changed(group));
        }
        if close {
            let failed = self.state.saved == Some(false);
            self.settings_closed();
            model.open = false;
            self.open = false;
            actions.push(if failed {
                Action::CloseWithoutSaving
            } else {
                Action::Close
            });
        }
        self.open = model.open || model.typing.is_some() || model.launcher.is_some();
        self.open |= self.exit.is_some();
        let egui::FullOutput {
            textures_delta,
            shapes,
            platform_output,
            ..
        } = full;
        // only the three shapes the host's windows know how to draw
        let cursor = match platform_output.cursor_icon {
            egui::CursorIcon::Text | egui::CursorIcon::VerticalText => crate::model::Cursor::Text,
            egui::CursorIcon::PointingHand
            | egui::CursorIcon::Grab
            | egui::CursorIcon::Grabbing => crate::model::Cursor::Hand,
            _ => crate::model::Cursor::Arrow,
        };
        let mut post = Vec::new();
        for command in platform_output.commands {
            match command {
                egui::OutputCommand::CopyText(text) => post.push(PostCommand::CopyText(text)),
                egui::OutputCommand::OpenUrl(url) => post.push(PostCommand::OpenUrl(url.url)),
                // selections and images have no handler on the host
                _ => {}
            }
        }
        let ime = platform_output.ime.map(|ime| ImeArea {
            rect: rect_points(ime.rect),
            cursor: rect_points(ime.cursor_rect),
        });
        let (textures, free) = self.textures.apply(textures_delta);
        let primitives = self.ctx.tessellate(shapes, ppp);
        let meshes = render::meshes(primitives, ppp, input.size_px, &self.textures);
        let consumed = model.typing.is_some()
            || self.ctx.egui_wants_pointer_input()
            || self.ctx.egui_wants_keyboard_input();
        Output {
            frame: OverlayFrame {
                textures,
                meshes,
                free,
            },
            actions,
            consumed,
            cursor,
            post,
            ime,
        }
    }
}

/// An egui rectangle as `[x0, y0, x1, y1]`, in logical points.
fn rect_points(rect: egui::Rect) -> [f32; 4] {
    [rect.min.x, rect.min.y, rect.max.x, rect.max.y]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::InputEvent;
    use crate::model::{Cursor, Hud, KeyTable, Model, PostCommand, SettingsGroup, Typing};

    fn open_model() -> Model {
        let mut model = Model {
            open: true,
            ..Default::default()
        };
        model.about.version = "test".to_owned();
        model.about.backend = "none".to_owned();
        model.about.font = "built-in".to_owned();
        model.about.config_path = "C:\\mirai\\config.toml".to_owned();
        model.about.languages_path = "C:\\mirai\\languages".to_owned();
        // These probe names use the built-in Chinese labels; keep that language explicit.
        let languages = crate::Languages::builtin();
        model.language = languages.resolve("zh-Hans", "");
        model.language_choices = languages.choices();
        model
    }

    fn frame(
        ui: &mut Ui,
        model: &mut Model,
        events: &[InputEvent],
        ppp: f32,
        size: [u32; 2],
        time: f64,
    ) -> Output {
        ui.frame(
            FrameInput {
                events,
                size_px: size,
                ppp,
                time,
            },
            model,
        )
    }

    fn escape() -> [InputEvent; 1] {
        [InputEvent::Key {
            scancode: 41,
            pressed: true,
            repeat: false,
            modifiers: 0,
        }]
    }

    /// Press and release the left button at the centre of a widget, one frame per event.
    fn click(
        ui: &mut Ui,
        model: &mut Model,
        size: [u32; 2],
        rect: egui::Rect,
        time: f64,
    ) -> Output {
        let at = rect.center();
        let events = [
            InputEvent::PointerMoved([at.x, at.y]),
            InputEvent::PointerButton {
                button: 1,
                pressed: true,
                position: [at.x, at.y],
            },
            InputEvent::PointerButton {
                button: 1,
                pressed: false,
                position: [at.x, at.y],
            },
        ];
        let mut last = Output::default();
        for (index, event) in events.into_iter().enumerate() {
            last = frame(ui, model, &[event], 1.0, size, time + index as f64 * 0.01);
        }
        last
    }

    fn key(scancode: u32) -> [InputEvent; 1] {
        [InputEvent::Key {
            scancode,
            pressed: true,
            repeat: false,
            modifiers: 0,
        }]
    }

    #[test]
    fn launcher_routes_buttons_and_gates_unavailable_actions() {
        use crate::lang::{LAUNCH_SELECT, LAUNCH_SETTINGS, LAUNCH_START, QUIT};
        let mut ui = Ui::new();
        let mut model = Model {
            launcher: Some(crate::Launcher::default()),
            ..Model::default()
        };
        for (index, size) in [[960, 620], [420, 540], [336, 256]].into_iter().enumerate() {
            let screen = egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size[0] as f32, size[1] as f32),
            );
            for (time, ready, busy, button, expected) in [
                (0.0, false, false, LAUNCH_START, None),
                (
                    0.2,
                    false,
                    false,
                    LAUNCH_SELECT,
                    Some(Action::SelectAndRecompile),
                ),
                (0.4, true, false, LAUNCH_START, Some(Action::StartGame)),
                (
                    0.6,
                    true,
                    false,
                    LAUNCH_SETTINGS,
                    Some(Action::OpenSettings),
                ),
                (0.8, true, true, LAUNCH_START, None),
                (1.0, true, true, LAUNCH_SELECT, None),
                (1.2, true, true, QUIT, None),
            ] {
                let time = time + index as f64 * 2.0;
                let launch = model.launcher.as_mut().unwrap();
                launch.ready = ready;
                launch.busy = busy;
                launch.path = "very long path/".repeat(50);
                frame(&mut ui, &mut model, &[], 1.0, size, time);
                let rect = panels::probe_rect(button).unwrap();
                assert!(screen.contains_rect(rect), "{button} {rect:?} in {size:?}");
                let output = click(&mut ui, &mut model, size, rect, time + 0.1);
                assert_eq!(output.actions, expected.as_slice(), "{button} in {size:?}");
                if button == QUIT {
                    assert!(ui.exit.is_some());
                    let out = frame(&mut ui, &mut model, &escape(), 1.0, size, time + 0.15);
                    assert!(out.actions.is_empty() && ui.exit.is_none());
                }
            }
        }
    }

    #[test]
    fn launcher_keeps_actions_visible_with_diagnostics_and_blocks_clicks_on_exit() {
        use crate::lang::{LAUNCH_SELECT, LAUNCH_SETTINGS, LAUNCH_START, QUIT};
        let mut ui = Ui::new();
        let mut model = Model {
            launcher: Some(crate::Launcher {
                path: "very long path/".repeat(50),
                error: Some("error details\n".repeat(30)),
                busy: true,
                quitting: true,
                ..Default::default()
            }),
            ..Model::default()
        };
        let languages = crate::Languages::builtin();
        let mut time = 0.0;
        for choice in languages.choices() {
            model.language = languages.resolve(&choice.code, "en");
            for size in [
                [960, 620],
                [720, 410],
                [640, 413],
                [480, 310],
                [336, 256],
                [320, 240],
            ] {
                time += 0.1;
                frame(&mut ui, &mut model, &[], 1.0, size, time);
                let viewport = egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(size[0] as f32, size[1] as f32),
                );
                for button in [LAUNCH_START, LAUNCH_SELECT, LAUNCH_SETTINGS, QUIT] {
                    let rect = panels::probe_rect(button).unwrap();
                    assert!(
                        viewport.contains_rect(rect),
                        "{} {button} {rect:?} in {size:?}",
                        choice.code
                    );
                }
            }
        }
        for button in [LAUNCH_START, LAUNCH_SELECT, LAUNCH_SETTINGS, QUIT] {
            time += 0.1;
            let rect = panels::probe_rect(button).unwrap();
            assert!(click(&mut ui, &mut model, [320, 240], rect, time)
                .actions
                .is_empty());
        }
    }

    #[test]
    fn preview_reuses_texture_until_context_reset() {
        let mut ui = Ui::new();
        let mut model = Model {
            launcher: Some(crate::Launcher {
                icon: vec![255; 48 * 48 * 4],
                scene_size: [400, 240],
                scene: vec![255; 400 * 240 * 4],
                ..Default::default()
            }),
            ..Model::default()
        };
        let size = [960, 620];
        let first = frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let artwork = |out: &Output| {
            out.frame
                .textures
                .iter()
                .filter(|t| matches!(t.size, [48, 48] | [400, 240]))
                .map(|t| t.id)
                .collect::<Vec<_>>()
        };
        let ids = artwork(&first);
        assert_eq!(ids.len(), 2);
        for id in &ids {
            assert!(first.frame.meshes.iter().any(|mesh| mesh.texture == *id));
        }
        let still = frame(&mut ui, &mut model, &[], 1.0, size, 0.1);
        assert!(artwork(&still).is_empty());
        model.launcher.as_mut().unwrap().scene[0] = 0;
        let next = frame(&mut ui, &mut model, &[], 1.0, size, 0.2);
        let update = next
            .frame
            .textures
            .iter()
            .find(|t| t.size == [400, 240])
            .unwrap();
        assert!(ids.contains(&update.id));
        assert_eq!(update.offset, Some([0, 0]));
        ui.reset_context();
        let reset = frame(&mut ui, &mut model, &[], 1.0, size, 0.3);
        assert_eq!(artwork(&reset).len(), 2);
        model.launcher = None;
        model.open = true;
        let settings = frame(&mut ui, &mut model, &[], 1.0, size, 0.4);
        assert!(artwork(&reset)
            .iter()
            .all(|id| settings.frame.free.contains(id)));
        let quit = panels::probe_rect("settings-quit").unwrap();
        assert!(click(&mut ui, &mut model, size, quit, 0.5)
            .actions
            .is_empty());
        assert!(ui.exit.is_some());
    }

    #[test]
    fn game_session_actions_are_confirmed_and_commit_pending_audio_once() {
        for (button, action) in [
            ("settings-quit", Action::Quit),
            ("settings-return", Action::ReturnToLauncher),
        ] {
            let mut ui = Ui::new();
            let mut model = open_model();
            model.in_game = true;
            ui.state.device_draft = Some(" Speakers ".into());
            let size = [960, 620];
            frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
            let rect = panels::probe_rect(button).unwrap();
            assert!(click(&mut ui, &mut model, size, rect, 0.1)
                .actions
                .is_empty());
            assert!(model.settings.audio_device.is_empty());
            for time in [0.2, 0.3] {
                frame(&mut ui, &mut model, &[], 1.0, size, time);
            }
            let cancel = panels::probe_rect("exit-cancel").unwrap();
            assert!(click(&mut ui, &mut model, size, cancel, 0.4)
                .actions
                .is_empty());
            assert!(ui.exit.is_none() && model.open && model.settings.audio_device.is_empty());
            frame(&mut ui, &mut model, &[], 1.0, size, 0.5);
            assert!(click(&mut ui, &mut model, size, rect, 0.6)
                .actions
                .is_empty());
            frame(&mut ui, &mut model, &[], 1.0, size, 0.7);
            let confirm = panels::probe_rect("exit-confirm").unwrap();
            let out = click(&mut ui, &mut model, size, confirm, 0.8);
            assert_eq!(out.actions, [Action::Changed(SettingsGroup::Audio), action]);
            assert_eq!(model.settings.audio_device, "Speakers");
            assert!(ui.exit.is_none());
        }
    }

    #[test]
    fn window_close_does_not_submit_or_discard_the_name() {
        let mut model = Model {
            typing: Some(Typing {
                initial: "Miku".into(),
                limit: 12,
            }),
            in_game: true,
            ..Model::default()
        };
        let mut ui = Ui::new();
        let size = [800, 480];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        ui.state.typing.as_mut().unwrap().text = "Rin".into();
        ui.request_quit();
        ui.request_quit();
        let out = frame(&mut ui, &mut model, &escape(), 1.0, size, 0.1);
        assert!(out.actions.is_empty() && ui.exit.is_none());
        assert_eq!(ui.state.typing.as_ref().unwrap().text, "Rin");
        assert!(ui.state.typing.as_ref().unwrap().focus);
        ui.request_quit();
        for time in [0.2, 0.3] {
            frame(&mut ui, &mut model, &[], 1.0, size, time);
        }
        let confirm = panels::probe_rect("exit-confirm").unwrap();
        assert_eq!(
            click(&mut ui, &mut model, size, confirm, 0.4).actions,
            [Action::Quit]
        );
    }

    #[test]
    fn session_controls_fit_each_language_on_small_screens() {
        let mut ui = Ui::new();
        let mut model = open_model();
        model.in_game = true;
        let languages = crate::Languages::builtin();
        let mut time = 0.0;
        for choice in languages.choices() {
            model.language = languages.resolve(&choice.code, "en");
            for size in [
                [320, 240],
                [336, 256],
                [760, 410],
                [910, 440],
                [960, 620],
                [1280, 720],
            ] {
                let viewport = egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(size[0] as f32, size[1] as f32),
                );
                let check = |names: &[&str]| {
                    let mut prior = Vec::new();
                    for &name in names {
                        let rect = panels::probe_rect(name).unwrap();
                        assert!(
                            viewport.contains_rect(rect),
                            "{} {name}: {rect:?} {size:?}",
                            choice.code
                        );
                        assert!(
                            !prior.iter().any(|&other| rect.intersects(other)),
                            "{} {name}: {rect:?} {prior:?}",
                            choice.code
                        );
                        prior.push(rect);
                    }
                };
                for saved in [None, Some(false), Some(true)] {
                    ui.state.saved = saved;
                    time += 0.1;
                    frame(&mut ui, &mut model, &[], 1.0, size, time);
                    check(&["settings-return", "settings-quit", "reset", "save", "done"]);
                }
                for exit in [panels::Exit::Quit, panels::Exit::Launcher] {
                    ui.exit = Some(exit);
                    for _ in 0..2 {
                        time += 0.1;
                        frame(&mut ui, &mut model, &[], 1.0, size, time);
                    }
                    check(&["exit-cancel", "exit-confirm"]);
                    ui.exit = None;
                }
            }
        }
    }

    #[test]
    fn an_open_interface_draws_and_escape_closes_it() {
        let mut ui = Ui::new();
        let mut model = open_model();
        let output = frame(&mut ui, &mut model, &[], 1.0, [1280, 800], 0.0);
        assert!(!output.frame.meshes.is_empty(), "the page paints triangles");
        assert!(
            !output.frame.textures.is_empty(),
            "the font atlas is uploaded"
        );
        assert!(output.post.is_empty(), "nothing is posted without a reason");
        assert!(output.ime.is_none(), "no text box is being edited");
        assert!(ui.is_open());
        let events = escape();
        let output = frame(&mut ui, &mut model, &events, 1.0, [1280, 800], 0.1);
        assert!(output.actions.contains(&Action::Close));
        assert!(!model.open);
        assert!(!ui.is_open());
    }

    #[test]
    fn a_closed_interface_draws_nothing_and_takes_no_input() {
        let mut ui = Ui::new();
        let mut model = open_model();
        model.open = false;
        let events = escape();
        let output = frame(&mut ui, &mut model, &events, 1.0, [1280, 800], 0.0);
        assert!(output.frame.is_empty());
        assert!(output.actions.is_empty());
        assert!(!output.consumed);
    }

    #[test]
    fn the_frame_is_in_physical_pixels() {
        let mut model = open_model();
        let mut ui = Ui::new();
        let logical = frame(&mut ui, &mut model, &[], 1.0, [800, 600], 0.0);
        let mut ui = Ui::new();
        let physical = frame(&mut ui, &mut model, &[], 2.0, [1600, 1200], 0.0);
        let rightmost = |output: &Output| {
            output
                .frame
                .meshes
                .iter()
                .flat_map(|mesh| mesh.vertices.iter())
                .map(|vertex| vertex.position[0])
                .fold(0.0f32, f32::max)
        };
        assert!((rightmost(&physical) - 2.0 * rightmost(&logical)).abs() <= 2.0);
        for mesh in &physical.frame.meshes {
            assert!(
                mesh.clip[0] < mesh.clip[2] && mesh.clip[1] < mesh.clip[3],
                "a mesh has an empty clip"
            );
            assert!(mesh.clip[2] <= 1600 && mesh.clip[3] <= 1200);
            for vertex in &mesh.vertices {
                assert!((0.0..=1.0).contains(&vertex.uv[0]));
                assert!((0.0..=1.0).contains(&vertex.uv[1]));
                assert!(
                    vertex.color[0] <= vertex.color[3]
                        && vertex.color[1] <= vertex.color[3]
                        && vertex.color[2] <= vertex.color[3],
                    "colours stay premultiplied"
                );
            }
        }
    }

    #[test]
    fn variable_fps_toggle_reports_each_video_change() {
        let mut ui = Ui::new();
        let mut model = open_model();
        ui.state.section = panels::Section::Video;
        let size = [1280, 900];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        assert!(!model.settings.variable_fps);
        assert_eq!(model.settings.target_fps, 60);
        for (time, enabled) in [(0.1, true), (0.3, false)] {
            let rect = panels::probe_rect("toggle:可变帧率").unwrap();
            let out = click(&mut ui, &mut model, size, rect, time);
            assert_eq!(out.actions, [Action::Changed(SettingsGroup::Video)]);
            assert_eq!(model.settings.variable_fps, enabled);
        }
    }

    #[test]
    fn target_fps_is_hidden_while_variable_fps_is_off() {
        // The probe table is thread-local, so a fresh thread starts with no recorded widgets.
        std::thread::spawn(|| {
            let mut ui = Ui::new();
            let mut model = open_model();
            ui.state.section = panels::Section::Video;
            frame(&mut ui, &mut model, &[], 1.0, [1280, 900], 0.0);
            assert!(!model.settings.variable_fps);
            assert!(
                panels::probe_rect("combo:TargetFps").is_none(),
                "the target rate is hidden while variable frame rate is off"
            );
        })
        .join()
        .unwrap();
    }

    #[test]
    fn target_fps_is_offered_and_reports_its_choice() {
        let mut ui = Ui::new();
        let mut model = open_model();
        ui.state.section = panels::Section::Video;
        let size = [1280, 900];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let toggle = panels::probe_rect("toggle:可变帧率").unwrap();
        let out = click(&mut ui, &mut model, size, toggle, 0.1);
        assert_eq!(out.actions, [Action::Changed(SettingsGroup::Video)]);
        assert!(model.settings.variable_fps);
        frame(&mut ui, &mut model, &[], 1.0, size, 0.4);
        let combo =
            panels::probe_rect("combo:TargetFps").expect("the target rate appears when it is on");
        frame(&mut ui, &mut model, &[], 1.0, size, 0.5);
        click(&mut ui, &mut model, size, combo, 0.6);
        frame(&mut ui, &mut model, &[], 1.0, size, 0.8);
        let option =
            panels::probe_rect("combo:TargetFps:120 帧").expect("the open list offers 120");
        let out = click(&mut ui, &mut model, size, option, 0.9);
        assert_eq!(out.actions, [Action::Changed(SettingsGroup::Video)]);
        assert_eq!(model.settings.target_fps, 120);
    }

    #[test]
    fn an_unsupported_target_fps_is_kept_as_60() {
        let mut ui = Ui::new();
        let mut model = open_model();
        model.settings.variable_fps = true;
        model.settings.target_fps = 75;
        ui.state.section = panels::Section::Video;
        let size = [1280, 900];
        let out = frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        assert_eq!(model.settings.target_fps, 60);
        assert_eq!(out.actions, [Action::Changed(SettingsGroup::Video)]);
    }

    #[test]
    fn the_language_picker_lists_languages_and_reports_its_choice() {
        let mut ui = Ui::new();
        let mut model = open_model();
        ui.state.section = panels::Section::About;
        let size = [1280, 900];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let combo = panels::probe_rect("combo:Language").expect("the language picker is drawn");
        click(&mut ui, &mut model, size, combo, 0.1);
        frame(&mut ui, &mut model, &[], 1.0, size, 0.4);
        for code in [
            "", "ja", "en", "fr", "de", "it", "es", "zh-Hans", "zh-Hant", "ko",
        ] {
            assert!(
                panels::probe_rect(&format!("combo:Language:{code}")).is_some(),
                "the list offers {code:?}"
            );
        }
        let option = panels::probe_rect("combo:Language:ja").unwrap();
        let out = click(&mut ui, &mut model, size, option, 0.5);
        assert_eq!(out.actions, [Action::Changed(SettingsGroup::Language)]);
        assert_eq!(model.settings.language, "ja");

        model.language = crate::Languages::builtin().resolve(&model.settings.language, "");
        ui.state.section = panels::Section::Video;
        frame(&mut ui, &mut model, &[], 1.0, size, 1.0);
        assert!(
            panels::probe_rect("toggle:可変フレームレート").is_some(),
            "the video page is drawn from the Japanese language file"
        );
    }

    #[test]
    fn clicking_the_volume_slider_changes_the_settings() {
        let mut ui = Ui::new();
        let mut model = open_model();
        ui.state.section = panels::Section::Audio;
        let size = [1280, 900];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let rect = panels::probe_rect("volume").expect("the volume slider was drawn");
        let center = rect.center();
        let moved = [InputEvent::PointerMoved([center.x, center.y])];
        frame(&mut ui, &mut model, &moved, 1.0, size, 0.1);
        let pressed = [InputEvent::PointerButton {
            button: 1,
            pressed: true,
            position: [center.x, center.y],
        }];
        let output = frame(&mut ui, &mut model, &pressed, 1.0, size, 0.2);
        let released = [InputEvent::PointerButton {
            button: 1,
            pressed: false,
            position: [center.x, center.y],
        }];
        let output_after = frame(&mut ui, &mut model, &released, 1.0, size, 0.3);
        assert!(
            output
                .actions
                .contains(&Action::Changed(SettingsGroup::Audio))
                || output_after
                    .actions
                    .contains(&Action::Changed(SettingsGroup::Audio)),
            "actions: {:?} / {:?}",
            output.actions,
            output_after.actions
        );
        assert!(
            (model.settings.audio_volume - 0.5).abs() < 0.15,
            "volume is {}",
            model.settings.audio_volume
        );
    }

    #[test]
    fn compact_navigation_and_footer_stay_reachable_while_scrolling() {
        let mut ui = Ui::new();
        let mut model = open_model();
        let size = [336, 256];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(336.0, 256.0));
        let probe = |id| panels::probe_rect(id).unwrap();
        for name in [
            "nav:Window",
            "nav:About",
            "reset",
            "settings-quit",
            "save",
            "done",
            "layout:Stacked",
        ] {
            assert!(
                viewport.contains_rect(probe(name)),
                "{name}: {:?}",
                probe(name)
            );
        }
        let first = probe("layout:Stacked");
        let done = probe("done");
        let out = click(&mut ui, &mut model, size, first, 0.1);
        assert_eq!(model.settings.layout, crate::Layout::Stacked);
        assert_eq!(out.actions, [Action::Changed(SettingsGroup::Window)]);
        frame(
            &mut ui,
            &mut model,
            &[
                InputEvent::PointerMoved([150.0, 105.0]),
                InputEvent::Wheel(-8.0),
            ],
            1.0,
            size,
            0.2,
        );
        frame(&mut ui, &mut model, &[], 1.0, size, 0.4);
        assert!(probe("layout:Stacked").top() < first.top());
        assert_eq!(probe("done"), done);
        click(&mut ui, &mut model, size, probe("nav:About"), 0.5);
        assert_eq!(ui.state.section, panels::Section::About);
        let out = click(&mut ui, &mut model, size, done, 0.6);
        assert_eq!(out.actions, [Action::Close]);
    }

    #[test]
    fn reset_needs_confirmation_and_escape_only_cancels_it() {
        let mut ui = Ui::new();
        let mut model = open_model();
        model.settings.audio_mute = true;
        let size = [336, 256];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let reset = panels::probe_rect("reset").unwrap();
        assert!(click(&mut ui, &mut model, size, reset, 0.1)
            .actions
            .is_empty());
        assert!(ui.state.confirming);
        assert!(frame(&mut ui, &mut model, &escape(), 1.0, size, 0.2)
            .actions
            .is_empty());
        assert!(model.open && model.settings.audio_mute && !ui.state.confirming);
        click(&mut ui, &mut model, size, reset, 0.3);
        frame(&mut ui, &mut model, &[], 1.0, size, 0.4);
        let confirm = panels::probe_rect("confirm-reset").unwrap();
        assert!(confirm.bottom() <= 256.0 && confirm.right() <= 336.0);
        assert_eq!(
            click(&mut ui, &mut model, size, confirm, 0.5).actions,
            [Action::Reset]
        );
        assert_eq!(model.settings, crate::Settings::default());
    }

    #[test]
    fn leaving_input_discards_capture_not_the_next_key() {
        let mut ui = Ui::new();
        let mut model = open_model();
        ui.state.section = panels::Section::Input;
        let size = [960, 600];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        click(
            &mut ui,
            &mut model,
            size,
            panels::probe_rect("bind:keys:a").unwrap(),
            0.1,
        );
        assert!(ui.state.binding.is_some());
        click(
            &mut ui,
            &mut model,
            size,
            panels::probe_rect("nav:Video").unwrap(),
            0.2,
        );
        assert!(ui.state.binding.is_none());
        assert_eq!(
            frame(&mut ui, &mut model, &escape(), 1.0, size, 0.3).actions,
            [Action::Close]
        );
    }

    #[test]
    fn device_edits_commit_once_before_save_and_gamepad_close() {
        for gamepad in [true, false] {
            let mut ui = Ui::new();
            let mut model = open_model();
            ui.state.section = panels::Section::Audio;
            let size = [960, 640];
            assert_eq!(
                frame(&mut ui, &mut model, &[], 1.0, size, 0.0).actions,
                [Action::RefreshDevices]
            );
            model.audio_devices = Some(Ok(vec!["Speakers".into()]));
            click(
                &mut ui,
                &mut model,
                size,
                panels::probe_rect("audio-device").unwrap(),
                0.1,
            );
            let out = frame(
                &mut ui,
                &mut model,
                &[InputEvent::Text("Speakers".into())],
                1.0,
                size,
                0.2,
            );
            assert!(out.actions.is_empty() && model.settings.audio_device.is_empty());
            let out = if gamepad {
                ui.request_close();
                frame(&mut ui, &mut model, &[], 1.0, size, 0.3)
            } else {
                click(
                    &mut ui,
                    &mut model,
                    size,
                    panels::probe_rect("save").unwrap(),
                    0.3,
                )
            };
            assert_eq!(
                out.actions,
                [
                    Action::Changed(SettingsGroup::Audio),
                    if gamepad { Action::Close } else { Action::Save }
                ]
            );
            assert_eq!(model.settings.audio_device, "Speakers");
        }
    }

    #[test]
    fn a_failed_save_can_be_retried_or_dismissed() {
        let mut ui = Ui::new();
        let mut model = open_model();
        let size = [336, 256];
        ui.report_save(false);
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let retry = panels::probe_rect("save").unwrap();
        assert_eq!(
            click(&mut ui, &mut model, size, retry, 0.1).actions,
            [Action::Save]
        );
        assert_eq!(ui.state.saved, Some(false));
        ui.report_save(true);
        assert_eq!(ui.state.saved, Some(true));
        ui.report_save(false);
        assert_eq!(
            frame(&mut ui, &mut model, &escape(), 1.0, size, 0.2).actions,
            [Action::CloseWithoutSaving]
        );
    }

    #[test]
    fn a_font_atlas_patch_keeps_its_offset() {
        let mut ui = Ui::new();
        let mut model = open_model();
        ui.state.section = panels::Section::About;
        frame(&mut ui, &mut model, &[], 1.0, [1280, 800], 0.0);
        // characters the first frame never drew make egui patch the atlas at an offset
        model.about.config_path = "C:\\x\\~&%\\config.toml".to_owned();
        let output = frame(&mut ui, &mut model, &[], 1.0, [1280, 800], 0.1);
        assert!(
            output
                .frame
                .textures
                .iter()
                .any(|texture| texture.offset.is_some()),
            "textures: {:?}",
            output
                .frame
                .textures
                .iter()
                .map(|texture| (texture.id, texture.offset, texture.size))
                .collect::<Vec<_>>()
        );
        for texture in &output.frame.textures {
            if let Some(offset) = texture.offset {
                assert!(offset[0] + texture.size[0] <= 8192);
                assert!(offset[1] + texture.size[1] <= 8192);
                assert_eq!(
                    texture.rgba.len(),
                    texture.size[0] as usize * texture.size[1] as usize * 4
                );
            }
        }
    }

    #[test]
    fn the_name_box_draws_while_the_page_is_closed_and_submits() {
        let mut ui = Ui::new();
        let mut model = open_model();
        model.open = false;
        model.typing = Some(Typing {
            initial: "Mirai".to_owned(),
            limit: 8,
        });
        let size = [1280, 800];
        let first = frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        assert!(!first.frame.meshes.is_empty(), "the name box paints");
        assert!(first.consumed, "the name box takes the keyboard");
        assert!(ui.is_open());
        let typed = [
            InputEvent::Text("D".to_owned()),
            InputEvent::Key {
                scancode: 40,
                pressed: true,
                repeat: false,
                modifiers: 0,
            },
        ];
        let output = frame(&mut ui, &mut model, &typed, 1.0, size, 0.1);
        assert!(
            output
                .actions
                .contains(&Action::TypingSubmit("MiraiD".to_owned())),
            "actions: {:?}",
            output.actions
        );
        assert!(model.typing.is_none());
        assert!(!ui.is_open());
    }

    #[test]
    fn the_name_box_asks_for_the_text_cursor() {
        let mut ui = Ui::new();
        let mut model = open_model();
        model.open = false;
        model.typing = Some(Typing {
            initial: String::new(),
            limit: 8,
        });
        let size = [1280, 800];
        let first = frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        assert_eq!(first.cursor, Cursor::Arrow, "nothing is hovered yet");
        let rect = panels::probe_rect("typing_box").expect("the box was drawn");
        let centre = rect.center();
        let moved = [InputEvent::PointerMoved([centre.x, centre.y])];
        let hovered = frame(&mut ui, &mut model, &moved, 1.0, size, 0.1);
        assert_eq!(
            hovered.cursor,
            Cursor::Text,
            "the box asks for the text caret under the pointer"
        );
    }

    #[test]
    fn escape_cancels_the_name_box() {
        let mut ui = Ui::new();
        let mut model = open_model();
        model.open = false;
        model.typing = Some(Typing {
            initial: "Mirai".to_owned(),
            limit: 8,
        });
        frame(&mut ui, &mut model, &[], 1.0, [1280, 800], 0.0);
        let output = frame(&mut ui, &mut model, &escape(), 1.0, [1280, 800], 0.1);
        assert!(
            output.actions.contains(&Action::TypingCancel),
            "actions: {:?}",
            output.actions
        );
        assert!(model.typing.is_none());
    }

    #[test]
    fn first_name_cannot_be_skipped_or_submitted_blank() {
        let mut ui = Ui::new();
        let mut model = open_model();
        model.open = false;
        model.typing = Some(Typing {
            initial: String::new(),
            limit: 10,
        });
        let size = [1280, 800];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        frame(
            &mut ui,
            &mut model,
            &[InputEvent::Text("  ".to_owned())],
            1.0,
            size,
            0.1,
        );
        frame(&mut ui, &mut model, &key(40), 1.0, size, 0.2);
        assert!(model.typing.is_some());
        frame(&mut ui, &mut model, &escape(), 1.0, size, 0.3);
        assert!(model.typing.is_some());
    }

    #[test]
    fn the_name_box_stops_at_its_limit() {
        let mut ui = Ui::new();
        let mut model = open_model();
        model.open = false;
        model.typing = Some(Typing {
            initial: String::new(),
            limit: 3,
        });
        let size = [1280, 800];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        frame(
            &mut ui,
            &mut model,
            &[InputEvent::Text("abcdef".to_owned())],
            1.0,
            size,
            0.1,
        );
        let output = frame(&mut ui, &mut model, &key(40), 1.0, size, 0.2);
        assert!(
            output
                .actions
                .contains(&Action::TypingSubmit("abc".to_owned())),
            "actions: {:?}",
            output.actions
        );
    }

    /// The host rebuilds the egui context when the page moves to another window; the name box
    /// must take the keyboard focus again or the window it moved to cannot be typed into.
    #[test]
    fn reset_context_makes_the_name_box_take_focus_again() {
        let mut ui = Ui::new();
        let mut model = open_model();
        model.open = false;
        model.typing = Some(Typing {
            initial: "Mirai".to_owned(),
            limit: 8,
        });
        let size = [1280, 800];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        ui.reset_context();
        frame(&mut ui, &mut model, &[], 1.0, size, 0.1);
        frame(
            &mut ui,
            &mut model,
            &[InputEvent::Text("D".to_owned())],
            1.0,
            size,
            0.2,
        );
        let output = frame(&mut ui, &mut model, &key(40), 1.0, size, 0.3);
        assert!(
            output
                .actions
                .contains(&Action::TypingSubmit("MiraiD".to_owned())),
            "the name box kept its caret after the context was rebuilt: {:?}",
            output.actions
        );
        assert!(model.typing.is_none());
    }

    /// The box reports where it is on screen so the host can place the IME candidate window and
    /// its composition text against the caret.
    #[test]
    fn the_name_box_reports_its_area_for_the_ime() {
        let mut ui = Ui::new();
        let mut model = open_model();
        model.open = false;
        model.typing = Some(Typing {
            initial: "Mirai".to_owned(),
            limit: 8,
        });
        let size = [1280, 800];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let output = frame(&mut ui, &mut model, &[], 1.0, size, 0.1);
        let ime = output
            .ime
            .expect("the focused name box gives the IME an area");
        let box_rect = panels::probe_rect("typing_box").expect("the box was drawn");
        assert!(
            ime.rect[0] < ime.rect[2] && ime.rect[1] < ime.rect[3],
            "the area has a size: {:?}",
            ime.rect
        );
        assert!(
            ime.rect[0] >= box_rect.min.x - 2.0
                && ime.rect[1] >= box_rect.min.y - 2.0
                && ime.rect[2] <= box_rect.max.x + 2.0
                && ime.rect[3] <= box_rect.max.y + 2.0,
            "the area sits in the box: {:?} in {box_rect:?}",
            ime.rect
        );
        assert!(
            ime.cursor[0] <= ime.cursor[2]
                && ime.cursor[1] < ime.cursor[3]
                && ime.cursor[0] >= ime.rect[0] - 2.0
                && ime.cursor[2] <= ime.rect[2] + 2.0
                && ime.cursor[1] >= ime.rect[1] - 2.0
                && ime.cursor[3] <= ime.rect[3] + 2.0,
            "the caret sits in the area: {:?} in {:?}",
            ime.cursor,
            ime.rect
        );
    }

    #[test]
    fn a_key_row_captures_the_next_key_and_escape_cancels() {
        let mut ui = Ui::new();
        let mut model = open_model();
        ui.state.section = panels::Section::Input;
        ui.state.input_tab = panels::InputTab::Keyboard;
        let size = [1280, 900];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let rect = panels::probe_rect("bind:keys:a").expect("the A row was drawn");
        click(&mut ui, &mut model, size, rect, 0.1);
        let output = frame(&mut ui, &mut model, &key(40), 1.0, size, 0.5);
        assert!(
            output.actions.iter().any(|action| matches!(
                action,
                Action::BindKey { table, button, scancode }
                    if *table == KeyTable::Keys && button == "a" && *scancode == 40
            )),
            "actions: {:?}",
            output.actions
        );
        // a second capture, then Escape: the press is dropped instead of bound
        frame(&mut ui, &mut model, &[], 1.0, size, 0.6);
        let rect = panels::probe_rect("bind:keys:a").expect("the A row is still drawn");
        click(&mut ui, &mut model, size, rect, 0.7);
        let output = frame(&mut ui, &mut model, &escape(), 1.0, size, 0.9);
        assert!(
            !output
                .actions
                .iter()
                .any(|action| matches!(action, Action::BindKey { .. })),
            "actions: {:?}",
            output.actions
        );
        // Escape ended the capture only: the page is still open and no Close was sent
        assert!(!output.actions.contains(&Action::Close));
        assert!(model.open && ui.is_open());
        let output = frame(&mut ui, &mut model, &key(5), 1.0, size, 1.0);
        assert!(
            !output
                .actions
                .iter()
                .any(|action| matches!(action, Action::BindKey { .. })),
            "the capture had ended: {:?}",
            output.actions
        );
    }

    #[test]
    fn a_gamepad_row_captures_the_next_button() {
        let mut ui = Ui::new();
        let mut model = open_model();
        ui.state.section = panels::Section::Input;
        ui.state.input_tab = panels::InputTab::Gamepad;
        let size = [1280, 900];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let rect = panels::probe_rect("bind:gamepad-buttons:a").expect("the A row was drawn");
        click(&mut ui, &mut model, size, rect, 0.1);
        let pad = [InputEvent::GamepadButton {
            name: "South".to_owned(),
            pressed: true,
        }];
        let output = frame(&mut ui, &mut model, &pad, 1.0, size, 0.5);
        assert!(
            output.actions.iter().any(|action| matches!(
                action,
                Action::BindPad { button, name } if button == "a" && name == "South"
            )),
            "actions: {:?}",
            output.actions
        );
    }

    /// The interface carries the system's own fonts, so a Japanese name the title already holds
    /// draws with glyphs instead of boxes.
    #[test]
    fn a_japanese_name_has_glyphs_to_draw_with() {
        let ui = Ui::new();
        let covered = ui
            .ctx
            .fonts_mut(|fonts| fonts.has_glyphs(&egui::FontId::proportional(14.0), "ミク"));
        assert!(covered, "a system font covers a Japanese name");
    }

    #[test]
    fn a_circle_row_captures_the_next_key() {
        let mut ui = Ui::new();
        let mut model = open_model();
        ui.state.section = panels::Section::Input;
        ui.state.input_tab = panels::InputTab::Keyboard;
        let size = [1280, 900];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let rect = panels::probe_rect("bind:circle:up").expect("the circle's Up row was drawn");
        click(&mut ui, &mut model, size, rect, 0.1);
        let output = frame(&mut ui, &mut model, &key(40), 1.0, size, 0.5);
        assert!(
            output.actions.iter().any(|action| matches!(
                action,
                Action::BindKey { table, button, scancode }
                    if *table == KeyTable::Circle && button == "up" && *scancode == 40
            )),
            "actions: {:?}",
            output.actions
        );
    }

    /// `up`, `down`, `left` and `right` name rows in both keyboard tables: a capture must stay
    /// with the table it was started in.
    #[test]
    fn the_same_row_name_in_both_key_tables_binds_its_own_table() {
        let mut ui = Ui::new();
        let mut model = open_model();
        ui.state.section = panels::Section::Input;
        ui.state.input_tab = panels::InputTab::Keyboard;
        let size = [1280, 900];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);

        let keys_up = panels::probe_rect("bind:keys:up").expect("the keys Up row was drawn");
        click(&mut ui, &mut model, size, keys_up, 0.1);
        assert_eq!(
            ui.state.binding,
            Some(panels::Binding::Key {
                table: KeyTable::Keys,
                button: "up".to_owned(),
            }),
            "the console buttons' Up row waits for the keys table"
        );
        let output = frame(&mut ui, &mut model, &key(40), 1.0, size, 0.5);
        assert!(
            output.actions.iter().any(|action| matches!(
                action,
                Action::BindKey { table, button, scancode }
                    if *table == KeyTable::Keys && button == "up" && *scancode == 40
            )),
            "actions: {:?}",
            output.actions
        );

        frame(&mut ui, &mut model, &[], 1.0, size, 0.6);
        let circle_up = panels::probe_rect("bind:circle:up").expect("the circle Up row was drawn");
        click(&mut ui, &mut model, size, circle_up, 0.7);
        assert_eq!(
            ui.state.binding,
            Some(panels::Binding::Key {
                table: KeyTable::Circle,
                button: "up".to_owned(),
            }),
            "the circle pad's Up row waits for the circle table"
        );
        let output = frame(&mut ui, &mut model, &key(40), 1.0, size, 1.0);
        assert!(
            output.actions.iter().any(|action| matches!(
                action,
                Action::BindKey { table, button, scancode }
                    if *table == KeyTable::Circle && button == "up" && *scancode == 40
            )),
            "actions: {:?}",
            output.actions
        );
        assert!(
            !output.actions.iter().any(|action| matches!(
                action,
                Action::BindKey {
                    table: KeyTable::Keys,
                    ..
                }
            )),
            "the keys table was not bound: {:?}",
            output.actions
        );
    }

    /// The page itself cannot read or own the clipboard; copying hands the text to the host.
    #[test]
    fn copying_the_config_path_posts_it_for_the_clipboard() {
        let mut ui = Ui::new();
        let mut model = open_model();
        ui.state.section = panels::Section::About;
        let size = [1280, 900];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let rect = panels::probe_rect("copy-path").expect("the copy button was drawn");
        let output = click(&mut ui, &mut model, size, rect, 0.1);
        assert!(
            output
                .post
                .contains(&PostCommand::CopyText("C:\\mirai\\config.toml".to_owned())),
            "post: {:?}",
            output.post
        );
    }

    /// Escape dismisses the open menu first; only the next one leaves the page.
    #[test]
    fn escape_closes_a_popup_before_the_page() {
        let mut ui = Ui::new();
        let mut model = open_model();
        let size = [1280, 900];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let combo = panels::probe_rect("combo:Screens").expect("the Screens combo was drawn");
        click(&mut ui, &mut model, size, combo, 0.1);
        let output = frame(&mut ui, &mut model, &escape(), 1.0, size, 0.5);
        assert!(
            !output.actions.contains(&Action::Close),
            "the open menu took the first Escape: {:?}",
            output.actions
        );
        assert!(model.open && ui.is_open());
        let output = frame(&mut ui, &mut model, &escape(), 1.0, size, 0.6);
        assert!(
            output.actions.contains(&Action::Close),
            "actions: {:?}",
            output.actions
        );
        assert!(!model.open);
    }

    /// A text box takes the first Escape to give up its caret; the next one leaves the page.
    #[test]
    fn escape_leaves_a_focused_text_box_before_closing_the_page() {
        let mut ui = Ui::new();
        let mut model = open_model();
        ui.state.section = panels::Section::Audio;
        let size = [1280, 900];
        frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        let rect = panels::probe_rect("audio-device").expect("the device box was drawn");
        click(&mut ui, &mut model, size, rect, 0.1);
        let output = frame(&mut ui, &mut model, &escape(), 1.0, size, 0.5);
        assert!(
            !output.actions.contains(&Action::Close),
            "the focused text box took the first Escape: {:?}",
            output.actions
        );
        assert!(model.open && ui.is_open());
        let output = frame(&mut ui, &mut model, &escape(), 1.0, size, 0.6);
        assert!(
            output.actions.contains(&Action::Close),
            "actions: {:?}",
            output.actions
        );
        assert!(!model.open);
    }

    #[test]
    fn the_hud_draws_only_when_the_host_supplies_numbers() {
        let mut ui = Ui::new();
        let mut model = open_model();
        model.open = false;
        let size = [1280, 800];
        let quiet = frame(&mut ui, &mut model, &[], 1.0, size, 0.0);
        assert!(quiet.frame.is_empty());
        assert!(!quiet.consumed);
        model.hud = Some(Hud {
            fps: 59.9,
            pad: 0x0800,
            touch: Some((123, 45)),
        });
        let output = frame(&mut ui, &mut model, &[], 1.0, size, 0.1);
        assert!(!output.frame.meshes.is_empty(), "the hud paints");
        assert!(!output.consumed, "the hud takes no input");
        model.hud = Some(Hud {
            fps: 60.0,
            pad: 0,
            touch: None,
        });
        let output = frame(&mut ui, &mut model, &[], 1.0, size, 0.2);
        assert!(!output.frame.meshes.is_empty());
    }

    /// A presenter the host rebuilds holds no textures, and egui only hands its atlas over on a
    /// context's first frame: the host makes a fresh context so the page comes back whole.
    #[test]
    fn a_new_context_sends_its_whole_atlas_on_the_first_frame() {
        let mut model = open_model();
        let mut ui = Ui::new();
        ui.state.section = panels::Section::Input;
        let opened = frame(&mut ui, &mut model, &[], 1.0, [1280, 900], 0.0);
        assert!(
            opened
                .frame
                .textures
                .iter()
                .any(|texture| texture.offset.is_none()),
            "the first frame of a context carries a whole texture"
        );
        let steady = frame(&mut ui, &mut model, &[], 1.0, [1280, 900], 0.1);
        assert!(
            steady.frame.textures.is_empty(),
            "a still page patches nothing"
        );
        ui.reset_context();
        assert_eq!(
            ui.state.section,
            panels::Section::Input,
            "the context is new, the page still shows its section"
        );
        let again = frame(&mut ui, &mut model, &[], 1.0, [1280, 900], 0.2);
        assert!(
            again
                .frame
                .textures
                .iter()
                .any(|texture| texture.offset.is_none()),
            "a context made after a rebuild carries the atlas again"
        );
    }
}
