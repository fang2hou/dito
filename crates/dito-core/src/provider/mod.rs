//! Speech recognition and polish engines behind two small traits.

pub mod bedrock;
pub mod configured_asr;
mod dropped_connection;
pub mod mock;
mod model_capabilities;
pub mod openai;
mod preconnect;
mod reason;
mod router;
mod test_outcome;
mod text_model;
mod timeout;
mod transcriber;

pub use model_capabilities::{TextModelCapabilities, ThinkingCapabilities, ThinkingLevel};
pub(crate) use preconnect::{PRECONNECT_TIMEOUT, host_root, preconnect, redirects_except_for_preconnect};
pub use router::Router;
pub use test_outcome::{TestOutcome, test_text_model, test_transcriber, test_transcriber_with_language};
pub use text_model::{
    ChatCancel, ChatDelta, ChatMessage, ChatRequest, ChatRole, Example, TextModel, TextRequest, Thinking,
};
pub(crate) use timeout::{CONNECT_TIMEOUT, default_timeout, next_stream_item};
pub use transcriber::{AsrRequest, Transcriber, Transcript};
