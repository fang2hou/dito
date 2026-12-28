//! An open meeting in every display language at the smallest window size (`design:tools/detail`), at rest, with
//! the pointer on the other speaker's name, recorded live, with the pointer on the system audio button, and folded into
//! the bar below the list. Opt-in: `DITO_SHOTS_ONLY=speakernames`.

use std::path::Path;
use std::sync::Arc;

use dito_core::config::{Appearance, DisplayLanguage};
use gpui_kit::*;

use super::capture::{close_window, resize_tools_window, theme_tag, tools_page_shot};
use super::input::{click, hover, on_tools_window};
use crate::services;
use crate::state::AppState;
use crate::tools;

/// The first row's speaker on the 900 by 640 window, found by looking at the shots.
const FIRST_SPEAKER: (f32, f32) = (225., 243.);
const SYSTEM_AUDIO: (f32, f32) = (677., 569.);
const BACK: (f32, f32) = (150., 68.);

pub async fn run(st: &Arc<AppState>, dir: &Path, cx: &mut AsyncApp) {
    let original = st.cfg.get();
    for appearance in [Appearance::Light, Appearance::Dark] {
        for language in DisplayLanguage::ALL.into_iter().filter(|language| *language != DisplayLanguage::System) {
            services::save_config(st, |c| {
                c.general.appearance = appearance;
                c.general.display_language = language;
            });
            cx.update(|cx| {
                tools::open(st.clone(), cx);
                resize_tools_window(cx, 900., 640.);
            });
            on_tools_window(cx, |w, cx, view| {
                view.update(cx, |t, cx| {
                    t.assume_transcription_ready(true, cx);
                    t.preview_transcript(w, cx);
                });
            });
            let tag = format!("{}-{}", language.resolve().code(), theme_tag(appearance));
            tools_page_shot(cx, dir, &format!("speaker-{tag}.png")).await;
            on_tools_window(cx, |w, cx, _| hover(w, cx, point(px(FIRST_SPEAKER.0), px(FIRST_SPEAKER.1))));
            tools_page_shot(cx, dir, &format!("speaker-hover-{tag}.png")).await;
            on_tools_window(cx, |w, cx, view| {
                view.update(cx, |t, cx| t.preview_live_transcript(crate::dev::seed::LIVE_TAIL, w, cx));
            });
            tools_page_shot(cx, dir, &format!("speaker-live-{tag}.png")).await;
            on_tools_window(cx, |w, cx, _| hover(w, cx, point(px(SYSTEM_AUDIO.0), px(SYSTEM_AUDIO.1))));
            tools_page_shot(cx, dir, &format!("speaker-source-{tag}.png")).await;
            on_tools_window(cx, |w, cx, _| click(w, cx, point(px(BACK.0), px(BACK.1))));
            tools_page_shot(cx, dir, &format!("speaker-bar-{tag}.png")).await;
            if let Some((window, _)) = cx.update(|cx| tools::handle(cx)) {
                close_window(cx, window);
            }
        }
    }
    services::save_config(st, |c| {
        c.general.appearance = original.general.appearance;
        c.general.display_language = original.general.display_language;
    });
}
