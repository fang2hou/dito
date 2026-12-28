//! Dito's UI kit facade plus the app-bound controls.

mod format;
mod prompt_text;
mod setting_text;
mod tag;
mod test_state;
#[path = "../typefaces.rs"]
mod typefaces;

pub use dito_ui::*;
pub use format::{
    download_error, error_line, error_message, error_summary, fmt_bytes, fmt_eta, history_target_label, joined,
    model_failed,
};
pub use prompt_text::prompt_name;
pub use setting_text::{setting_label, setting_value};
pub use tag::tag;
pub use test_state::{ErrorPlacement, TestState, test_status, test_summary};
pub use typefaces::{set_ui_language, startup_options};
