use std::path::{Path, PathBuf};

/// Debug builds never read or write the installed app's data.
const APP_NAME: &str = if cfg!(debug_assertions) { "Dito-dev" } else { "Dito" };

pub fn data_dir() -> PathBuf {
    directories::ProjectDirs::from("com", "fang2hou", APP_NAME)
        .map(|dirs| dirs.data_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from(".dito"))
}

/// A directory of its own, so that it can be closed to other accounts without touching the rest of the data.
pub fn socket_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("agent")
}

pub fn socket_path(data_dir: &Path) -> PathBuf {
    socket_dir(data_dir).join("agent.sock")
}
