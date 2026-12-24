//! User-configurable synchronous ASR requests. Secrets are supplied at runtime only.

mod engine;
mod reason;
mod spec;
mod template;
mod validate;

pub use crate::config::CloudAsrConfigurations;
pub use engine::ConfiguredAsr;
pub use spec::configuration_spec;
pub use validate::{ValidationError, ValidationReason, validate};
