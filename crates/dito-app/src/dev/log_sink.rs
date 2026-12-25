use dito_core::config::InsertMethod;
use dito_core::controller::{CorrectionSource, Delivery, InsertedSpan, Sink};
use dito_core::i18n::Lang;

pub struct LogSink;

impl Sink for LogSink {
    fn deliver(&self, text: &str, _: InsertMethod) -> Delivery {
        tracing::info!("would insert: {text}");
        Delivery::Inserted
    }

    fn copy(&self, text: &str) -> Delivery {
        tracing::info!("would copy: {text}");
        Delivery::Copied
    }
}

/// Goes with [`LogSink`]: no field holds the text, so there is nothing to read again.
pub struct NoCorrections;

impl CorrectionSource for NoCorrections {
    fn mark(&self, _: &str) -> Option<Box<dyn InsertedSpan>> {
        None
    }

    fn reading(&self, _: &str, _: Option<Lang>) -> Option<String> {
        None
    }
}
