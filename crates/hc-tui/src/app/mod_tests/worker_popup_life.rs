//! The worker popup's title bar, keep refusal, lifetime, and view/seen
//! behaviour.
use super::image_paste::{core_id, operations};
use super::pane_cache::{drive_until, next_attach, serve, with_openers};
use super::worker_popup::{multi, press, single};
use super::*;
use crate::app::float::FloatKey;
use crate::chrome::status::AgentStatus;
use hc_proto::frame::Kind;

#[rustfmt::skip]
fn open_in(mut app: App, terminal: &str) -> App {
    app.focused = app.focused.take().or(Some("t3".into()));
    app.refresh_projection();
    app.open_worker_popup(terminal.into());
    draw_to(&mut app, 120, 40);
    app
}

#[rustfmt::skip]
fn status_of(app: &App, id: &str) -> AgentStatus {
    app.projection.snapshot.agents.iter().find(|agent| agent.pane_id == id).unwrap().agent_status
}

#[rustfmt::skip]
fn bar(app: &mut App) -> (String, ratatui::backend::TestBackend) {
    let backend = draw_to(app, 120, 40);
    let line = screen_lines(&backend).into_iter().find(|line| line.contains("↗ keep")).expect("a title bar");
    (line, backend)
}

#[rustfmt::skip]
fn open_single() -> App {
    open_in(single(), "t5")
}

#[rustfmt::skip]
#[tokio::test]
async fn the_title_bar_has_the_worker_status_name_parent_and_buttons_in_the_overlay() {
    let mut app = open_single();
    let (line, backend) = bar(&mut app);
    let dot = crate::chrome::status::status_icon(AgentStatus::Blocked, app.shell.status_indicators);
    for part in [dot, "bwau-1", "blocked", "from t3", "↗ keep", "×"] {
        assert!(line.contains(part), "{part:?} missing in {line:?}");
    }
    let buttons = app.hit_map.extra.popup_buttons.unwrap();
    let row = screen_lines(&backend).iter().position(|l| l == &line).unwrap() as u16;
    for (rect, text) in [(buttons.keep, "↗ keep"), (buttons.close, "×")] {
        assert_eq!(rect.y, row);
        assert!(line.chars().skip(rect.x as usize).take(rect.width as usize).collect::<String>().contains(text));
    }

    super::worker_fixture::edit_inventory(&mut app, |terms| { terms.iter_mut().find(|t| t.address == "t5").unwrap()
            .labels.insert("herdr.title".into(), "zq".repeat(50));
    });
    app.open_worker_popup("t5".into());
    let (line, _) = bar(&mut app);
    assert!(!line.contains("zq"), "{line:?}");
}

#[rustfmt::skip]
#[tokio::test]
async fn the_title_names_the_parent_or_falls_back_and_hides_missing_status() {
    for (name, expected) in [(Some("task-1"), "from task-1"), (None, "from t3"), (Some(""), "from t3"),] {
        let mut app = single();
        super::worker_fixture::edit_inventory(&mut app, |terms| {
            terms.iter_mut().find(|t| t.address == "t3").unwrap().name = name.map(str::to_owned);
        });
        let mut app = open_in(app, "t5");
        assert!(bar(&mut app).0.contains(expected), "{name:?}");
    }
    let mut app = single();
    super::worker_fixture::edit_inventory(&mut app, |terms| { let mut plain = crate::sidebar::fixture::term("t6");
        plain.created_ms = 1;
        plain.parent = Some("t3".into());
        plain.name = Some("plain".into());
        terms.push(plain);
    });
    let mut app = open_in(app, "t6");
    let line = bar(&mut app).0;
    assert!(line.contains("plain") && !line.contains("unknown"), "{line:?}");
}

#[rustfmt::skip]
#[tokio::test]
async fn keep_on_another_machines_worker_is_refused_and_leaves_the_popup_open() {
    let mut app = multi();
    operations(&mut app);
    core_id(&mut app, "core-fake-1");
    app.focused = Some("t1".into());
    app.refresh_projection();
    let mut app = open_in(app, "host-a/t5");
    let keep = app.hit_map.extra.popup_buttons.unwrap().keep;
    press(&mut app, keep);
    let notice = app.notice.as_ref().expect("a refusal notice");
    assert_eq!(notice.title, "Keep unavailable");
    assert!(notice.body.contains("that terminal's machine"), "{}", notice.body);
    assert_eq!(app.pending_actions, 0);
}

#[rustfmt::skip]
#[tokio::test]
async fn the_worker_leaving_the_inventory_closes_the_popup() {
    let mut app = open_single();
    super::worker_fixture::edit_inventory(&mut app, |terms| terms.retain(|t| t.address != "t5"));
    assert!(app.popup.is_none());
}

#[rustfmt::skip]
fn unseen_done_app(id: &str) -> App {
    let mut app = single();
    super::worker_fixture::edit_inventory(&mut app, |terms| {
        for term in terms.iter_mut().filter(|term| term.address == id) {
            term.status.as_mut().unwrap().state = "done".into();
            term.turn = 5;
            term.labels.insert("herdr.seen".into(), "0".into());
        }
    });
    app.focused = Some("t3".into());
    app.refresh_projection();
    app
}

#[rustfmt::skip]
fn seen_writes(app: &mut App) -> Vec<(String, u64)> {
    let rx = app.seen_req_rx.as_mut().expect("no seen worker started");
    std::iter::from_fn(|| rx.try_recv().ok()).map(|write| (write.terminal, write.turn)).collect()
}

#[rustfmt::skip]
async fn paint_popup(app: &mut App,
    requests: &mut mpsc::Receiver<(crate::testcore::FakeCore, hc_proto::terminal::AttachParams)>,
) -> crate::testcore::FakeCore {
    let (core, params) = next_attach(app, requests).await;
    let mut core = serve(core, &params, 1).await;
    core.send_stream(1, Kind::Data, b"\x1b[?9001lhello").await;
    drive_until(app, |app| { app.popup.as_ref().is_some_and(|p| p.pane.has_fresh_paint()) }).await;
    core
}

#[rustfmt::skip]
#[tokio::test]
async fn reading_a_done_worker_in_the_popup_marks_it_seen() {
    let mut app = unseen_done_app("t5");
    assert_eq!(status_of(&app, "t5"), AgentStatus::Idle);
    let mut requests = with_openers(&mut app);
    app.open_worker_popup("t5".into());
    let _core = paint_popup(&mut app, &mut requests).await;
    draw_to(&mut app, 120, 40);
    assert_eq!(status_of(&app, "t5"), AgentStatus::Idle);
    app.share_seen();
    assert_eq!(seen_writes(&mut app), [("t5".to_owned(), 5)]);
}

#[rustfmt::skip]
#[tokio::test]
async fn a_painted_worker_kept_later_shows_no_stale_unread_marker() {
    let mut app = unseen_done_app("t5");
    let mut requests = with_openers(&mut app);
    app.open_worker_popup("t5".into());
    let _core = paint_popup(&mut app, &mut requests).await;
    draw_to(&mut app, 120, 40);
    assert_eq!(status_of(&app, "t5"), AgentStatus::Idle);
    super::worker_fixture::edit_inventory(&mut app, |terms| {
        for terminal in terms.iter_mut().filter(|terminal| terminal.address == "t5") {
            terminal.labels.insert("herdr.space".into(), "S".into());
            terminal.labels.insert("herdr.tab".into(), "kept".into());
        }
    });
    assert_eq!(status_of(&app, "t5"), AgentStatus::Idle, "the popup acknowledged the completion");
}

#[rustfmt::skip]
#[tokio::test]
async fn only_an_open_worker_counts_as_viewed_for_seen() {
    let mut app = unseen_done_app("t5");
    app.open_worker_popup("t5".into());
    draw_to(&mut app, 120, 40);
    app.share_seen();
    assert_eq!(seen_writes(&mut app), [("t5".to_owned(), 5)]);

    for persistent in [false, true] {
        let mut app = unseen_done_app("t9");
        let mut requests = with_openers(&mut app);
        let mut pane = app.new_pane();
        pane.want(Some(pane::Spec { terminal: "t9".into(), role: pane::Role::Active, }));
        pane.on_view(&app.view);
        let key = persistent.then(|| FloatKey { owner: app.focused_owner_key().expect("a focused tab"),
            command: "alt+f".into(), });
        app.popup = Some(popup::PopupState { pane, terminal: "t9".into(), width: None, height: None, owner_tab: None,
            persistent, key, created_ms: app.view.inventory.get("t9").unwrap().created_ms, seen: true, worker: None, });
        let _core = paint_popup(&mut app, &mut requests).await;
        draw_to(&mut app, 120, 40);
        app.share_seen();
        assert_eq!(status_of(&app, "t9"), AgentStatus::Done, "persistent={persistent}");
        assert_eq!(seen_writes(&mut app), [], "persistent={persistent}");
    }
}

#[rustfmt::skip]
#[tokio::test]
async fn after_the_popup_closes_a_new_completion_is_not_marked_seen() {
    let mut app = unseen_done_app("t5");
    let mut requests = with_openers(&mut app);
    app.open_worker_popup("t5".into());
    let _core = paint_popup(&mut app, &mut requests).await;
    draw_to(&mut app, 120, 40);
    app.share_seen();
    assert_eq!(seen_writes(&mut app), [("t5".to_owned(), 5)]);
    app.close_popup();
    super::worker_fixture::edit_inventory(&mut app, |terms| { terms.iter_mut().find(|term| term.address == "t5")
            .unwrap().turn = 6;
    });
    draw_to(&mut app, 120, 40);
    app.share_seen();
    assert_eq!(seen_writes(&mut app), [], "no longer viewed");
    assert_eq!(status_of(&app, "t5"), AgentStatus::Idle);
}
