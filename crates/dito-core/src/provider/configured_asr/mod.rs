//! User-configurable synchronous ASR requests. Secrets are supplied at runtime only.

mod engine;
mod spec;
mod template;
mod text_service;
mod validate;

pub use crate::config::CloudAsrConfigurations;
pub use engine::ConfiguredAsr;
pub use spec::configuration_spec;
pub use text_service::{same_server, text_base_url};
pub use validate::{ValidationError, ValidationReason, validate};
