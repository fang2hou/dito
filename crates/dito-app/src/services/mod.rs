//! App-level operations on shared state. The re-exports below are the whole public surface: views call
//! `services::<fn>`, never the submodules.

mod agents;
mod chat_model;
mod compare_asr;
mod connection;
mod find_words;
mod history;
mod local_api;
mod local_models;
mod meeting_notes;
mod own_window_sink;
mod queries;
mod recording_needs;
mod save_config;
mod store_secret;
mod updater;
mod watch_config;

pub use agents::MacPermissions;
pub use chat_model::{
    ChatModelKeeper, ModelFacts, chat_left, chat_model_facts, chat_model_is_local, chat_model_label, chat_opened,
    chat_thinking_choice, follow_chat_model, warm_on_demand,
};
pub use compare_asr::{Heard, compare_transcribe};
pub use connection::{test_asr_draft, test_cloud_speech, test_connection, test_text_draft, try_polish};
pub use find_words::{WordSearchError, find_words};
pub use history::{delete_history_entry, history_entry, polish_again, transcribe_again};
pub use local_api::InstalledCatalog;
pub use local_models::follow_local_models;
pub use meeting_notes::{ChatModelWatch, cloud_chat_model, follow_meeting_notes, meeting_notes_deps};
pub use own_window_sink::{OwnWindowInserts, own_window_sink, serve_own_window_inserts};
pub use queries::{
    StatsSnapshot, SuggestedWord, WordbookWords, aws_profiles, chars_since, history_list, stats_snapshot,
    wordbook_words,
};
pub use recording_needs::{MacRecordingNeeds, permission_answer};
pub use save_config::{save_config, try_save_config};
pub use store_secret::{copy_secret, try_store_secret};
pub use updater::{UpdateSnapshot, UpdaterService};
pub use watch_config::watch_config;
