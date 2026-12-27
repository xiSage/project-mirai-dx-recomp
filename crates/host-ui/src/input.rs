//! The input the host feeds in, and the translation to egui's own events.
//!
//! The host translates SDL events into these; nothing here depends on SDL, so the interface can
//! be driven from a test without opening a window.

/// What happened in the window since the last frame.
#[derive(Clone, Debug, Default)]
pub struct FrameInput<'a> {
    /// events in the order they arrived
    pub events: &'a [InputEvent],
    /// the window's present size in physical pixels
    pub size_px: [u32; 2],
    /// physical pixels per logical point
    pub ppp: f32,
    /// seconds since the host started, for egui's animations
    pub time: f64,
}

/// One input event, in the host's own terms.
#[derive(Clone, Debug, PartialEq)]
pub enum InputEvent {
    /// a physical key changed state; `scancode` is SDL's, `modifiers` its modifier bits
    Key {
        /// SDL's physical scancode
        scancode: u32,
        pressed: bool,
        /// whether this is an auto-repeat of a held key
        repeat: bool,
        /// SDL's `Mod` bits
        modifiers: u16,
    },
    /// committed text, outside of any IME composition
    Text(String),
    /// IME composition: a new pre-edit, and/or the committed result
    Ime {
        commit: Option<String>,
        preedit: Option<String>,
    },
    /// copy the selection to the clipboard (Ctrl+C on the host)
    Copy,
    /// cut the selection to the clipboard (Ctrl+X on the host)
    Cut,
    /// paste this text into the focused text box (Ctrl+V on the host, which reads the clipboard)
    Paste(String),
    /// the pointer moved, in logical points
    PointerMoved([f32; 2]),
    /// a mouse button changed state at `position`, in logical points
    PointerButton {
        /// SDL's button number: 1 left, 2 middle, 3 right, 4 and 5 extra
        button: u8,
        pressed: bool,
        position: [f32; 2],
    },
    /// vertical wheel travel in lines, positive up
    Wheel(f32),
    /// the window gained or lost focus
    Focused(bool),
    /// a gamepad button while the page is open; `name` is SDL's button name
    GamepadButton {
        /// SDL's button variant name: `South`, `DPadUp`, `LeftShoulder`, …
        name: String,
        pressed: bool,
    },
}

/// The keys and gamepad buttons a frame carried, kept raw for rebinding.
///
/// egui only sees keys it has a name for, and never sees a scancode or an SDL button name; the
/// page needs exactly those when it catches a press, so they are taken aside first.
#[derive(Clone, Debug, Default)]
pub(crate) struct Captured {
    /// key presses that are not auto-repeats, by SDL scancode
    pub(crate) keys: Vec<u32>,
    /// gamepad button presses by SDL button name
    pub(crate) buttons: Vec<String>,
}

impl Captured {
    /// Take the presses out of one frame's events, in the order they arrived.
    pub(crate) fn from_events(events: &[InputEvent]) -> Captured {
        let mut captured = Captured::default();
        for event in events {
            match event {
                InputEvent::Key {
                    scancode,
                    pressed: true,
                    repeat: false,
                    ..
                } => captured.keys.push(*scancode),
                InputEvent::GamepadButton {
                    name,
                    pressed: true,
                } => captured.buttons.push(name.clone()),
                _ => {}
            }
        }
        captured
    }
}

/// Build egui's raw input for one pass.
///
/// `last_pointer` and `focused` carry state between frames: egui wants the pointer position that
/// a button press happened at, and whether the window is focused.
pub(crate) fn raw_input(
    input: &FrameInput<'_>,
    last_pointer: &mut Option<egui::Pos2>,
    focused: &mut bool,
) -> egui::RawInput {
    let ppp = if input.ppp > 0.0 { input.ppp } else { 1.0 };
    let size = [input.size_px[0] as f32 / ppp, input.size_px[1] as f32 / ppp];
    let screen_rect =
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(size[0], size[1]));
    let mut raw = egui::RawInput {
        screen_rect: Some(screen_rect),
        time: Some(input.time),
        focused: *focused,
        ..Default::default()
    };
    // the real scale factor of the window: egui reaches pixels_per_point as this times its own
    // zoom factor. Setting the zoom instead would make egui rescale the screen rect once, on the
    // frame the factor changes, and the page would jump.
    if let Some(viewport) = raw.viewports.get_mut(&egui::ViewportId::ROOT) {
        viewport.native_pixels_per_point = Some(ppp);
    }
    raw.predicted_dt = 1.0 / 60.0;

    // the host may send copy and cut as events of their own, or leave Ctrl+C / Ctrl+X as plain
    // key presses for us to translate; either way egui must see each command once
    let explicit_copy = input
        .events
        .iter()
        .any(|event| matches!(event, InputEvent::Copy));
    let explicit_cut = input
        .events
        .iter()
        .any(|event| matches!(event, InputEvent::Cut));

    for event in input.events {
        match event {
            InputEvent::Key {
                scancode,
                pressed,
                repeat,
                modifiers,
            } => {
                let modifiers = modifiers_from_bits(*modifiers);
                if *pressed && modifiers.ctrl {
                    let chord = match *scancode {
                        // SDL's physical scancodes for C and X
                        6 => Some((egui::Event::Copy, explicit_copy)),
                        27 => Some((egui::Event::Cut, explicit_cut)),
                        _ => None,
                    };
                    if let Some((command, already_sent)) = chord {
                        if !*repeat && !already_sent {
                            raw.events.push(command);
                        }
                        continue;
                    }
                }
                let Some(key) = key_from_scancode(*scancode) else {
                    continue;
                };
                raw.events.push(egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed: *pressed,
                    repeat: *repeat,
                    modifiers,
                });
            }
            InputEvent::Text(text) => {
                if !text.is_empty() {
                    raw.events.push(egui::Event::Text(text.clone()));
                }
            }
            InputEvent::Ime { commit, preedit } => {
                if let Some(text) = preedit {
                    raw.events.push(egui::Event::Ime(egui::ImeEvent::Preedit {
                        text: text.clone(),
                        active_range_chars: None,
                    }));
                }
                if let Some(text) = commit {
                    raw.events
                        .push(egui::Event::Ime(egui::ImeEvent::Commit(text.clone())));
                }
            }
            InputEvent::Copy => raw.events.push(egui::Event::Copy),
            InputEvent::Cut => raw.events.push(egui::Event::Cut),
            InputEvent::Paste(text) => raw.events.push(egui::Event::Paste(text.clone())),
            InputEvent::PointerMoved(position) => {
                let position = egui::pos2(position[0], position[1]);
                *last_pointer = Some(position);
                raw.events.push(egui::Event::PointerMoved(position));
            }
            InputEvent::PointerButton {
                button,
                pressed,
                position,
            } => {
                let Some(button) = pointer_button(*button) else {
                    continue;
                };
                let position = egui::pos2(position[0], position[1]);
                *last_pointer = Some(position);
                raw.events.push(egui::Event::PointerButton {
                    pos: position,
                    button,
                    pressed: *pressed,
                    modifiers: egui::Modifiers::default(),
                });
            }
            InputEvent::Wheel(delta) => {
                raw.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::Vec2::new(0.0, *delta),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: egui::Modifiers::default(),
                });
            }
            InputEvent::Focused(now_focused) => {
                *focused = *now_focused;
                raw.focused = *now_focused;
                raw.events.push(egui::Event::WindowFocused(*now_focused));
            }
            // only the page itself cares, and it takes these aside before egui sees them
            InputEvent::GamepadButton { .. } => {}
        }
    }

    raw
}

/// SDL's physical scancode to egui's key.
fn key_from_scancode(scancode: u32) -> Option<egui::Key> {
    use egui::Key;
    const LETTERS: [Key; 26] = [
        Key::A,
        Key::B,
        Key::C,
        Key::D,
        Key::E,
        Key::F,
        Key::G,
        Key::H,
        Key::I,
        Key::J,
        Key::K,
        Key::L,
        Key::M,
        Key::N,
        Key::O,
        Key::P,
        Key::Q,
        Key::R,
        Key::S,
        Key::T,
        Key::U,
        Key::V,
        Key::W,
        Key::X,
        Key::Y,
        Key::Z,
    ];
    const DIGITS: [Key; 9] = [
        Key::Num1,
        Key::Num2,
        Key::Num3,
        Key::Num4,
        Key::Num5,
        Key::Num6,
        Key::Num7,
        Key::Num8,
        Key::Num9,
    ];
    const FUNCTIONS: [Key; 12] = [
        Key::F1,
        Key::F2,
        Key::F3,
        Key::F4,
        Key::F5,
        Key::F6,
        Key::F7,
        Key::F8,
        Key::F9,
        Key::F10,
        Key::F11,
        Key::F12,
    ];
    Some(match scancode {
        4..=29 => LETTERS[(scancode - 4) as usize],
        30..=38 => DIGITS[(scancode - 30) as usize],
        39 => Key::Num0,
        40 => Key::Enter,
        41 => Key::Escape,
        42 => Key::Backspace,
        43 => Key::Tab,
        44 => Key::Space,
        45 => Key::Minus,
        46 => Key::Equals,
        47 => Key::OpenBracket,
        48 => Key::CloseBracket,
        49 => Key::Backslash,
        51 => Key::Semicolon,
        52 => Key::Quote,
        53 => Key::Backtick,
        54 => Key::Comma,
        55 => Key::Period,
        56 => Key::Slash,
        58..=69 => FUNCTIONS[(scancode - 58) as usize],
        73 => Key::Insert,
        74 => Key::Home,
        75 => Key::PageUp,
        76 => Key::Delete,
        77 => Key::End,
        78 => Key::PageDown,
        79 => Key::ArrowRight,
        80 => Key::ArrowLeft,
        81 => Key::ArrowDown,
        82 => Key::ArrowUp,
        84 => Key::Slash,
        86 => Key::Minus,
        87 => Key::Plus,
        88 => Key::Enter,
        89..=97 => DIGITS[(scancode - 89) as usize],
        98 => Key::Num0,
        99 => Key::Period,
        224 => Key::ControlLeft,
        225 => Key::ShiftLeft,
        226 => Key::AltLeft,
        228 => Key::ControlRight,
        229 => Key::ShiftRight,
        230 => Key::AltRight,
        _ => return None,
    })
}

/// SDL's modifier bits to egui's modifiers.
pub(crate) fn modifiers_from_bits(bits: u16) -> egui::Modifiers {
    const LSHIFT: u16 = 0x0002;
    const RSHIFT: u16 = 0x0020;
    const LCTRL: u16 = 0x0040;
    const RCTRL: u16 = 0x0080;
    const LALT: u16 = 0x0100;
    const RALT: u16 = 0x0200;
    let ctrl = bits & (LCTRL | RCTRL) != 0;
    egui::Modifiers {
        alt: bits & (LALT | RALT) != 0,
        ctrl,
        shift: bits & (LSHIFT | RSHIFT) != 0,
        mac_cmd: false,
        command: ctrl,
    }
}

/// SDL's mouse button number to egui's, which renumbers them.
fn pointer_button(button: u8) -> Option<egui::PointerButton> {
    Some(match button {
        1 => egui::PointerButton::Primary,
        2 => egui::PointerButton::Middle,
        3 => egui::PointerButton::Secondary,
        4 => egui::PointerButton::Extra1,
        5 => egui::PointerButton::Extra2,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(events: &[InputEvent]) -> egui::RawInput {
        let mut pointer = None;
        let mut focused = true;
        raw_input(
            &FrameInput {
                events,
                size_px: [800, 600],
                ppp: 2.0,
                time: 3.0,
            },
            &mut pointer,
            &mut focused,
        )
    }

    #[test]
    fn screen_rect_is_physical_size_over_pixels_per_point() {
        let raw = frame(&[]);
        let screen = raw.screen_rect.expect("a screen rect");
        assert_eq!(screen.min, egui::Pos2::ZERO);
        assert_eq!(screen.width(), 400.0);
        assert_eq!(screen.height(), 300.0);
        assert_eq!(raw.time, Some(3.0));
    }

    #[test]
    fn letters_and_digits_and_escape_arrive_as_egui_keys() {
        let events = [
            InputEvent::Key {
                scancode: 4,
                pressed: true,
                repeat: false,
                modifiers: 0x0002,
            },
            InputEvent::Key {
                scancode: 41,
                pressed: true,
                repeat: false,
                modifiers: 0,
            },
        ];
        let raw = frame(&events);
        let keys: Vec<(egui::Key, egui::Modifiers)> = raw
            .events
            .iter()
            .filter_map(|event| match event {
                egui::Event::Key { key, modifiers, .. } => Some((*key, *modifiers)),
                _ => None,
            })
            .collect();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].0, egui::Key::A);
        assert!(keys[0].1.shift);
        assert!(!keys[0].1.ctrl);
        assert_eq!(keys[1].0, egui::Key::Escape);
    }

    #[test]
    fn wheel_and_pointer_arrive_in_logical_points() {
        let events = [
            InputEvent::PointerMoved([12.5, 30.0]),
            InputEvent::Wheel(2.0),
            InputEvent::PointerButton {
                button: 1,
                pressed: true,
                position: [12.5, 30.0],
            },
        ];
        let raw = frame(&events);
        let mut wheel = 0.0;
        let mut press = None;
        for event in &raw.events {
            match event {
                egui::Event::MouseWheel { delta, .. } => wheel = delta.y,
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    ..
                } => press = Some((*pos, *button, *pressed)),
                _ => {}
            }
        }
        assert_eq!(wheel, 2.0);
        assert_eq!(
            press,
            Some((egui::pos2(12.5, 30.0), egui::PointerButton::Primary, true))
        );
    }

    #[test]
    fn ime_preedit_and_commit_both_arrive() {
        let events = [InputEvent::Ime {
            preedit: Some("か".to_owned()),
            commit: Some("火".to_owned()),
        }];
        let raw = frame(&events);
        let ime: Vec<&egui::ImeEvent> = raw
            .events
            .iter()
            .filter_map(|event| match event {
                egui::Event::Ime(event) => Some(event),
                _ => None,
            })
            .collect();
        assert_eq!(ime.len(), 2);
        assert!(matches!(ime[0], egui::ImeEvent::Preedit { .. }));
        assert!(matches!(ime[1], egui::ImeEvent::Commit(_)));
    }

    #[test]
    fn copy_cut_and_paste_arrive_as_egui_events() {
        let events = [
            InputEvent::Copy,
            InputEvent::Cut,
            InputEvent::Paste("Mirai".to_owned()),
        ];
        let raw = frame(&events);
        assert_eq!(
            raw.events,
            vec![
                egui::Event::Copy,
                egui::Event::Cut,
                egui::Event::Paste("Mirai".to_owned()),
            ]
        );
    }

    #[test]
    fn ctrl_c_and_ctrl_x_keydowns_become_copy_and_cut() {
        const LCTRL: u16 = 0x0040;
        const LSHIFT: u16 = 0x0002;
        let events = [
            InputEvent::Key {
                scancode: 6,
                pressed: true,
                repeat: false,
                modifiers: LCTRL,
            },
            InputEvent::Key {
                scancode: 27,
                pressed: true,
                repeat: false,
                modifiers: LCTRL | LSHIFT,
            },
            // an auto-repeat must not copy again
            InputEvent::Key {
                scancode: 6,
                pressed: true,
                repeat: true,
                modifiers: LCTRL,
            },
        ];
        let raw = frame(&events);
        let copies = raw
            .events
            .iter()
            .filter(|event| matches!(event, egui::Event::Copy))
            .count();
        let cuts = raw
            .events
            .iter()
            .filter(|event| matches!(event, egui::Event::Cut))
            .count();
        assert_eq!(copies, 1, "events: {:?}", raw.events);
        assert_eq!(cuts, 1, "events: {:?}", raw.events);
        let keys: Vec<egui::Key> = raw
            .events
            .iter()
            .filter_map(|event| match event {
                egui::Event::Key {
                    key, pressed: true, ..
                } => Some(*key),
                _ => None,
            })
            .collect();
        assert!(
            !keys.contains(&egui::Key::C) && !keys.contains(&egui::Key::X),
            "the plain key presses are skipped: {keys:?}"
        );
    }

    #[test]
    fn a_host_sent_copy_event_is_not_sent_twice_when_the_key_arrives_too() {
        const LCTRL: u16 = 0x0040;
        let events = [
            InputEvent::Key {
                scancode: 6,
                pressed: true,
                repeat: false,
                modifiers: LCTRL,
            },
            InputEvent::Copy,
        ];
        let raw = frame(&events);
        let copies = raw
            .events
            .iter()
            .filter(|event| matches!(event, egui::Event::Copy))
            .count();
        assert_eq!(copies, 1, "events: {:?}", raw.events);
        assert!(
            raw.events
                .iter()
                .all(|event| !matches!(event, egui::Event::Key { .. })),
            "events: {:?}",
            raw.events
        );
    }
}
