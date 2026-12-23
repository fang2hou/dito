use gpui_kit::App;

use super::{assets, motion, typography};
use crate::{FontFile, UiFonts};

pub struct Options {
    pub fonts: UiFonts,
    /// The font files of the families in `fonts` that neither the kit's Outfit nor macOS provides, for example
    /// [`crate::mplus_1p`] or files of the host.
    pub font_files: Vec<FontFile>,
    /// Reads the system's Reduce Motion setting. The kit asks again whenever it draws something that moves.
    pub reduce_motion: fn() -> bool,
}

/// Call it once, on the main thread and before the first window.
pub fn init(cx: &mut App, options: Options) {
    gpui_kit::init(cx);
    cx.text_system().add_fonts([assets::outfit(), options.font_files].concat()).expect("bundled fonts");
    motion::install_reduce_motion_source(options.reduce_motion);
    typography::init_text_system(cx);
    typography::set_ui_fonts(options.fonts);
}
