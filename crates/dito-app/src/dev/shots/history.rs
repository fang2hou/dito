use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use dito_core::config::{Appearance, DisplayLanguage, EngineLabels};
use dito_core::prompts::AppTarget;
use dito_core::store::{HistoryKind, NewHistory, StepMillis};
use gpui_kit::*;

use super::capture::{page_shot, resize_settings_window, theme_tag};
use super::input::on_settings_window;
use crate::services;
use crate::settings::{self, Page};
use crate::state::AppState;

const ORIGINAL: &str = "えっと、修正した提案書は、あの、月曜日にお送りします。";
const POLISHED: &str = "ありがとうございます。修正した提案書は月曜日にお送りします。";

fn dictation(age: i64, polished: Option<&str>, error: Option<&str>) -> NewHistory {
    NewHistory {
        ts: crate::timefmt::now() - age,
        kind: HistoryKind::Dictation,
        style: AppTarget::General,
        app: "Notes".into(),
        lang: "ja".into(),
        duration_ms: 5_000,
        raw: ORIGINAL.into(),
        polished: polished.map(Into::into),
        error: error.map(Into::into),
        audio_path: None,
        engines: EngineLabels { asr: None, polish: Some("local:sample-chat".into()) },
        timings: StepMillis::default(),
        source: None,
        command: None,
    }
}

/// The rows of `design:settings/history/not-polished`, driven through the mock server. Opt-in:
/// `DITO_SHOTS_ONLY=notpolished`.
pub async fn not_polished_shots(st: &Arc<AppState>, dir: &Path, cx: &mut AsyncApp) {
    let original = st.cfg.get();
    let add = |entry: NewHistory| st.store.add_history(&entry).expect("add a dictation");
    add(dictation(5, None, Some("Unavailable: not downloaded")));
    add(dictation(4, None, Some("Other: HTTP 500: never shown")));
    let failing = add(dictation(3, Some(POLISHED), None));
    let running = add(dictation(2, Some(POLISHED), None));
    add(dictation(1, None, Some("Network: refused")));
    let server = st._mock_server.as_ref().expect("the screenshots run on the mock server");
    let polish_again = |cx: &mut AsyncApp, id| {
        on_settings_window(cx, |_, cx, view| view.update(cx, |view, cx| view.preview_polish_again(id, cx)));
    };
    cx.update(|cx| {
        settings::open(st.clone(), Page::History, cx);
        resize_settings_window(cx, 1120., 860.);
    });
    server.behavior(|b| b.fail_status = Some(504));
    polish_again(cx, failing);
    cx.background_executor().timer(Duration::from_millis(1500)).await;
    server.behavior(|b| (b.fail_status, b.latency) = (None, Duration::from_secs(600)));
    polish_again(cx, running);
    for (language, tag) in [
        (DisplayLanguage::Ja, "ja"),
        (DisplayLanguage::En, "en"),
        (DisplayLanguage::Fr, "fr"),
        (DisplayLanguage::Mn, "mn"),
    ] {
        for appearance in [Appearance::Light, Appearance::Dark] {
            services::save_config(st, |c| {
                c.general.appearance = appearance;
                c.general.display_language = language;
            });
            page_shot(cx, dir, &format!("history-not-polished-{tag}-{}.png", theme_tag(appearance))).await;
        }
    }
    services::save_config(st, |c| *c = (*original).clone());
}
