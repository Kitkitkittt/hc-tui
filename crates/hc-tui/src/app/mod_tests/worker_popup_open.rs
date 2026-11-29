//! Opening the worker popup from a row, replacing other popups, and the
//! rule that closing it never kills the worker.
use super::image_paste::{core_id, operations};
use super::worker_fixture::{
    PopupSetup, click_agent, command, draw, finish_terminal, focus, opened, press, show_float,
    single, spawn_command_popup,
};
use super::*;
use crate::input::KeybindAction as A;

#[rustfmt::skip]
fn counting() -> (App, mpsc::Receiver<crate::testcore::FakeCore>) {
    let mut app = single();
    let rx = operations(&mut app);
    core_id(&mut app, "core-fake-1");
    focus(&mut app, "t3");
    draw(&mut app);
    (app, rx)
}

#[rustfmt::skip]
fn outside(app: &mut App) {
    let area = app.frame_area();
    press(app, ratatui::layout::Rect::new(area.x, area.y, 1, 1));
}

#[rustfmt::skip]
fn open_counted() -> (App, mpsc::Receiver<crate::testcore::FakeCore>) {
    let (app, rx) = PopupSetup::open(single(), "t5").counted().drawn().finish();
    (app, rx.expect("counted"))
}

#[rustfmt::skip]
#[tokio::test]
async fn a_click_opens_an_active_worker_popup_over_the_current_tab() {
    let (mut app, _rx) = counting();
    click_agent(&mut app, "t5");
    let popup = app.popup.as_ref().expect("the worker popup is open");
    assert_eq!(popup.terminal, "t5");
    assert_eq!(popup.worker.as_ref().unwrap().parent, "t3");
    assert!(!popup.persistent && popup.owner_tab.is_some());
    assert_eq!(popup.pane.spec().map(|spec| spec.role), Some(pane::Role::Active));
    assert_eq!(app.focused.as_deref(), Some("t3"));
    assert!(app.peek.is_none());
}

#[rustfmt::skip]
#[tokio::test]
async fn opening_a_worker_parks_a_shown_float_and_replaces_a_command_popup() {
    for by_row in [false, true] {
        let (mut app, _rx) = counting();
        let key = show_float(&mut app);
        draw(&mut app);
        let before = app.pending_actions;
        if by_row {
            click_agent(&mut app, "t5");
        } else {
            app.on_action(A::NextAgent, 120);
        }
        assert_eq!(opened(&app), Some("t5"), "by_row={by_row}");
        assert!(app.floats.get(&key).is_some_and(|entry| entry.restore));
        assert_eq!(app.pending_actions, before, "parking is no kill");
    }

    let (mut app, _rx) = counting();
    spawn_command_popup(&mut app);
    draw(&mut app);
    let before = app.pending_actions;
    click_agent(&mut app, "t5");
    assert_eq!(opened(&app), Some("t5"));
    assert_eq!(app.pending_actions, before + 1, "the command terminal is killed");
}

#[rustfmt::skip]
#[tokio::test]
async fn row_and_plain_outside_presses_close_a_worker_popup_without_killing_it() {
    let (mut app, _rx) = counting();
    app.open_worker_popup("t5".into());
    draw(&mut app);
    let before = app.pending_actions;
    click_agent(&mut app, "t9");
    assert!(app.popup.is_none() && app.peek.is_none());
    assert_eq!(app.focused.as_deref(), Some("t9"));
    assert_eq!(app.pending_actions, before);

    let (mut app, _rx) = open_counted();
    let before = app.pending_actions;
    outside(&mut app);
    assert!(app.popup.is_none());
    assert_eq!(app.focused.as_deref(), Some("t3"));
    assert_eq!(app.pending_actions, before);
}

#[rustfmt::skip]
#[tokio::test]
async fn a_worker_that_is_gone_shows_a_notice_and_opens_nothing() {
    let (mut app, _rx) = counting();
    app.open_worker_popup("t77".into());
    assert!(app.popup.is_none());
    assert_eq!(app.notice.as_ref().unwrap().title, "Worker unavailable");
}

#[rustfmt::skip]
fn close_by_x(app: &mut App) {
    press(app, app.hit_map.extra.popup_buttons.unwrap().close);
}
#[rustfmt::skip]
fn close_by_outside(app: &mut App) {
    outside(app);
}
#[rustfmt::skip]
fn close_by_tab_change(app: &mut App) {
    app.focused = Some("t9".into());
    app.refresh_projection();
    app.reconcile_published_view();
}
#[rustfmt::skip]
fn close_by_finish(app: &mut App) {
    finish_terminal(app, "t5");
}

#[rustfmt::skip]
#[tokio::test]
async fn every_close_detaches_the_worker_and_never_kills_it() {
    for (name, close) in [("x", close_by_x as fn(&mut App)), ("outside", close_by_outside),
        ("tab change", close_by_tab_change), ("worker finished", close_by_finish),] {
        let (mut app, _rx) = open_counted();
        let before = app.pending_actions;
        close(&mut app);
        assert!(opened(&app) != Some("t5"), "{name}: still open");
        assert_eq!(app.pending_actions, before, "{name}: an action was submitted");
        assert!(app.notice.is_none(), "{name}: {:?}", app.notice.as_ref().map(|n| &n.body));
    }

    let (mut app, _rx) = open_counted();
    let before = app.pending_actions;
    app.run_custom_command(&command(false));
    assert!(app.popup.is_none());
    assert_eq!(app.pending_actions, before + 1);
}
