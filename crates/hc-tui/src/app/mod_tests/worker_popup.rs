//! Worker terminals that get no tab: creation never labels one, and their
//! rows open the popup without moving focus.
use super::worker_fixture::{click_agent, draw, focus};
use super::*;
use crate::chrome::render::ClientMobileTarget;
use crate::input::KeybindAction as A;
use hc_proto::terminal::Terminal;

pub(super) use super::worker_fixture::{child, multi, opened, press, row_app, single, spaced};

#[rustfmt::skip]
fn worker(address: &str, parent: &str, created_ms: u64) -> Terminal {
    let mut terminal = crate::sidebar::fixture::term(address);
    terminal.created_ms = created_ms;
    terminal.parent = Some(parent.into());
    terminal.name = Some("bwau-1".into());
    terminal
}

#[rustfmt::skip]
fn nesting(terms: Vec<Terminal>) -> App {
    let mut app = app_with_terms(terms);
    app.shell.nest_worker_terminals = true;
    app.focused = Some("t3".into());
    app.refresh_projection();
    app
}

#[rustfmt::skip]
fn promoted(app: &App) -> Vec<String> {
    app.creation(None, false).unwrap().promotion.expect("the unlabelled space is promoted").members.into_iter()
        .map(|member| member.terminal).collect()
}

#[rustfmt::skip]
#[tokio::test]
async fn creation_promotions_match_the_projection_with_and_without_nesting() {
    for (nest, expected) in [(true, vec!["t3"]), (false, vec!["t3", "t5"])] {
        let mut app = nesting(vec![crate::sidebar::fixture::term("t3"), worker("t5", "t3", 1)]);
        app.shell.nest_worker_terminals = nest;
        app.refresh_projection();
        assert_eq!(promoted(&app), expected, "nest={nest}");
    }
}

#[rustfmt::skip]
#[tokio::test]
async fn the_creation_re_read_drops_what_the_projection_drops() {
    // A popup-owned terminal is not projected, so its worker is an orphan
    // there and sits in the space as a tab. The re-read must agree.
    let mut popup = crate::sidebar::fixture::term("t7");
    popup.created_ms = 1;
    popup.labels.insert(popup::POPUP_LABEL.into(), "1".into());
    let app = nesting(vec![crate::sidebar::fixture::term("t3"), popup, worker("t8", "t7", 2)]);
    assert_eq!(promoted(&app), ["t3", "t8"]);
}

#[rustfmt::skip]
fn drawn_single(headers: bool) -> App {
    let mut app = single();
    app.shell.agent_panel_space_headers = headers;
    focus(&mut app, "t3");
    draw(&mut app);
    app
}

#[rustfmt::skip]
#[tokio::test]
async fn worker_rows_open_with_or_without_headers_and_ordinary_rows_still_focus() {
    for headers in [true, false] {
        let mut app = drawn_single(headers);
        assert_eq!(app.hit_map.extra.agent_space_headers.is_empty(), !headers);
        click_agent(&mut app, "t5");
        assert_eq!(opened(&app), Some("t5"), "headers={headers}");
        assert_eq!(app.focused.as_deref(), Some("t3"), "headers={headers}");

        let mut app = drawn_single(headers);
        click_agent(&mut app, "t9");
        assert!(app.popup.is_none());
        assert_eq!(app.focused.as_deref(), Some("t9"), "headers={headers}");
    }
}

#[rustfmt::skip]
#[tokio::test]
async fn focus_agent_next_agent_and_the_mobile_switcher_open_a_worker_in_place() {
    let mut app = drawn_single(true);
    assert_eq!(crate::chrome::agents::ordered_agent_pane_ids(&app.projection.snapshot, app.shell.agent_panel_sort),
        ["t3", "t5", "t9"]
    );
    app.on_action(A::FocusAgent(1), 120);
    assert_eq!(opened(&app), Some("t5"));
    assert_eq!(app.focused.as_deref(), Some("t3"));
    app.close_popup();

    app.on_action(A::NextAgent, 120);
    assert_eq!(opened(&app), Some("t5"));
    assert_eq!(app.focused.as_deref(), Some("t3"));
    app.close_popup();

    app.mode = Mode::Navigate;
    app.on_mobile_target(&ClientMobileTarget::Agent { endpoint_id: crate::chrome::snapshot::ClientEndpointId::Local,
        pane_id: "t5".into(), });
    assert_eq!(opened(&app), Some("t5"));
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.navigate_target.is_none());
    assert_eq!(app.focused.as_deref(), Some("t3"));
}

#[rustfmt::skip]
#[tokio::test]
async fn a_remote_worker_opens_from_its_row_and_the_endpoint_walk() {
    let mut app = multi();
    focus(&mut app, "t1");
    draw(&mut app);
    let rect = app.hit_map.endpoint_agents.iter().find(|(_, _, id)| id == "host-a/t5")
        .expect("the remote worker row is drawn").0;
    press(&mut app, rect);
    assert_eq!(opened(&app), Some("host-a/t5"));
    assert_eq!(app.focused.as_deref(), Some("t1"));

    app.close_popup();
    focus(&mut app, "host-a/t3");
    app.on_action(A::NextAgent, 120);
    assert_eq!(opened(&app), Some("host-a/t5"));
    assert_eq!(app.focused.as_deref(), Some("host-a/t3"));
}

#[rustfmt::skip]
#[tokio::test]
async fn a_restored_focus_on_a_now_hidden_worker_moves_to_its_parent() {
    let mut app = single();
    app.view.documents_mut().insert(
        hc_proto::watch::DocKey { machine: None, name: "hc-tui".into() },
        Arc::new(hc_proto::watch::Document {
            value: serde_json::json!({"schema":1,"focus":"t5"}), version: 1, ..Default::default()
        }),
    );
    app.reconcile_published_view();
    assert_eq!(app.focused.as_deref(), Some("t3"));
    assert!(app.projection.snapshot.focused_tab_id.is_some());
    assert!(app.projection.snapshot.panes.iter().any(|pane| pane.pane_id == "t3"));
}

#[rustfmt::skip]
#[tokio::test]
async fn reloading_nesting_on_moves_focus_off_a_now_hidden_worker() {
    let mut app = single();
    app.shell.nest_worker_terminals = false;
    focus(&mut app, "t5");
    assert!(app.projection.snapshot.panes.iter().any(|pane| pane.pane_id == "t5"));
    let root = crate::test_support::TestDir::new("hctui-worker-reload");
    app.shell.local_config_path = root.join("config.toml");
    std::fs::write(&app.shell.local_config_path, "[ui]\n").unwrap();
    app.on_action(A::ReloadConfig, 120);
    assert!(app.shell.nest_worker_terminals);
    assert_eq!(app.focused.as_deref(), Some("t3"));
    assert!(app.projection.snapshot.focused_tab_id.is_some());
}
