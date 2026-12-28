//! The Tools window: the same shell as Settings with the meeting tools in its sidebar.

pub(crate) mod agents;
pub(crate) mod chat;
pub(crate) mod local_api;
mod service_page;
mod shell;
pub(crate) mod transcription;
mod window;

#[cfg(feature = "screenshots")]
pub(crate) use local_api::LocalApiPose;
#[cfg(feature = "screenshots")]
pub use shell::Tools;
#[cfg(feature = "screenshots")]
pub(crate) use shell::ToolsPage;
pub use window::handle;
pub use window::{is_open, open, open_recording};
#[cfg(feature = "screenshots")]
pub use window::{page_motion, shell_motion};

pub(crate) use window::bring_to_front;
