//! What the host reads from `config.toml` before it opens a window: how the screens are laid
//! out, how the keyboard and gamepads drive the console, and what the audio output should do.
//!
//! Every field has a default, and a missing or broken file is not fatal: the host says what it
//! could not read and runs with the defaults. The file is written back when the window closes,
//! so the size, position and layout the user left it at come back next time.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// how the two screens are shown
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// one window holding both screens in `layout`
    #[default]
    Single,
    /// two windows, the top screen in one and the bottom in the other
    Dual,
}

/// where the screens sit in a single window
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// the top screen over the bottom one, like the console
    Stacked,
    /// next to each other, the top screen on the left
    #[default]
    SideBySide,
    /// the top screen big, the bottom one small at its lower right
    LargeTop,
    /// the bottom screen big, the top one small at its upper left
    LargeBottom,
    /// the top screen alone
    TopOnly,
    /// the bottom screen alone
    BottomOnly,
}

/// how large the window is compared with the screens' own pixels
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scale {
    /// the largest whole number that fits on the display
    #[default]
    Auto,
    /// as large as fits, whole pixels not required
    Fit,
    /// one window pixel per screen pixel
    X1,
    /// two window pixels per screen pixel
    X2,
    /// three
    X3,
    /// four
    X4,
}

impl Scale {
    /// the whole-number factor this asks for, or `None` for `auto` and `fit`
    pub fn fixed(self) -> Option<f32> {
        match self {
            Scale::X1 => Some(1.0),
            Scale::X2 => Some(2.0),
            Scale::X3 => Some(3.0),
            Scale::X4 => Some(4.0),
            Scale::Auto | Scale::Fit => None,
        }
    }
}

/// how the screens' pixels are filtered when they are scaled
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Filter {
    /// whole pixels kept sharp, blended only where two meet
    #[default]
    Sharp,
    /// blended between pixels
    Smooth,
    /// every pixel a square of the nearest one
    Pixels,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub window: WindowConfig,
    pub video: VideoConfig,
    pub input: InputConfig,
    pub audio: AudioConfig,
    pub debug: DebugConfig,
    pub ui: UiConfig,
}

/// Render resolution and target frame rate.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoConfig {
    /// PICA's render target is this many times its own pixels (1..8); the window stays a
    /// separate size, so 2 here and x1 there is supersampling, 2 and x2 is one to one
    pub render_scale: u32,
    /// Produce native frames during supported screens and gameplay instead of interpolating.
    pub variable_fps: bool,
    /// Target frame rate while variable frame rate is on: 60, 90 or 120; any other value falls
    /// back to 60.
    pub target_fps: u32,
}

impl Default for VideoConfig {
    fn default() -> Self {
        VideoConfig {
            render_scale: 1,
            variable_fps: false,
            target_fps: 60,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowConfig {
    pub mode: Mode,
    pub layout: Layout,
    pub scale: Scale,
    pub filter: Filter,
    /// start both windows fullscreen
    pub fullscreen: bool,
    /// keep the window above others
    pub always_on_top: bool,
    /// where the single window starts, in desktop coordinates
    pub x: Option<i32>,
    pub y: Option<i32>,
    /// the top screen's own settings in dual mode
    pub top: ScreenConfig,
    /// the bottom screen's own settings in dual mode
    pub bottom: ScreenConfig,
}

impl Default for WindowConfig {
    fn default() -> Self {
        WindowConfig {
            mode: Mode::Single,
            layout: Layout::SideBySide,
            scale: Scale::Auto,
            filter: Filter::Sharp,
            fullscreen: false,
            always_on_top: false,
            x: None,
            y: None,
            top: ScreenConfig::default(),
            bottom: ScreenConfig::default(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenConfig {
    /// which display the screen's window goes on in dual mode
    pub monitor: usize,
    /// where the window starts, in desktop coordinates; `None` lets the host pick
    pub x: Option<i32>,
    pub y: Option<i32>,
    /// start this screen's window fullscreen
    pub fullscreen: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InputConfig {
    pub keyboard: KeyboardConfig,
    pub gamepad: GamepadConfig,
    pub motion: MotionConfig,
}

/// The keys that hold the console's buttons and turn its circle pad.
///
/// The keys of both tables are the console's own button names (`a`, `b`, `x`, `y`, `l`,
/// `r`, `start`, `select`, and `up`/`down`/`left`/`right` for the D-pad or the circle pad);
/// the values are SDL's physical key names (`L`, `Return`, `Up`, `Space`). Button names are
/// read in any case, and the circle pad only takes the four directions.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyboardConfig {
    /// the keys that hold the console's buttons
    pub keys: BTreeMap<String, String>,
    /// the keys that push the circle pad in one of four directions; any other button name is
    /// dropped with a warning
    pub circle: BTreeMap<String, String>,
}

impl Default for KeyboardConfig {
    fn default() -> Self {
        let keys = [
            ("a", "L"),
            ("b", "K"),
            ("x", "I"),
            ("y", "J"),
            ("l", "Q"),
            ("r", "E"),
            ("start", "Return"),
            ("select", "Backspace"),
            ("up", "W"),
            ("down", "S"),
            ("left", "A"),
            ("right", "D"),
        ];
        let circle = [
            ("up", "Up"),
            ("down", "Down"),
            ("left", "Left"),
            ("right", "Right"),
        ];
        KeyboardConfig {
            keys: keys
                .into_iter()
                .map(|(key, name)| (key.to_owned(), name.to_owned()))
                .collect(),
            circle: circle
                .into_iter()
                .map(|(key, name)| (key.to_owned(), name.to_owned()))
                .collect(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct GamepadConfig {
    pub enabled: bool,
    /// the console button each gamepad button holds, by the console's own button names.
    ///
    /// The values are the `sdl3` crate's button variant names (`South`, `East`, `DPadUp`, …),
    /// which name positions rather than labels, not SDL's mapping-string names (`a`, `dpup`).
    pub buttons: BTreeMap<String, String>,
    /// stick travel ignored around the centre, 0..1
    pub deadzone: f32,
    /// how far a trigger has to travel before it counts as pressed, 0..32767
    pub trigger_threshold: i16,
}

impl Default for GamepadConfig {
    fn default() -> Self {
        let buttons = [
            ("a", "East"),
            ("b", "South"),
            ("x", "North"),
            ("y", "West"),
            ("l", "LeftShoulder"),
            ("r", "RightShoulder"),
            ("start", "Start"),
            ("select", "Back"),
            ("up", "DPadUp"),
            ("down", "DPadDown"),
            ("left", "DPadLeft"),
            ("right", "DPadRight"),
        ];
        GamepadConfig {
            enabled: true,
            buttons: buttons
                .into_iter()
                .map(|(key, name)| (key.to_owned(), name.to_owned()))
                .collect(),
            deadzone: 0.15,
            trigger_threshold: 10_000,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MotionConfig {
    pub enabled: bool,
    /// how far the console tilts for the same controller motion
    pub sensitivity: f32,
    pub invert_x: bool,
    pub invert_y: bool,
    pub invert_z: bool,
}

impl Default for MotionConfig {
    fn default() -> Self {
        MotionConfig {
            enabled: true,
            sensitivity: 1.0,
            invert_x: false,
            invert_y: false,
            invert_z: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// output device name; `None` is the system default
    pub device: Option<String>,
    /// Target depth of the output queue (video frames); raise it for slow devices.
    pub buffer_frames: u32,
    /// how loud the host plays the title, 0..1
    pub volume: f32,
    pub mute: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        AudioConfig {
            device: None,
            buffer_frames: 1,
            volume: 1.0,
            mute: false,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DebugConfig {
    /// draw frame and timing text in the window
    pub overlay: bool,
}

/// Display options for the settings page.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// UI language code (e.g. `ja`); an empty string follows the system language.
    pub language: String,
    /// Recorded only after a successful rebuild; cancelling or failing leaves the last working
    /// game unchanged.
    pub game_file: Option<PathBuf>,
}

impl Config {
    /// the file the host reads and writes when `--config` names none
    pub fn default_path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "mirai-dx")
            .map(|dirs| dirs.config_dir().join("config.toml"))
    }

    /// Reads the config, or the defaults when the file is missing or cannot be parsed.
    pub fn load(path: Option<&Path>) -> Config {
        let path = path.map(Path::to_path_buf).or_else(Config::default_path);
        let Some(path) = path else {
            return Config::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let (config, warnings) =
                    Config::from_toml_source(&text, &path.display().to_string());
                for warning in warnings {
                    eprintln!("{warning}");
                }
                config
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(error) => {
                eprintln!(
                    "config: cannot read {}, using the defaults — {error}",
                    path.display()
                );
                Config::default()
            }
        }
    }

    /// Reads config text the way [`Config::load`] does, and hands the warning lines back
    /// rather than printing them.
    ///
    /// A section that cannot be deserialized is replaced by its defaults while the others are
    /// kept, and a binding that names an unknown console button or SDL key is dropped while the
    /// rest of its table is kept. Only a syntax error leaves every section at its default.
    ///
    /// The binary reads through [`Config::load`], which names the file in the one warning that
    /// cannot name a section; this entry is what the tests read through.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn from_toml(text: &str) -> (Config, Vec<String>) {
        Config::from_toml_source(text, "the file")
    }

    /// [`Config::from_toml`], naming the source in the one warning that cannot name a section.
    fn from_toml_source(text: &str, source: &str) -> (Config, Vec<String>) {
        let mut warnings = Vec::new();
        let table: toml::Table = match text.parse() {
            Ok(table) => table,
            Err(error) => {
                warnings.push(format!(
                    "config: {source} is not readable, using the defaults — {error}"
                ));
                return (Config::default(), warnings);
            }
        };
        let mut config = Config {
            window: Config::section(&table, "window", &mut warnings),
            video: Config::section(&table, "video", &mut warnings),
            input: Config::section(&table, "input", &mut warnings),
            audio: Config::section(&table, "audio", &mut warnings),
            debug: Config::section(&table, "debug", &mut warnings),
            ui: Config::section(&table, "ui", &mut warnings),
        };
        migrate_gamepad_layout(&table, &mut config, &mut warnings);
        config.normalize_bindings(&mut warnings);
        config.validate_bindings(&mut warnings);
        config.clamp_values();
        (config, warnings)
    }

    /// One section of the file, or its defaults when the section is missing or does not fit
    /// its type. Unknown top-level keys never get here and are ignored.
    fn section<T: Default + serde::de::DeserializeOwned>(
        table: &toml::Table,
        name: &str,
        warnings: &mut Vec<String>,
    ) -> T {
        let Some(value) = table.get(name) else {
            return T::default();
        };
        match value.clone().try_into::<T>() {
            Ok(section) => section,
            Err(error) => {
                warnings.push(format!(
                    "config: [{name}] is not readable, using the defaults — {error}"
                ));
                T::default()
            }
        }
    }

    /// Rewrites the button names to one case before they are looked up, so `A = "L"` works as
    /// well as `a = "L"`. TOML keeps `A` and `a` apart, so the later of the two wins.
    fn normalize_bindings(&mut self, warnings: &mut Vec<String>) {
        Config::normalize_table(
            "input.keyboard.keys",
            &mut self.input.keyboard.keys,
            warnings,
        );
        Config::normalize_table(
            "input.keyboard.circle",
            &mut self.input.keyboard.circle,
            warnings,
        );
        Config::normalize_table(
            "input.gamepad.buttons",
            &mut self.input.gamepad.buttons,
            warnings,
        );
    }

    /// The body of [`Config::normalize_bindings`] for one table.
    fn normalize_table(
        section: &str,
        table: &mut BTreeMap<String, String>,
        warnings: &mut Vec<String>,
    ) {
        let entries = std::mem::take(table);
        for (button, name) in entries {
            let button = button.trim().to_ascii_lowercase();
            let name = name.trim().to_string();
            if table.insert(button.clone(), name).is_some() {
                warnings.push(format!(
                    "config: [{section}] \"{button}\" is written twice, the last one wins"
                ));
            }
        }
    }

    /// Keeps the numeric settings inside the ranges the page and the mixer can use, so a
    /// hand-edited file cannot ask for a mixer queue of eight seconds or a stick deadzone
    /// larger than half its travel. The page's writes go through the same pass.
    pub(crate) fn clamp_values(&mut self) {
        self.ui.language = self.ui.language.trim().to_owned();
        if self.ui.language.eq_ignore_ascii_case("auto") {
            self.ui.language.clear();
        }
        self.video.render_scale = self.video.render_scale.clamp(1, 8);
        self.video.target_fps = host_ui::Settings::supported_target_fps(self.video.target_fps);
        self.audio.buffer_frames = self.audio.buffer_frames.clamp(1, 8);
        self.audio.volume = clamp_float(self.audio.volume, 0.0, 1.0, AudioConfig::default().volume);
        self.input.gamepad.deadzone = clamp_float(
            self.input.gamepad.deadzone,
            0.0,
            0.5,
            GamepadConfig::default().deadzone,
        );
        self.input.gamepad.trigger_threshold =
            self.input.gamepad.trigger_threshold.clamp(0, i16::MAX);
        self.input.motion.sensitivity = clamp_float(
            self.input.motion.sensitivity,
            0.1,
            3.0,
            MotionConfig::default().sensitivity,
        );
    }

    /// Drops the bindings that cannot work, one entry at a time, so a single typo does not cost
    /// the rest of the table.
    fn validate_bindings(&mut self, warnings: &mut Vec<String>) {
        Config::validate_table(
            "input.keyboard.keys",
            &mut self.input.keyboard.keys,
            is_console_button,
            "not a console button",
            |name| sdl3::keyboard::Scancode::from_name(name).is_some(),
            "not an SDL key name",
            warnings,
        );
        Config::dedupe_table(
            "input.keyboard.keys",
            &mut self.input.keyboard.keys,
            sdl3::keyboard::Scancode::from_name,
            warnings,
        );
        Config::validate_table(
            "input.keyboard.circle",
            &mut self.input.keyboard.circle,
            is_circle_direction,
            "not a circle pad direction",
            |name| sdl3::keyboard::Scancode::from_name(name).is_some(),
            "not an SDL key name",
            warnings,
        );
        Config::dedupe_table(
            "input.keyboard.circle",
            &mut self.input.keyboard.circle,
            sdl3::keyboard::Scancode::from_name,
            warnings,
        );
        Config::validate_table(
            "input.gamepad.buttons",
            &mut self.input.gamepad.buttons,
            is_console_button,
            "not a console button",
            |name| gamepad_button(name).is_some(),
            "not an SDL gamepad button name",
            warnings,
        );
        Config::dedupe_table(
            "input.gamepad.buttons",
            &mut self.input.gamepad.buttons,
            gamepad_button,
            warnings,
        );
    }

    /// The body of [`Config::validate_bindings`] for one table.
    fn validate_table(
        section: &str,
        table: &mut BTreeMap<String, String>,
        accepts_button: impl Fn(&str) -> bool,
        button_reason: &str,
        accepts_name: impl Fn(&str) -> bool,
        name_reason: &str,
        warnings: &mut Vec<String>,
    ) {
        table.retain(|button, name| {
            if !accepts_button(button) {
                warnings.push(format!(
                    "config: [{section}] drops \"{button}\" — {button_reason}"
                ));
                return false;
            }
            if !accepts_name(name) {
                warnings.push(format!(
                    "config: [{section}] drops \"{button}\" = \"{name}\" — {name_reason}"
                ));
                return false;
            }
            true
        });
    }

    /// Drops the bindings whose key is already held by another button of the same table: one key
    /// belongs to one button. The earlier button in name order keeps it; only the table's own
    /// entries take part, so the keyboard and the gamepad may share a name.
    fn dedupe_table<K: PartialEq>(
        section: &str,
        table: &mut BTreeMap<String, String>,
        key: impl Fn(&str) -> Option<K>,
        warnings: &mut Vec<String>,
    ) {
        let mut seen: Vec<(K, String)> = Vec::new();
        table.retain(|button, name| {
            let Some(resolved) = key(name) else {
                return true;
            };
            if let Some((_, holder)) = seen.iter().find(|(each, _)| *each == resolved) {
                warnings.push(format!(
                    "config: [{section}] drops \"{button}\" = \"{name}\" — already bound to \"{holder}\""
                ));
                return false;
            }
            seen.push((resolved, button.clone()));
            true
        });
    }

    /// Returns true only when the config has been written to disk.
    pub fn save(&self, path: Option<&Path>) -> bool {
        let path = path.map(Path::to_path_buf).or_else(Config::default_path);
        let Some(path) = path else { return false };
        let text = match toml::to_string_pretty(self) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("config: cannot write {} — {error}", path.display());
                return false;
            }
        };
        if let Some(parent) = path.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                eprintln!("config: cannot make {} — {error}", parent.display());
                return false;
            }
        }
        if let Err(error) = std::fs::write(&path, text) {
            eprintln!("config: cannot write {} — {error}", path.display());
            return false;
        }
        true
    }
}

/// The console buttons a binding may name: the face and shoulder buttons, start and select, and
/// the four directions the D-pad and the circle pad share.
const CONSOLE_BUTTONS: [&str; 12] = [
    "a", "b", "x", "y", "l", "r", "start", "select", "up", "down", "left", "right",
];

fn is_console_button(name: &str) -> bool {
    CONSOLE_BUTTONS.contains(&name)
}

/// The four directions the circle pad takes; the other console buttons only go on the D-pad.
const CIRCLE_DIRECTIONS: [&str; 4] = ["up", "down", "left", "right"];

fn is_circle_direction(name: &str) -> bool {
    CIRCLE_DIRECTIONS.contains(&name)
}

/// The old `[input.gamepad] layout = "label"` field moved the face buttons by label. Keep a
/// config that still names it working: when its button table is the positional default, move
/// the face buttons over to the labels; custom bindings are left as written and get a warning.
fn migrate_gamepad_layout(table: &toml::Table, config: &mut Config, warnings: &mut Vec<String>) {
    let Some(layout) = table
        .get("input")
        .and_then(toml::Value::as_table)
        .and_then(|input| input.get("gamepad"))
        .and_then(toml::Value::as_table)
        .and_then(|gamepad| gamepad.get("layout"))
        .and_then(toml::Value::as_str)
    else {
        return;
    };
    match layout.trim().to_ascii_lowercase().as_str() {
        "position" => {}
        "label" => {
            let positional = [("a", "East"), ("b", "South"), ("x", "North"), ("y", "West")];
            let buttons = &config.input.gamepad.buttons;
            let untouched = positional
                .iter()
                .all(|(button, name)| buttons.get(*button).map(String::as_str) == Some(*name));
            if untouched {
                for (button, name) in [("a", "South"), ("b", "East"), ("x", "North"), ("y", "West")]
                {
                    config
                        .input
                        .gamepad
                        .buttons
                        .insert(button.to_owned(), name.to_owned());
                }
                warnings.push(
                    "config: [input.gamepad] layout = \"label\" is now recorded in \
                     [input.gamepad.buttons]; the face buttons were moved by label"
                        .to_owned(),
                );
            } else {
                warnings.push(
                    "config: [input.gamepad] layout = \"label\" is ignored; \
                     [input.gamepad.buttons] decides the gamepad buttons"
                        .to_owned(),
                );
            }
        }
        other => warnings.push(format!(
            "config: [input.gamepad] layout = {other:?} is not a known layout and is ignored"
        )),
    }
}

/// `value` kept inside `min..=max`, with `NaN` falling back to `default`.
fn clamp_float(value: f32, min: f32, max: f32, default: f32) -> f32 {
    if value.is_nan() {
        default
    } else {
        value.clamp(min, max)
    }
}

/// The gamepad button a binding value stands for, in the `sdl3` crate's own vocabulary
/// (`South`, `DPadUp`, …).
///
/// `sdl3::gamepad::Button::from_string` is deliberately not used here: it reads SDL's
/// mapping-string names (`a`, `dpup`, `leftshoulder`), which are a different set from the
/// variant names the config and the window use.
pub(crate) fn gamepad_button(name: &str) -> Option<sdl3::gamepad::Button> {
    use sdl3::gamepad::Button;
    Some(match name {
        "North" => Button::North,
        "East" => Button::East,
        "South" => Button::South,
        "West" => Button::West,
        "Back" => Button::Back,
        "Guide" => Button::Guide,
        "Start" => Button::Start,
        "LeftStick" => Button::LeftStick,
        "RightStick" => Button::RightStick,
        "LeftShoulder" => Button::LeftShoulder,
        "RightShoulder" => Button::RightShoulder,
        "DPadUp" => Button::DPadUp,
        "DPadDown" => Button::DPadDown,
        "DPadLeft" => Button::DPadLeft,
        "DPadRight" => Button::DPadRight,
        "Misc1" => Button::Misc1,
        "Misc2" => Button::Misc2,
        "Misc3" => Button::Misc3,
        "Misc4" => Button::Misc4,
        "Misc5" => Button::Misc5,
        "Misc6" => Button::Misc6,
        "RightPaddle1" => Button::RightPaddle1,
        "LeftPaddle1" => Button::LeftPaddle1,
        "RightPaddle2" => Button::RightPaddle2,
        "LeftPaddle2" => Button::LeftPaddle2,
        "Touchpad" => Button::Touchpad,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file that touches every section and table with values the parser should keep.
    const GOOD: &str = r#"
[window]
mode = "dual"
layout = "large_top"
scale = "x3"
filter = "smooth"
fullscreen = true
always_on_top = true
x = 10
y = -20

[window.top]
monitor = 1
x = 100
y = 200
fullscreen = true

[window.bottom]
monitor = 0
x = 300
y = 400
fullscreen = false

[video]
render_scale = 4

[input.keyboard.keys]
a = "L"
b = "K"

[input.keyboard.circle]
up = "Up"

[input.gamepad]
enabled = false
deadzone = 0.25
trigger_threshold = 12000

[input.gamepad.buttons]
a = "East"
b = "South"

[input.motion]
enabled = false
sensitivity = 2.0
invert_x = true

[audio]
device = "Speakers"
buffer_frames = 2
volume = 0.5
mute = true

[debug]
overlay = true
"#;

    #[test]
    fn a_good_file_is_read_as_written() {
        let (config, warnings) = Config::from_toml(GOOD);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(config.window.mode, Mode::Dual);
        assert_eq!(config.window.layout, Layout::LargeTop);
        assert_eq!(config.window.scale, Scale::X3);
        assert_eq!(config.window.filter, Filter::Smooth);
        assert!(config.window.fullscreen);
        assert!(config.window.always_on_top);
        assert_eq!(config.window.x, Some(10));
        assert_eq!(config.window.y, Some(-20));
        assert_eq!(config.window.top.monitor, 1);
        assert_eq!(config.window.top.x, Some(100));
        assert!(config.window.top.fullscreen);
        assert_eq!(config.window.bottom.x, Some(300));
        assert!(!config.window.bottom.fullscreen);
        assert_eq!(config.video.render_scale, 4);
        assert_eq!(
            config.input.keyboard.keys.get("a").map(String::as_str),
            Some("L")
        );
        assert_eq!(config.input.keyboard.keys.len(), 2);
        assert_eq!(
            config.input.keyboard.circle.get("up").map(String::as_str),
            Some("Up")
        );
        assert!(!config.input.gamepad.enabled);
        assert_eq!(config.input.gamepad.deadzone, 0.25);
        assert_eq!(config.input.gamepad.trigger_threshold, 12_000);
        assert_eq!(
            config.input.gamepad.buttons.get("a").map(String::as_str),
            Some("East")
        );
        assert_eq!(config.input.gamepad.buttons.len(), 2);
        assert!(!config.input.motion.enabled);
        assert_eq!(config.input.motion.sensitivity, 2.0);
        assert!(config.input.motion.invert_x);
        assert_eq!(config.audio.device.as_deref(), Some("Speakers"));
        assert_eq!(config.audio.buffer_frames, 2);
        assert_eq!(config.audio.volume, 0.5);
        assert!(config.audio.mute);
        assert!(config.debug.overlay);
    }

    #[test]
    fn variable_fps_and_target_fps_are_opt_in_and_survive_a_save() {
        assert!(!Config::default().video.variable_fps);
        assert_eq!(Config::default().video.target_fps, 60);
        let (mut config, warnings) = Config::from_toml("[video]\nrender_scale = 4\n");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(!config.video.variable_fps);
        assert_eq!(config.video.target_fps, 60);
        config.video.variable_fps = true;
        config.video.target_fps = 120;
        let text = toml::to_string_pretty(&config).unwrap();
        let (loaded, warnings) = Config::from_toml(&text);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(loaded.video.variable_fps);
        assert_eq!(loaded.video.target_fps, 120);
        assert_eq!(loaded.video.render_scale, 4);
    }

    #[test]
    fn the_interface_language_follows_the_system_by_default_and_round_trips() {
        assert_eq!(Config::default().ui.language, "");
        let (config, warnings) = Config::from_toml("[ui]\nlanguage = \" ja \"\n");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(config.ui.language, "ja");
        for auto in ["auto", "AUTO", "  "] {
            let (config, warnings) = Config::from_toml(&format!("[ui]\nlanguage = \"{auto}\"\n"));
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(config.ui.language, "", "language = {auto:?}");
        }
        let mut config = Config::default();
        config.ui.language = "zh-Hant".to_owned();
        let text = toml::to_string_pretty(&config).unwrap();
        let (loaded, warnings) = Config::from_toml(&text);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(loaded.ui.language, "zh-Hant");
    }

    #[test]
    fn unsupported_target_fps_falls_back_to_60() {
        for fps in [0, 30, 61, 75, 144, u32::MAX] {
            let (config, warnings) = Config::from_toml(&format!("[video]\ntarget_fps = {fps}\n"));
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(config.video.target_fps, 60, "target_fps = {fps}");
        }
        for fps in [60, 90, 120] {
            let (config, warnings) = Config::from_toml(&format!("[video]\ntarget_fps = {fps}\n"));
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(config.video.target_fps, fps);
        }
    }

    /// The bindings the interface opens with are part of the contract: the D-pad on WASD, the
    /// circle pad on the arrows, and every default name one SDL knows, so the defaults a user
    /// writes back into the file load again without a warning.
    #[test]
    fn the_default_bindings_are_accepted_as_written() {
        let config = Config::default();
        fn read<'a>(table: &'a BTreeMap<String, String>, button: &str) -> Option<&'a str> {
            table.get(button).map(String::as_str)
        }
        let keys = &config.input.keyboard.keys;
        assert_eq!(read(keys, "up"), Some("W"));
        assert_eq!(read(keys, "down"), Some("S"));
        assert_eq!(read(keys, "left"), Some("A"));
        assert_eq!(read(keys, "right"), Some("D"));
        assert_eq!(read(keys, "a"), Some("L"));
        assert_eq!(read(keys, "b"), Some("K"));
        assert_eq!(read(keys, "x"), Some("I"));
        assert_eq!(read(keys, "y"), Some("J"));
        assert_eq!(read(keys, "l"), Some("Q"));
        assert_eq!(read(keys, "r"), Some("E"));
        assert_eq!(read(keys, "start"), Some("Return"));
        assert_eq!(read(keys, "select"), Some("Backspace"));
        let circle = &config.input.keyboard.circle;
        assert_eq!(read(circle, "up"), Some("Up"));
        assert_eq!(read(circle, "down"), Some("Down"));
        assert_eq!(read(circle, "left"), Some("Left"));
        assert_eq!(read(circle, "right"), Some("Right"));
        let pad = &config.input.gamepad.buttons;
        assert_eq!(read(pad, "a"), Some("East"));
        assert_eq!(read(pad, "b"), Some("South"));
        assert_eq!(read(pad, "x"), Some("North"));
        assert_eq!(read(pad, "y"), Some("West"));
        assert_eq!(read(pad, "start"), Some("Start"));
        assert_eq!(read(pad, "select"), Some("Back"));

        // writing the defaults out and reading them back is what the page's Save does: it has
        // to cost no warning and come back the same
        let text = toml::to_string_pretty(&config).expect("the defaults write");
        let (loaded, warnings) = Config::from_toml(&text);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(loaded.input.keyboard.keys, config.input.keyboard.keys);
        assert_eq!(loaded.input.keyboard.circle, config.input.keyboard.circle);
        assert_eq!(loaded.input.gamepad.buttons, config.input.gamepad.buttons);
    }

    #[test]
    fn one_bad_section_keeps_the_others() {
        let text = r#"
[window]
layout = "large_top"

[video]
render_scale = "four"

[audio]
volume = 0.25
"#;
        let (config, warnings) = Config::from_toml(text);
        assert_eq!(config.window.layout, Layout::LargeTop);
        assert_eq!(
            config.video.render_scale,
            VideoConfig::default().render_scale
        );
        assert_eq!(config.audio.volume, 0.25);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with("config: [video] is not readable"),
            "{warnings:?}"
        );
    }

    #[test]
    fn one_bad_binding_drops_only_its_entry() {
        let text = r#"
[input.keyboard.keys]
a = "L"
b = "NotAKey"
nope = "K"

[input.keyboard.circle]
up = "Up"
down = "Nonsense"

[input.gamepad.buttons]
a = "East"
b = "South"
start = "DPadUp"
select = ""
"#;
        let (config, warnings) = Config::from_toml(text);
        // the keyboard keeps its one good key and its one good direction
        assert_eq!(config.input.keyboard.keys.len(), 1);
        assert_eq!(
            config.input.keyboard.keys.get("a").map(String::as_str),
            Some("L")
        );
        assert_eq!(config.input.keyboard.circle.len(), 1);
        assert_eq!(
            config.input.keyboard.circle.get("up").map(String::as_str),
            Some("Up")
        );
        // the gamepad keeps every button whose name SDL knows
        assert_eq!(config.input.gamepad.buttons.len(), 3);
        assert_eq!(
            config.input.gamepad.buttons.get("b").map(String::as_str),
            Some("South")
        );
        assert_eq!(
            config
                .input
                .gamepad
                .buttons
                .get("start")
                .map(String::as_str),
            Some("DPadUp")
        );
        assert_eq!(warnings.len(), 4, "{warnings:?}");
        assert_eq!(
            warnings[0],
            "config: [input.keyboard.keys] drops \"b\" = \"NotAKey\" — not an SDL key name"
        );
        assert_eq!(
            warnings[1],
            "config: [input.keyboard.keys] drops \"nope\" — not a console button"
        );
        assert_eq!(
            warnings[2],
            "config: [input.keyboard.circle] drops \"down\" = \"Nonsense\" — not an SDL key name"
        );
        assert_eq!(
            warnings[3],
            "config: [input.gamepad.buttons] drops \"select\" = \"\" — not an SDL gamepad button name"
        );
    }

    #[test]
    fn missing_sections_take_their_defaults() {
        let (config, warnings) = Config::from_toml("[audio]\nvolume = 0.25\n");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(config.window.mode, WindowConfig::default().mode);
        assert_eq!(config.window.layout, WindowConfig::default().layout);
        assert!(!config.window.fullscreen);
        assert_eq!(
            config.video.render_scale,
            VideoConfig::default().render_scale
        );
        // the default tables must survive validation: nothing in them is a typo
        assert_eq!(config.input.keyboard.keys, KeyboardConfig::default().keys);
        assert_eq!(
            config.input.keyboard.circle,
            KeyboardConfig::default().circle
        );
        assert_eq!(
            config.input.gamepad.buttons,
            GamepadConfig::default().buttons
        );
        assert_eq!(config.input.motion.sensitivity, 1.0);
        assert_eq!(config.audio.volume, 0.25);
        assert!(!config.audio.mute);
        assert!(!config.debug.overlay);
    }

    #[test]
    fn a_syntax_error_leaves_everything_at_its_default() {
        let (config, warnings) = Config::from_toml("[window\nlayout = \"large_top\"\n");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with("config: the file is not readable, using the defaults"),
            "{warnings:?}"
        );
        assert_eq!(config.window.layout, WindowConfig::default().layout);
        assert_eq!(
            config.video.render_scale,
            VideoConfig::default().render_scale
        );
        assert_eq!(config.input.keyboard.keys, KeyboardConfig::default().keys);
        assert_eq!(config.audio.volume, AudioConfig::default().volume);
        assert!(!config.debug.overlay);
    }

    #[test]
    fn unknown_top_level_keys_are_ignored() {
        let text = r#"
nonsense = 3

[window]
layout = "stacked"

[surprise]
thing = "x"
"#;
        let (config, warnings) = Config::from_toml(text);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(config.window.layout, Layout::Stacked);
    }

    #[test]
    fn bindings_are_read_in_any_case() {
        let text = r#"
[input.keyboard.keys]
A = "L"
B = "K"

[input.keyboard.circle]
" Up " = "W"
"#;
        let (config, warnings) = Config::from_toml(text);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            config.input.keyboard.keys.get("a").map(String::as_str),
            Some("L")
        );
        assert_eq!(
            config.input.keyboard.keys.get("b").map(String::as_str),
            Some("K")
        );
        assert_eq!(
            config.input.keyboard.circle.get("up").map(String::as_str),
            Some("W")
        );
    }

    #[test]
    fn a_binding_written_twice_keeps_the_last() {
        let text = r#"
[input.keyboard.keys]
A = "L"
a = "K"
"#;
        let (config, warnings) = Config::from_toml(text);
        assert_eq!(config.input.keyboard.keys.len(), 1);
        assert_eq!(
            config.input.keyboard.keys.get("a").map(String::as_str),
            Some("K")
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("written twice"), "{warnings:?}");
    }

    #[test]
    fn the_circle_pad_only_takes_four_directions() {
        let text = r#"
[input.keyboard.circle]
a = "L"
up = "Up"
right = "D"
"#;
        let (config, warnings) = Config::from_toml(text);
        assert_eq!(config.input.keyboard.circle.len(), 2);
        assert_eq!(
            config.input.keyboard.circle.get("up").map(String::as_str),
            Some("Up")
        );
        assert_eq!(
            config
                .input
                .keyboard
                .circle
                .get("right")
                .map(String::as_str),
            Some("D")
        );
        assert_eq!(
            warnings,
            vec!["config: [input.keyboard.circle] drops \"a\" — not a circle pad direction"]
        );
    }

    #[test]
    fn a_syntax_error_names_the_file() {
        let (_config, warnings) = Config::from_toml_source("[window\n", "C:\\games\\config.toml");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with("config: C:\\games\\config.toml is not readable"),
            "{warnings:?}"
        );
    }

    #[test]
    fn out_of_range_numbers_are_clamped() {
        let text = r#"
[video]
render_scale = 99

[input.gamepad]
deadzone = 0.9
trigger_threshold = -500

[input.motion]
sensitivity = 0.01

[audio]
buffer_frames = 0
volume = 4.0
"#;
        let (config, warnings) = Config::from_toml(text);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(config.video.render_scale, 8);
        assert_eq!(config.input.gamepad.deadzone, 0.5);
        assert_eq!(config.input.gamepad.trigger_threshold, 0);
        assert_eq!(config.input.motion.sensitivity, 0.1);
        assert_eq!(config.audio.buffer_frames, 1);
        assert_eq!(config.audio.volume, 1.0);
    }

    #[test]
    fn clamping_keeps_the_page_ranges() {
        let mut config = Config::default();
        config.video.render_scale = 0;
        config.video.target_fps = 75;
        config.audio.buffer_frames = 99;
        config.audio.volume = f32::NAN;
        config.input.gamepad.deadzone = 0.9;
        config.input.gamepad.trigger_threshold = -1;
        config.input.motion.sensitivity = 9.0;
        config.clamp_values();
        assert_eq!(config.video.render_scale, 1);
        assert_eq!(config.video.target_fps, 60);
        assert_eq!(config.audio.buffer_frames, 8);
        assert_eq!(config.audio.volume, 1.0);
        assert_eq!(config.input.gamepad.deadzone, 0.5);
        assert_eq!(config.input.gamepad.trigger_threshold, 0);
        assert_eq!(config.input.motion.sensitivity, 3.0);
    }

    /// One key belongs to one button of a table: a second button naming the same key is dropped
    /// with a warning, while the other tables may still use the same name.
    #[test]
    fn one_key_belongs_to_one_button_of_a_table() {
        let text = r#"
[input.keyboard.keys]
a = "L"
b = "L"
x = "K"

[input.keyboard.circle]
down = "Down"
left = "K"
up = "Down"

[input.gamepad.buttons]
a = "East"
b = "East"
x = "West"
"#;
        let (config, warnings) = Config::from_toml(text);
        assert_eq!(
            config.input.keyboard.keys,
            [
                ("a".to_owned(), "L".to_owned()),
                ("x".to_owned(), "K".to_owned()),
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(
            config.input.keyboard.circle,
            [
                ("down".to_owned(), "Down".to_owned()),
                ("left".to_owned(), "K".to_owned()),
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(
            config.input.gamepad.buttons,
            [
                ("a".to_owned(), "East".to_owned()),
                ("x".to_owned(), "West".to_owned()),
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(
            warnings,
            vec![
                "config: [input.keyboard.keys] drops \"b\" = \"L\" — already bound to \"a\"",
                "config: [input.keyboard.circle] drops \"up\" = \"Down\" — already bound to \"down\"",
                "config: [input.gamepad.buttons] drops \"b\" = \"East\" — already bound to \"a\"",
            ]
        );
    }

    /// The old gamepad face-button layout is folded into the bindings it used to stand for.
    /// Position is the new default, a label config moves the face buttons by label, and custom
    /// bindings are kept while the obsolete field gets a warning.
    #[test]
    fn the_old_gamepad_layout_is_migrated_to_bindings() {
        let label = r#"
[input.gamepad]
layout = "label"
"#;
        let (config, warnings) = Config::from_toml(label);
        assert_eq!(
            config.input.gamepad.buttons.get("a").map(String::as_str),
            Some("South")
        );
        assert_eq!(
            config.input.gamepad.buttons.get("b").map(String::as_str),
            Some("East")
        );
        assert_eq!(
            config.input.gamepad.buttons.get("x").map(String::as_str),
            Some("North")
        );
        assert_eq!(
            config.input.gamepad.buttons.get("y").map(String::as_str),
            Some("West")
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("layout = \"label\""), "{warnings:?}");

        let position = r#"
[input.gamepad]
layout = "position"
"#;
        let (config, warnings) = Config::from_toml(position);
        assert_eq!(
            config.input.gamepad.buttons.get("a").map(String::as_str),
            Some("East")
        );
        assert!(warnings.is_empty(), "{warnings:?}");

        let custom = r#"
[input.gamepad]
layout = "label"

[input.gamepad.buttons]
a = "Start"
b = "Back"
"#;
        let (config, warnings) = Config::from_toml(custom);
        assert_eq!(
            config.input.gamepad.buttons.get("a").map(String::as_str),
            Some("Start")
        );
        assert_eq!(
            config.input.gamepad.buttons.get("b").map(String::as_str),
            Some("Back")
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("is ignored"), "{warnings:?}");
    }
}
