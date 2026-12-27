//! The host's settings interface: an egui context in, a neutral frame of triangles and textures
//! out.
//!
//! Nothing here knows about SDL or about the GPU. The host feeds input events and the current
//! settings in, and gets back a [`Output`]: an [`OverlayFrame`] in physical pixels plus the
//! [`Action`]s the user asked for. The host turns that frame into whatever its renderer wants.
//!
//! ```no_run
//! let mut ui = host_ui::Ui::new();
//! let mut model = host_ui::Model::default();
//! model.open = true;
//! let output = ui.frame(
//!     host_ui::FrameInput { events: &[], size_px: [1280, 720], ppp: 1.0, time: 0.0 },
//!     &mut model,
//! );
//! assert!(!output.frame.meshes.is_empty());
//! ```

mod frame;
mod input;
mod lang;
mod model;
mod panels;
mod render;
mod ui;

pub use frame::{Mesh, OverlayFrame, Texture, Vertex, DEFAULT_TEXTURE_ID};
pub use input::{FrameInput, InputEvent};
pub use lang::{Language, LanguageChoice, Languages};
pub use model::{
    About, Action, Cursor, Diagnostics, Filter, Hud, ImeArea, KeyTable, Launcher, Layout, Mode,
    Model, Output, PostCommand, Scale, Settings, SettingsGroup, Typing, CIRCLE_ORDER, KEY_ORDER,
};
pub use ui::Ui;
