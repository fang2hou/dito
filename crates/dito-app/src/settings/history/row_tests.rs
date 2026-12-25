//! The buttons of a row, pressed with the pointer.

use std::time::Duration;

use dito_core::config::EngineLabels;
use dito_core::prompts::AppTarget;
use dito_core::store::{HistoryKind, NewHistory, StepMillis};
use gpui_kit::{ElementId, ListOffset, Pixels, Point, point, px};

use super::page::HistoryPage;
use crate::dev::test_app::wait_until;
use crate::settings::Page;
use crate::settings::page_query::QueryPage as _;
use crate::settings::shell::test_rig::SettingsRig;
use crate::ui;

const DAY: i64 = 86_400;

fn dictation(age: i64) -> NewHistory {
    NewHistory {
        ts: crate::timefmt::now() - age,
        kind: HistoryKind::Dictation,
        style: AppTarget::General,
        app: "Notes".into(),
        lang: "en".into(),
        duration_ms: 1_000,
        raw: "um hello".into(),
        polished: Some("Hello.".into()),
        error: None,
        audio_path: None,
        engines: EngineLabels { asr: None, polish: Some("local:sample-chat".into()) },
        timings: StepMillis::default(),
        source: None,
        command: None,
    }
}

fn unpolished(age: i64) -> NewHistory {
    NewHistory { polished: None, error: Some("Network: refused".into()), ..dictation(age) }
}

fn command(age: i64) -> NewHistory {
    NewHistory { kind: HistoryKind::Command, ..dictation(age) }
}

/// The History page with `rows`, newest first, and their ids.
fn history_with(rows: &[NewHistory]) -> (SettingsRig, Vec<i64>) {
    let mut rig = SettingsRig::open(Page::History);
    let st = rig.state();
    let ids: Vec<i64> = rows.iter().map(|row| st.store.add_history(row).unwrap()).collect();
    rig.history(HistoryPage::changed);
    rig.pass(Duration::from_millis(ui::GLASS_MS));
    wait_until("the rows replace the skeleton", || {
        rig.history(|page, _| !page.skeleton && ids.iter().all(|id| page.list.data.item_index(*id).is_some()))
    });
    (rig, ids)
}

/// Scrolls the row to the top of the list, as far as the list goes.
fn scroll_to(rig: &mut SettingsRig, id: i64) {
    rig.history(|page, cx| {
        let item_ix = page.list.data.item_index(id).unwrap();
        page.list_state.scroll_to(ListOffset { item_ix, offset_in_item: px(0.) });
        cx.notify();
    });
}

/// The centers of the copy and the three dots button of a row on screen, which end it on the right.
fn buttons(rig: &mut SettingsRig, id: i64) -> [Point<Pixels>; 2] {
    const PADDING: f32 = 18.;
    const RADIUS: f32 = ui::CONTROL_H / 2.;
    let row = rig.history(|page, _| {
        let index = page.list.data.item_index(id).unwrap();
        page.list_state.bounds_for_item(index).expect("the row is on screen")
    });
    let more = point(row.right() - px(24. + RADIUS), row.top() + px(PADDING + RADIUS));
    [point(more.x - px(ui::CONTROL_H + 8.), more.y), more]
}

fn menu(rig: &mut SettingsRig) -> Option<i64> {
    rig.history(|page, _| page.menu)
}

fn confirms_copy(rig: &mut SettingsRig, id: i64) -> bool {
    rig.history(|page, _| ui::has_confirmed_copy(&page.motion_scope(), &ElementId::from(("copy", id as u64))))
}

fn is_lit(rig: &mut SettingsRig, button: ElementId) -> bool {
    // The hover has to outlive the render it asked for.
    rig.history(|_, cx| cx.notify());
    rig.history(|page, _| ui::is_hovered_in(&page.motion_scope(), &button))
}

#[test]
fn every_row_opens_its_menu_and_confirms_a_copy() {
    let rows = [
        ("polished", dictation(1)),
        ("not polished", unpolished(2)),
        ("command", command(3)),
        ("polished, yesterday", dictation(DAY + 1)),
        ("not polished, yesterday", unpolished(DAY + 2)),
        ("polished, days ago", dictation(5 * DAY)),
        ("not polished, days ago", unpolished(5 * DAY + 1)),
    ];
    let entries: Vec<NewHistory> = rows.iter().map(|(_, entry)| entry.clone()).collect();
    let (mut rig, ids) = history_with(&entries);
    for ((name, _), id) in rows.iter().zip(ids) {
        scroll_to(&mut rig, id);
        let [copy, more] = buttons(&mut rig, id);
        rig.point_at(more);
        assert!(is_lit(&mut rig, ("more", id as u64).into()), "{name}: the three dots light up");
        rig.click(more);
        assert_eq!(menu(&mut rig), Some(id), "{name}: the three dots open the menu");
        rig.click(more);
        assert_eq!(menu(&mut rig), None, "{name}: a second click closes it");
        rig.click(copy);
        assert!(!is_lit(&mut rig, ("more", id as u64).into()), "{name}: the three dots rest without the pointer");
        assert!(confirms_copy(&mut rig, id), "{name}: the copy button confirms");
        assert!(rig.history(|page, _| page.expanded.is_empty()), "{name}: the row under the buttons stays closed");
    }
}

#[test]
fn a_click_reaches_an_expanded_row_while_the_list_is_read_again() {
    let (mut rig, ids) = history_with(&[dictation(1)]);
    let id = ids[0];
    let [copy, more] = buttons(&mut rig, id);
    rig.click(point(more.x - px(400.), more.y));
    assert!(rig.history(|page, _| page.expanded.contains(&id)), "the row shows its original text");
    for button in [copy, more] {
        rig.point_at(button);
        rig.mouse_down(button);
        // Older than the row, so the row stays under the pointer.
        let added = rig.state().store.add_history(&dictation(9 * DAY)).unwrap();
        rig.history(HistoryPage::changed);
        wait_until("the list is read again", || rig.history(|page, _| page.list.data.item_index(added).is_some()));
        rig.mouse_up(button);
    }
    assert!(confirms_copy(&mut rig, id));
    assert_eq!(menu(&mut rig), Some(id));
}
