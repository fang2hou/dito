use dito_core::agents::PromptName;
use dito_core::i18n::{Lang, Tr, fmt};

/// A prompt and its language, in the words of the Prompts page.
pub fn prompt_name(lang: Lang, prompt: &PromptName) -> String {
    let name = match (&prompt.app, &prompt.id.target) {
        (Some(app), _) => app,
        (None, Some(_)) => lang.tr(Tr::PromptsOther),
        (None, None) => lang.tr(Tr::PromptsBase),
    };
    fmt::text_with_detail(lang, fmt::TextWithDetail { text: name, detail: prompt.id.language.name(lang) })
}
