//! What Dito and the `dito` command agree on (ADR-0017): where the socket is, which tools agents have and the types
//! they exchange. It stays small, because the command is started for every call.

mod paths;
mod rights;
mod status;
mod tools;

pub use paths::{data_dir, socket_dir, socket_path};
pub use rights::{Right, Rights};
pub use status::{Dictation, Meeting, Model, Permission, Permissions, Status};
pub use tools::{AgentTool, server_config, tool_list};
