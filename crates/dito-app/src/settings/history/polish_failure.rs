//! What a row says when its text could not be polished (`design:settings/history/not-polished`).

use dito_core::error::ErrorKind;
use dito_core::i18n::{Lang, Tr, fmt};

use crate::ui;

/// The reason shown for a failure of `engine`, an engine label as history rows keep it. Only these texts reach the
/// row: the provider's own words can quote the dictation or carry a key.
pub(super) fn reason(kind: ErrorKind, engine: Option<&str>) -> Option<Tr> {
    match kind {
        ErrorKind::Network
        | ErrorKind::Auth
        | ErrorKind::Timeout
        | ErrorKind::RateLimit
        | ErrorKind::ModelNotFound
        | ErrorKind::BadResponse => Some(ui::error_message(kind)),
        ErrorKind::Unavailable => unavailable(engine?),
        ErrorKind::NoSpeech | ErrorKind::Mic | ErrorKind::Other => None,
    }
}

/// A cloud configuration is unavailable when it is incomplete, which its label shows for the model only.
fn unavailable(engine: &str) -> Option<Tr> {
    match engine.split_once(':')? {
        ("local", _) => Some(Tr::HistoryReasonModelNotReady),
        (_, model) if model.trim().is_empty() => Some(Tr::ErrorsModelNotFound),
        _ => None,
    }
}

pub(super) fn line(lang: Lang, message: Tr, reason: Option<Tr>) -> String {
    match reason {
        Some(reason) => fmt::history_with_reason(
            lang,
            fmt::HistoryWithReason { message: lang.tr(message), reason: lang.tr(reason) },
        ),
        None => lang.tr(message).to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unavailable_engine_is_explained_by_what_its_label_says() {
        let of = |engine| reason(ErrorKind::Unavailable, engine);
        assert_eq!(of(Some("local:some-model")), Some(Tr::HistoryReasonModelNotReady));
        assert_eq!(of(Some("bedrock:")), Some(Tr::ErrorsModelNotFound), "no model id is set");
        assert_eq!(of(Some("compat:some-model")), None, "the address is missing, not the model");
        assert_eq!(of(None), None, "a row from before labels were recorded");
    }
}
