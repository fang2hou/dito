use std::ops::Range;

use dito_core::agents::ScreenLock;
use dito_core::config::InsertMethod;
use dito_core::controller::{CorrectionSource, Delivery, InsertedSpan, Sink};
use dito_core::i18n::Lang;
use dito_core::wordbook_learn::Linguist;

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
}

impl Linguist for NoCorrections {
    fn reading(&self, _: &str, _: Option<Lang>) -> Option<String> {
        None
    }

    fn person_name(&self, _: &str, _: &Range<usize>, _: Option<Lang>) -> Option<Range<usize>> {
        None
    }

    fn is_ordinary(&self, _: &str, _: Option<Lang>) -> bool {
        false
    }

    fn is_dictionary_word(&self, _: &str) -> bool {
        false
    }
}

/// Goes with `--mock`: an automated run shows confirmation cards on a locked Mac too.
pub struct UnlockedScreen;

impl ScreenLock for UnlockedScreen {
    fn locked(&self) -> bool {
        false
    }
}
