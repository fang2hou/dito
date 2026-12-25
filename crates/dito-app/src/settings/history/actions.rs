use std::sync::Arc;

use dito_core::i18n::Tr;
use dito_core::store::HistoryFilter;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::export::history_csv;
use super::page::{HistoryPage, Job};
use super::polish_failure::reason;
use crate::services;
use crate::settings::downloads_dir::downloads_dir;
use crate::settings::page_query::QueryPage;
use crate::state::AppState;

/// Fails with the reason a row can show for it.
async fn run(st: Arc<AppState>, id: i64, job: Job) -> Result<(), Option<Tr>> {
    let entry = match services::history_entry(st.clone(), id).await {
        Ok(Some(entry)) => entry,
        Ok(None) => return Ok(()),
        Err(e) => {
            tracing::warn!("history action failed: {e:#}");
            return Err(None);
        }
    };
    let engine = st.cfg.get().text_model.label();
    let done = match job {
        Job::Transcribe => services::transcribe_again(st, entry).await,
        Job::Polish => services::polish_again(st, entry).await,
    };
    done.map_err(|e| {
        tracing::warn!("history action failed: {e}");
        e.kind().and_then(|kind| reason(kind, Some(&engine)))
    })
}

impl HistoryPage {
    pub(super) fn run_job(&mut self, id: i64, job: Job, cx: &mut Context<Self>) {
        // Reserve before the first await: repeated clicks while the lookup runs must not launch a second lookup for the
        // same row.
        if self.busy.contains_key(&id) {
            return;
        }
        self.busy.insert(id, job);
        self.polish_again_failed.remove(&id);
        self.remeasure(id);
        cx.notify();
        let st = self.st.clone();
        cx.spawn(async move |this, cx| {
            let failure = run(st, id, job).await.err();
            let _ = this.update(cx, |t, cx| {
                if let Some(reason) = failure
                    && job == Job::Polish
                {
                    t.polish_again_failed.insert(id, reason);
                }
                t.settling.push(id);
                // A list read before the job wrote its row must not settle it.
                t.changed(cx);
            });
        })
        .detach();
    }

    pub(super) fn toggle_original(&mut self, id: i64, cx: &mut Context<Self>) {
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
        self.remeasure(id);
        cx.notify();
    }

    /// For a row whose height changes without a change in the list.
    pub(super) fn remeasure(&self, id: i64) {
        if let Some(index) = self.listed.as_ref().and_then(|listed| listed.item_index(id)) {
            self.list_state.remeasure_items(index..index + 1);
        }
    }

    pub(super) fn copy(&self, text: &str) -> bool {
        if !self.st.opts.uses_clipboard() {
            return true;
        }
        let copied = dito_platform::insert::copy_to_clipboard(text);
        if let Err(e) = &copied {
            tracing::warn!("copy failed: {e}");
        }
        copied.is_ok()
    }

    pub(super) fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        let st = self.st.clone();
        cx.spawn(async move |this, cx| {
            if let Err(e) = services::delete_history_entry(st, id).await {
                tracing::warn!("history delete failed: {e:#}");
            }
            let _ = this.update(cx, |t, cx| t.load(cx));
        })
        .detach();
    }

    pub(super) fn export(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_new_path(&downloads_dir(), Some("dito-history.csv"));
        let st = self.st.clone();
        cx.spawn(async move |_, _| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let rows = match services::history_list(st.clone(), HistoryFilter::default()).await {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::warn!("export: could not read the history: {e:#}");
                    return;
                }
            };
            let cfg = st.cfg.get();
            let utc_offset_secs = dito_platform::local_utc_offset_secs();
            // The export covers the whole history, which only grows, so its text is built off the UI thread too.
            let written = st.rt.clone().spawn_blocking(move || {
                let csv = history_csv(&rows, &cfg.prompts, cfg.general.lang(), utc_offset_secs);
                std::fs::write(&path, csv)
            });
            match written.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::warn!("export: {e}"),
                Err(e) => tracing::warn!("export: {e}"),
            }
        })
        .detach();
    }
}

#[cfg(all(test, feature = "screenshots"))]
mod tests {
    use std::time::Duration;

    use dito_core::config::EngineLabels;
    use dito_core::error::ErrorKind;
    use dito_core::i18n::{Lang, Tr};
    use dito_core::prompts::AppTarget;
    use dito_core::store::{HistoryKind, NewHistory, StepMillis};

    use crate::dev::test_app::wait_until;
    use crate::settings::Page;
    use crate::settings::history::page::{HistoryPage, Job};
    use crate::settings::history::polish_failure;
    use crate::settings::page_query::QueryPage as _;
    use crate::settings::shell::test_rig::SettingsRig;
    use crate::ui;

    /// The failure line of the newest row, once no job runs on it.
    fn settled_line(rig: &mut SettingsRig, id: i64) -> Option<String> {
        wait_until("the row is settled", || rig.history(|page, _| !page.busy.contains_key(&id)));
        rig.history(|page, _| {
            let row = page.list.data.rows.iter().find(|row| row.id == id).unwrap();
            page.polish_failure(Lang::En, row).map(String::from)
        })
    }

    #[test]
    fn polishing_again_asks_once_and_shows_why_it_failed_until_it_succeeds() {
        let mut rig = SettingsRig::open(Page::History);
        let st = rig.state();
        crate::services::save_config(&st, |c| c.general.display_language = dito_core::config::DisplayLanguage::En);
        let id = st
            .store
            .add_history(&NewHistory {
                ts: crate::timefmt::now() + 60,
                kind: HistoryKind::Dictation,
                style: AppTarget::General,
                app: "Editor".into(),
                lang: "en".into(),
                duration_ms: 1_000,
                raw: "um hello".into(),
                polished: None,
                error: Some("Network: could not connect".into()),
                audio_path: None,
                engines: EngineLabels { asr: None, polish: Some("azure:some-model".into()) },
                timings: StepMillis::default(),
                source: None,
                command: None,
            })
            .unwrap();
        let stored = st.store.get_history(id).unwrap().unwrap();
        rig.history(HistoryPage::changed);
        wait_until("the row is listed", || rig.history(|page, _| page.list.data.item_index(id).is_some()));
        let line = |message, kind| polish_failure::line(Lang::En, message, Some(ui::error_message(kind)));
        assert_eq!(settled_line(&mut rig, id), Some(line(Tr::HistoryNotPolished, ErrorKind::Network)));

        let server = st._mock_server.as_ref().unwrap();
        let polishes = || server.requests().iter().filter(|request| request.user.is_some()).count();
        server.behavior(|b| (b.fail_status, b.latency) = (Some(429), Duration::from_millis(200)));
        rig.history(|page, cx| {
            page.run_job(id, Job::Polish, cx);
            page.run_job(id, Job::Polish, cx);
        });
        rig.history(|page, cx| page.run_job(id, Job::Polish, cx));
        assert_eq!(settled_line(&mut rig, id), Some(line(Tr::HistoryPolishAgainFailed, ErrorKind::RateLimit)));
        assert_eq!(polishes(), 1, "a press while it runs does nothing");
        assert_eq!(st.store.get_history(id).unwrap().unwrap(), stored, "the text is kept and the reason is not saved");

        server.behavior(|b| b.fail_status = None);
        // A hidden page reads no list, so the row still holds its old text when the job ends.
        rig.show(Page::Models);
        rig.history(|page, cx| page.run_job(id, Job::Polish, cx));
        wait_until("the job ends", || rig.history(|page, _| !page.settling.is_empty() || !page.busy.contains_key(&id)));
        assert!(
            rig.history(|page, _| page.busy.contains_key(&id)),
            "the row is busy until the list shows the new text"
        );
        rig.show(Page::History);
        assert_eq!(settled_line(&mut rig, id), None);
        assert_eq!(polishes(), 2);
        let polished = st.store.get_history(id).unwrap().unwrap().polished;
        assert!(polished.is_some());
        rig.history(|page, _| {
            let row = page.list.data.rows.iter().find(|row| row.id == id).unwrap();
            assert_eq!(row.result.as_deref(), polished.as_deref(), "the row shows the polished text as it settles");
        });
    }
}
