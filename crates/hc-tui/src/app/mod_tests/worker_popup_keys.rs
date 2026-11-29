//! Keys while a worker popup is open: they type into the worker, the prefix
//! is a two-key chord, and lock/text-commit state follows the popup.
use super::endpoint_nav::pending_attach;
use super::image_paste::{core_id, operations, press_key};
use super::pane_cache::{drive_until, next_attach, serve, with_openers};
use super::worker_fixture::{edit_inventory, show_float};
use super::worker_popup::{multi, opened, press, single};
use super::*;
use hc_vt::{Action as KeyAction, Key, Mods};

#[rustfmt::skip]
pub(super) fn key(app: &mut App, key: Key, mods: Mods, action: KeyAction) {
    press_key(app, term_key(key, mods, action));
}
#[rustfmt::skip]
pub(super) fn ctrl_b(app: &mut App, action: KeyAction) {
    key(app, Key::Char('b'), Mods::CTRL, action);
}
#[rustfmt::skip]
pub(super) fn typed(app: &App) -> usize {
    app.popup.as_ref().map_or(0, |popup| popup.pane.input_backlog().0)
}
#[rustfmt::skip]
pub(super) fn nav_live() -> crate::config::LiveKeybindConfig {
    toml::from_str::<crate::config::Config>(
        "[keys]\nnext_agent=\"alt+down\"\nprevious_agent=\"alt+up\"\nnext_tab=\"alt+right\"\nprevious_tab=\"alt+left\"\n\n[[keys.command]]\nkey=\"alt+f\"\ntype=\"popup\"\ncommand=\"exec \\\"${SHELL:-sh}\\\"\"\n",
    ).unwrap().live_keybinds()
}
#[rustfmt::skip]
pub(super) fn open_app() -> (App, mpsc::Receiver<crate::testcore::FakeCore>) {
    let mut app = single();
    let rx = operations(&mut app);
    core_id(&mut app, "core-fake-1");
    app.live = nav_live();
    app.focused = Some("t3".into());
    app.refresh_projection();
    app.open_worker_popup("t5".into());
    (app, rx)
}

#[rustfmt::skip]
type K = (Key, Mods, KeyAction);
const P: KeyAction = KeyAction::Press;
const R: KeyAction = KeyAction::Release;
const REPEAT: KeyAction = KeyAction::Repeat;
const B: K = (Key::Char('b'), Mods::CTRL, P);
const B_UP: K = (Key::Char('b'), Mods::CTRL, R);
const fn ch(c: char) -> K {
    (Key::Char(c), Mods::NONE, P)
}
#[rustfmt::skip]
const fn ch_up(c: char) -> K {
    (Key::Char(c), Mods::NONE, R)
}
#[rustfmt::skip]
const fn plain(key: Key) -> K {
    (key, Mods::NONE, P)
}
#[rustfmt::skip]
const fn alt(key: Key) -> K {
    (key, Mods::ALT, P)
}
#[rustfmt::skip]
const fn ctrl(key: Key) -> K {
    (key, Mods::CTRL, P)
}

#[rustfmt::skip]
fn press_each(app: &mut App, keys: &[K]) {
    for &(key, mods, action) in keys {
        self::key(app, key, mods, action);
    }
}

#[rustfmt::skip]
type Case = (&'static str, bool, Vec<K>, usize, bool, usize);
#[rustfmt::skip]
fn cases() -> Vec<Case> { vec![("plain", false, vec![ch('a'), plain(Key::Enter), plain(Key::Escape)], 3, true, 0),
    ("popup chord", false, vec![(Key::Char('f'), Mods::ALT, P)], 1, true, 0),
    ("lock chord", false, vec![ctrl(Key::Char('g'))], 1, true, 0), ("locked plain", true, vec![ch('a')], 1, true, 0),
    ("locked navigation", true, vec![alt(Key::ArrowDown)], 1, true, 0),
    ("prefix escape", false, vec![B, plain(Key::Escape)], 0, false, 0),
    ("prefix enter", false, vec![B, plain(Key::Enter)], 0, false, 1), ("prefix prefix", false, vec![B, B], 1, true, 0),
    ("prefix x", false, vec![B, ch('x')], 0, true, 0), ("locked chord", true, vec![B, alt(Key::ArrowDown)], 2, true, 0),
    ("locked escape", true, vec![B, plain(Key::Escape)], 0, false, 0),
    ("locked literal and enter", true, vec![B, B, B, plain(Key::Enter)], 3, true, 0),] }

#[tokio::test]
async fn typing_and_chord_cases_follow_the_popup_rules() {
    for (name, locked, keys, want_typed, want_open, want_actions) in cases() {
        let (mut app, _rx) = open_app();
        app.keyboard_locked = locked;
        press_each(&mut app, &keys);
        assert_eq!(typed(&app), want_typed, "{name}");
        assert_eq!(app.popup.is_some(), want_open, "{name}");
        assert_eq!(app.pending_actions, want_actions, "{name}");
        assert_eq!(app.keyboard_locked, locked, "{name}");
        assert!(!app.prefix.armed(), "{name}");
        if want_open {
            assert_eq!(opened(&app), Some("t5"), "{name}");
        }
    }
    let (mut app, _rx) = open_app();
    key(&mut app, Key::Char('x'), Mods::NONE, P);
    assert_eq!(app.pane.input_backlog().0, 0, "nothing reaches the parent");
}

#[rustfmt::skip]
#[tokio::test]
async fn a_prefix_armed_in_the_pane_is_not_the_workers_chord() {
    let mut app = single();
    app.live = nav_live();
    app.focused = Some("t3".into());
    app.refresh_projection();
    draw_to(&mut app, 120, 40);
    ctrl_b(&mut app, P);
    assert!(app.prefix.armed());
    let row = app.hit_map.agents.iter().find(|(_, id)| id == "t5").unwrap().0;
    press(&mut app, row);
    assert_eq!(opened(&app), Some("t5"));
    assert!(!app.prefix.armed());
    key(&mut app, Key::Char('x'), Mods::NONE, P);
    assert_eq!(typed(&app), 1);
    assert_eq!(opened(&app), Some("t5"));
}

#[rustfmt::skip]
#[tokio::test]
async fn repeats_releases_and_text_commits_follow_the_key_that_own_them() {
    let (mut app, _rx) = open_app();
    ctrl_b(&mut app, P);
    ctrl_b(&mut app, REPEAT);
    ctrl_b(&mut app, REPEAT);
    assert_eq!(typed(&app), 0);
    assert!(app.prefix.armed());

    #[rustfmt::skip]
    let cases: &[(&str, bool, &[K], usize)] = &[("double tap", false, &[B, B, B_UP][..], 2),
        ("held-back release", false, &[B, B_UP, ch('x'), ch_up('x')][..], 0),
        ("typed release", false, &[ch('a'), ch_up('a')][..], 2), ("locked replay", true, &[B, B_UP, ch('x')][..], 3),
        ("locked release after key", true, &[B, ch('y'), B_UP][..], 3),];
    for &(name, locked, keys, want) in cases {
        let (mut app, _rx) = open_app();
        app.keyboard_locked = locked;
        app.host_reports_key_releases = true;
        press_each(&mut app, keys);
        assert_eq!(typed(&app), want, "{name}");
    }
}

#[rustfmt::skip]
#[tokio::test]
async fn a_refused_keep_still_swallows_the_enter_release() {
    let mut app = multi();
    operations(&mut app);
    core_id(&mut app, "core-fake-1");
    pending_attach(&mut app);
    app.host_reports_key_releases = true;
    app.focused = Some("t1".into());
    app.refresh_projection();
    app.open_worker_popup("host-a/t5".into());
    press_each(&mut app, &[B, B_UP, plain(Key::Enter), (Key::Enter, Mods::NONE, R)]);
    assert_eq!(opened(&app), Some("host-a/t5"));
    assert_eq!(typed(&app), 0);
}

#[rustfmt::skip]
#[tokio::test]
async fn the_popup_closing_with_the_prefix_armed_leaves_nothing_armed() {
    let (mut app, _rx) = open_app();
    ctrl_b(&mut app, P);
    assert!(app.prefix.armed());
    edit_inventory(&mut app, |terms| { for terminal in terms.iter_mut().filter(|terminal| terminal.address == "t5") {
            terminal.state = "finished".into();
        }
    });
    assert!(app.popup.is_none() && !app.prefix.armed());
    key(&mut app, Key::Char('x'), Mods::NONE, P);
    assert_eq!(app.pending_actions, 0);
}

#[rustfmt::skip]
#[tokio::test]
async fn a_locked_prefix_then_x_reaches_the_worker_in_order() {
    let mut app = single();
    app.focused = Some("t3".into());
    app.refresh_projection();
    let mut requests = with_openers(&mut app);
    app.open_worker_popup("t5".into());
    let (core, params) = next_attach(&mut app, &mut requests).await;
    let mut core = serve(core, &params, 1).await;
    core.send_stream(1, hc_proto::frame::Kind::Data, b"\x1b[?9001l$ ").await;
    drive_until(&mut app, |app| { app.popup.as_ref().is_some_and(|p| p.pane.has_fresh_paint()) }).await;
    app.keyboard_locked = true;
    ctrl_b(&mut app, P);
    key(&mut app, Key::Char('x'), Mods::NONE, P);
    let mut sent = Vec::new();
    while sent.len() < 2 {
        let read = tokio::select! {
            frame = core.read_stream(1) => frame, event = app.pane_rx.recv() => {
                app.pane_event(event.expect("pane event"), Instant::now());
                continue;
            }
        };
        if read.kind == hc_proto::frame::Kind::Data {
            sent.extend_from_slice(&read.payload);
        }
    }
    assert_eq!(sent, b"\x02x");
}

#[rustfmt::skip]
#[tokio::test]
async fn a_shown_float_under_the_lock_is_unchanged_by_the_worker_chord() {
    let mut app = single();
    app.focused = Some("t3".into());
    app.refresh_projection();
    show_float(&mut app);
    app.keyboard_locked = true;
    ctrl_b(&mut app, P);
    assert!(!app.prefix.armed());
    assert_eq!(typed(&app), 1);
    key(&mut app, Key::Escape, Mods::NONE, P);
    assert!(app.popup.is_some());
    assert_eq!(typed(&app), 2);
}
