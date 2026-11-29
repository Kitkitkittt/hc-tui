//! Keyboard navigation around worker popups: the agent walk, owner-tab
//! rules, and paging of the popup's own scrollback.
use super::endpoint_nav::pending_attach;
use super::image_paste::{core_id, operations};
use super::worker_popup::{child, opened, row_app, spaced};
use super::worker_popup_keys::{ctrl_b, key, nav_live, open_app, typed};
use super::*;
use crate::app::float::{FloatEntry, FloatKey};
use crate::popup_size::PopupSize;
use hc_vt::{Action as KeyAction, Key, Mods};

#[rustfmt::skip]
fn next(app: &mut App) {
    key(app, Key::ArrowDown, Mods::ALT, KeyAction::Press);
}

#[rustfmt::skip]
fn previous(app: &mut App) {
    key(app, Key::ArrowUp, Mods::ALT, KeyAction::Press);
}

#[rustfmt::skip]
fn walk_app(remote: bool) -> App {
    let (terms, machines) = if remote {
        (vec![spaced("t1", "one", 0), spaced("host-a/t3", "S", 0), child("host-a/t5", "host-a/t3", 1),
                child("host-a/t6", "host-a/t3", 2), child("host-a/t7", "host-a/t5", 3), spaced("host-a/t9", "U", 4),],
            vec![crate::sidebar::fixture::machine("host-a", "connected")])
    } else {
        (vec![spaced("t3", "S", 0), child("t5", "t3", 1), child("t6", "t3", 2), child("t7", "t5", 3),
                spaced("t9", "U", 4),], vec![])
    };
    let mut app = row_app(terms, machines);
    operations(&mut app);
    core_id(&mut app, "core-fake-1");
    if remote {
        pending_attach(&mut app);
    }
    app.live = nav_live();
    app.focused = Some(if remote { "host-a/t3" } else { "t3" }.into());
    app.refresh_projection();
    app
}

#[rustfmt::skip]
#[tokio::test]
async fn the_agent_walk_opens_workers_then_closes_and_focuses_the_next_agent() {
    for remote in [false, true] {
        let (p, w1, w2, w3, end) = if remote {
            ("host-a/t3", "host-a/t5", "host-a/t7", "host-a/t6", "host-a/t9")
        } else {
            ("t3", "t5", "t7", "t6", "t9")
        };
        let mut app = walk_app(remote);
        if !remote {
            assert_eq!(crate::chrome::agents::ordered_agent_pane_ids(&app.projection.snapshot,
                    app.shell.agent_panel_sort
                ), ["t3", "t5", "t7", "t6", "t9"]
            );
        }
        app.on_action(crate::input::KeybindAction::NextAgent, 120);
        assert_eq!(opened(&app), Some(w1), "remote={remote}");
        next(&mut app);
        assert_eq!(opened(&app), Some(w2), "remote={remote}");
        next(&mut app);
        assert_eq!(opened(&app), Some(w3), "remote={remote}");
        let before = app.pending_actions;
        next(&mut app);
        assert!(app.popup.is_none(), "remote={remote}");
        assert_eq!(app.focused.as_deref(), Some(end), "remote={remote}");
        if !remote {
            assert_eq!(app.pending_actions, before + 1, "detach only");
        }

        app.open_worker_popup(w1.into());
        previous(&mut app);
        assert!(app.popup.is_none(), "remote={remote}");
        assert_eq!(app.focused.as_deref(), Some(p), "remote={remote}");
        if !remote {
            assert_eq!(app.pending_actions, before + 2);
            previous(&mut app);
            assert_eq!(app.focused.as_deref(), Some("t9"), "a second press passes the parent");
        }
    }
}

#[rustfmt::skip]
fn two_tab_app(with_popup: bool) -> (App, FloatKey) {
    let mut tab_two = spaced("t4", "S", 2);
    tab_two.labels.insert("herdr.tab".into(), "two".into());
    let mut app = row_app(vec![spaced("t3", "S", 0), child("t5", "t3", 1), tab_two], vec![]);
    operations(&mut app);
    core_id(&mut app, "core-fake-1");
    app.live = nav_live();
    app.focused = Some("t4".into());
    app.refresh_projection();
    let key = FloatKey {
        owner: app.focused_owner_key().expect("a focused tab"), command: "alt+f".into(), };
    app.hide_float(key.clone(), FloatEntry { terminal: "t8".into(), width: Some(PopupSize::Percent(80)),
            height: Some(PopupSize::Percent(80)), restore: true, created_ms: 8, seen: false, kill_sent: false, });
    app.focused = Some("t3".into());
    app.refresh_projection();
    if with_popup {
        app.open_worker_popup("t5".into());
    }
    (app, key)
}

#[rustfmt::skip]
#[tokio::test]
async fn a_tab_chord_closes_a_worker_popup_whose_tab_left_and_restores_its_float() {
    let (mut control, _) = two_tab_app(false);
    key(&mut control, Key::ArrowRight, Mods::ALT, KeyAction::Press);
    let control_actions = control.pending_actions;
    let (mut app, key_two) = two_tab_app(true);
    assert_eq!(opened(&app), Some("t5"));
    key(&mut app, Key::ArrowRight, Mods::ALT, KeyAction::Press);
    assert_eq!(app.focused.as_deref(), Some("t4"));
    assert!(opened(&app).is_none());
    let popup = app.popup.as_ref().expect("the new tab's float is shown");
    assert!(popup.persistent && popup.terminal == "t8" && popup.key.as_ref() == Some(&key_two));
    assert_eq!(app.pending_actions, control_actions, "closing added no Kill");

    let (mut app, _) = two_tab_app(true);
    for _ in 0..3 {
        app.refresh_projection();
        app.share_seen();
        app.mark_active_seen();
    }
    assert_eq!(opened(&app), Some("t5"), "unchanged focus leaves it open");
}

#[rustfmt::skip]
fn scrollback_vt() -> hc_vt::Vt {
    let mut vt = hc_vt::Vt::new(40, 5, 8192);
    for i in 1..=20 {
        vt.feed(format!("line-{i:02}\r\n").as_bytes());
    }
    vt
}

#[rustfmt::skip]
fn scrolled_back(app: &App) -> u64 {
    let bar = app.popup.as_ref().and_then(|popup| popup.pane.vt_ref()).and_then(|vt| vt.scrollbar())
        .expect("scrollbar state");
    bar.total - bar.offset - bar.len
}

#[rustfmt::skip]
#[tokio::test]
async fn page_keys_page_the_popup_and_worker_input_returns_the_view_to_the_bottom() {
    for mode in ["plain", "locked chord", "literal prefix"] {
        let (mut app, _rx) = open_app();
        app.keyboard_locked = mode == "locked chord";
        app.popup.as_mut().unwrap().pane.install_vt(scrollback_vt());
        key(&mut app, Key::PageUp, Mods::NONE, KeyAction::Press);
        assert_eq!(scrolled_back(&app), 5, "{mode}: one popup height");
        assert_eq!(typed(&app), 0, "{mode}: page keys never type");
        assert_eq!(app.pane.input_backlog().0, 0, "{mode}: the pane behind never moves");
        match mode {
            "plain" => key(&mut app, Key::Char('x'), Mods::NONE, KeyAction::Press), "locked chord" => {
                ctrl_b(&mut app, KeyAction::Press);
                assert_eq!(scrolled_back(&app), 5, "a held prefix has not reached the worker");
                key(&mut app, Key::Char('x'), Mods::NONE, KeyAction::Press);
            }
            _ => {
                ctrl_b(&mut app, KeyAction::Press);
                ctrl_b(&mut app, KeyAction::Press);
            }
        }
        let want_typed = if mode == "locked chord" { 2 } else { 1 };
        assert_eq!(typed(&app), want_typed, "{mode}");
        assert_eq!(scrolled_back(&app), 0, "{mode}: input jumps to the bottom");
    }
}
