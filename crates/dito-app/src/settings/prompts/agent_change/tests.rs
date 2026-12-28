use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dito_core::agents::{Change, NotChanged, PromptChange, PromptName, Request};
use dito_core::config::ConfigStore;
use dito_core::i18n::Lang;
use dito_core::prompts::{AppRules, AppTarget, PromptId};
use gpui_kit::{EntityInputHandler, Focusable, Pixels, Point, point, px};
use tokio_util::sync::CancellationToken;

use super::super::{Editor, PromptsPage};
use crate::settings::Page;
use crate::settings::shell::test_rig::SettingsRig;
use crate::state::AppState;
use crate::ui;

const AUTOSAVE: Duration = Duration::from_secs(3);

fn common() -> PromptId {
    PromptId { language: Lang::Ja, target: None }
}

fn other_apps() -> PromptId {
    PromptId { language: Lang::Ja, target: Some(AppTarget::General) }
}

fn rules(text: &str) -> AppRules {
    AppRules { instruction: text.to_owned(), samples: Vec::new() }
}

fn open() -> SettingsRig {
    let mut rig = SettingsRig::open(Page::Prompts);
    rig.state()
        .cfg
        .update(|cfg| {
            cfg.agents.enabled = true;
            cfg.agents.rights.change_settings_and_prompts = true;
        })
        .unwrap();
    rig.prompts(|page, window, cx| page.switch(Lang::Ja, AppTarget::General, window, cx));
    rig
}

fn change_as_agent(rig: &mut SettingsRig, prompt: &PromptId, text: &str) {
    rig.state().cfg.update(|cfg| cfg.change_prompt_for_agent(prompt, rules(text))).unwrap();
    rig.point_at(point(px(0.), px(0.)));
}

fn shown(rig: &mut SettingsRig, editor: Editor) -> String {
    rig.prompts(|page, _, cx| {
        let input = if editor == Editor::Common { &page.base } else { &page.instruction };
        input.read(cx).value().to_string()
    })
}

fn saved(rig: &SettingsRig, prompt: &PromptId) -> String {
    rig.state().cfg.get().prompts.text(prompt).instruction
}

fn kept(rig: &SettingsRig, prompt: &PromptId) -> Option<String> {
    rig.state().cfg.get().agents.kept_prompt(prompt).map(|rules| rules.instruction.clone())
}

/// Text as macOS commits it to the focused field.
fn type_into(rig: &mut SettingsRig, editor: Editor, text: &str) {
    rig.prompts(|page, window, cx| {
        let input = if editor == Editor::Common { &page.base } else { &page.instruction };
        input.update(cx, |state, cx| {
            state.focus_handle(cx).focus(window, cx);
            state.replace_text_in_range(None, text, window, cx);
        });
    });
}

/// The keep button of the line in the common rules, found by moving the pointer down the edge it is on.
fn keep_button(rig: &mut SettingsRig) -> Option<Point<Pixels>> {
    let x = rig.update(|_, window, _| window.viewport_size().width) - px(56. + 22. + 12.);
    (100..400).step_by(6).map(|y| point(x, px(y as f32))).find(|position| {
        rig.point_at(*position);
        rig.prompts(|page: &mut PromptsPage, _, _| {
            ui::is_hovered_in(&page.motion.handle(), &"prompt-Common-agent-keep".into())
        })
    })
}

fn ask(rig: &SettingsRig) -> Option<Result<(), NotChanged>> {
    asked_in(&rig.state())
}

/// What an agent gets for a change of the common rules within a moment, or `None` when the user is asked.
fn asked_in(state: &AppState) -> Option<Result<(), NotChanged>> {
    // Two requests for the same text without an answer would block it.
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    let new = format!("new {}", ASKED.fetch_add(1, Ordering::Relaxed));
    let prompt = PromptName { id: common(), app: None };
    let change = PromptChange { prompt, undo: false, old: rules("old"), new: rules(&new) };
    let request = Request {
        agent: "test-agent".into(),
        change: Change::Prompt(change),
        apply: Box::new(|cfg| Some(cfg.clone())),
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    runtime.block_on(async {
        let answer = state.confirmations.ask(request, CancellationToken::new());
        tokio::time::timeout(Duration::from_millis(50), answer).await.ok()
    })
}

#[test]
fn an_agents_change_shows_at_once_and_a_later_save_of_the_page_keeps_it() {
    let mut rig = open();
    let own = saved(&rig, &common());
    change_as_agent(&mut rig, &common(), "written by an agent");
    assert_eq!(shown(&mut rig, Editor::Common), "written by an agent");

    type_into(&mut rig, Editor::Application, "typed by the user");
    change_as_agent(&mut rig, &common(), "written again");
    rig.pass(AUTOSAVE);
    assert!(saved(&rig, &other_apps()).contains("typed by the user"));
    assert_eq!(saved(&rig, &common()), "written again");
    assert_eq!(shown(&mut rig, Editor::Common), "written again");
    assert_eq!(kept(&rig, &common()), Some(own.clone()));
    let after_a_restart = ConfigStore::open(rig.state().cfg.path().to_owned()).unwrap().get();
    assert_eq!(after_a_restart.agents.kept_prompts, rig.state().cfg.get().agents.kept_prompts);

    // Both in the same moment, before the page has drawn the agent's text.
    let state = rig.state();
    rig.prompts(|page, _, cx| {
        state.cfg.update(|cfg| cfg.change_prompt_for_agent(&common(), rules("written at last"))).unwrap();
        page.changed(Editor::Application, cx);
        page.save(cx);
    });
    assert_eq!(saved(&rig, &common()), "written at last");

    rig.prompts(|page, window, cx| {
        (0..3).for_each(|_| page.undo(Editor::Common, window, cx));
    });
    assert_eq!(shown(&mut rig, Editor::Common), own, "the undo button knows every step");
}

#[test]
fn putting_back_returns_the_users_own_text_and_the_line_goes() {
    let mut rig = open();
    assert_eq!(keep_button(&mut rig), None);
    let own = saved(&rig, &common());
    change_as_agent(&mut rig, &common(), "written by an agent");
    change_as_agent(&mut rig, &common(), "written again");
    let keep = keep_button(&mut rig).expect("the line shows");
    rig.click(keep - point(px(12. + 12. + 15.), px(0.)));
    assert_eq!(saved(&rig, &common()), own);
    assert_eq!(shown(&mut rig, Editor::Common), own);
    assert_eq!(kept(&rig, &common()), None);
    assert_eq!(keep_button(&mut rig), None);
}

#[test]
fn the_line_goes_with_its_button_or_with_an_edit_and_the_kept_text_with_it() {
    let mut rig = open();
    change_as_agent(&mut rig, &common(), "written by an agent");
    let keep = keep_button(&mut rig).expect("the line shows");
    rig.click(keep);
    assert_eq!(saved(&rig, &common()), "written by an agent");
    assert_eq!((kept(&rig, &common()), keep_button(&mut rig)), (None, None));

    change_as_agent(&mut rig, &common(), "written again");
    assert!(keep_button(&mut rig).is_some());
    type_into(&mut rig, Editor::Common, "typed by the user");
    assert_eq!(keep_button(&mut rig), None);
    rig.pass(AUTOSAVE);
    assert!(saved(&rig, &common()).contains("typed by the user"));
    assert_eq!(kept(&rig, &common()), None);
}

#[test]
fn no_agent_changes_a_prompt_while_the_user_types_in_it() {
    let mut rig = open();
    assert_eq!(ask(&rig), None, "the user is asked");

    rig.prompts(|page, window, cx| {
        page.base.update(cx, |state, cx| {
            state.focus_handle(cx).focus(window, cx);
            state.replace_and_mark_text_in_range(None, "being composed", None, window, cx);
        });
    });
    rig.point_at(point(px(0.), px(0.)));
    assert_eq!(ask(&rig), Some(Err(NotChanged::UserEdits)));

    type_into(&mut rig, Editor::Common, "typed by the user");
    assert_eq!(ask(&rig), Some(Err(NotChanged::UserEdits)));
    assert!(shown(&mut rig, Editor::Common).contains("typed by the user"));
    rig.pass(AUTOSAVE);
    assert_eq!(ask(&rig), None, "the text is saved");
}

#[test]
fn an_agent_may_ask_again_once_the_user_has_left_the_page() {
    let mut rig = open();
    type_into(&mut rig, Editor::Common, "typed by the user");
    rig.point_at(point(px(0.), px(0.)));
    assert_eq!(ask(&rig), Some(Err(NotChanged::UserEdits)));
    rig.show(Page::General);
    assert!(saved(&rig, &common()).contains("typed by the user"));
    assert_eq!(ask(&rig), None);

    rig.show(Page::Prompts);
    rig.prompts(|page, window, cx| {
        page.base.update(cx, |state, cx| {
            state.focus_handle(cx).focus(window, cx);
            state.replace_and_mark_text_in_range(None, "being composed", None, window, cx);
        });
    });
    rig.point_at(point(px(0.), px(0.)));
    assert_eq!(ask(&rig), Some(Err(NotChanged::UserEdits)));
    rig.show(Page::General);
    assert_eq!(ask(&rig), None);

    // A window out of sight draws no frame after the save.
    let state = rig.state();
    rig.prompts(|page, window, cx| {
        page.changed(Editor::Common, cx);
        page.follow_configuration(window, cx);
        assert_eq!(asked_in(&state), Some(Err(NotChanged::UserEdits)));
        page.save(cx);
        assert_eq!(asked_in(&state), None);
    });
}

#[test]
fn a_text_that_could_not_be_saved_stays_and_no_agent_changes_it() {
    let mut rig = open();
    let path = rig.state().cfg.path().to_owned();
    let aside = path.with_extension("aside");
    std::fs::rename(&path, &aside).unwrap();
    std::fs::create_dir(&path).unwrap();
    type_into(&mut rig, Editor::Common, "typed by the user");
    rig.pass(AUTOSAVE);
    rig.point_at(point(px(0.), px(0.)));
    assert!(!saved(&rig, &common()).contains("typed by the user"));
    assert!(shown(&mut rig, Editor::Common).contains("typed by the user"));
    assert_eq!(ask(&rig), Some(Err(NotChanged::UserEdits)));
    rig.show(Page::General);
    assert_eq!(ask(&rig), Some(Err(NotChanged::UserEdits)));

    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&aside, &path).unwrap();
    rig.show(Page::Prompts);
    assert!(saved(&rig, &common()).contains("typed by the user"));
    assert_eq!(ask(&rig), None);
}

#[test]
fn the_undo_button_keeps_the_line_until_the_users_own_text_is_back() {
    let mut rig = open();
    let own = saved(&rig, &common());
    change_as_agent(&mut rig, &common(), "written by an agent");
    change_as_agent(&mut rig, &common(), "written again");
    rig.prompts(|page, window, cx| page.undo(Editor::Common, window, cx));
    assert!(keep_button(&mut rig).is_some());
    rig.pass(AUTOSAVE);
    assert_eq!((saved(&rig, &common()), kept(&rig, &common())), ("written by an agent".into(), Some(own.clone())));
    let keep = keep_button(&mut rig).expect("the line still shows");

    // Put back while a step is not saved yet.
    rig.prompts(|page, window, cx| page.redo(Editor::Common, window, cx));
    rig.click(keep - point(px(12. + 12. + 15.), px(0.)));
    rig.pass(AUTOSAVE);
    assert_eq!((saved(&rig, &common()), kept(&rig, &common())), (own.clone(), None));
    assert_eq!(shown(&mut rig, Editor::Common), own);

    change_as_agent(&mut rig, &common(), "written by an agent");
    change_as_agent(&mut rig, &common(), "written again");
    rig.prompts(|page, window, cx| (0..2).for_each(|_| page.undo(Editor::Common, window, cx)));
    rig.pass(AUTOSAVE);
    assert_eq!((saved(&rig, &common()), kept(&rig, &common())), (own, None));

    change_as_agent(&mut rig, &common(), "written by an agent");
    change_as_agent(&mut rig, &common(), "written again");
    type_into(&mut rig, Editor::Common, "typed by the user");
    rig.prompts(|page, window, cx| page.undo(Editor::Common, window, cx));
    rig.pass(AUTOSAVE);
    assert_eq!(kept(&rig, &common()), None, "the user has edited it");
}

#[test]
fn the_kept_text_of_an_app_goes_with_the_app() {
    let mut rig = open();
    let slack = AppTarget::builtin("slack").unwrap();
    let prompt = PromptId { language: Lang::Ja, target: Some(slack.clone()) };
    rig.prompts(|page, window, cx| page.switch(Lang::Ja, slack, window, cx));
    change_as_agent(&mut rig, &prompt, "written by an agent");
    assert!(kept(&rig, &prompt).is_some());
    rig.prompts(|page, window, cx| page.remove_application(window, cx));
    assert_eq!(kept(&rig, &prompt), None);
}
