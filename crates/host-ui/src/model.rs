//! The data the interface shows: the settings it edits, what the host tells it about itself, and
//! the actions it asks the host to perform.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::frame::OverlayFrame;
use crate::lang::{self, Language, LanguageChoice};

/// The console's buttons, in the order the key tables are shown.
pub const KEY_ORDER: [&str; 12] = [
    "a", "b", "x", "y", "l", "r", "start", "select", "up", "down", "left", "right",
];
/// The circle pad's directions, in the order the circle table is shown.
pub const CIRCLE_ORDER: [&str; 4] = ["up", "down", "left", "right"];

/// Which key table a caught key belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyTable {
    /// the console buttons table
    Keys,
    /// the circle pad table
    Circle,
}

/// How the two screens are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// one window holding both screens
    #[default]
    Single,
    /// two windows, the top screen in one and the bottom in the other
    Dual,
}

impl Mode {
    /// every choice, for a combo box
    pub const ALL: [Mode; 2] = [Mode::Single, Mode::Dual];

    /// the choice's label
    pub fn label(self, language: &Language) -> &str {
        language.tr(match self {
            Mode::Single => lang::MODE_SINGLE,
            Mode::Dual => lang::MODE_DUAL,
        })
    }
}

/// Where the screens sit in a single window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    /// the top screen over the bottom one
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

impl Layout {
    /// every choice, for a combo box
    pub const ALL: [Layout; 6] = [
        Layout::Stacked,
        Layout::SideBySide,
        Layout::LargeTop,
        Layout::LargeBottom,
        Layout::TopOnly,
        Layout::BottomOnly,
    ];

    /// the choice's label
    pub fn label(self, language: &Language) -> &str {
        language.tr(match self {
            Layout::Stacked => lang::LAYOUT_STACKED,
            Layout::SideBySide => lang::LAYOUT_SIDE_BY_SIDE,
            Layout::LargeTop => lang::LAYOUT_LARGE_TOP,
            Layout::LargeBottom => lang::LAYOUT_LARGE_BOTTOM,
            Layout::TopOnly => lang::LAYOUT_TOP_ONLY,
            Layout::BottomOnly => lang::LAYOUT_BOTTOM_ONLY,
        })
    }
}

/// How large the window is compared with the screens' own pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scale {
    /// the largest whole number that fits on the display
    #[default]
    Auto,
    /// as large as fits, whole pixels not required
    Fit,
    /// one window pixel per screen pixel
    X1,
    /// two
    X2,
    /// three
    X3,
    /// four
    X4,
}

impl Scale {
    /// every choice, for a combo box
    pub const ALL: [Scale; 6] = [
        Scale::Auto,
        Scale::Fit,
        Scale::X1,
        Scale::X2,
        Scale::X3,
        Scale::X4,
    ];

    /// the choice's label
    pub fn label(self, language: &Language) -> &str {
        language.tr(match self {
            Scale::Auto => lang::SCALE_AUTO,
            Scale::Fit => lang::SCALE_FIT,
            Scale::X1 => lang::SCALE_X1,
            Scale::X2 => lang::SCALE_X2,
            Scale::X3 => lang::SCALE_X3,
            Scale::X4 => lang::SCALE_X4,
        })
    }
}

/// How the screens' pixels are filtered when they are scaled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    /// whole pixels kept sharp
    #[default]
    Sharp,
    /// blended between pixels
    Smooth,
    /// every pixel a square of the nearest one
    Pixels,
}

impl Filter {
    /// every choice, for a combo box
    pub const ALL: [Filter; 3] = [Filter::Sharp, Filter::Smooth, Filter::Pixels];

    /// the choice's label
    pub fn label(self, language: &Language) -> &str {
        language.tr(match self {
            Filter::Sharp => lang::FILTER_SHARP,
            Filter::Smooth => lang::FILTER_SMOOTH,
            Filter::Pixels => lang::FILTER_PIXELS,
        })
    }
}

/// Every setting the interface can change, as plain data.
///
/// The host copies its config in at the start of a frame and reads it back when a
/// [`Action::Changed`] says something moved.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// interface language tag; empty means follow the system
    pub language: String,
    /// how the two screens are shown
    pub mode: Mode,
    /// where the screens sit in a single window
    pub layout: Layout,
    /// how large the window is
    pub scale: Scale,
    /// how scaled screen pixels are filtered
    pub filter: Filter,
    /// the windows are fullscreen
    pub fullscreen: bool,
    /// keep the window above others
    pub always_on_top: bool,
    /// the game's own render target scale, 1..8
    pub render_scale: u32,
    /// Render natively in supported screens and during gameplay, without frame interpolation.
    pub variable_fps: bool,
    /// Target frame rate while variable frame rate is on: 60, 90, or 120.
    pub target_fps: u32,
    /// a gamepad drives the console
    pub gamepad_enabled: bool,
    /// stick travel ignored around the centre, 0..1
    pub gamepad_deadzone: f32,
    /// how far a trigger travels before it counts, 0..32767
    pub gamepad_trigger_threshold: i16,
    /// the console's motion comes from the gamepad's
    pub motion_enabled: bool,
    /// how far the console tilts for the same controller motion
    pub motion_sensitivity: f32,
    /// invert the console's X, Y and Z axes
    pub motion_invert: [bool; 3],
    /// the output device name; empty is the system default
    pub audio_device: String,
    /// frames of audio the host keeps queued
    pub audio_buffer_frames: u32,
    /// how loud the host plays, 0..1
    pub audio_volume: f32,
    /// silence the host's output
    pub audio_mute: bool,
    /// draw the frame and timing overlay
    pub debug_overlay: bool,
    /// the console button each key holds
    pub keys: BTreeMap<String, String>,
    /// the keys that push the circle pad
    pub circle: BTreeMap<String, String>,
    /// the console button each gamepad button holds
    pub gamepad_buttons: BTreeMap<String, String>,
}

impl Default for Settings {
    fn default() -> Settings {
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
        let table = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(key, name)| ((*key).to_owned(), (*name).to_owned()))
                .collect()
        };
        Settings {
            language: String::new(),
            mode: Mode::Single,
            layout: Layout::SideBySide,
            scale: Scale::Auto,
            filter: Filter::Sharp,
            fullscreen: false,
            always_on_top: false,
            render_scale: 1,
            variable_fps: false,
            target_fps: 60,
            gamepad_enabled: true,
            gamepad_deadzone: 0.15,
            gamepad_trigger_threshold: 10_000,
            motion_enabled: true,
            motion_sensitivity: 1.0,
            motion_invert: [false; 3],
            audio_device: String::new(),
            audio_buffer_frames: 1,
            audio_volume: 1.0,
            audio_mute: false,
            debug_overlay: false,
            keys: table(&keys),
            circle: table(&circle),
            gamepad_buttons: table(&buttons),
        }
    }
}

impl Settings {
    /// The target frame rates the video page offers.
    pub const TARGET_FPS_CHOICES: [u32; 3] = [60, 90, 120];

    /// A supported target frame rate, or the default 60 when the number is not one of the choices.
    pub fn supported_target_fps(fps: u32) -> u32 {
        if Self::TARGET_FPS_CHOICES.contains(&fps) {
            fps
        } else {
            Self::TARGET_FPS_CHOICES[0]
        }
    }
}

/// The title's name being typed: while a modal box is up, the page gives way to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Typing {
    /// the text the box opens with, as the title already holds it
    pub initial: String,
    /// how many characters the box takes
    pub limit: usize,
}

/// The numbers the debug overlay shows, once the host has measured them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hud {
    /// frames per second the host measured
    pub fps: f32,
    /// the console's button word, as the title sees it
    pub pad: u32,
    /// the touch in screen pixels, if a finger is down
    pub touch: Option<(u16, u16)>,
}

/// What the host tells the interface about itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct About {
    /// the host's version
    pub version: String,
    /// where the config file is, or will be
    pub config_path: String,
    /// where extra language files are read from
    pub languages_path: String,
    /// the name of the renderer's backend
    pub backend: String,
    /// the font the interface draws with
    pub font: String,
}

/// The live numbers only the host can measure.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Diagnostics {
    /// the window the page covers, in physical pixels
    pub window: [u32; 2],
    /// the window's physical pixels per logical point
    pub ppp: f32,
    /// the window the page covers: "top", "bottom", or "none"
    pub window_name: String,
    /// whether SDL is passing on text input events on that window
    pub text_input: bool,
    /// whether an input method is pre-editing the text now
    pub ime: bool,
}

/// Host-provided launch state. Images are unpremultiplied RGBA8 or empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Launcher {
    /// Path to the selected game file.
    pub path: String,
    /// The host has everything it needs to start the game.
    pub ready: bool,
    /// A compilation is in progress.
    pub busy: bool,
    /// The user requested an exit after compilation finishes.
    pub quitting: bool,
    /// Diagnostic from the last failed operation.
    pub error: Option<String>,
    /// 48 × 48 title icon.
    pub icon: Vec<u8>,
    /// Physical texel dimensions of the current preview frame.
    pub scene_size: [usize; 2],
    pub scene: Vec<u8>,
}

/// Everything the interface needs to draw and edit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    /// When present, show the launcher in place of settings.
    pub launcher: Option<Launcher>,
    /// Only an active game can return to the launcher.
    pub in_game: bool,
    /// whether the interface is showing; the host paints it only while this is true
    pub open: bool,
    /// the title's name waiting to be typed; drawn even while the page is closed
    pub typing: Option<Typing>,
    /// the settings being edited
    pub settings: Settings,
    /// the language the interface is drawn in, resolved from the config and system locale
    pub language: Arc<Language>,
    /// every language the picker offers
    pub language_choices: Vec<LanguageChoice>,
    /// whether a gamepad is connected
    pub gamepad_connected: bool,
    /// the connected gamepad's name, if the host knows it
    pub gamepad_name: Option<String>,
    /// Device names from the most recent scan, or an error if enumeration failed.
    pub audio_devices: Option<Result<Vec<String>, String>>,
    /// the HUD's numbers, if the host measured them
    pub hud: Option<Hud>,
    /// what the About section shows
    pub about: About,
    /// what the host measured, for checking the interface while it runs
    pub diagnostics: Diagnostics,
}

impl Model {
    /// a model with the given settings, closed
    pub fn new(settings: Settings) -> Model {
        Model {
            settings,
            ..Model::default()
        }
    }
}

/// Which section of the interface the user is looking at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsGroup {
    /// how the screens are shown
    #[default]
    Window,
    /// render scale, target frame rate and debug info.
    Video,
    /// keyboard, gamepad and motion
    Input,
    /// device, volume and mute
    Audio,
    /// the interface language
    Language,
    /// version, paths and fonts; nothing here is a setting
    About,
}

/// What the user asked the host to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Pick a game file and recompile it.
    SelectAndRecompile,
    /// Start the prepared game.
    StartGame,
    /// Switch from the launcher to settings.
    OpenSettings,
    /// Exit the host from the launcher or settings.
    Quit,
    /// Stop the current game and show the launcher after confirmation.
    ReturnToLauncher,
    /// hide the interface and save the settings
    Close,
    /// Leave after a failed save without retrying the write.
    CloseWithoutSaving,
    /// save the settings now
    Save,
    /// Enumerate audio outputs on demand, not on every frame.
    RefreshDevices,
    /// put every setting back to its default
    Reset,
    /// the settings in `group` changed and should be applied
    Changed(SettingsGroup),
    /// the name box was confirmed: the whole text, to hand to the title
    TypingSubmit(String),
    /// the name box was cancelled
    TypingCancel,
    /// a key was caught for `button` in `table`; `scancode` is SDL's, for the host to name
    BindKey {
        table: KeyTable,
        button: String,
        scancode: u32,
    },
    /// a gamepad button was caught for `button`; `name` is SDL's button name
    BindPad { button: String, name: String },
}

/// The pointer shape the interface asked the host for this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cursor {
    /// the plain arrow
    #[default]
    Arrow,
    /// the text caret, over a box the name can be typed into
    Text,
    /// the hand, over a control that can be pressed
    Hand,
}

/// A command the interface asks the host to perform outside of drawing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostCommand {
    /// put this text on the system clipboard
    CopyText(String),
    /// open this URL in the browser
    OpenUrl(String),
}

/// Where a text box being edited is, in logical window points, for the IME.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImeArea {
    /// the text box, as `[x0, y0, x1, y1]`
    pub rect: [f32; 4],
    /// the caret, as `[x0, y0, x1, y1]`
    pub cursor: [f32; 4],
}

/// What one frame produced.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Output {
    /// what to draw, in physical pixels
    pub frame: OverlayFrame,
    /// what the user asked for
    pub actions: Vec<Action>,
    /// whether the interface took the pointer or the keyboard this frame
    pub consumed: bool,
    /// the pointer shape to put over the window, while the interface is showing
    pub cursor: Cursor,
    /// commands to perform once the frame is drawn, such as putting text on the clipboard
    pub post: Vec<PostCommand>,
    /// the text box the IME should compose for, while one is being edited
    pub ime: Option<ImeArea>,
}
