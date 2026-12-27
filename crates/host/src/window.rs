//! The host's window: the console's two screens on a desktop.
//!
//! The window itself is SDL3's: it gives the host a window it can hand to the presenter, the
//! keyboard, text input, mouse, gamepads and their motion sensors, on every desktop the host
//! builds for. The screens are what the GPU drew, and the window shows that without the picture
//! coming back to the processor: the host's GPU keeps the screens' images and the window's
//! presenter draws them. A copy into memory only happens when the GPU cannot reach the window.
//!
//! One window holds both screens in a layout, or two windows hold one screen each on the same
//! shared device. The window lives on the guest's thread, because the images it draws belong to
//! the GPU state that only that thread drives.

mod launcher;
mod software;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(feature = "vulkan")]
use std::sync::Arc;
use std::time::{Duration, Instant};

use sdl3::event::{Event, WindowEvent};
use sdl3::gamepad::{Axis, Button, Gamepad};
use sdl3::keyboard::{Keycode, Mod, Scancode};
use sdl3::mouse::{Cursor, SystemCursor};
use sdl3::sensor::SensorType;
use sdl3::video::{Window, WindowBuilder};
use sdl3::{GamepadSubsystem, VideoSubsystem};

use zakuro_gpu::backend::{
    self, GpuScreen, Overlay, OverlayMesh, OverlayTexture, OverlayVertex, Presenter, ScreenFilter,
    ScreenImage, ScreenLayout, ScreenOrientation,
};
#[cfg(feature = "vulkan")]
use zakuro_gpu::SharedDevice;

use crate::config::{gamepad_button, Config, Filter, Layout, Mode, Scale};
use host_ui::{
    About, Action as UiAction, Cursor as UiCursor, Diagnostics, FrameInput, Hud, InputEvent,
    KeyTable, Languages, Model as UiModel, OverlayFrame, PostCommand, Settings as UiSettings,
    Typing, Ui,
};

pub const TOP: (usize, usize) = (400, 240);
pub const BOTTOM: (usize, usize) = (320, 240);
const PADDING: u32 = 8;
const GAP: u32 = 12;

/// one keypress the window collected for a title that is waiting for text
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Typed {
    /// a character to add to the text being typed
    Char(char),
    /// take the last character back
    Backspace,
    /// replace the whole text, for a field that edits the string rather than appending to it
    Set(String),
    /// the text is finished
    Enter,
    /// the text is abandoned
    Escape,
}

/// what the window has to show of one screen: the image the host's GPU holds of it, or RGBA
/// pixels to copy into the window's own buffer
pub enum Shown<'a> {
    /// the screen's picture, still on the GPU
    OnTheGpu(GpuScreen),
    /// the screen's pixels, upright RGBA
    InMemory(&'a [u8]),
}

/// what a presenter is handed for one screen: the GPU's image, or pixels to copy in
fn image<'a>(shown: &'a Shown, size: (usize, usize)) -> ScreenImage<'a> {
    match shown {
        // the picture stays on the GPU: no pixels for the window to copy
        Shown::OnTheGpu(screen) => ScreenImage {
            width: size.0 as u32,
            height: size.1 as u32,
            pixels: &[],
            gpu: Some(*screen),
        },
        Shown::InMemory(rgba) => ScreenImage {
            width: size.0 as u32,
            height: size.1 as u32,
            pixels: rgba,
            gpu: None,
        },
    }
}

/// what the console's input is this frame, as the window read it
pub struct InputState {
    pub pad: u32,
    pub circle: (i16, i16),
    /// the accelerometer and gyroscope, raw console units
    pub motion: Option<([i16; 3], [i16; 3])>,
    /// the gamepad's button edges since the last frame, as the whole pad mask at each edge
    pub pad_events: Vec<(Instant, u32)>,
    pub touch_events: Vec<(Instant, Option<(u16, u16)>)>,
}

/// What a view draws: both screens in one window, in a layout, or one screen alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shows {
    Both(Layout),
    Top,
    Bottom,
}

impl Shows {
    /// how the presenter lays out the screens this view hands it
    fn layout(self) -> ScreenLayout {
        match self {
            Shows::Both(layout) => layout_screen(layout),
            Shows::Top => ScreenLayout::TopOnly,
            Shows::Bottom => ScreenLayout::BottomOnly,
        }
    }

    /// the name the diagnostics page gives the window
    fn name(self) -> &'static str {
        match self {
            Shows::Both(_) => "both",
            Shows::Top => "top",
            Shows::Bottom => "bottom",
        }
    }
}

/// The presenter layout a config layout asks for.
fn layout_screen(layout: Layout) -> ScreenLayout {
    match layout {
        Layout::Stacked => ScreenLayout::Stacked,
        Layout::SideBySide => ScreenLayout::SideBySide,
        Layout::LargeTop => ScreenLayout::LargeTop,
        Layout::LargeBottom => ScreenLayout::LargeBottom,
        Layout::TopOnly => ScreenLayout::TopOnly,
        Layout::BottomOnly => ScreenLayout::BottomOnly,
    }
}

/// One window and what it shows. A view lives as long as this host does: a change of mode or
/// layout changes its role and size instead of making a new window, so the window id, the
/// focus, the text input and the presenter's textures survive the change.
struct View {
    /// declared before the window so it is dropped first: a Vulkan surface must go while the
    /// window it belongs to still exists
    presenter: Option<Box<dyn Presenter>>,
    window: Window,
    id: u32,
    shows: Shows,
    /// the whole-number factor this view was opened with, for the presenter's filter
    integer: bool,
}

pub struct Screens {
    video: VideoSubsystem,
    gamepads: GamepadSubsystem,
    pump: sdl3::EventPump,
    views: Vec<View>,
    #[cfg(feature = "vulkan")]
    device: Option<Arc<SharedDevice>>,
    config: Config,
    config_path: Option<PathBuf>,
    languages: Languages,
    system_language: String,
    languages_path: Option<PathBuf>,
    typed: Vec<Typed>,
    text: String,
    /// Touch edges seen since the last poll, with the moment SDL stamped them. A press and
    /// its release inside one frame stay two edges; a single state kept only the last one.
    touch_events: Vec<(Instant, Option<(u16, u16)>)>,
    /// Button edges seen since the last poll, as the pad mask at the edge. The mask is the
    /// whole state rather than one bit, because a title reads the pad as a word.
    pad_events: Vec<(Instant, u32)>,
    /// the mask the queued button edges add up to, so each edge carries the whole state
    pad_state: u32,
    /// the buttons the keyboard holds, from `[input.keyboard.keys]`, kept apart from the
    /// gamepad's mask so a release on one side never clears a button held on the other
    keyboard_pad: u32,
    /// the circle pad's four directions as the keyboard holds them: `[up, down, left, right]`
    keyboard_circle: [bool; 4],
    /// SDL's clock when `anchor_at` was taken. Event timestamps count nanoseconds since SDL
    /// started, so an event's wall time is the anchor plus their difference.
    anchor_at: Instant,
    anchor_ns: u64,
    /// the finger a touch device is holding down, while one is: the mouse events SDL makes up
    /// from the same touch are ignored until it lifts
    finger: Option<u64>,
    mouse: (f32, f32),
    mouse_down: bool,
    /// the mouse button the page saw go down and has not seen come up since
    ui_pointer: Option<u8>,
    pad: u32,
    circle: (i16, i16),
    motion: Option<([i16; 3], [i16; 3])>,
    gamepad: Option<(sdl3::joystick::JoystickId, Gamepad)>,
    gamepad_warned: bool,
    gamepad_log: bool,
    quit: bool,
    /// the settings overlay: egui, the events it has not read yet, and its last frame
    ui: Ui,
    ui_open: bool,
    launcher: Option<host_ui::Launcher>,
    launch_action: Option<UiAction>,
    painter: software::Painter,
    audio_devices: Option<Result<Vec<String>, String>>,
    ui_events: Vec<InputEvent>,
    /// whether an IME pre-edit of the text being typed is in progress
    ui_ime: bool,
    /// the text a title's software keyboard opened with, while its input box is showing
    typing: Option<String>,
    /// the box was answered this time round: keep it hidden until the applet has closed
    typing_dismissed: bool,
    /// the view whose window had the focus last: the page follows the window in use
    focused_view: usize,
    /// the window SDL last reported as having keyboard focus; a window the pointer went to
    /// is followed without SDL reporting a change, so the message is only acted on when it
    /// is a different one
    sdl_focused: Option<u32>,
    /// the window the page's frames go to now: moving to another window must hand it the
    /// whole font atlas again, because a texture map is only sent in full once per context
    page_window: Option<u32>,
    /// the pointer shape the interface last asked for
    ui_cursor: UiCursor,
    /// the pointer shape on the window now, if it was set
    cursor_set: Option<UiCursor>,
    /// the system cursors the interface asks for, made once
    cursors: Option<Cursors>,
    /// the window SDL is passing text input events for, while the page or the name box is up
    text_input_window: Option<u32>,
    /// the text input area last given to SDL for that window: `[x, y, w, h]` in window points,
    /// and the caret's offset from the box's left edge. `None` when no box was set.
    ime_area: Option<([i32; 4], i32)>,
    /// the frames seen per second, for the debug HUD
    fps: f32,
    last_present: Option<Instant>,
    /// the last place the lower screen was touched, for the debug HUD
    last_touch: Option<(u16, u16)>,
    /// owns the SDL library, and is declared last so it goes after everything SDL made
    _sdl: sdl3::Sdl,
}

impl Screens {
    /// Opens the window or windows the config asks for, with the presenter that draws the
    /// screens on the GPU when there is one.
    pub fn open(config_path: Option<&Path>, launcher: bool) -> Result<Screens, String> {
        let mut config = Config::load(config_path);
        if std::env::var_os("MIRAI_WINDOW_TOP").is_some() {
            config.window.always_on_top = true;
        }
        // the renderer reads this when it starts, before the first frame; the command line
        // still wins over the file
        if std::env::var_os("MIRAI_RENDER_SCALE").is_none() {
            std::env::set_var(
                "MIRAI_RENDER_SCALE",
                config.video.render_scale.clamp(1, 8).to_string(),
            );
        }
        let sdl = sdl3::init().map_err(|error| format!("no SDL: {error}"))?;
        let video = sdl
            .video()
            .map_err(|error| format!("no SDL video: {error}"))?;
        let gamepads = sdl
            .gamepad()
            .map_err(|error| format!("no SDL gamepads: {error}"))?;
        let pump = sdl
            .event_pump()
            .map_err(|error| format!("no SDL events: {error}"))?;
        // an event's timestamp is SDL's monotonic clock, not the host's: this pair turns one
        // into the `Instant` the engine lines its frames up with
        let anchor_at = Instant::now();
        // SAFETY: SDL is initialised, and SDL_GetTicksNS has no preconditions.
        let anchor_ns = unsafe { sdl3::sys::timer::SDL_GetTicksNS() };
        let config_path = config_path
            .map(Path::to_path_buf)
            .or_else(Config::default_path);
        let system_language = system_language_tag();
        let languages_path = languages_dir(config_path.as_deref());
        let languages = match &languages_path {
            Some(dir) => {
                if let Err(error) = std::fs::create_dir_all(dir) {
                    eprintln!("language folder {}: {error}", dir.display());
                }
                let (languages, warnings) = Languages::load_dir(dir);
                for warning in warnings {
                    eprintln!("{warning}");
                }
                languages
            }
            None => Languages::builtin(),
        };
        if !config.ui.language.is_empty() {
            match languages.get(&config.ui.language) {
                Some(found) => config.ui.language = found.code().to_owned(),
                None => {
                    eprintln!(
                        "config: [ui] language \"{}\" is not available, following the system language",
                        config.ui.language
                    );
                    config.ui.language.clear();
                }
            }
        }
        let mut screens = Screens {
            _sdl: sdl,
            video,
            gamepads,
            pump,
            views: Vec::new(),
            #[cfg(feature = "vulkan")]
            device: None,
            ui: Ui::new(),
            ui_open: false,
            launcher: launcher.then(host_ui::Launcher::default),
            launch_action: None,
            painter: software::Painter::default(),
            audio_devices: None,
            ui_events: Vec::new(),
            ui_ime: false,
            typing: None,
            typing_dismissed: false,
            focused_view: 0,
            sdl_focused: None,
            page_window: None,
            ui_cursor: UiCursor::Arrow,
            cursor_set: None,
            cursors: make_cursors(),
            text_input_window: None,
            ime_area: None,
            fps: 0.0,
            last_present: None,
            last_touch: None,
            config,
            config_path,
            languages,
            system_language,
            languages_path,
            typed: Vec::new(),
            text: String::new(),
            touch_events: Vec::new(),
            pad_events: Vec::new(),
            pad_state: 0,
            keyboard_pad: 0,
            keyboard_circle: [false; 4],
            anchor_at,
            anchor_ns,
            finger: None,
            mouse: (0.0, 0.0),
            mouse_down: false,
            ui_pointer: None,
            pad: 0,
            circle: (0, 0),
            motion: None,
            gamepad: None,
            gamepad_warned: false,
            gamepad_log: std::env::var_os("MIRAI_GAMEPAD_LOG").is_some(),
            quit: false,
        };
        if launcher {
            screens.open_view(Shows::Both(screens.config.window.layout));
        } else {
            screens.reconcile_windows();
        }
        if !screens.is_open() {
            return Err("cannot create the host window".into());
        }
        screens.open_gamepad();
        if std::env::var_os("MIRAI_SETTINGS").is_some() {
            screens.open_settings();
        }
        Ok(screens)
    }

    /// Makes the views the config asks for: one window for both screens, or one per screen. A
    /// view that already exists keeps its window and presenter and only changes role and size,
    /// so a mode or layout change keeps the focus, the text input and the GPU textures.
    fn reconcile_windows(&mut self) {
        let desired: Vec<Shows> = match self.config.window.mode {
            Mode::Single => vec![Shows::Both(self.config.window.layout)],
            Mode::Dual => vec![Shows::Top, Shows::Bottom],
        };
        while self.views.len() > desired.len() {
            self.close_view();
        }
        for (index, shows) in desired.iter().enumerate().take(self.views.len()) {
            self.retarget_view(index, *shows);
        }
        for shows in desired.iter().skip(self.views.len()) {
            self.open_view(*shows);
        }
        // a presenter opened here has no textures, and egui hands its whole atlas over on a
        // context's first frame only: a fresh context makes the next frame send it all again,
        // while the page keeps the section it was showing
        self.ui.reset_context();
        let sdl_focused = self._sdl.keyboard().focused_window_id();
        self.sdl_focused = sdl_focused;
        if let Some(window_id) = sdl_focused {
            if let Some(index) = self.view_index(window_id) {
                self.focused_view = index;
            }
        }
    }

    /// Changes what an existing view shows: the presenter's layout, the window's size and place,
    /// and the filter's whole-number factor.
    fn retarget_view(&mut self, index: usize, shows: Shows) {
        let (width, height, integer) = self.view_size(shows);
        let place = self.view_place(shows);
        let filter = self.screen_filter();
        let fullscreen = self.config.window.fullscreen || self.view_fullscreen(shows);
        let Some(view) = self.views.get_mut(index) else {
            return;
        };
        view.shows = shows;
        view.integer = integer;
        if let Some(presenter) = view.presenter.as_mut() {
            presenter.resize(width, height);
            presenter.set_layout(shows.layout());
            presenter.set_scaling(filter, integer);
        }
        let _ = view.window.set_size(width, height);
        if let Some((x, y)) = place {
            let _ = view.window.set_position(
                sdl3::video::WindowPos::Positioned(x),
                sdl3::video::WindowPos::Positioned(y),
            );
        }
        let _ = view.window.set_fullscreen(fullscreen);
    }

    /// Opens one more window for the role it is given.
    fn open_view(&mut self, shows: Shows) {
        let (width, height, integer) = self.view_size(shows);
        let place = self.view_place(shows);
        let title = match shows {
            Shows::Both(_) => "Project Mirai DX",
            Shows::Top => "Project Mirai DX — top",
            Shows::Bottom => "Project Mirai DX — bottom",
        };
        let window = match place {
            Some((x, y)) => self.make_window(title, width, height, Some(x), Some(y)),
            None => self.make_window(title, width, height, None, None),
        };
        let mut window = match window {
            Ok(window) => window,
            Err(error) => {
                eprintln!("window: cannot open a window — {error}");
                self.quit = true;
                return;
            }
        };
        if self.launcher.is_none() && (self.config.window.fullscreen || self.view_fullscreen(shows))
        {
            let _ = window.set_fullscreen(true);
        }
        let id = window.id();
        let presenter = self.make_presenter(&window, shows.layout(), integer);
        self.views.push(View {
            presenter,
            window,
            id,
            shows,
            integer,
        });
    }

    /// Closes the last view, stopping text input first when it was the window SDL typed into.
    fn close_view(&mut self) {
        let Some(view) = self.views.last() else {
            return;
        };
        if self.text_input_window == Some(view.id) {
            self.video.text_input().stop(&view.window);
            self.text_input_window = None;
            self.ime_area = None;
            ui_log("text input stopped");
        }
        let mut view = self.views.pop().expect("checked above");
        // the surface goes while the window it belongs to still exists
        view.presenter = None;
        drop(view);
        self.focused_view = self.focused_view.min(self.views.len().saturating_sub(1));
    }

    /// The size a view's window should have, and whether it is a whole-number factor.
    fn view_size(&self, shows: Shows) -> (u32, u32, bool) {
        if self.launcher.is_some() {
            let (w, h) = self.display_size();
            return (960.min(w * 9 / 10), 620.min(h * 9 / 10), false);
        }
        let (content_width, content_height) = match shows {
            Shows::Both(layout) => layout_screen(layout).size(backend::TOP_WIDTH),
            Shows::Top => (TOP.0 as u32, TOP.1 as u32),
            Shows::Bottom => (BOTTOM.0 as u32, BOTTOM.1 as u32),
        };
        self.window_size(content_width, content_height)
    }

    /// Where a view's window should sit, when the config names a place.
    fn view_place(&self, shows: Shows) -> Option<(i32, i32)> {
        if self.launcher.is_some() {
            return None;
        }
        match shows {
            Shows::Both(_) => self.config.window.x.zip(self.config.window.y),
            Shows::Top => self
                .config
                .window
                .top
                .x
                .or(self.config.window.x)
                .zip(self.config.window.top.y.or(self.config.window.y)),
            Shows::Bottom => {
                let top_x = self.config.window.top.x.or(self.config.window.x);
                let top_y = self.config.window.top.y.or(self.config.window.y);
                // the top window may already be on screen without a place in the config: its
                // own place is where the lower one goes beside
                let (placed_x, placed_y) = self
                    .views
                    .first()
                    .map(|view| {
                        let (x, y) = view.window.position();
                        (x, y)
                    })
                    .unwrap_or((0, 0));
                let top_width = self
                    .views
                    .first()
                    .map(|view| view.window.size().0)
                    .unwrap_or(TOP.0 as u32);
                let base_x = top_x.unwrap_or(placed_x);
                let base_y = top_y.unwrap_or(placed_y);
                let x = self
                    .config
                    .window
                    .bottom
                    .x
                    .or(Some(base_x + top_width as i32 + GAP as i32));
                let y = self.config.window.bottom.y.or(Some(base_y));
                x.zip(y)
            }
        }
    }

    /// Whether this view asks for fullscreen on its own, beside the config's global flag.
    fn view_fullscreen(&self, shows: Shows) -> bool {
        match shows {
            Shows::Both(_) => false,
            Shows::Top => self.config.window.top.fullscreen,
            Shows::Bottom => self.config.window.bottom.fullscreen,
        }
    }

    /// The window's size for one screen's content: the whole number that fits, the largest
    /// that fits, or the number the config names.
    fn window_size(&self, content_width: u32, content_height: u32) -> (u32, u32, bool) {
        let base_width = content_width as f32 + 2.0 * PADDING as f32;
        let base_height = content_height as f32 + 2.0 * PADDING as f32;
        let (available_width, available_height) = self.display_size();
        let available_width = available_width as f32 * 0.92;
        let available_height = available_height as f32 * 0.92;
        let (factor, integer) = match self.config.window.scale {
            Scale::Auto => {
                let fit = (available_width / base_width).min(available_height / base_height);
                (fit.floor().clamp(1.0, 4.0), true)
            }
            Scale::Fit => {
                let fit = (available_width / base_width).min(available_height / base_height);
                (fit.clamp(0.5, 4.0), false)
            }
            scale => (scale.fixed().unwrap_or(1.0), true),
        };
        (
            ((base_width * factor).round() as u32).max(base_width as u32 / 2),
            ((base_height * factor).round() as u32).max(base_height as u32 / 2),
            integer,
        )
    }

    fn display_size(&self) -> (u32, u32) {
        let displays = self.video.displays().unwrap_or_default();
        let display = displays.first();
        let bounds = display.and_then(|display| display.get_bounds().ok());
        match bounds {
            Some(bounds) => (bounds.width(), bounds.height()),
            None => (1920, 1080),
        }
    }

    fn make_window(
        &self,
        title: &str,
        width: u32,
        height: u32,
        x: Option<i32>,
        y: Option<i32>,
    ) -> Result<Window, String> {
        let mut builder = WindowBuilder::new(&self.video, title, width, height);
        builder.resizable();
        #[cfg(feature = "vulkan")]
        {
            builder.vulkan();
            #[cfg(target_os = "macos")]
            builder.metal_view();
        }
        match (x, y) {
            (Some(x), Some(y)) => {
                builder.position(x, y);
            }
            _ => {
                builder.position_centered();
            }
        }
        let window = builder
            .build()
            .map_err(|error| format!("no window: {error}"))?;
        if self.config.window.always_on_top {
            unsafe { sdl3::sys::video::SDL_SetWindowAlwaysOnTop(window.raw(), true) };
        }
        Ok(window)
    }

    /// The presenter for a window, on the first window's device when there is one so both
    /// windows show what the one renderer drew.
    fn make_presenter(
        &mut self,
        window: &Window,
        layout: ScreenLayout,
        integer: bool,
    ) -> Option<Box<dyn Presenter>> {
        #[cfg(feature = "vulkan")]
        {
            let size = window.size();
            let made = match self.device.clone() {
                Some(device) => zakuro_gpu::backend::vulkan::VulkanPresenter::new_with_device(
                    window, size, device,
                ),
                None => zakuro_gpu::backend::vulkan::VulkanPresenter::new(window, size),
            };
            match made {
                Ok(mut presenter) => {
                    if self.device.is_none() {
                        self.device = presenter.shared_device();
                    }
                    presenter.set_layout(layout);
                    presenter.set_orientation(ScreenOrientation::North);
                    presenter.set_scaling(self.screen_filter(), integer);
                    eprintln!(
                        "window: drawing the screens on the host's GPU — {}",
                        presenter.name()
                    );
                    Some(Box::new(presenter))
                }
                Err(error) => {
                    eprintln!("window: no Vulkan presenter, the screens stay black — {error}");
                    None
                }
            }
        }
        #[cfg(not(feature = "vulkan"))]
        {
            let _ = (window, layout, integer);
            eprintln!("window: built without Vulkan, the screens stay black");
            None
        }
    }

    /// No Vulkan presenter: draw the pixels SDL gave the window into its own surface. The
    /// screens are already RGBA, so this is the same picture, one software scale later.
    fn software_present(&mut self, top: Shown, bottom: Shown, overlay: Option<OverlayFrame>) {
        for (index, view) in self.views.iter().enumerate() {
            let Ok(mut surface) = view.window.surface(&self.pump) else {
                continue;
            };
            let (width, height) = (surface.width().max(1), surface.height().max(1));
            let pitch = surface.pitch() as usize;
            let bytes = surface.pixel_format().bytes_per_pixel();
            let mut canvas = vec![0u8; width as usize * height as usize * 4];
            for pixel in canvas.as_chunks_mut::<4>().0 {
                pixel.copy_from_slice(&[0x14, 0x10, 0x10, 0xff]);
            }
            match view.shows {
                Shows::Both(layout) => {
                    let (top_view, bottom_view) = backend::layout(
                        width,
                        height,
                        layout_screen(layout),
                        ScreenOrientation::North,
                        backend::TOP_WIDTH,
                        view.integer,
                    );
                    if let Some(made) = top_view {
                        blit_viewport(&mut canvas, width, height, &made, &top, TOP);
                    }
                    if let Some(made) = bottom_view {
                        blit_viewport(&mut canvas, width, height, &made, &bottom, BOTTOM);
                    }
                }
                Shows::Top => blit_cover(&mut canvas, width, height, &top, TOP),
                Shows::Bottom => blit_cover(&mut canvas, width, height, &bottom, BOTTOM),
            }
            if index == self.focused_view() {
                if let Some(frame) = &overlay {
                    self.painter.paint(frame, &mut canvas, width, height);
                }
            }
            surface.with_lock_mut(|pixels| {
                // SDL's window surface is a byte order, not an API: BGR(A) on every platform
                // this host runs on, and a pixel per 3 or 4 bytes
                for y in 0..height as usize {
                    for x in 0..width as usize {
                        let source = (y * width as usize + x) * 4;
                        let target = y * pitch + x * bytes;
                        if target + 2 < pixels.len() {
                            pixels[target] = canvas[source + 2];
                            pixels[target + 1] = canvas[source + 1];
                            pixels[target + 2] = canvas[source];
                            if bytes >= 4 && target + 3 < pixels.len() {
                                pixels[target + 3] = 0xff;
                            }
                        }
                    }
                }
            });
            let _ = surface.update_window();
        }
    }

    fn screen_filter(&self) -> ScreenFilter {
        match self.config.window.filter {
            Filter::Sharp => ScreenFilter::Sharp,
            Filter::Smooth => ScreenFilter::Smooth,
            Filter::Pixels => ScreenFilter::Pixels,
        }
    }

    /// The device the host's GPU draws on, once the window is open: the renderer has to share
    /// it for the screens not to be copied back.
    #[cfg(feature = "vulkan")]
    pub fn device(&self) -> Option<Arc<SharedDevice>> {
        self.device.clone()
    }

    pub fn is_open(&self) -> bool {
        !self.quit && !self.return_to_launcher() && !self.views.is_empty()
    }

    pub fn return_to_launcher(&self) -> bool {
        matches!(self.launch_action, Some(UiAction::ReturnToLauncher))
    }

    fn request_quit(&mut self) {
        if self.quit {
            return;
        }
        if self.launcher.is_none() && !self.ui_open && self.typing.is_none() {
            self.open_settings();
        }
        self.ui.request_quit();
    }

    /// Target frame rate for native frame output; `None` when variable frame rate is off.
    pub fn target_fps(&self) -> Option<u32> {
        let video = &self.config.video;
        video.variable_fps.then_some(video.target_fps)
    }

    /// How loud the title should come out of the host right now: the config's volume, or zero
    /// while it is muted. The engine multiplies every sample it hands the output by this.
    pub fn audio_gain(&self) -> f32 {
        if self.config.audio.mute {
            0.0
        } else {
            self.config.audio.volume.clamp(0.0, 1.0)
        }
    }

    /// The audio section of the config, for the engine to hand to the output and to follow the
    /// changes the page makes.
    pub fn audio_config(&self) -> crate::config::AudioConfig {
        self.config.audio.clone()
    }

    /// Process window and UI events first; game input is sampled later, just before the game
    /// resumes.
    pub fn pump_events(&mut self) {
        while let Some(event) = self.pump.poll_event() {
            self.handle_event(event);
        }
    }

    pub fn take_input(&mut self, captured: bool) -> InputState {
        // The key press that closes the menu must not also operate the game.
        if captured || self.ui_active() {
            // the overlay owns the keyboard and the pad while it is up; the title behind it
            // must not see the keys that move the menu
            self.touch_events.clear();
            self.push_touch(Instant::now(), None);
            self.pad_events.clear();
            self.pad_state = 0;
            self.keyboard_pad = 0;
            self.keyboard_circle = [false; 4];
            self.pad = 0;
            self.circle = (0, 0);
            return InputState {
                pad: 0,
                circle: (0, 0),
                motion: None,
                pad_events: Vec::new(),
                touch_events: std::mem::take(&mut self.touch_events),
            };
        }
        self.poll_gamepad();
        // the edge masks are rebuilt from the button events, which describe the sequence SDL
        // saw; reading the pad live while an event is handled would answer with the state at
        // the end of the pump and lose a tap that was pressed and let go inside it
        self.pad_state = self.pad;
        // the keys and the pad share the same word: a title reads one word for both
        self.pad |= self.keyboard_pad;
        // the stick wins while it is pushed; the keys turn the circle pad when it rests
        if self.circle == (0, 0) {
            self.circle = self.keyboard_circle_vector();
        }
        // the frame's last state closes the batch: a change that came without a button event
        // of its own, a trigger crossing its threshold for one, still lands on the tick it
        // happened on instead of turning up a frame late
        if !self.pad_events.is_empty() {
            let mask = self.pad;
            self.push_pad(Instant::now(), mask);
        }
        InputState {
            pad: self.pad,
            circle: self.circle,
            motion: self.motion,
            pad_events: std::mem::take(&mut self.pad_events),
            touch_events: std::mem::take(&mut self.touch_events),
        }
    }

    fn handle_event(&mut self, event: Event) {
        if self.gamepad_log {
            if let Event::GamepadButtonDown { button, .. } = &event {
                eprintln!("window: gamepad button {button:?}");
            }
        }
        if matches!(event, Event::Quit { .. })
            || matches!(event, Event::KeyDown { keycode: Some(Keycode::Q), keymod, repeat: false, .. } if keymod.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD))
        {
            self.request_quit();
            return;
        }
        // the pad can come and go at any time, whether or not the page is up: the page shows
        // whether one is connected, and the title must not keep reading a pad that left
        match &event {
            Event::GamepadAdded { .. } => {
                self.gamepad_added();
                return;
            }
            Event::GamepadRemoved { which, .. }
            | Event::GamepadButtonDown { which, .. }
            | Event::GamepadButtonUp { which, .. }
            | Event::GamepadAxisMotion { which, .. }
                if self.gamepad.as_ref().map(|(id, _)| id) != Some(which) =>
            {
                return;
            }
            Event::GamepadRemoved { timestamp, .. } => {
                self.gamepad_removed(*timestamp);
                return;
            }
            _ => {}
        }
        // window events belong to the windows, not to the page on top of them: the close
        // button, a resize and a change of focus must keep working while the page is up
        if let Event::Window {
            window_id,
            win_event,
            ..
        } = &event
        {
            self.handle_window_event(*window_id, win_event);
            return;
        }
        if let Event::MouseButtonDown { window_id, .. } | Event::FingerDown { window_id, .. } =
            &event
        {
            self.follow_pointer(*window_id);
        }
        if self.ui_active() {
            // a pointer on the window the page is not on moves the page there when the
            // focus follows; the click must not also press whatever sits under the same
            // point of the page
            if let Event::MouseButtonDown { window_id, .. }
            | Event::MouseMotion { window_id, .. }
            | Event::FingerDown { window_id, .. } = &event
            {
                if self.page_window.is_some_and(|page| page != *window_id) {
                    return;
                }
            }
            self.handle_ui_event(event);
            return;
        }
        match event {
            Event::KeyDown {
                timestamp,
                scancode,
                keycode,
                repeat,
                ..
            } => {
                let Some(key) = keycode else { return };
                match key {
                    // held down, the key would close the page on its release edge and open it
                    // again on the next repeat: only the first press counts
                    Keycode::Escape | Keycode::F10 if !repeat => self.open_settings(),
                    Keycode::F11 => self.toggle_fullscreen(),
                    Keycode::F1 => {
                        self.config.window.layout = next_layout(self.config.window.layout);
                        self.reconcile_windows();
                    }
                    Keycode::F3 => {
                        self.config.window.scale = next_scale(self.config.window.scale);
                        self.apply_scale();
                    }
                    Keycode::F2 => {
                        self.config.window.mode = match self.config.window.mode {
                            Mode::Single => Mode::Dual,
                            Mode::Dual => Mode::Single,
                        };
                        self.reconcile_windows();
                    }
                    _ => {}
                }
                // the keys that hold a console button or turn the circle pad; a repeat is the
                // same button still down, and the pad word it builds is already what it was
                if !repeat {
                    if let Some(scancode) = scancode {
                        self.key_down(timestamp, scancode);
                    }
                }
            }
            Event::KeyUp {
                timestamp,
                scancode: Some(scancode),
                ..
            } => {
                self.key_up(timestamp, scancode);
            }
            Event::TextInput {
                window_id, text, ..
            } => {
                if self.view_index(window_id).is_some() {
                    for character in text.chars() {
                        self.typed.push(Typed::Char(character));
                    }
                    self.text.push_str(&text);
                }
            }
            Event::MouseMotion {
                timestamp,
                window_id,
                x,
                y,
                ..
            } => {
                self.mouse = (x, y);
                if self.mouse_down && self.finger.is_none() {
                    let touch = self.touch_at(window_id, x, y);
                    self.push_touch(self.event_time(timestamp), touch);
                }
            }
            Event::MouseButtonDown {
                mouse_btn: sdl3::mouse::MouseButton::Left,
                timestamp,
                window_id,
                x,
                y,
                ..
            } => {
                self.mouse = (x, y);
                self.mouse_down = true;
                if self.finger.is_none() {
                    let touch = self.touch_at(window_id, x, y);
                    self.push_touch(self.event_time(timestamp), touch);
                }
            }
            Event::MouseButtonUp {
                mouse_btn: sdl3::mouse::MouseButton::Left,
                timestamp,
                ..
            } => {
                self.mouse_down = false;
                if self.finger.is_none() {
                    self.push_touch(self.event_time(timestamp), None);
                }
            }
            Event::FingerDown {
                timestamp,
                finger_id,
                x,
                y,
                window_id,
                ..
            } => {
                self.finger = Some(finger_id);
                if let Some((px, py)) = self.finger_point(window_id, x, y) {
                    let touch = self.touch_at(window_id, px, py);
                    self.push_touch(self.event_time(timestamp), touch);
                }
            }
            Event::FingerMotion {
                timestamp,
                finger_id,
                x,
                y,
                window_id,
                ..
            } if self.finger == Some(finger_id) => {
                if let Some((px, py)) = self.finger_point(window_id, x, y) {
                    let touch = self.touch_at(window_id, px, py);
                    self.push_touch(self.event_time(timestamp), touch);
                }
            }
            Event::FingerUp {
                timestamp,
                finger_id,
                ..
            } if self.finger == Some(finger_id) => {
                self.finger = None;
                self.push_touch(self.event_time(timestamp), None);
            }
            Event::GamepadButtonDown {
                button: Button::Guide | Button::Misc1,
                ..
            } => self.open_settings(),
            Event::GamepadButtonDown {
                timestamp, button, ..
            } => self.pad_edge(timestamp, button, true),
            Event::GamepadButtonUp {
                timestamp, button, ..
            } => self.pad_edge(timestamp, button, false),
            Event::GamepadAxisMotion {
                timestamp,
                axis: axis @ (Axis::TriggerLeft | Axis::TriggerRight),
                value,
                ..
            } => {
                let bit = if axis == Axis::TriggerLeft { 14 } else { 15 };
                let down = value > self.config.input.gamepad.trigger_threshold;
                self.pad_bit_edge(timestamp, 1 << bit, down);
            }
            _ => {}
        }
    }

    /// Whether the interface owns the input this frame: the settings page or the name box.
    pub fn ui_active(&self) -> bool {
        self.launcher.is_some() || self.ui_open || self.typing.is_some()
    }

    /// A gamepad appeared: open it when there is none yet and the config allows one.
    fn gamepad_added(&mut self) {
        if self.gamepad.is_none() {
            self.open_gamepad();
        }
    }

    /// A gamepad went away: forget its state, and let the title see every button come up so a
    /// button held when it vanished is not stuck down.
    fn gamepad_removed(&mut self, timestamp: u64) {
        self.gamepad = None;
        self.pad = 0;
        self.circle = (0, 0);
        self.motion = None;
        self.pad_state = 0;
        self.push_pad(self.event_time(timestamp), self.keyboard_pad);
        self.open_gamepad();
    }

    fn view_index(&self, window_id: u32) -> Option<usize> {
        self.views.iter().position(|view| view.id == window_id)
    }

    /// The events a window raises about itself, whether or not the page is on top of it.
    fn handle_window_event(&mut self, window_id: u32, win_event: &WindowEvent) {
        match win_event {
            WindowEvent::CloseRequested => self.request_quit(),
            WindowEvent::Resized(width, height) => {
                if let Some(index) = self.view_index(window_id) {
                    if let Some(view) = self.views.get_mut(index) {
                        if let Some(presenter) = view.presenter.as_mut() {
                            presenter.resize((*width).max(0) as u32, (*height).max(0) as u32);
                        }
                    }
                }
            }
            WindowEvent::FocusLost => {
                let pointer = self.ui_pointer.take();
                self.focus_lost();
                if self.ui_active() {
                    if let Some(button) = pointer {
                        // the release never arrives after the focus went to another window;
                        // let the page's pointer go so it is not still dragging when it returns
                        let (x, y) = self.mouse;
                        self.ui_events.push(InputEvent::PointerButton {
                            button,
                            pressed: false,
                            position: [x, y],
                        });
                    }
                    self.ui_events.push(InputEvent::Focused(false));
                }
            }
            WindowEvent::FocusGained => {
                self.follow_pointer(window_id);
                if self.ui_active() {
                    self.ui_events.push(InputEvent::Focused(true));
                }
            }
            _ => {}
        }
    }

    /// The window the page and the HUD follow: the one used last, or the first one before any
    /// of them has had the focus.
    fn focused_view(&self) -> usize {
        self.focused_view.min(self.views.len().saturating_sub(1))
    }

    /// A window was clicked or touched: the page follows the pointer even when SDL reports
    /// no focus change, so the name box stays usable on the screen that was pressed.
    fn follow_pointer(&mut self, window_id: u32) {
        let Some(index) = self.view_index(window_id) else {
            return;
        };
        // keep the last reported window as the baseline: only a later change from SDL
        // moves the focus away again
        let reported = self._sdl.keyboard().focused_window_id();
        follow_pointer_focus(
            &mut self.focused_view,
            &mut self.sdl_focused,
            index,
            reported,
        );
    }

    /// Starts or stops SDL's text input events. They are off by default and an input method
    /// only reports through them, so this is what makes typing into the page possible at all.
    /// The window, not its slot, is remembered: rebuilding the windows makes new ones with new
    /// ids, and the old id would keep this from starting text input on the window now in use.
    fn sync_text_input(&mut self, wanted: bool) {
        let target = if wanted {
            self.views.get(self.focused_view()).map(|view| view.id)
        } else {
            None
        };
        if target == self.text_input_window {
            return;
        }
        self.stop_text_input();
        let Some(window_id) = target else {
            return;
        };
        let Some(view) = self.views.iter().find(|view| view.id == window_id) else {
            return;
        };
        let text_input = self.video.text_input();
        text_input.start(&view.window);
        ui_log(&format!(
            "text input started on window {window_id} (active {})",
            text_input.is_active(&view.window)
        ));
        self.text_input_window = Some(window_id);
    }

    /// Stops SDL's text input events for the window they were started on, while it still exists.
    fn stop_text_input(&mut self) {
        let Some(window_id) = self.text_input_window.take() else {
            return;
        };
        let had_area = self.ime_area.take().is_some();
        if let Some(view) = self.views.iter().find(|view| view.id == window_id) {
            // SDL remembers the box across a stop and a start; the next text input must not
            // begin with the area of the one that ended
            if had_area {
                let ok = unsafe {
                    sdl3::sys::keyboard::SDL_SetTextInputArea(
                        view.window.raw(),
                        std::ptr::null(),
                        0,
                    )
                };
                if !ok {
                    eprintln!(
                        "window: cannot clear the text input area — {}",
                        sdl3::get_error()
                    );
                }
            }
            self.video.text_input().stop(&view.window);
            ui_log("text input stopped");
        }
    }

    /// Tells SDL where the text box being edited is, so the input method puts its candidate
    /// window beside the caret. The area belongs to the window text input is on, in window
    /// points, and is only changed when it moves; `None` forgets the box.
    fn sync_ime_area(&mut self, view_index: usize, area: Option<host_ui::ImeArea>) {
        let wanted = area.map(ime_area);
        if wanted == self.ime_area {
            return;
        }
        let Some(view) = self.views.get(view_index) else {
            return;
        };
        if self.text_input_window != Some(view.id) {
            return;
        }
        let ok = match &wanted {
            Some(([x, y, width, height], cursor)) => unsafe {
                let rect = sdl3::sys::rect::SDL_Rect {
                    x: *x,
                    y: *y,
                    w: *width,
                    h: *height,
                };
                sdl3::sys::keyboard::SDL_SetTextInputArea(view.window.raw(), &rect, *cursor)
            },
            // SDL wants a null rect to forget the box; its safe wrapper can only pass one
            None => unsafe {
                sdl3::sys::keyboard::SDL_SetTextInputArea(view.window.raw(), std::ptr::null(), 0)
            },
        };
        if !ok {
            eprintln!(
                "window: cannot set the text input area — {}",
                sdl3::get_error()
            );
        }
        // remember the attempt even when SDL refused it, so a failure is not tried and logged
        // again on every frame; a moved box asks again with its new area
        self.ime_area = wanted;
    }

    /// Puts the pointer shape the interface asked for on the window. SDL cursors are global, so
    /// the shape only changes when the interface asks for another one.
    fn apply_cursor(&mut self, wanted: UiCursor) {
        if self.cursor_set == Some(wanted) {
            return;
        }
        let Some(cursors) = &self.cursors else {
            return;
        };
        let cursor = match wanted {
            UiCursor::Arrow => &cursors.arrow,
            UiCursor::Text => &cursors.text,
            UiCursor::Hand => &cursors.hand,
        };
        cursor.set();
        self.cursor_set = Some(wanted);
    }

    fn toggle_fullscreen(&mut self) {
        for view in &mut self.views {
            let fullscreen = !matches!(
                view.window.fullscreen_state(),
                sdl3::video::FullscreenType::Off
            );
            let _ = view.window.set_fullscreen(!fullscreen);
        }
    }

    /// Opens the settings page over the windows, and shows the pointer so its controls can be
    /// used. SDL has no way to ask whether the pointer was visible before, and the host never
    /// hides it itself, so showing it here is what the window looked like anyway.
    ///
    /// Without a Vulkan presenter there is nothing to draw the page on, and an invisible page
    /// would only eat the title's input, so it stays closed.
    fn open_settings(&mut self) {
        ui_log("the settings page opens");
        self.ui_open = true;
        self.ui_events.clear();
        self.ui_ime = false;
        self._sdl.mouse().show_cursor(true);
    }

    /// Tear down the page only after saving, or after the user dismisses a write failure.
    fn close_settings(&mut self) {
        ui_log("the settings page closes");
        self.ui_open = false;
        self.ui_events.clear();
        self.ui_ime = false;
        self.ui_pointer = None;
        self.page_window = None;
        self.audio_devices = None;
    }

    /// Turns one SDL event into the one the interface understands, while the settings page is
    /// open. Everything the interface does not use is dropped: the title behind must not see it.
    fn handle_ui_event(&mut self, event: Event) {
        match &event {
            Event::TextInput { text, .. } => ui_log(&format!("text input {text:?}")),
            Event::TextEditing { text, .. } => ui_log(&format!("pre-edit {text:?}")),
            Event::KeyDown {
                keycode,
                repeat: false,
                ..
            } => ui_log(&format!("key {keycode:?} down")),
            Event::MouseButtonDown { mouse_btn, .. } => {
                ui_log(&format!("pointer {mouse_btn:?} down"))
            }
            Event::GamepadButtonDown { button, .. } => ui_log(&format!("pad {button:?} down")),
            _ => {}
        }
        match event {
            Event::KeyDown {
                scancode,
                keymod,
                repeat,
                ..
            } => {
                // the clipboard chords are commands, not letters: the page edits its text
                // boxes from them, and the title behind must not see the keys either. A held
                // key repeats the press but must not copy, cut or paste again.
                if keymod.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD) {
                    match scancode {
                        Some(Scancode::C) => {
                            if !repeat {
                                self.ui_events.push(InputEvent::Copy);
                            }
                            return;
                        }
                        Some(Scancode::X) => {
                            if !repeat {
                                self.ui_events.push(InputEvent::Cut);
                            }
                            return;
                        }
                        Some(Scancode::V) => {
                            if !repeat {
                                if let Some(text) = clipboard_text() {
                                    self.ui_events.push(InputEvent::Paste(text));
                                }
                            }
                            return;
                        }
                        _ => {}
                    }
                }
                self.ui_events.push(InputEvent::Key {
                    scancode: scancode.map(|scancode| scancode as u32).unwrap_or(0),
                    pressed: true,
                    repeat,
                    modifiers: keymod.bits(),
                });
            }
            Event::KeyUp {
                scancode, keymod, ..
            } => self.ui_events.push(InputEvent::Key {
                scancode: scancode.map(|scancode| scancode as u32).unwrap_or(0),
                pressed: false,
                repeat: false,
                modifiers: keymod.bits(),
            }),
            // SDL reports a pre-edit as it changes, then the committed text as a text input
            Event::TextEditing { text, .. } => {
                self.ui_ime = !text.is_empty();
                self.ui_events.push(InputEvent::Ime {
                    commit: None,
                    preedit: Some(text),
                });
            }
            Event::TextInput { text, .. } => {
                if self.ui_ime {
                    self.ui_ime = false;
                    self.ui_events.push(InputEvent::Ime {
                        commit: Some(text),
                        preedit: None,
                    });
                } else {
                    self.ui_events.push(InputEvent::Text(text));
                }
            }
            Event::MouseMotion { x, y, .. } => {
                self.mouse = (x, y);
                self.ui_events.push(InputEvent::PointerMoved([x, y]));
            }
            Event::MouseButtonDown {
                mouse_btn, x, y, ..
            } => {
                self.mouse = (x, y);
                self.mouse_down = true;
                self.ui_pointer = Some(mouse_btn as u8);
                self.ui_events.push(InputEvent::PointerButton {
                    button: mouse_btn as u8,
                    pressed: true,
                    position: [x, y],
                });
            }
            Event::MouseButtonUp {
                mouse_btn, x, y, ..
            } => {
                self.mouse_down = false;
                self.ui_pointer = None;
                self.ui_events.push(InputEvent::PointerButton {
                    button: mouse_btn as u8,
                    pressed: false,
                    position: [x, y],
                });
            }
            Event::MouseWheel { y, .. } => self.ui_events.push(InputEvent::Wheel(y)),
            // the guide button is the one the page itself answers, so a pad-only player can
            // close it again; every other button is the page's to bind
            Event::GamepadButtonDown {
                button: Button::Guide | Button::Misc1,
                ..
            } => {
                // the name box owns the frame while it is up: the page waits behind it
                if self.typing.is_none() {
                    if self.ui_open {
                        self.ui.request_close();
                    } else {
                        self.open_settings();
                    }
                }
            }
            Event::GamepadButtonDown { button, .. } => {
                self.ui_events.push(InputEvent::GamepadButton {
                    name: format!("{button:?}"),
                    pressed: true,
                })
            }
            Event::GamepadButtonUp { button, .. } => {
                self.ui_events.push(InputEvent::GamepadButton {
                    name: format!("{button:?}"),
                    pressed: false,
                })
            }
            _ => {}
        }
    }

    fn save_config(&mut self) -> bool {
        let saved = self
            .config_path
            .as_deref()
            .is_some_and(|path| self.config.save(Some(path)));
        self.ui.report_save(saved);
        saved
    }

    /// Performs the commands the page asked for after a frame: putting text on the system
    /// clipboard, opening a link. A command that fails is logged and the frame goes on.
    fn flush_post(&mut self, post: &[PostCommand]) {
        for command in post {
            match command {
                PostCommand::CopyText(text) => {
                    if let Err(error) = set_clipboard_text(text) {
                        eprintln!("window: cannot put text on the clipboard — {error}");
                    }
                }
                PostCommand::OpenUrl(url) => match sdl3::url::open_url(url) {
                    Ok(()) => ui_log(&format!("opened {url}")),
                    Err(error) => eprintln!("window: cannot open {url} — {error}"),
                },
            }
        }
    }

    /// The interface's copy of the settings, plus what it can only show: the pad, the HUD, and
    /// where the config lives.
    fn ui_model(&self) -> UiModel {
        let mut model = UiModel::new(settings_from_config(&self.config));
        model.language = self
            .languages
            .resolve(&self.config.ui.language, &self.system_language);
        model.language_choices = self.languages.choices();
        model.open = self.ui_open;
        model.in_game = self.launcher.is_none();
        model.typing = self.typing.as_ref().map(|initial| Typing {
            initial: initial.clone(),
            limit: crate::kernel::KEYBOARD_TEXT_LIMIT,
        });
        model.hud = (self.launcher.is_none() && self.config.debug.overlay).then_some(Hud {
            fps: self.fps,
            pad: self.pad,
            touch: self.last_touch,
        });
        let (window_px, logical, window_name) = match self.views.get(self.focused_view()) {
            Some(view) => (
                view.window.size_in_pixels(),
                view.window.size(),
                view.shows.name(),
            ),
            None => ((0, 0), (0, 0), "none"),
        };
        model.diagnostics = Diagnostics {
            window: [window_px.0, window_px.1],
            ppp: if logical.0 > 0 {
                window_px.0 as f32 / logical.0 as f32
            } else {
                1.0
            },
            window_name: window_name.to_owned(),
            text_input: self.text_input_window.is_some(),
            ime: self.ui_ime,
        };
        model.gamepad_connected = self.gamepad.is_some();
        if self.ui_open {
            model.audio_devices.clone_from(&self.audio_devices);
        }
        model.gamepad_name = self.gamepad.as_ref().and_then(|(_, pad)| pad.name());
        model.about = About {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            config_path: self
                .config_path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            languages_path: self
                .languages_path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            backend: self
                .views
                .iter()
                .find_map(|view| view.presenter.as_ref())
                .map(|presenter| presenter.name().to_owned())
                .unwrap_or_else(|| "software, no Vulkan".to_owned()),
            font: "egui built-in sans, system fallback".to_owned(),
        };
        model
    }

    /// Draws one frame of the settings page and folds its answer back into the config. The frame
    /// is already in present pixels, in the top left of the window.
    fn update_settings_frame(&mut self, view_index: usize) -> Option<OverlayFrame> {
        let window_id = self.views.get(view_index)?.id;
        // the interface sends a texture map only once per context: a frame drawn on another
        // window starts the map over so that it carries every glyph the text needs, and the
        // window's presenter replaces whatever atlas it had under the same texture id
        if self.page_window != Some(window_id) {
            self.ui.reset_context();
            self.page_window = Some(window_id);
            if self.ui_active() {
                ui_log(&format!(
                    "the page moves to view {view_index}, window {window_id}"
                ));
            }
        }
        let (size_px, ppp) = {
            let view = self.views.get(view_index)?;
            let (logical_width, logical_height) = view.window.size();
            let (width, height) = view.window.size_in_pixels();
            if logical_width == 0 || logical_height == 0 || width == 0 || height == 0 {
                return None;
            }
            ([width, height], width as f32 / logical_width as f32)
        };
        let before = self.config.clone();
        let mut events = std::mem::take(&mut self.ui_events);
        let mut model = self.ui_model();
        // Lend the preview to the UI instead of cloning up to 6 MiB per frame.
        if !self.ui_open {
            model.launcher = self.launcher.take();
        }
        // SDL reports logical coordinates. A maximized launcher uses larger
        // points, so hit testing must use the inverse of the same extra scale.
        let zoom = if model.launcher.is_some() {
            launcher::zoom(size_px, ppp)
        } else {
            1.0
        };
        if zoom != 1.0 {
            for event in &mut events {
                if let InputEvent::PointerMoved(position)
                | InputEvent::PointerButton { position, .. } = event
                {
                    *position = position.map(|x| x / zoom);
                }
            }
        }
        let output = self.ui.frame(
            FrameInput {
                events: &events,
                size_px,
                ppp: ppp * zoom,
                time: self.anchor_at.elapsed().as_secs_f64(),
            },
            &mut model,
        );
        if model.launcher.is_some() {
            self.launcher = model.launcher.take();
        }
        self.ui_cursor = output.cursor;
        self.flush_post(&output.post);
        self.sync_ime_area(view_index, output.ime);
        let frame = output.frame;
        for action in output.actions {
            match action {
                UiAction::OpenSettings => self.open_settings(),
                UiAction::Quit => self.quit = true,
                UiAction::SelectAndRecompile | UiAction::StartGame | UiAction::ReturnToLauncher => {
                    self.launch_action = Some(action)
                }
                UiAction::Close => {
                    if self.save_config() {
                        self.close_settings();
                    }
                }
                UiAction::CloseWithoutSaving => self.close_settings(),
                UiAction::Save => {
                    self.save_config();
                }
                UiAction::RefreshDevices => {
                    self.audio_devices = Some(crate::audio::Output::device_names());
                }
                UiAction::Reset => {
                    // only the settings the page shows go back to their defaults; the fields
                    // it does not show (window position, monitor) stay as they are
                    reset_ui_settings(&mut self.config);
                    self.apply_settings(&before);
                    self.save_config();
                }
                UiAction::Changed(_) => {
                    apply_ui_settings(&mut self.config, &model.settings);
                    self.apply_settings(&before);
                }
                UiAction::TypingSubmit(text) => {
                    self.typing_dismissed = true;
                    self.typed.push(Typed::Set(text));
                    self.typed.push(Typed::Enter);
                }
                UiAction::TypingCancel => {
                    self.typing_dismissed = true;
                    self.typed.push(Typed::Escape);
                }
                UiAction::BindKey {
                    table,
                    button,
                    scancode,
                } => self.bind_key(table, &button, scancode),
                UiAction::BindPad { button, name } => self.bind_pad(&button, &name),
            }
        }
        Some(frame)
    }

    /// Points a console button at a key in the table it was caught in. One key holds one button
    /// of its table, so a key that was already taken moves over instead of holding two at once.
    fn bind_key(&mut self, table: KeyTable, button: &str, scancode: u32) {
        let Some(scancode) = Scancode::from_i32(scancode as i32) else {
            return;
        };
        let keys = match table {
            KeyTable::Keys => &mut self.config.input.keyboard.keys,
            KeyTable::Circle => &mut self.config.input.keyboard.circle,
        };
        rebind_key(keys, button, scancode.name());
        self.save_config();
    }

    /// Points a console button at a gamepad button, by the name the config and the pad share.
    /// One gamepad button holds one console button, so it moves over from whatever held it.
    fn bind_pad(&mut self, button: &str, name: &str) {
        rebind_pad(&mut self.config.input.gamepad.buttons, button, name);
        self.save_config();
    }

    /// Applies the settings page's changes, which are already in `self.config`, to the live
    /// windows. The renderer's own scale is the one setting that has to wait for a restart.
    fn apply_settings(&mut self, before: &Config) {
        if self.launcher.is_none() {
            if before.window.mode != self.config.window.mode
                || before.window.layout != self.config.window.layout
            {
                self.reconcile_windows();
            } else if before.window.scale != self.config.window.scale {
                self.apply_scale();
            }
        }
        if before.window.filter != self.config.window.filter {
            let filter = self.screen_filter();
            for view in &mut self.views {
                if let Some(presenter) = view.presenter.as_mut() {
                    presenter.set_scaling(filter, view.integer);
                }
            }
        }
        if self.launcher.is_none() && before.window.fullscreen != self.config.window.fullscreen {
            for view in &mut self.views {
                let _ = view.window.set_fullscreen(self.config.window.fullscreen);
            }
        }
        if before.window.always_on_top != self.config.window.always_on_top {
            for view in &self.views {
                unsafe {
                    sdl3::sys::video::SDL_SetWindowAlwaysOnTop(
                        view.window.raw(),
                        self.config.window.always_on_top,
                    )
                };
            }
        }
        if before.input.gamepad.enabled != self.config.input.gamepad.enabled {
            if self.config.input.gamepad.enabled {
                self.open_gamepad();
            } else {
                self.gamepad = None;
                self.pad = 0;
                self.circle = (0, 0);
                self.motion = None;
            }
        }
        if before.input.motion.enabled != self.config.input.motion.enabled {
            let enabled = self.config.input.motion.enabled;
            if let Some((_, gamepad)) = &self.gamepad {
                for (sensor, name) in [
                    (SensorType::Accelerometer, "accelerometer"),
                    (SensorType::Gyroscope, "gyroscope"),
                ] {
                    if let Err(error) = gamepad.sensor_set_enabled(sensor, enabled) {
                        eprintln!("window: the gamepad has no {name} — {error}");
                    }
                }
            }
            self.motion = None;
        }
        if before.video.render_scale != self.config.video.render_scale {
            std::env::set_var(
                "MIRAI_RENDER_SCALE",
                self.config.video.render_scale.clamp(1, 8).to_string(),
            );
            eprintln!("window: render scale changes on the next start");
        }
    }

    fn apply_scale(&mut self) {
        let filter = self.screen_filter();
        for index in 0..self.views.len() {
            let shows = self.views[index].shows;
            let (width, height, integer) = self.view_size(shows);
            let Some(view) = self.views.get_mut(index) else {
                continue;
            };
            view.integer = integer;
            let _ = view.window.set_size(width, height);
            if let Some(presenter) = view.presenter.as_mut() {
                presenter.resize(width, height);
                presenter.set_scaling(filter, integer);
            }
        }
    }

    fn open_gamepad(&mut self) {
        if !self.config.input.gamepad.enabled {
            return;
        }
        let Ok(ids) = self.gamepads.gamepads() else {
            if !self.gamepad_warned {
                eprintln!("window: SDL could not list the gamepads");
                self.gamepad_warned = true;
            }
            return;
        };
        if ids.is_empty() {
            if !self.gamepad_warned {
                eprintln!("window: no gamepad is connected");
                self.gamepad_warned = true;
            }
            return;
        }
        // a Steam Controller can show up beside the virtual pad Steam Input makes for it, and
        // the real one is the one that reports the Steam/Home button; try it first
        let mut candidates: Vec<_> = ids
            .into_iter()
            .map(|id| {
                (
                    id,
                    self.gamepads.name_for_id(id).unwrap_or_default(),
                    self.gamepads.type_for_id(id),
                )
            })
            .collect();
        candidates.sort_by_key(|(_, name, _)| {
            if name.to_lowercase().contains("steam") {
                0
            } else {
                1
            }
        });
        for (id, name, kind) in candidates {
            eprintln!("window: gamepad candidate {id:?} {name:?} {kind:?}");
            match self.gamepads.open(id) {
                Ok(gamepad) => {
                    if self.config.input.motion.enabled {
                        if let Err(error) =
                            gamepad.sensor_set_enabled(SensorType::Accelerometer, true)
                        {
                            eprintln!("window: the gamepad has no accelerometer — {error}");
                        }
                        if let Err(error) = gamepad.sensor_set_enabled(SensorType::Gyroscope, true)
                        {
                            eprintln!("window: the gamepad has no gyroscope — {error}");
                        }
                    }
                    eprintln!(
                        "window: gamepad {}",
                        gamepad.name().unwrap_or_else(|| "connected".into())
                    );
                    self.gamepad = Some((id, gamepad));
                    return;
                }
                Err(error) => eprintln!("window: cannot open gamepad {id:?} — {error}"),
            }
        }
    }

    fn poll_gamepad(&mut self) {
        // The pad and circle already merged the keyboard on the previous frame; with no
        // gamepad, the merged values must not be read back.
        let Some((_, gamepad)) = &self.gamepad else {
            self.pad = 0;
            self.circle = (0, 0);
            self.motion = None;
            return;
        };
        self.pad = self.pad_mask(gamepad);
        self.circle = circle_pad(
            gamepad.axis(Axis::LeftX),
            gamepad.axis(Axis::LeftY).saturating_neg(),
            self.config.input.gamepad.deadzone,
        );
        self.motion = self.gamepad_motion(gamepad);
    }

    /// The buttons and triggers the gamepad holds right now, as the console's HID bit
    /// numbers, in the console button each gamepad button is bound to in the config.
    fn pad_mask(&self, gamepad: &Gamepad) -> u32 {
        let mut pad = 0;
        for (button, bit) in pad_bindings(&self.config.input.gamepad.buttons) {
            if gamepad.button(button) {
                pad |= 1 << bit;
            }
        }
        let threshold = self.config.input.gamepad.trigger_threshold;
        if gamepad.axis(Axis::TriggerLeft) > threshold {
            pad |= 1 << 14;
        }
        if gamepad.axis(Axis::TriggerRight) > threshold {
            pad |= 1 << 15;
        }
        pad
    }

    /// The bit `button` reports under the configured bindings, or `None` for a button no
    /// console button is bound to (the guide button the overlay uses, for one).
    fn pad_bit(&self, button: Button) -> Option<u32> {
        if !self.config.input.gamepad.enabled {
            return None;
        }
        pad_bindings(&self.config.input.gamepad.buttons)
            .find_map(|(each, bit)| (each == button).then_some(1 << bit))
    }

    /// Records a button edge with the whole pad mask it leaves behind. The mask is rebuilt
    /// from the events, not read off the gamepad: the pad already holds the state of every
    /// event in the pump, so a tap pressed and let go inside one pump would carry the release
    /// into both edges and vanish.
    fn pad_edge(&mut self, timestamp: u64, button: Button, down: bool) {
        let Some(bit) = self.pad_bit(button) else {
            return;
        };
        self.pad_bit_edge(timestamp, bit, down);
    }

    fn pad_bit_edge(&mut self, timestamp: u64, bit: u32, down: bool) {
        if (self.pad_state & bit != 0) == down {
            return;
        }
        if down {
            self.pad_state |= bit;
        } else {
            self.pad_state &= !bit;
        }
        let mask = self.pad_state | self.keyboard_pad;
        self.push_pad(self.event_time(timestamp), mask);
    }

    /// A key the bindings hold went down: the button it holds, or the direction it turns.
    fn key_down(&mut self, timestamp: u64, scancode: Scancode) {
        if let Some(bit) = self.key_button(scancode) {
            self.keyboard_pad |= 1 << bit;
            let mask = self.pad_state | self.keyboard_pad;
            self.push_pad(self.event_time(timestamp), mask);
        }
        if let Some(direction) = self.key_direction(scancode) {
            self.keyboard_circle[direction] = true;
        }
    }

    /// The same key came up again.
    fn key_up(&mut self, timestamp: u64, scancode: Scancode) {
        if let Some(bit) = self.key_button(scancode) {
            self.keyboard_pad &= !(1 << bit);
            let mask = self.pad_state | self.keyboard_pad;
            self.push_pad(self.event_time(timestamp), mask);
        }
        if let Some(direction) = self.key_direction(scancode) {
            self.keyboard_circle[direction] = false;
        }
    }

    /// The console button a key holds, from `[input.keyboard.keys]`.
    fn key_button(&self, scancode: Scancode) -> Option<u32> {
        self.config
            .input
            .keyboard
            .keys
            .iter()
            .find_map(|(button, name)| {
                (Scancode::from_name(name) == Some(scancode))
                    .then(|| console_bit(button))
                    .flatten()
            })
    }

    /// Which of the four directions a key turns the circle pad, from `[input.keyboard.circle]`.
    fn key_direction(&self, scancode: Scancode) -> Option<usize> {
        self.config
            .input
            .keyboard
            .circle
            .iter()
            .find_map(|(direction, name)| {
                (Scancode::from_name(name) == Some(scancode))
                    .then(|| circle_direction(direction))
                    .flatten()
            })
    }

    /// The circle pad as the keys push it: the four directions summed and normalized to the
    /// stick's full travel, so one key is 150 and a diagonal is 106 on each axis.
    fn keyboard_circle_vector(&self) -> (i16, i16) {
        circle_from_keys(self.keyboard_circle)
    }

    fn gamepad_motion(&self, gamepad: &Gamepad) -> Option<([i16; 3], [i16; 3])> {
        if !self.config.input.motion.enabled {
            return None;
        }
        let mut acceleration = [0.0f32; 3];
        let mut rate = [0.0f32; 3];
        gamepad
            .sensor_get_data(SensorType::Accelerometer, &mut acceleration)
            .ok()?;
        gamepad
            .sensor_get_data(SensorType::Gyroscope, &mut rate)
            .ok()?;
        let sensitivity = self.config.input.motion.sensitivity;
        let invert = |value: f32, invert: bool| if invert { -value } else { value };
        let mut accel = [0i16; 3];
        let mut gyro = [0i16; 3];
        for (index, value) in acceleration.iter().enumerate() {
            let value = invert(
                *value,
                match index {
                    0 => self.config.input.motion.invert_x,
                    1 => self.config.input.motion.invert_y,
                    _ => self.config.input.motion.invert_z,
                },
            ) / 9.80665
                * 512.0
                * sensitivity;
            accel[index] = value.clamp(-32768.0, 32767.0) as i16;
        }
        for (index, value) in rate.iter().enumerate() {
            let value = invert(
                *value,
                match index {
                    0 => self.config.input.motion.invert_x,
                    1 => self.config.input.motion.invert_y,
                    _ => self.config.input.motion.invert_z,
                },
            ) * 180.0
                / std::f32::consts::PI
                * 14.375
                * sensitivity;
            gyro[index] = value.clamp(-32768.0, 32767.0) as i16;
        }
        Some((accel, gyro))
    }

    /// Where the lower screen's touch falls for a point in the pixels of the window it came
    /// from: `None` on the upper screen, in a window showing no lower screen, or outside both,
    /// which is what the title reads as "not touched".
    fn touch_at(&self, window_id: u32, x: f32, y: f32) -> Option<(u16, u16)> {
        let view = self.view_index(window_id).map(|index| &self.views[index])?;
        let (width, height) = view.window.size();
        let (_, bottom) = backend::layout(
            width,
            height,
            view.shows.layout(),
            ScreenOrientation::North,
            backend::TOP_WIDTH,
            view.integer,
        );
        let bottom = bottom?;
        if x < bottom.x
            || y < bottom.y
            || x >= bottom.x + bottom.width
            || y >= bottom.y + bottom.height
        {
            return None;
        }
        let touch_x = (x - bottom.x) * BOTTOM.0 as f32 / bottom.width;
        let touch_y = (y - bottom.y) * BOTTOM.1 as f32 / bottom.height;
        Some((
            touch_x.clamp(0.0, BOTTOM.0 as f32 - 1.0) as u16,
            touch_y.clamp(0.0, BOTTOM.1 as f32 - 1.0) as u16,
        ))
    }

    /// Records a touch edge at the moment SDL says it happened, skipping a repeat of the
    /// edge before it: a drag across a frame is one entry, not one per motion event.
    fn push_touch(&mut self, at: Instant, touch: Option<(u16, u16)>) {
        if self.touch_events.last().map(|(_, last)| *last) == Some(touch) {
            return;
        }
        if touch.is_some() {
            self.last_touch = touch;
        }
        self.touch_events.push((at, touch));
    }

    /// Records the pad mask at a button edge, skipping a repeat of the mask before it: a
    /// button that was already down must not push the same state again.
    fn push_pad(&mut self, at: Instant, mask: u32) {
        if self.pad_events.last().map(|(_, last)| *last) == Some(mask) {
            return;
        }
        self.pad_events.push((at, mask));
    }

    /// The wall time of an SDL event, from the timestamp its header carries.
    fn event_time(&self, timestamp: u64) -> Instant {
        self.anchor_at + Duration::from_nanos(timestamp.saturating_sub(self.anchor_ns))
    }

    /// A finger's position on the window it is on, in that window's pixels: SDL reports touch
    /// positions normalized to the window.
    fn finger_point(&self, window_id: u32, x: f32, y: f32) -> Option<(f32, f32)> {
        let view = self.views.iter().find(|view| view.id == window_id)?;
        let (width, height) = view.window.size();
        Some((
            x.clamp(0.0, 1.0) * width as f32,
            y.clamp(0.0, 1.0) * height as f32,
        ))
    }

    /// The window lost the focus: a button pressed before the switch never reports its
    /// release here, so the screen is let go or the title keeps reading a touch nobody holds.
    fn focus_lost(&mut self) {
        if self.keyboard_pad != 0 {
            self.keyboard_pad = 0;
            self.push_pad(Instant::now(), self.pad_state);
        }
        self.keyboard_circle = [false; 4];
        if self.mouse_down || self.finger.is_some() {
            self.mouse_down = false;
            self.finger = None;
            self.push_touch(Instant::now(), None);
        }
    }

    /// The keys pressed since the last call, as the characters a title's text field can take.
    pub fn typed(&mut self) -> Vec<Typed> {
        std::mem::take(&mut self.typed)
    }

    /// One display refresh: the screens as the GPU has them. `caption` is what the title bar
    /// says besides the frame count.
    pub fn present(&mut self, top: Shown, bottom: Shown, caption: Option<&str>) {
        let now = Instant::now();
        // focus follows SDL's own answer, so a rebuilt or newly focused window is the one the
        // page and the HUD are drawn on without waiting for a focus event. Only a change of
        // answer moves it: the same window keeps being reported after the pointer already
        // chose another one, and must not pull the page back.
        let sdl_focused = self._sdl.keyboard().focused_window_id();
        let index = sdl_focused.and_then(|window_id| self.view_index(window_id));
        follow_sdl_focus(
            &mut self.focused_view,
            &mut self.sdl_focused,
            sdl_focused,
            index,
        );
        if let Some(last) = self.last_present {
            let seconds = now.duration_since(last).as_secs_f32();
            if seconds > 0.0 {
                let instant = 1.0 / seconds;
                self.fps = if self.fps == 0.0 {
                    instant
                } else {
                    // follow the frame just drawn without the jitter of any one frame
                    self.fps * 0.9 + instant * 0.1
                };
            }
        }
        self.last_present = Some(now);
        self.typing = typing_caption(caption, &mut self.typing_dismissed);
        // the name box needs text input events; the page and the debug overlay do not
        self.sync_text_input(self.ui_open || self.typing.is_some());
        let overlay_open = self.ui_active() || self.config.debug.overlay;
        let has_presenter = self.views.iter().any(|view| view.presenter.is_some());
        if !has_presenter {
            let overlay = if overlay_open {
                self.update_settings_frame(self.focused_view())
            } else {
                None
            };
            self.apply_cursor(if overlay_open {
                self.ui_cursor
            } else {
                UiCursor::Arrow
            });
            self.software_present(top, bottom, overlay);
        } else {
            let mut overlays: Vec<Overlay> =
                (0..self.views.len()).map(|_| Overlay::default()).collect();
            // the page and the HUD cover the window in use; the others would show copies of it
            if overlay_open {
                let focus = self.focused_view();
                if let Some(frame) = self.update_settings_frame(focus) {
                    if let Some(overlay) = overlays.get_mut(focus) {
                        *overlay = overlay_from_frame(&frame);
                    }
                }
            }
            // the pointer shape follows the interface: an arrow once it is gone
            let wanted = if overlay_open {
                self.ui_cursor
            } else {
                UiCursor::Arrow
            };
            self.apply_cursor(wanted);
            let empty = Overlay::default();
            for (index, view) in self.views.iter_mut().enumerate() {
                let Some(presenter) = view.presenter.as_mut() else {
                    continue;
                };
                let right = ScreenImage {
                    width: 0,
                    height: 0,
                    pixels: &[],
                    gpu: None,
                };
                let overlay = overlays.get(index).unwrap_or(&empty);
                if let Err(error) =
                    presenter.present(image(&top, TOP), image(&bottom, BOTTOM), right, overlay)
                {
                    // a window that was just resized or re-roled recreates its swapchain and
                    // hands that one frame back; the next one draws
                    if !matches!(&error, backend::PresentError::OutOfDate) {
                        eprintln!("window: the presenter could not show a frame — {error}");
                    }
                }
            }
        }
    }
}

impl Drop for Screens {
    fn drop(&mut self) {
        self.capture_geometry();
        self.config.save(self.config_path.as_deref());
        // the windows and presenters must go before the SDL library and its subsystems do,
        // whatever order the fields are declared in
        self.views.clear();
        self.gamepad = None;
        #[cfg(feature = "vulkan")]
        self.device.take();
    }
}

impl Screens {
    fn capture_geometry(&mut self) {
        if self.launcher.is_some() {
            return;
        }
        match self.config.window.mode {
            Mode::Single => {
                if let Some(view) = self.views.first() {
                    let (x, y) = view.window.position();
                    self.config.window.x = Some(x);
                    self.config.window.y = Some(y);
                }
            }
            Mode::Dual => {
                if let Some(view) = self.views.first() {
                    let (x, y) = view.window.position();
                    self.config.window.top.x = Some(x);
                    self.config.window.top.y = Some(y);
                }
                if let Some(view) = self.views.get(1) {
                    let (x, y) = view.window.position();
                    self.config.window.bottom.x = Some(x);
                    self.config.window.bottom.y = Some(y);
                }
            }
        }
    }
}

fn blit_viewport(
    canvas: &mut [u8],
    width: u32,
    height: u32,
    view: &backend::Viewport,
    shown: &Shown,
    size: (usize, usize),
) {
    if let Shown::InMemory(pixels) = shown {
        let (source_width, source_height) = (size.0 as u32, size.1 as u32);
        if pixels.len() < (source_width * source_height * 4) as usize {
            return;
        }
        let x = view.x.round().max(0.0) as u32;
        let y = view.y.round().max(0.0) as u32;
        let w = view.width.round().max(0.0) as u32;
        let h = view.height.round().max(0.0) as u32;
        for row in 0..h.min(height.saturating_sub(y)) {
            let source_y = row * source_height / h.max(1);
            for column in 0..w.min(width.saturating_sub(x)) {
                let source_x = column * source_width / w.max(1);
                let source = ((source_y * source_width + source_x) * 4) as usize;
                let target = (((y + row) * width + x + column) * 4) as usize;
                canvas[target..target + 4].copy_from_slice(&pixels[source..source + 4]);
            }
        }
    }
}

fn blit_cover(canvas: &mut [u8], width: u32, height: u32, shown: &Shown, size: (usize, usize)) {
    if let Shown::InMemory(pixels) = shown {
        let (source_width, source_height) = (size.0 as f32, size.1 as f32);
        if pixels.len() < size.0 * size.1 * 4 {
            return;
        }
        let scale = (width as f32 / source_width).max(height as f32 / source_height);
        let w = source_width * scale;
        let h = source_height * scale;
        let view = backend::Viewport {
            x: (width as f32 - w) / 2.0,
            y: (height as f32 - h) / 2.0,
            width: w,
            height: h,
        };
        blit_viewport(canvas, width, height, &view, shown, size);
    }
}

/// Copies the settings the host keeps into the interface's own shape. The interface never sees a
/// `Config`: its enums and maps are its own, so the two can be changed apart.
fn settings_from_config(config: &Config) -> UiSettings {
    UiSettings {
        mode: match config.window.mode {
            Mode::Single => host_ui::Mode::Single,
            Mode::Dual => host_ui::Mode::Dual,
        },
        layout: match config.window.layout {
            Layout::Stacked => host_ui::Layout::Stacked,
            Layout::SideBySide => host_ui::Layout::SideBySide,
            Layout::LargeTop => host_ui::Layout::LargeTop,
            Layout::LargeBottom => host_ui::Layout::LargeBottom,
            Layout::TopOnly => host_ui::Layout::TopOnly,
            Layout::BottomOnly => host_ui::Layout::BottomOnly,
        },
        scale: match config.window.scale {
            Scale::Auto => host_ui::Scale::Auto,
            Scale::Fit => host_ui::Scale::Fit,
            Scale::X1 => host_ui::Scale::X1,
            Scale::X2 => host_ui::Scale::X2,
            Scale::X3 => host_ui::Scale::X3,
            Scale::X4 => host_ui::Scale::X4,
        },
        filter: match config.window.filter {
            Filter::Sharp => host_ui::Filter::Sharp,
            Filter::Smooth => host_ui::Filter::Smooth,
            Filter::Pixels => host_ui::Filter::Pixels,
        },
        fullscreen: config.window.fullscreen,
        always_on_top: config.window.always_on_top,
        render_scale: config.video.render_scale.clamp(1, 8),
        variable_fps: config.video.variable_fps,
        target_fps: host_ui::Settings::supported_target_fps(config.video.target_fps),
        gamepad_enabled: config.input.gamepad.enabled,
        gamepad_deadzone: config.input.gamepad.deadzone,
        gamepad_trigger_threshold: config.input.gamepad.trigger_threshold,
        motion_enabled: config.input.motion.enabled,
        motion_sensitivity: config.input.motion.sensitivity,
        motion_invert: [
            config.input.motion.invert_x,
            config.input.motion.invert_y,
            config.input.motion.invert_z,
        ],
        audio_device: config.audio.device.clone().unwrap_or_default(),
        audio_buffer_frames: config.audio.buffer_frames,
        audio_volume: config.audio.volume,
        audio_mute: config.audio.mute,
        debug_overlay: config.debug.overlay,
        language: config.ui.language.clone(),
        keys: config.input.keyboard.keys.clone(),
        circle: config.input.keyboard.circle.clone(),
        gamepad_buttons: config.input.gamepad.buttons.clone(),
    }
}

/// Writes the settings the interface edited back into the config the host runs on. Fields the
/// page does not show (window position, which device audio uses when named) are left alone.
fn apply_ui_settings(config: &mut Config, settings: &UiSettings) {
    config.window.mode = match settings.mode {
        host_ui::Mode::Single => Mode::Single,
        host_ui::Mode::Dual => Mode::Dual,
    };
    config.window.layout = match settings.layout {
        host_ui::Layout::Stacked => Layout::Stacked,
        host_ui::Layout::SideBySide => Layout::SideBySide,
        host_ui::Layout::LargeTop => Layout::LargeTop,
        host_ui::Layout::LargeBottom => Layout::LargeBottom,
        host_ui::Layout::TopOnly => Layout::TopOnly,
        host_ui::Layout::BottomOnly => Layout::BottomOnly,
    };
    config.window.scale = match settings.scale {
        host_ui::Scale::Auto => Scale::Auto,
        host_ui::Scale::Fit => Scale::Fit,
        host_ui::Scale::X1 => Scale::X1,
        host_ui::Scale::X2 => Scale::X2,
        host_ui::Scale::X3 => Scale::X3,
        host_ui::Scale::X4 => Scale::X4,
    };
    config.window.filter = match settings.filter {
        host_ui::Filter::Sharp => Filter::Sharp,
        host_ui::Filter::Smooth => Filter::Smooth,
        host_ui::Filter::Pixels => Filter::Pixels,
    };
    config.window.fullscreen = settings.fullscreen;
    config.window.always_on_top = settings.always_on_top;
    config.video.render_scale = settings.render_scale.clamp(1, 8);
    config.video.variable_fps = settings.variable_fps;
    config.video.target_fps = host_ui::Settings::supported_target_fps(settings.target_fps);
    config.input.gamepad.enabled = settings.gamepad_enabled;
    config.input.gamepad.deadzone = settings.gamepad_deadzone;
    config.input.gamepad.trigger_threshold = settings.gamepad_trigger_threshold;
    config.input.motion.enabled = settings.motion_enabled;
    config.input.motion.sensitivity = settings.motion_sensitivity;
    config.input.motion.invert_x = settings.motion_invert[0];
    config.input.motion.invert_y = settings.motion_invert[1];
    config.input.motion.invert_z = settings.motion_invert[2];
    config.audio.device = if settings.audio_device.is_empty() {
        None
    } else {
        Some(settings.audio_device.clone())
    };
    config.audio.buffer_frames = settings.audio_buffer_frames;
    config.audio.volume = settings.audio_volume;
    config.audio.mute = settings.audio_mute;
    config.debug.overlay = settings.debug_overlay;
    config.ui.language = settings.language.trim().to_owned();
    config.input.keyboard.keys = settings.keys.clone();
    config.input.keyboard.circle = settings.circle.clone();
    config.input.gamepad.buttons = settings.gamepad_buttons.clone();
    // the page's sliders already stay in range, but a settings object from elsewhere must not
    // put numbers the mixer or the pad code cannot use into the config
    config.clamp_values();
}

/// Resets the page's settings, keeping the interface language the user is reading it in.
fn reset_ui_settings(config: &mut Config) {
    let language = config.ui.language.clone();
    apply_ui_settings(config, &UiSettings::default());
    config.ui.language = language;
}

/// Prints one line about the interface when `MIRAI_UI_LOG` is set: a build can be checked from
/// a console, without anyone looking at the window from outside.
fn ui_log(line: &str) {
    if std::env::var_os("MIRAI_UI_LOG").is_some() {
        eprintln!("ui: {line}");
    }
}

/// Where language files live: a `languages` folder beside the config file.
fn languages_dir(config_path: Option<&Path>) -> Option<PathBuf> {
    config_path
        .and_then(Path::parent)
        .map(|parent| parent.join("languages"))
}

/// The user's preferred language tag, in the BCP 47 form [`Languages::resolve`] reads: `ja-JP`,
/// `zh-TW`, `fr-FR` and so on. Empty when the platform does not say.
#[cfg(windows)]
fn system_language_tag() -> String {
    use windows::Win32::Globalization::GetUserDefaultLocaleName;

    // LOCALE_NAME_MAX_LENGTH, including the terminating nul
    let mut buffer = [0u16; 85];
    // SAFETY: `buffer` is valid for `GetUserDefaultLocaleName` to write up to its length.
    let len = unsafe { GetUserDefaultLocaleName(&mut buffer) };
    if len > 1 {
        String::from_utf16_lossy(&buffer[..(len as usize - 1)])
    } else {
        String::new()
    }
}

/// POSIX exposes the user's locale through these variables. A desktop session normally sets
/// `LANG`; `LC_ALL` and `LC_MESSAGES` take precedence when they are present.
#[cfg(not(windows))]
fn system_language_tag() -> String {
    for name in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        let Ok(value) = std::env::var(name) else {
            continue;
        };
        let tag = value.split(['.', '@']).next().unwrap_or("");
        if !tag.is_empty() {
            return tag.replace('_', "-");
        }
    }
    String::new()
}

/// The three system cursors the interface asks for, made once so a change of shape costs
/// nothing per frame.
struct Cursors {
    arrow: Cursor,
    text: Cursor,
    hand: Cursor,
}

/// Makes the cursors, or none of them if SDL cannot: the page still works without them.
fn make_cursors() -> Option<Cursors> {
    let arrow = Cursor::from_system(SystemCursor::Arrow).ok()?;
    let text = Cursor::from_system(SystemCursor::IBeam).ok()?;
    let hand = Cursor::from_system(SystemCursor::Hand).ok()?;
    Some(Cursors { arrow, text, hand })
}

/// The interface's neutral frame in the shape the presenter draws: same geometry, same colours,
/// in pixels of the window it covers.
fn overlay_from_frame(frame: &OverlayFrame) -> Overlay {
    let mut overlay = Overlay::default();
    for texture in &frame.textures {
        overlay.textures.push(OverlayTexture {
            id: texture.id,
            offset: texture.offset,
            size: texture.size,
            pixels: texture.rgba.clone(),
            linear: texture.linear,
        });
    }
    for mesh in &frame.meshes {
        overlay.meshes.push(OverlayMesh {
            texture: mesh.texture,
            clip: mesh.clip,
            vertices: mesh
                .vertices
                .iter()
                .map(|vertex| OverlayVertex {
                    position: vertex.position,
                    uv: vertex.uv,
                    color: vertex.color,
                })
                .collect(),
            indices: mesh.indices.clone(),
        });
    }
    overlay.free = frame.free.clone();
    overlay
}

fn circle_pad(x: i16, y: i16, deadzone: f32) -> (i16, i16) {
    let magnitude = (x as f32).hypot(y as f32);
    if magnitude < deadzone.clamp(0.0, 1.0) * 32767.0 {
        return (0, 0);
    }
    let scale = 150.0 / 32767.0;
    (
        (x as f32 * scale).clamp(-150.0, 150.0) as i16,
        (y as f32 * scale).clamp(-150.0, 150.0) as i16,
    )
}

/// What the settings page shows while a title's software keyboard is open: the text the
/// keyboard opened with, or nothing once the page has been answered, until it closes.
fn typing_caption(caption: Option<&str>, dismissed: &mut bool) -> Option<String> {
    match (caption, *dismissed) {
        // the keyboard is gone: the next one starts with a box again
        (None, _) => {
            *dismissed = false;
            None
        }
        (Some(_), true) => None,
        (Some(text), false) => Some(text.to_owned()),
    }
}

/// Makes the view the pointer went to the focused one. SDL's current answer is recorded
/// as the baseline, so a stale answer repeated afterwards does not pull the page back.
fn follow_pointer_focus(
    view: &mut usize,
    last_sdl: &mut Option<u32>,
    index: usize,
    sdl_focused: Option<u32>,
) {
    *view = index;
    *last_sdl = sdl_focused;
}

/// Applies SDL's reported keyboard-focus window only when it changed since the last report.
/// The pointer may already have moved the page to the other screen while SDL keeps naming
/// the same window; only a changed answer means the keyboard focus itself moved.
fn follow_sdl_focus(
    view: &mut usize,
    last_sdl: &mut Option<u32>,
    sdl_focused: Option<u32>,
    index: Option<usize>,
) {
    if *last_sdl == sdl_focused {
        return;
    }
    *last_sdl = sdl_focused;
    if let Some(index) = index {
        *view = index;
    }
}

/// Points a console button at a key name. One key holds one button, so the key moves over from
/// whatever held it before instead of holding two at once.
fn rebind_key(keys: &mut BTreeMap<String, String>, button: &str, name: &str) {
    let Some(scancode) = Scancode::from_name(name) else {
        return;
    };
    keys.retain(|_, value| Scancode::from_name(value) != Some(scancode));
    keys.insert(button.to_owned(), name.to_owned());
}

/// Points a console button at a gamepad button name. One gamepad button belongs to one console
/// button, so it moves over from whatever held it before instead of driving two at once.
fn rebind_pad(buttons: &mut BTreeMap<String, String>, button: &str, name: &str) {
    if gamepad_button(name).is_none() {
        return;
    }
    buttons.retain(|other, value| other == button || value != name);
    buttons.insert(button.to_owned(), name.to_owned());
}

/// The gamepad buttons the config drives, each with the console bit its press reports: every
/// console button the table names, resolved to an SDL button and its HID bit. The trigger bits
/// 14 and 15 come from the axes instead.
fn pad_bindings(buttons: &BTreeMap<String, String>) -> impl Iterator<Item = (Button, u32)> + '_ {
    buttons
        .iter()
        .filter_map(|(console, name)| Some((gamepad_button(name)?, console_bit(console)?)))
}

/// Reads the system clipboard as text. `None` when it is empty or cannot be read; bytes that
/// are not UTF-8 come through lossily, so a paste never brings the host down.
fn clipboard_text() -> Option<String> {
    unsafe {
        let buffer = sdl3::sys::clipboard::SDL_GetClipboardText();
        if buffer.is_null() {
            eprintln!("window: cannot read the clipboard — {}", sdl3::get_error());
            return None;
        }
        let text = std::ffi::CStr::from_ptr(buffer)
            .to_string_lossy()
            .into_owned();
        sdl3::sys::stdinc::SDL_free(buffer.cast::<std::ffi::c_void>());
        (!text.is_empty()).then_some(text)
    }
}

/// Puts text on the system clipboard. `SDL_SetClipboardText` is called directly because the
/// safe wrapper panics on text that carries a nul byte.
fn set_clipboard_text(text: &str) -> Result<(), String> {
    let text =
        std::ffi::CString::new(text).map_err(|_| "the text carries a nul byte".to_owned())?;
    let ok = unsafe { sdl3::sys::clipboard::SDL_SetClipboardText(text.as_ptr()) };
    if ok {
        Ok(())
    } else {
        Err(sdl3::get_error().to_string())
    }
}

/// The text input area SDL wants, from the interface's logical-point rectangles (`[x0, y0, x1,
/// y1]`): `[x, y, width, height]` in window points, and the caret's offset from the box's left
/// edge. SDL's window coordinates are points, the same space egui lays the page out in.
fn ime_area(area: host_ui::ImeArea) -> ([i32; 4], i32) {
    let [x0, y0, x1, y1] = area.rect;
    let x = x0.round() as i32;
    let y = y0.round() as i32;
    let width = ((x1 - x0).round() as i32).max(0);
    let height = ((y1 - y0).round() as i32).max(0);
    let cursor = (area.cursor[0].round() as i32 - x).max(0);
    ([x, y, width, height], cursor)
}

/// The bit the console's pad reports for a button, named the way the keyboard and gamepad
/// bindings name it.
fn console_bit(name: &str) -> Option<u32> {
    Some(match name {
        "a" => 0,
        "b" => 1,
        "select" => 2,
        "start" => 3,
        "right" => 4,
        "left" => 5,
        "up" => 6,
        "down" => 7,
        "r" => 8,
        "l" => 9,
        "x" => 10,
        "y" => 11,
        _ => return None,
    })
}

/// The index one of the circle pad's four directions has in `keyboard_circle`.
fn circle_direction(name: &str) -> Option<usize> {
    Some(match name {
        "up" => 0,
        "down" => 1,
        "left" => 2,
        "right" => 3,
        _ => return None,
    })
}

/// The circle pad the four keys make: opposite keys cancel, and the sum is normalized to the
/// stick's full travel (150), so one key is 150 and a diagonal is 106 on each axis.
fn circle_from_keys(held: [bool; 4]) -> (i16, i16) {
    let [up, down, left, right] = held;
    let x = i32::from(right) - i32::from(left);
    let y = i32::from(up) - i32::from(down);
    if x == 0 && y == 0 {
        return (0, 0);
    }
    let length = ((x * x + y * y) as f32).sqrt();
    let scale = 150.0 / length;
    (
        (x as f32 * scale).round() as i16,
        (y as f32 * scale).round() as i16,
    )
}

fn next_layout(layout: Layout) -> Layout {
    match layout {
        Layout::SideBySide => Layout::Stacked,
        Layout::Stacked => Layout::LargeTop,
        Layout::LargeTop => Layout::LargeBottom,
        Layout::LargeBottom => Layout::TopOnly,
        Layout::TopOnly => Layout::BottomOnly,
        Layout::BottomOnly => Layout::SideBySide,
    }
}

fn next_scale(scale: Scale) -> Scale {
    match scale {
        Scale::Auto => Scale::X1,
        Scale::X1 => Scale::X2,
        Scale::X2 => Scale::X3,
        Scale::X3 => Scale::X4,
        Scale::X4 | Scale::Fit => Scale::Auto,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use host_ui::{Mesh, Texture, Vertex};

    /// The presenter's shape keeps every pixel of the neutral frame: colour bytes go through
    /// untouched (they are already premultiplied sRGB), offsets and clips are copied, and the
    /// index order that gives the triangles their order is kept.
    #[test]
    fn a_neutral_frame_reaches_the_presenter_unchanged() {
        let frame = OverlayFrame {
            textures: vec![Texture {
                id: host_ui::DEFAULT_TEXTURE_ID,
                offset: Some([3, 4]),
                size: [2, 1],
                rgba: vec![10, 20, 30, 40, 50, 60, 70, 80],
                linear: true,
            }],
            meshes: vec![Mesh {
                texture: host_ui::DEFAULT_TEXTURE_ID,
                clip: [1, 2, 30, 40],
                vertices: vec![
                    Vertex {
                        position: [0.0, 0.0],
                        uv: [0.0, 0.0],
                        color: [255, 0, 0, 255],
                    },
                    Vertex {
                        position: [10.0, 0.0],
                        uv: [1.0, 0.0],
                        color: [0, 255, 0, 128],
                    },
                    Vertex {
                        position: [10.0, 10.0],
                        uv: [1.0, 1.0],
                        color: [0, 0, 255, 0],
                    },
                ],
                indices: vec![0, 1, 2],
            }],
            free: vec![host_ui::DEFAULT_TEXTURE_ID],
        };
        let overlay = overlay_from_frame(&frame);
        assert_eq!(overlay.textures.len(), 1);
        let texture = &overlay.textures[0];
        assert_eq!(texture.id, host_ui::DEFAULT_TEXTURE_ID);
        assert_eq!(texture.offset, Some([3, 4]));
        assert_eq!(texture.size, [2, 1]);
        assert_eq!(texture.pixels, frame.textures[0].rgba);
        assert!(texture.linear);
        assert_eq!(overlay.meshes.len(), 1);
        let mesh = &overlay.meshes[0];
        assert_eq!(mesh.texture, host_ui::DEFAULT_TEXTURE_ID);
        assert_eq!(mesh.clip, [1, 2, 30, 40]);
        assert_eq!(mesh.indices, vec![0, 1, 2]);
        assert_eq!(mesh.vertices.len(), 3);
        for (written, read) in mesh.vertices.iter().zip(&frame.meshes[0].vertices) {
            assert_eq!(written.position, read.position);
            assert_eq!(written.uv, read.uv);
            assert_eq!(written.color, read.color);
        }
        assert_eq!(overlay.free, vec![host_ui::DEFAULT_TEXTURE_ID]);
    }

    /// A frame with nothing in it must not make the presenter clear a texture or draw anything.
    #[test]
    fn an_empty_frame_is_an_empty_overlay() {
        let overlay = overlay_from_frame(&OverlayFrame::default());
        assert!(overlay.textures.is_empty());
        assert!(overlay.meshes.is_empty());
        assert!(overlay.free.is_empty());
    }

    /// The four keys turn the circle pad the way a stick at full travel would, and a diagonal
    /// keeps the same travel instead of pushing the stick past its own ring.
    #[test]
    fn a_key_turns_the_circle_pad_the_way_the_stick_does() {
        assert_eq!(circle_from_keys([false; 4]), (0, 0));
        assert_eq!(circle_from_keys([true, false, false, false]), (0, 150));
        assert_eq!(circle_from_keys([false, true, false, false]), (0, -150));
        assert_eq!(circle_from_keys([false, false, true, false]), (-150, 0));
        assert_eq!(circle_from_keys([false, false, false, true]), (150, 0));
        assert_eq!(circle_from_keys([true, false, false, true]), (106, 106));
        // opposite keys cancel, the way the console's own stick ring does
        assert_eq!(circle_from_keys([true, true, false, false]), (0, 0));
        assert_eq!(circle_from_keys([true, true, true, true]), (0, 0));
    }

    /// The keyboard and gamepad bindings both name the console's buttons, so one table of bits
    /// serves both.
    #[test]
    fn a_console_button_names_the_bit_the_title_reads() {
        for (name, bit) in [
            ("a", 0),
            ("b", 1),
            ("select", 2),
            ("start", 3),
            ("right", 4),
            ("left", 5),
            ("up", 6),
            ("down", 7),
            ("r", 8),
            ("l", 9),
            ("x", 10),
            ("y", 11),
        ] {
            assert_eq!(console_bit(name), Some(bit), "{name}");
        }
        assert_eq!(console_bit("nope"), None);
        assert_eq!(circle_direction("up"), Some(0));
        assert_eq!(circle_direction("down"), Some(1));
        assert_eq!(circle_direction("left"), Some(2));
        assert_eq!(circle_direction("right"), Some(3));
        assert_eq!(circle_direction("a"), None);
    }

    /// A rebound key moves over from the button that held it: the table maps one key to one
    /// button, and the page shows the new holder.
    #[test]
    fn rebinding_a_key_takes_it_from_its_last_button() {
        let mut keys = BTreeMap::new();
        keys.insert("a".to_owned(), "L".to_owned());
        keys.insert("b".to_owned(), "K".to_owned());
        rebind_key(&mut keys, "b", "L");
        assert_eq!(keys.get("a"), None, "A gave L up to B");
        assert_eq!(keys.get("b").map(String::as_str), Some("L"));
        // a name SDL does not know is dropped instead of written and warned about later
        rebind_key(&mut keys, "a", "not a key");
        assert_eq!(keys.get("a"), None);
    }

    /// The default gamepad bindings drive the console's bits: the face buttons
    /// by the positions the config maps them to, the rest straight across. The config decides
    /// which SDL button reports which console bit.
    #[test]
    fn the_config_binds_each_gamepad_button_to_a_console_bit() {
        let defaults = crate::config::GamepadConfig::default();
        let bindings: Vec<_> = pad_bindings(&defaults.buttons).collect();
        assert_eq!(bindings.len(), 12);
        for (button, bit) in [
            (Button::East, 0),
            (Button::South, 1),
            (Button::Back, 2),
            (Button::Start, 3),
            (Button::DPadRight, 4),
            (Button::DPadLeft, 5),
            (Button::DPadUp, 6),
            (Button::DPadDown, 7),
            (Button::RightShoulder, 8),
            (Button::LeftShoulder, 9),
            (Button::North, 10),
            (Button::West, 11),
        ] {
            assert!(bindings.contains(&(button, bit)), "{button:?} -> {bit}");
        }

        // a table that names other SDL buttons moves the console bits with it; entries that do
        // not resolve are left out instead of panicking
        let mut swapped = BTreeMap::new();
        swapped.insert("a".to_owned(), "South".to_owned());
        swapped.insert("b".to_owned(), "East".to_owned());
        swapped.insert("x".to_owned(), "DPadUp".to_owned());
        swapped.insert("y".to_owned(), "Guide".to_owned());
        swapped.insert("l".to_owned(), "NotAButton".to_owned());
        swapped.insert("nope".to_owned(), "Start".to_owned());
        assert_eq!(
            pad_bindings(&swapped).collect::<Vec<_>>(),
            vec![
                (Button::South, 0),
                (Button::East, 1),
                (Button::DPadUp, 10),
                (Button::Guide, 11),
            ]
        );
    }

    /// A rebound gamepad button moves over from the console button that held it: one SDL button
    /// drives one console button, and a name SDL does not know is dropped.
    #[test]
    fn rebinding_a_pad_button_takes_it_from_its_last_console_button() {
        let mut buttons = BTreeMap::new();
        buttons.insert("a".to_owned(), "East".to_owned());
        buttons.insert("b".to_owned(), "South".to_owned());
        rebind_pad(&mut buttons, "b", "East");
        assert_eq!(buttons.get("a"), None, "a gave East up to b");
        assert_eq!(buttons.get("b").map(String::as_str), Some("East"));
        rebind_pad(&mut buttons, "a", "NotAButton");
        assert_eq!(buttons.get("a"), None);
    }

    /// SDL wants the text input area in window points, with the caret offset counted from the
    /// box's left edge; the interface hands it logical-point corners.
    #[test]
    fn the_ime_area_counts_the_caret_from_the_box() {
        let area = host_ui::ImeArea {
            rect: [10.4, 20.6, 210.0, 52.2],
            cursor: [12.0, 24.0, 13.0, 48.0],
        };
        assert_eq!(ime_area(area), ([10, 21, 200, 32], 2));
        // a caret left of the box cannot pull the offset negative
        let early = host_ui::ImeArea {
            rect: [10.4, 20.6, 210.0, 52.2],
            cursor: [5.0, 24.0, 6.0, 48.0],
        };
        assert_eq!(ime_area(early), ([10, 21, 200, 32], 0));
    }

    #[test]
    fn variable_fps_and_target_fps_round_trip_through_the_video_page() {
        let mut config = Config::default();
        let mut settings = settings_from_config(&config);
        assert!(!settings.variable_fps);
        assert_eq!(settings.target_fps, 60);
        settings.variable_fps = true;
        settings.target_fps = 90;
        apply_ui_settings(&mut config, &settings);
        assert!(config.video.variable_fps);
        assert_eq!(config.video.target_fps, 90);
        let read_back = settings_from_config(&config);
        assert!(read_back.variable_fps);
        assert_eq!(read_back.target_fps, 90);
        // a number the page does not offer falls back to 60 on the way in and out
        config.video.target_fps = 75;
        assert_eq!(settings_from_config(&config).target_fps, 60);
        let mut odd = settings_from_config(&config);
        odd.target_fps = 144;
        apply_ui_settings(&mut config, &odd);
        assert_eq!(config.video.target_fps, 60);
        apply_ui_settings(&mut config, &UiSettings::default());
        assert!(!config.video.variable_fps);
        assert_eq!(config.video.target_fps, 60);
    }

    #[test]
    fn the_interface_language_round_trips_through_the_page() {
        let mut config = Config::default();
        assert_eq!(config.ui.language, "");
        let mut settings = settings_from_config(&config);
        assert_eq!(settings.language, "");
        settings.language = " ja ".to_owned();
        apply_ui_settings(&mut config, &settings);
        assert_eq!(config.ui.language, "ja");
        assert_eq!(settings_from_config(&config).language, "ja");
        apply_ui_settings(&mut config, &UiSettings::default());
        assert_eq!(config.ui.language, "");
    }

    #[test]
    fn resetting_the_page_keeps_the_interface_language_and_hidden_fields() {
        let mut config = Config::default();
        config.ui.language = "ja".to_owned();
        config.window.x = Some(120);
        config.audio.mute = true;
        reset_ui_settings(&mut config);
        assert_eq!(config.ui.language, "ja");
        assert_eq!(config.window.x, Some(120));
        assert!(!config.audio.mute);
    }

    #[test]
    fn language_files_sit_beside_the_config_file() {
        assert_eq!(languages_dir(None), None);
        assert_eq!(
            languages_dir(Some(Path::new("config.toml"))),
            Some(PathBuf::from("languages"))
        );
        assert_eq!(
            languages_dir(Some(Path::new("/etc/mirai/config.toml"))),
            Some(PathBuf::from("/etc/mirai/languages"))
        );
    }

    /// The page's rounded numbers are kept inside the ranges the config clamps to, and resetting
    /// the page leaves the fields it does not show alone.
    #[test]
    fn applying_the_pages_settings_clamps_numbers_and_keeps_hidden_fields() {
        let mut config = Config::default();
        config.window.x = Some(120);
        config.window.y = Some(-40);
        config.window.top.monitor = 2;
        let settings = UiSettings {
            audio_buffer_frames: 0,
            audio_volume: 4.0,
            gamepad_deadzone: 0.9,
            gamepad_trigger_threshold: -5,
            motion_sensitivity: 9.0,
            render_scale: 99,
            audio_device: "Headphones".to_owned(),
            ..UiSettings::default()
        };
        apply_ui_settings(&mut config, &settings);
        assert_eq!(config.audio.buffer_frames, 1);
        assert_eq!(config.audio.volume, 1.0);
        assert_eq!(config.input.gamepad.deadzone, 0.5);
        assert_eq!(config.input.gamepad.trigger_threshold, 0);
        assert_eq!(config.input.motion.sensitivity, 3.0);
        assert_eq!(config.video.render_scale, 8);
        assert_eq!(config.window.x, Some(120));
        assert_eq!(config.window.y, Some(-40));
        assert_eq!(config.window.top.monitor, 2);
        assert_eq!(config.audio.device.as_deref(), Some("Headphones"));

        // the page's Reset hands in the interface defaults; the hidden fields still survive
        apply_ui_settings(&mut config, &UiSettings::default());
        assert_eq!(config.window.mode, Mode::Single);
        assert_eq!(config.window.layout, Layout::SideBySide);
        assert_eq!(config.audio.volume, 1.0);
        assert_eq!(config.window.x, Some(120));
        assert_eq!(config.window.top.monitor, 2);
        assert_eq!(config.audio.device, None);
    }

    /// Putting text with a nul byte on the clipboard is refused before SDL is asked, instead of
    /// panicking inside the safe wrapper.
    #[test]
    fn clipboard_text_with_a_nul_byte_is_refused() {
        assert_eq!(
            set_clipboard_text("before\0after"),
            Err("the text carries a nul byte".to_owned())
        );
    }

    /// The page's box shows while a keyboard is open, hides once it was answered, and comes
    /// back for the next keyboard.
    #[test]
    fn the_box_hides_after_it_is_answered_until_the_keyboard_closes() {
        let mut dismissed = false;
        assert_eq!(
            typing_caption(Some("Mirai"), &mut dismissed),
            Some("Mirai".to_owned())
        );
        dismissed = true;
        assert_eq!(typing_caption(Some("Mirai"), &mut dismissed), None);
        // the keyboard closed, so a new one gets its box again
        assert_eq!(typing_caption(None, &mut dismissed), None);
        assert!(!dismissed);
        assert_eq!(
            typing_caption(Some(""), &mut dismissed),
            Some(String::new())
        );
    }

    /// In dual-screen mode the page follows a click or touch on either window at once. SDL
    /// still reporting the window it reported before that click must not pull the page
    /// back to it; only a changed SDL answer does.
    #[test]
    fn the_page_follows_a_pointer_across_the_two_screens() {
        let mut view = 0;
        let mut last_sdl = Some(10);
        // the first report names the top window and changes nothing
        follow_sdl_focus(&mut view, &mut last_sdl, Some(10), Some(0));
        assert_eq!(view, 0);
        // the pointer presses the bottom window while SDL still names the top one
        follow_pointer_focus(&mut view, &mut last_sdl, 1, Some(10));
        assert_eq!(view, 1);
        assert_eq!(last_sdl, Some(10));
        // the same SDL answer is repeated: the page stays on the screen that was pressed
        follow_sdl_focus(&mut view, &mut last_sdl, Some(10), Some(0));
        assert_eq!(view, 1);
        // SDL agrees the focus moved to the bottom window: the page stays there
        follow_sdl_focus(&mut view, &mut last_sdl, Some(20), Some(1));
        assert_eq!(view, 1);
        assert_eq!(last_sdl, Some(20));
        // the keyboard focus really returns to the top window: the page follows it
        follow_sdl_focus(&mut view, &mut last_sdl, Some(10), Some(0));
        assert_eq!(view, 0);
    }

    /// The first SDL focus report after startup moves the page to that window, and a report
    /// that names no window leaves it where it was.
    #[test]
    fn the_first_sdl_focus_report_moves_the_page() {
        let mut view = 0;
        let mut last_sdl = None;
        follow_sdl_focus(&mut view, &mut last_sdl, None, None);
        assert_eq!(view, 0);
        assert_eq!(last_sdl, None);
        follow_sdl_focus(&mut view, &mut last_sdl, Some(20), Some(1));
        assert_eq!(view, 1);
        assert_eq!(last_sdl, Some(20));
        follow_sdl_focus(&mut view, &mut last_sdl, None, None);
        assert_eq!(view, 1);
        assert_eq!(last_sdl, None);
    }
}
