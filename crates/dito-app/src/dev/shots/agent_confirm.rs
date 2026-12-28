//! The confirmation card (`design:hud/agent-confirm`). Opt-in: `DITO_SHOTS_ONLY=agentconfirm`, where
//! `DITO_HUD_CASES=paste` renders only the cases whose name starts with it.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dito_core::agents::{Card, Consequence, Phase, Setting, SettingChange};
use dito_core::config::{Appearance, DisplayLanguage, RecordMode};
use dito_core::controller::{ErrorAction, HudState};
use dito_core::error::ErrorKind;
use gpui_kit::*;
use serde_json::{Value, json};

use super::capture::{
    BACKDROP_DARK, BACKDROP_LIGHT, close_window, hud_view, open_card_window, over_backdrop, render, save, theme_tag,
};
use crate::hud::{HudView, PreviewHover};
use crate::services;
use crate::state::AppState;

const FULL_ROOM: f32 = 600.;
const LOW_ROOM: f32 = 360.;
const LOWEST_ROOM: f32 = 328.;

struct Case {
    name: &'static str,
    agent: &'static str,
    changes: Vec<SettingChange>,
    consequences: Vec<Consequence>,
    seconds_left: u64,
    room: f32,
    state: HudState,
    hover: PreviewHover,
    outcome: Option<Phase>,
}

fn change(setting: Setting, old: Value, new: Value) -> SettingChange {
    SettingChange { setting, old, new }
}

fn cases() -> Vec<Case> {
    let host = || "eastus2-long-resource-name.openai.azure.com".to_owned();
    let paste = || Case {
        name: "paste",
        agent: "claude-code",
        changes: vec![change(Setting::InsertMethod, json!("key_input"), json!("paste"))],
        consequences: vec![Consequence::PassesClipboard],
        seconds_left: 45,
        room: FULL_ROOM,
        state: HudState::Hidden,
        hover: PreviewHover::Away,
        outcome: None,
    };
    let polish = || Case {
        name: "polish",
        changes: vec![
            change(Setting::Polish, json!(false), json!(true)),
            change(Setting::WordbookForPolish, json!(false), json!(true)),
            change(Setting::AutoTitle, json!(false), json!(true)),
        ],
        consequences: vec![
            Consequence::SendsTextAndCursorText { host: host() },
            Consequence::SendsWords { host: host() },
            Consequence::SendsMeetings { host: host() },
        ],
        seconds_left: 30,
        ..paste()
    };
    let checks = Case {
        name: "checks",
        changes: vec![
            change(Setting::ConfirmBeforeReplace, json!(true), json!(false)),
            change(Setting::AutoCheckUpdates, json!(true), json!(false)),
            change(Setting::HudLanguages, json!(["ja", "en", "zh"]), json!(["auto", "ja", "en"])),
        ],
        consequences: vec![Consequence::DropsReplaceCheck, Consequence::DropsUpdateCheck],
        seconds_left: 20,
        ..paste()
    };
    let toggle = HudState::Listening { mode: RecordMode::Toggle };
    let error = HudState::Error { kind: ErrorKind::Mic, detail: String::new(), action: ErrorAction::OpenSettings };
    vec![
        polish(),
        checks,
        Case {
            name: "suggestions",
            changes: vec![change(Setting::WordbookSuggestions, json!(false), json!(true))],
            consequences: vec![Consequence::ReadsBack],
            ..paste()
        },
        Case { name: "nearly-over", seconds_left: 5, ..paste() },
        Case { name: "scrolls", room: LOW_ROOM, ..polish() },
        Case { name: "lowest", room: LOWEST_ROOM, ..polish() },
        Case { name: "unnamed", agent: "", ..paste() },
        Case { name: "dictation", state: toggle.clone(), ..paste() },
        Case { name: "stop", state: HudState::Transcribing, hover: PreviewHover::Zone, ..paste() },
        Case { name: "language-row", state: toggle, hover: PreviewHover::Zone, ..paste() },
        Case { name: "error", state: error, hover: PreviewHover::Action, ..paste() },
        Case { name: "changed", outcome: Some(Phase::Changed), ..paste() },
        Case { name: "not-saved", outcome: Some(Phase::NotSaved), ..paste() },
        paste(),
    ]
}

pub async fn run(st: &Arc<AppState>, dir: &Path, cx: &mut AsyncApp) {
    let before = st.cfg.get();
    let only = std::env::var("DITO_HUD_CASES").ok();
    let languages = [
        ("ja", DisplayLanguage::Ja),
        ("en", DisplayLanguage::En),
        ("zh", DisplayLanguage::Zh),
        ("zh-hant", DisplayLanguage::ZhHant),
        ("ko", DisplayLanguage::Ko),
        ("mn", DisplayLanguage::Mn),
        ("fr", DisplayLanguage::Fr),
    ];
    for (tag, language) in languages {
        for (appearance, backdrop) in [(Appearance::Light, BACKDROP_LIGHT), (Appearance::Dark, BACKDROP_DARK)] {
            services::save_config(st, |c| {
                c.general.hud_appearance = appearance;
                c.general.display_language = language;
            });
            for case in cases().into_iter().filter(|c| only.as_deref().is_none_or(|p| c.name.starts_with(p))) {
                let card = Card {
                    id: 1,
                    agent: case.agent.to_owned(),
                    changes: case.changes,
                    consequences: case.consequences,
                    phase: Phase::Asking { until: Instant::now() + Duration::from_secs(case.seconds_left) },
                };
                let (view_st, state, asked) = (st.clone(), case.state, card.clone());
                let window = open_card_window(cx, move |cx| {
                    HudView::card_preview(view_st, state, case.hover, asked, case.room, cx)
                })
                .expect("HUD window");
                cx.background_executor().timer(Duration::from_millis(60)).await;
                if let Some(phase) = case.outcome {
                    render(cx, window);
                    let view = hud_view(cx, window).expect("HUD view");
                    cx.update(|cx| view.update(cx, |view, cx| view.show_card(Card { phase, ..card }, cx)));
                    cx.background_executor().timer(Duration::from_millis(200)).await;
                }
                // The first frames measure what fits, and the last one draws a scroll thumb for the rest.
                for _ in 0..3 {
                    render(cx, window);
                    cx.background_executor().timer(Duration::from_millis(60)).await;
                }
                if let Some(image) = render(cx, window) {
                    let name = format!("agent-confirm-{}-{tag}-{}.png", case.name, theme_tag(appearance));
                    save(dir, &name, over_backdrop(&image, backdrop));
                }
                close_window(cx, window);
            }
        }
    }
    services::save_config(st, |c| {
        c.general.hud_appearance = before.general.hud_appearance;
        c.general.display_language = before.general.display_language;
    });
}
