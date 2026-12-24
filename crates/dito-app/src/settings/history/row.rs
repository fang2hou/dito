use dito_core::i18n::{Lang, Tr};
use dito_core::intent::Intent;
use dito_core::store::{CommandOutcome, HistoryKind};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::day_list::HistoryRow;
use super::disclosure::Disclosure;
use super::page::{HistoryPage, Job};
use super::polish_failure;
use crate::assets::Ic;
use crate::settings::Ctx;
use crate::theme::Tint;
use crate::ui::{self, BtnKind, Cb, MenuItem, MenuTone, cbk, text};

/// Width of the label column in a command's disclosure.
const COMMAND_LABEL_WIDTH: f32 = 72.;

type PageAction = Box<dyn Fn(&mut HistoryPage, &mut Context<HistoryPage>)>;

struct RowParts {
    meta: Div,
    body: Div,
    actions: Div,
}

impl HistoryPage {
    pub(super) fn menu_for(&self, c: &Ctx, cx: &mut Context<Self>, e: &HistoryRow) -> Div {
        let id = e.id;
        let close: Cb = cbk(cx, |this: &mut Self, _, cx| {
            this.menu = None;
            cx.notify();
        });
        let wrap = |cx: &mut Context<Self>, f: PageAction| -> Cb { cbk(cx, move |this: &mut Self, _, cx| f(this, cx)) };
        let mut items = Vec::new();
        // A command has no recording to transcribe or polish again, and its text is copied from the row.
        if e.kind != HistoryKind::Command {
            items.push(MenuItem {
                icon: Some(Ic::Mic),
                label: c.t(Tr::HistoryTranscribeAgain),
                tone: MenuTone::Default,
                on_click: wrap(cx, Box::new(move |t, cx| t.run_job(id, Job::Transcribe, cx))),
            });
            items.push(MenuItem {
                icon: Some(Ic::Sparkles),
                label: c.t(Tr::HistoryPolishAgain),
                tone: MenuTone::Default,
                on_click: wrap(cx, Box::new(move |t, cx| t.run_job(id, Job::Polish, cx))),
            });
            let raw = e.raw.clone();
            items.push(MenuItem {
                icon: Some(Ic::Copy),
                label: c.t(Tr::HistoryCopyOriginal),
                tone: MenuTone::Default,
                on_click: wrap(
                    cx,
                    Box::new(move |t, _| {
                        t.copy(&raw);
                    }),
                ),
            });
        }
        if let Some(path) = e.audio_path.clone() {
            items.push(MenuItem {
                icon: Some(Ic::Play),
                label: c.t(Tr::HistoryPlayAudio),
                tone: MenuTone::Default,
                on_click: wrap(cx, Box::new(move |t, _| t.st.player.play(std::path::Path::new(path.as_str())))),
            });
        }
        items.push(MenuItem {
            icon: Some(Ic::Trash),
            label: c.t(Tr::ModelsDelete),
            tone: MenuTone::Danger,
            on_click: wrap(cx, Box::new(move |t, cx| t.delete(id, cx))),
        });
        ui::popup_menu(ElementId::from(("hist-menu", id as u64)), &c.p, items, close)
    }

    pub(super) fn row(&self, c: &Ctx, cx: &mut Context<Self>, e: &HistoryRow, last: bool, window: &Window) -> Div {
        let p = &c.p;
        let id = e.id;
        let RowParts { meta, body, actions } = self.kind_parts(c, cx, e);
        let actions = actions.child(self.more_control(c, cx, e));

        let body_id = ElementId::from(("hist-body", id as usize));
        let trigger = self.trigger(cx, e, body_id.clone(), meta, body);
        let mut row = div()
            .relative()
            .w_full()
            .px(px(24.))
            .py(px(18.))
            .flex()
            .items_start()
            .gap(px(20.))
            .child(trigger)
            .child(actions);
        if expandable(e) {
            row = row.child(self.original_tip(c, window, id, body_id));
        }
        if !last {
            row = row.border_b_1().border_color(p.border);
        }
        row
    }

    fn kind_parts(&self, c: &Ctx, cx: &mut Context<Self>, e: &HistoryRow) -> RowParts {
        let p = &c.p;
        let meta = div().flex().items_center().gap(px(10.)).child(
            // Fixed-width slot: times are always 00:00-shaped but the font is proportional, so
            // without this the tag after it starts at a different x on every row.
            div().w(px(38.)).flex_none().child(text(e.time.clone(), 13., FontWeight::NORMAL, p.muted)),
        );
        let body = div().w_full().flex().flex_col().gap(px(10.));
        let actions = div().flex().items_center().gap(px(8.)).flex_none();
        let parts = RowParts { meta, body, actions };
        match e.kind {
            HistoryKind::Dictation => self.dictation_parts(c, cx, e, parts),
            HistoryKind::Cancelled => self.cancelled_parts(c, cx, e, parts),
            HistoryKind::Failed => self.failed_parts(c, cx, e, parts),
            HistoryKind::Command => self.command_parts(c, cx, e, parts),
        }
    }

    /// The result, with the instruction and the text it worked on in the same disclosure a dictation uses for its
    /// original text. A run that ended without a result shows its error, if it has one.
    fn command_parts(&self, c: &Ctx, cx: &mut Context<Self>, e: &HistoryRow, parts: RowParts) -> RowParts {
        let p = &c.p;
        let id = e.id;
        let RowParts { mut meta, mut body, mut actions } = parts;
        meta = meta.child(ui::tag(p, c.t(Tr::HistoryCommand), Tint::Command));
        if let Some(tool) = e.command_tool {
            meta = meta.child(ui::tag(p, intent_label(c.lang, tool), Tint::Neutral));
        }
        match e.command_outcome {
            Some(CommandOutcome::Failed) => meta = meta.child(ui::tag(p, c.t(Tr::ModelsFailed), Tint::Danger)),
            Some(CommandOutcome::Cancelled) => meta = meta.child(ui::tag(p, c.t(Tr::ModelsCancel), Tint::Warning)),
            _ => {}
        }
        match (&e.result, &e.error) {
            (Some(result), _) => {
                body = body.child(text(result.clone(), 14., FontWeight::NORMAL, p.text).line_height(relative(1.6)));
            }
            (None, Some(error)) => {
                body = body.child(text(error.clone(), 14., FontWeight::NORMAL, p.muted));
            }
            (None, None) => {}
        }
        if expandable(e) {
            let mut lines = Vec::new();
            if !e.raw.trim().is_empty() {
                lines.push((c.t(Tr::HistoryInstruction), e.raw.clone()));
            }
            if let Some(source) = e.source.as_ref().filter(|source| !source.trim().is_empty()) {
                lines.push((c.t(Tr::HistoryOriginal), source.clone()));
            }
            let (open, p) = (self.expanded.contains(&id), *p);
            body = body.gap(px(0.)).child(Disclosure { id, lines, min_label_width: COMMAND_LABEL_WIDTH, p, open });
        }
        if let Some(result) = e.result.clone() {
            actions = actions.child(ui::copy_button(
                ElementId::from(("copy", id as u64)),
                p,
                ui::cbk_copy(cx, move |this: &mut Self, _, _| this.copy(&result)),
            ));
        }
        RowParts { meta, body, actions }
    }

    fn dictation_parts(&self, c: &Ctx, cx: &mut Context<Self>, e: &HistoryRow, parts: RowParts) -> RowParts {
        let p = &c.p;
        let id = e.id;
        let RowParts { mut meta, mut body, mut actions } = parts;
        meta = meta.child(ui::tag(p, e.target.clone(), Tint::Blue));
        body = body
            .gap(px(0.))
            .child(text(e.final_text.clone(), 14., FontWeight::NORMAL, p.text).line_height(relative(1.6)));
        let failure = self.polish_failure(c.lang, e);
        let polishing = self.busy.get(&id) == Some(&Job::Polish);
        if let Some(line) = failure.clone().filter(|_| !polishing) {
            body = body.child(
                div().pt(px(10.)).child(text(line, 12., FontWeight::NORMAL, p.muted).line_height(relative(1.5))),
            );
        }
        if failure.is_some() || polishing {
            let label = c.t(Tr::HistoryPolishAgain);
            actions = actions.child(self.job_button(c, cx, id, label, Ic::Sparkles, Job::Polish));
        }
        if expandable(e) {
            let lines = vec![(c.t(Tr::HistoryOriginal), e.raw.clone())];
            let (p, open) = (*p, self.expanded.contains(&id));
            body = body.child(Disclosure { id, lines, min_label_width: 0., p, open });
        }
        let t = e.final_text.clone();
        actions = actions.child(ui::copy_button(
            ElementId::from(("copy", id as u64)),
            p,
            ui::cbk_copy(cx, move |this: &mut Self, _, _| this.copy(&t)),
        ));
        RowParts { meta, body, actions }
    }

    fn cancelled_parts(&self, c: &Ctx, cx: &mut Context<Self>, e: &HistoryRow, parts: RowParts) -> RowParts {
        let p = &c.p;
        let RowParts { mut meta, mut body, mut actions } = parts;
        meta = meta.child(ui::tag(p, c.t(Tr::ModelsCancel), Tint::Warning)).child(text(
            e.duration.clone(),
            12.,
            FontWeight::NORMAL,
            p.muted,
        ));
        body = body.child(text(c.t(Tr::HistoryCancelled), 14., FontWeight::NORMAL, p.muted));
        actions =
            actions.child(self.job_button(c, cx, e.id, c.t(Tr::HistoryTranscribeAgain), Ic::Mic, Job::Transcribe));
        RowParts { meta, body, actions }
    }

    fn failed_parts(&self, c: &Ctx, cx: &mut Context<Self>, e: &HistoryRow, parts: RowParts) -> RowParts {
        let p = &c.p;
        let RowParts { mut meta, mut body, mut actions } = parts;
        meta = meta.child(ui::tag(p, c.t(Tr::ModelsFailed), Tint::Danger));
        body = body.child(text(e.error.clone().unwrap_or_default(), 14., FontWeight::NORMAL, p.muted));
        actions = actions.child(self.job_button(c, cx, e.id, c.t(Tr::HistoryRetry), Ic::Refresh, Job::Transcribe));
        RowParts { meta, body, actions }
    }

    /// The line under a dictation whose text could not be polished, or could not be polished again.
    pub(super) fn polish_failure(&self, lang: Lang, e: &HistoryRow) -> Option<SharedString> {
        match self.polish_again_failed.get(&e.id) {
            Some(reason) => Some(polish_failure::line(lang, Tr::HistoryPolishAgainFailed, *reason).into()),
            None => e.not_polished.clone(),
        }
    }

    fn job_button(
        &self,
        c: &Ctx,
        cx: &mut Context<Self>,
        id: i64,
        label: SharedString,
        icon: Ic,
        job: Job,
    ) -> AnyElement {
        let p = &c.p;
        if let Some(running) = self.busy.get(&id) {
            let working = match running {
                Job::Transcribe => Tr::MenubarWorking,
                Job::Polish => Tr::HudPolishing,
            };
            return text(c.t(working), 13., FontWeight::NORMAL, p.muted).into_any_element();
        }
        ui::button(
            ElementId::from(("retry", id as u64)),
            p,
            &label,
            BtnKind::Secondary,
            Some(icon),
            cbk(cx, move |t: &mut Self, _, cx| t.run_job(id, job, cx)),
        )
        .into_any_element()
    }

    fn more_control(&self, c: &Ctx, cx: &mut Context<Self>, e: &HistoryRow) -> Stateful<Div> {
        let p = &c.p;
        let id = e.id;
        let more_open = self.menu == Some(id);
        let btn = ui::menu_button(
            ElementId::from(("more", id as u64)),
            p,
            Ic::MoreV,
            more_open,
            cbk(cx, move |this: &mut Self, _, cx| {
                this.menu = if this.menu == Some(id) { None } else { Some(id) };
                cx.notify();
            }),
        );
        // Same guard as the model rows: eat clicks over the ⋮ so dismissing the menu with a
        // second press never toggles the row underneath.
        let mut w = div()
            .relative()
            .id(ElementId::from(("more-wrap", id as u64)))
            .child(btn)
            .on_click(ui::click_cb(cbk(cx, |_: &mut Self, _, cx| cx.stop_propagation())));
        if more_open {
            w = w.child(self.menu_for(c, cx, e));
        }
        w
    }

    fn trigger(
        &self,
        cx: &mut Context<Self>,
        e: &HistoryRow,
        body_id: ElementId,
        meta: Div,
        body: Div,
    ) -> Stateful<Div> {
        let id = e.id;
        let mut trigger =
            div().id(body_id.clone()).flex_1().min_w(px(0.)).flex().flex_col().gap(px(10.)).child(meta).child(body);
        if expandable(e) {
            trigger = trigger
                .cursor_pointer()
                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                    if update_original_hover(&mut this.hovered_original, id, *over) {
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_original(id, cx)));
            if let Some(focus) = self.row_focus.get(&id).map(|f| &f.handle) {
                trigger = trigger.track_focus(focus).on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _, cx| {
                    if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        this.toggle_original(id, cx);
                    }
                }));
            }
        }
        trigger
    }

    fn original_tip(&self, c: &Ctx, window: &Window, id: i64, body_id: ElementId) -> Deferred {
        let p = &c.p;
        let focused =
            window.last_input_was_keyboard() && self.row_focus.get(&id).is_some_and(|f| f.handle.is_focused(window));
        deferred(
            // Anchor to the entire row, including its action column. The
            // bubble's centre sits on the inside 1px bottom border.
            div()
                .absolute()
                .top_full()
                .mt(px(-ui::TIP_BUBBLE_H / 2. - 0.5))
                .left(px(0.5))
                .right(px(0.5))
                .flex()
                .justify_center()
                .child(ui::history_tip(
                    p,
                    body_id.clone(),
                    c.t(Tr::HistoryShowOriginal),
                    c.t(Tr::HistoryHideOriginal),
                    self.expanded.contains(&id),
                    self.hovered_original == Some(id) || focused,
                )),
        )
        .with_priority(2)
    }
}

fn intent_label(lang: Lang, intent: Intent) -> &'static str {
    lang.tr(match intent {
        Intent::Polish => Tr::HudIntentPolish,
        Intent::Rewrite => Tr::HudIntentRewrite,
        Intent::Translate => Tr::HudIntentTranslate,
        Intent::Summarize => Tr::HudIntentSummarize,
        Intent::Cancel => Tr::ModelsCancel,
        Intent::Reply => Tr::HudIntentReply,
        // Rows saved before the router had `ask` recorded a question as `none`.
        Intent::Ask | Intent::None => Tr::HudIntentAsk,
    })
}

/// A late leave from the previous row must not clear the new row's hint.
pub(super) fn update_original_hover(current: &mut Option<i64>, id: i64, over: bool) -> bool {
    let next = if over { Some(id) } else { current.filter(|owner| *owner != id) };
    let changed = *current != next;
    *current = next;
    changed
}

pub(super) fn expandable(entry: &HistoryRow) -> bool {
    match entry.kind {
        HistoryKind::Dictation => entry.result.is_some() && !entry.raw.is_empty(),
        HistoryKind::Command => {
            !entry.raw.trim().is_empty() || entry.source.as_ref().is_some_and(|s| !s.trim().is_empty())
        }
        HistoryKind::Cancelled | HistoryKind::Failed => false,
    }
}

#[cfg(test)]
mod tests {
    use super::update_original_hover;

    #[test]
    fn rapid_row_transfers_keep_only_the_current_hint() {
        let mut owner = None;
        update_original_hover(&mut owner, 1, true);
        update_original_hover(&mut owner, 2, true);
        assert_eq!(owner, Some(2));
        update_original_hover(&mut owner, 1, false);
        assert_eq!(owner, Some(2), "a late leave belongs to the old row");
        update_original_hover(&mut owner, 2, false);
        assert_eq!(owner, None, "leaving the active row dismisses the hint");
        update_original_hover(&mut owner, 1, false);
        assert_eq!(owner, None, "repeated leaves must not restore an old hint");
    }
}
