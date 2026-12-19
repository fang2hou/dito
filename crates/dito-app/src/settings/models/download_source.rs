//! Where Hugging Face model files are downloaded from (`design:settings/local-models/download-source`).

use dito_core::config::{DEFAULT_HF_ENDPOINT, HfEndpoint};
use dito_core::i18n::Tr;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::page::ModelsPage;
use crate::services;
use crate::settings::Ctx;
use crate::ui::{self, BtnKind, InputEvent, InputState, cbk, cbk_idx, text};

const PLACEHOLDER: &str = "https://hf-mirror.com";
pub(super) const HUGGING_FACE: &str = "Hugging Face";

pub(super) struct DownloadSourceForm {
    pub(super) input: Entity<InputState>,
    /// Custom stays chosen while the field is empty or invalid; only the saved endpoint decides where files come from.
    pub(super) custom: bool,
}

/// What the typed text means for the saved setting: `None` when it cannot be saved, so the last valid source stays.
fn typed_endpoint(text: &str) -> Option<Option<HfEndpoint>> {
    if text.trim().is_empty() {
        return Some(None);
    }
    HfEndpoint::parse(text).ok().map(|endpoint| (!endpoint.is_default()).then_some(endpoint))
}

/// The host after the title: the saved endpoint's, or Hugging Face's.
fn endpoint_host(endpoint: Option<&HfEndpoint>) -> &str {
    endpoint.map_or_else(|| DEFAULT_HF_ENDPOINT.trim_start_matches("https://"), HfEndpoint::host)
}

impl DownloadSourceForm {
    pub(super) fn new(endpoint: Option<&HfEndpoint>, window: &mut Window, cx: &mut Context<ModelsPage>) -> Self {
        let input = ui::new_input(window, cx, false);
        let saved = endpoint.filter(|endpoint| !endpoint.is_default());
        let value = saved.map(|endpoint| endpoint.as_str().to_owned()).unwrap_or_default();
        input.update(cx, |input, cx| {
            input.set_value(value, window, cx);
            input.set_placeholder(PLACEHOLDER, window, cx);
        });
        cx.subscribe_in(&input, window, |this: &mut ModelsPage, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                this.download_source_edited(cx);
            }
        })
        .detach();
        Self { input, custom: saved.is_some() }
    }

    fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }
}

impl ModelsPage {
    fn save_endpoint(&mut self, endpoint: Option<HfEndpoint>) -> bool {
        if self.st.cfg.get().hf_endpoint == endpoint {
            return true;
        }
        let saved = services::try_save_config(&self.st, |cfg| cfg.hf_endpoint = endpoint).is_ok();
        self.note_save(saved);
        saved
    }

    fn download_source_edited(&mut self, cx: &mut Context<Self>) {
        if let Some(endpoint) = typed_endpoint(&self.download_source.text(cx)) {
            self.save_endpoint(endpoint);
        }
        cx.notify();
    }

    /// Hugging Face hides the field and keeps its text; choosing Custom again uses that text if it is valid. A failed
    /// save leaves the switch where it was, so it keeps matching the source in use.
    fn choose_download_source(&mut self, custom: bool, cx: &mut Context<Self>) {
        let endpoint = if custom { typed_endpoint(&self.download_source.text(cx)) } else { Some(None) };
        if endpoint.is_none_or(|endpoint| self.save_endpoint(endpoint)) {
            self.download_source.custom = custom;
        }
        cx.notify();
    }

    fn restore_download_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.save_endpoint(None) {
            self.download_source.input.update(cx, |input, cx| input.set_value("", window, cx));
            self.download_source.custom = false;
        }
        cx.notify();
    }

    pub(super) fn download_source_card(&self, c: &Ctx, cx: &mut Context<Self>) -> Div {
        let p = &c.p;
        let form = &self.download_source;
        let typed = form.text(cx);
        let invalid = typed_endpoint(&typed).is_none();
        let endpoint = self.st.cfg.get().hf_endpoint.clone();
        let head = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.))
                            .flex()
                            .items_baseline()
                            .gap(px(8.))
                            .child(text(c.t(Tr::ModelsDownloadSource), 14., FontWeight::BOLD, p.text).flex_none())
                            .child(
                                text(endpoint_host(endpoint.as_ref()).to_owned(), 14., FontWeight::NORMAL, p.muted)
                                    .min_w(px(0.))
                                    .truncate(),
                            ),
                    )
                    .child(ui::muted12(p, c.t(Tr::ModelsDownloadSourceDesc))),
            )
            .child(ui::seg(
                "download-source",
                p,
                &[HUGGING_FACE.into(), c.t(Tr::ModelsDownloadSourceCustom)],
                usize::from(form.custom),
                cbk_idx(cx, |this: &mut Self, i, _, cx| this.choose_download_source(i == 1, cx)),
            ));
        let card = ui::card(p).px(px(26.)).py(px(18.)).gap(px(14.)).child(head);
        if !form.custom {
            return card;
        }
        let field_row = div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(ui::text_input(p, &form.input, None).form().invalid(invalid))
            .when(!typed.is_empty(), |row| {
                row.child(ui::button(
                    "download-source-restore",
                    p,
                    &c.t(Tr::GeneralRestoreDefault),
                    BtnKind::Secondary,
                    None,
                    cbk(cx, |this: &mut Self, window, cx| this.restore_download_source(window, cx)),
                ))
            });
        let below = if invalid {
            text(c.t(Tr::ModelsDownloadSourceInvalid), 12., FontWeight::NORMAL, p.danger)
        } else {
            ui::muted12(p, c.t(Tr::ModelsDownloadSourceHint))
        };
        card.child(field_row).child(below)
    }
}

#[cfg(test)]
mod tests {
    use dito_core::config::HfEndpoint;

    use super::{endpoint_host, typed_endpoint};

    #[test]
    fn typed_text_saves_only_a_valid_source() {
        let mirror = HfEndpoint::parse("https://hf-mirror.com").unwrap();
        assert_eq!(typed_endpoint("https://hf-mirror.com/"), Some(Some(mirror)));
        assert_eq!(typed_endpoint("  "), Some(None), "an empty field is the default");
        assert_eq!(typed_endpoint("https://huggingface.co"), Some(None));
        assert_eq!(typed_endpoint("http://hf-mirror.com"), None);
        assert_eq!(typed_endpoint("hf-mirror.com"), None);
    }

    #[test]
    fn host_drops_scheme_and_path() {
        assert_eq!(endpoint_host(None), "huggingface.co");
        let endpoint = HfEndpoint::parse("https://mirror.example.com:8443/hf").unwrap();
        assert_eq!(endpoint_host(Some(&endpoint)), "mirror.example.com:8443");
    }
}
