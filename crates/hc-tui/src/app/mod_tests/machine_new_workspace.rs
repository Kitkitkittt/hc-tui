//! The machine menu's New workspace (#82): a connected machine's menu offers
//! the action on that machine, and it follows the menu's row rather than the
//! active machine. Connect is withheld where it would do nothing. The
//! reviewed one-shot launch only runs on Local — a remote start, even with
//! Local selected, refuses with the Core's reason and sends nothing.

use super::empty_core_workspace::{
    adoption_of, insert_document, only_run, request_of, serve_launch, stages,
};
use super::endpoint_nav::{app_multi, spaced_term};
use super::*;
use crate::chrome::menu::ContextMenuTarget;
use crate::chrome::render::MachineHit;
use crate::sidebar::fixture::machine;
use crate::structure::Document;
use crate::testcore;
use hc_vt::{Action as VtAction, Key, Mods};
use ratatui::layout::Rect;
use serde_json::json;

fn press(key: Key) -> input::TerminalKey {
    term_key(key, Mods::NONE, VtAction::Press)
}

fn pending(app: &mut App) {
    app.open_attach = Arc::new(|_| Box::pin(std::future::pending()));
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
}

/// A menu over two online machines (`Local` and connected `host-b`), active
/// on Local with `t1` focused. The caller publishes the owned document after
/// the projection refresh, so the launch review reads the layout the fake
/// core will: a read published earlier is replaced by the fake
/// subscription's own snapshot.
fn two_machine_app() -> App {
    let mut app = app_multi(
        vec![spaced_term("t1", "work")],
        vec![machine("host-b", "connected")],
    );
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();
    assert_eq!(
        app.projection.active_endpoint_id,
        ClientEndpointId::Local,
        "the active machine stays Local"
    );
    app
}

fn operations(app: &mut App) -> mpsc::Receiver<testcore::FakeCore> {
    let (accepted, rx) = mpsc::channel(4);
    let (rpc, _sub) = testcore::openers(accepted);
    app.set_operations(rpc);
    app.view.core.as_mut().unwrap().id = "core-fake-1".into();
    rx
}

async fn settle(app: &mut App) {
    let result = tokio::time::timeout(
        testcore::DEADLINE,
        App::operation_result(&mut app.operations),
    )
    .await
    .unwrap();
    app.on_operation(result);
}

/// The machine row at the point opens its context menu; returns the item
/// labels, the menu's machine alias (`None` for Local) and its connectivity.
fn open_machine_menu(
    app: &mut App,
    endpoint: ClientEndpointId,
) -> (Vec<&'static str>, Option<String>, bool) {
    app.hit_map.machines.push(MachineHit {
        rect: Rect::new(0, 0, 12, 1),
        status_badge: Rect::default(),
        collapse_toggle: Rect::default(),
        endpoint_id: endpoint,
    });
    app.context_menu_press((1, 0));
    let menu = app
        .menu
        .as_ref()
        .expect("the machine row opens a context menu");
    let ContextMenuTarget::Machine { name, connected } = &menu.target else {
        panic!("the menu targets the machine");
    };
    let target = (name.clone(), *connected);
    let labels = menu.items().iter().map(|i| i.label).collect();
    (labels, target.0, target.1)
}

#[tokio::test]
async fn a_connected_machine_menu_offers_new_workspace_on_that_machine() {
    let mut app = two_machine_app();
    insert_document(&mut app, Document::default());
    let (labels, name, connected) =
        open_machine_menu(&mut app, ClientEndpointId::Remote("host-b".into()));
    assert!(labels.contains(&"New workspace"), "menu: {labels:?}");
    assert!(
        !labels.contains(&"Connect"),
        "a connected machine does nothing with Connect: {labels:?}"
    );
    assert_eq!(name.as_deref(), Some("host-b"), "the menu targets the row");
    assert!(connected, "host-b is online");

    let (creation, suggested) = app
        .workspace_creation_on_machine(name.as_deref())
        .expect("a connected machine is a creation target");
    assert_eq!(creation.params.on.as_deref(), Some("host-b"));
    assert_eq!(creation.params.cwd, None, "an empty machine has no cwd");
    assert_eq!(suggested, "workspace");
}

#[tokio::test]
async fn the_remote_shortcut_refuses_with_zero_dispatch_even_with_local_selected() {
    // Activating host-b's New workspace while Local is the active machine
    // still names host-b in `on`; the reviewed authority refuses it and no
    // connection, write or run reaches the Core.
    let mut app = two_machine_app();
    insert_document(&mut app, Document::default());
    let (labels, name, _) = open_machine_menu(&mut app, ClientEndpointId::Remote("host-b".into()));
    assert!(labels.contains(&"New workspace"), "menu: {labels:?}");
    assert_eq!(name.as_deref(), Some("host-b"));
    let mut accepted = operations(&mut app);

    app.menu_key(&press(Key::Enter));
    assert!(app.menu.is_none(), "the activation closes the menu");
    let notice = app
        .notice
        .as_ref()
        .expect("a refused remote creation is reported");
    assert_eq!(notice.title, "Session creation unavailable");
    assert!(
        notice.body.contains("remote start unsupported"),
        "{}",
        notice.body
    );
    assert_eq!(app.pending_actions, 0, "nothing was submitted");
    assert!(
        accepted.try_recv().is_err(),
        "a refused remote creation reached the Core"
    );
    assert_eq!(
        app.projection.active_endpoint_id,
        ClientEndpointId::Local,
        "the refusal left the active machine alone"
    );
}

#[tokio::test]
async fn local_from_a_remote_focused_workspace_runs_the_guarded_launch_on_local() {
    // A focused terminal on host-b makes it the active machine; Local's own
    // menu still creates on Local (no `on`), and because the focused anchor
    // is not a Local terminal the launch sends no cwd and lets the core use
    // its home. The frozen reviewed sequence runs against Local's one run.
    let mut app = app_multi(
        vec![spaced_term("host-b/t1", "work")],
        vec![machine("host-b", "connected")],
    );
    pending(&mut app);
    app.focused = Some("host-b/t1".into());
    app.refresh_projection();
    insert_document(&mut app, Document::default());
    assert_eq!(
        app.projection.active_endpoint_id,
        ClientEndpointId::Remote("host-b".into())
    );

    let (labels, name, connected) = open_machine_menu(&mut app, ClientEndpointId::Local);
    assert!(labels.contains(&"New workspace"), "menu: {labels:?}");
    assert_eq!(name, None, "Local's row names no remote alias");
    assert!(connected, "Local is always online");

    let rx = operations(&mut app);
    let server = tokio::spawn(serve_launch(rx));
    app.menu_key(&press(Key::Enter));
    assert!(app.menu.is_none());
    assert_eq!(app.pending_actions, 1);
    settle(&mut app).await;
    assert_eq!(app.pending_actions, 0);
    let notice = app.notice.as_ref().expect("the launch reports its receipt");
    assert_eq!(notice.title, "Session ready", "{}", notice.body);

    let (calls, spawned, document) = server.await.unwrap();
    let run = only_run(&calls);
    assert!(run["on"].is_null(), "a local launch names no remote alias");
    assert!(
        run.get("cwd").is_none(),
        "a remote anchor's folder is not a Local cwd: {run}"
    );
    assert_eq!(
        stages(&calls, &request_of(run)),
        ["reserved", "claimed", "created", "placed"]
    );
    assert_eq!(
        calls.iter().filter(|(m, _)| m == "terminal.list").count(),
        1
    );
    assert_eq!(calls.iter().filter(|(m, _)| m == "terminal.get").count(), 2);
    assert_eq!(document.focus, None, "the placement activated shared focus");
    let adoption = adoption_of(&document, run);
    assert_eq!(adoption.machine, None, "adopted on Local");
    assert!(adoption.name.is_empty(), "{adoption:?}");
    assert!(!adoption.custom_label);
    // The fake core echoes the run's own cwd, so "no cwd sent" is visible
    // in the spawned record too — Local starts in its own default.
    assert_eq!(spawned["cwd"], "");
}

#[tokio::test]
async fn the_new_workspace_action_follows_the_sidebar_highlight() {
    // The sidebar's only "selected row" is the Navigate/mobile picker
    // highlight (a workspace). A highlight on host-b's workspace makes the
    // `new workspace` action create on host-b even though the focused pane
    // and active machine are Local.
    let mut app = app_multi(
        vec![
            spaced_term("t1", "work"),
            spaced_term("host-b/t2", "remote"),
        ],
        vec![machine("host-b", "connected")],
    );
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();
    assert_eq!(app.projection.active_endpoint_id, ClientEndpointId::Local);

    let remote = app
        .projection
        .endpoints
        .iter()
        .find(|e| e.endpoint_id == ClientEndpointId::Remote("host-b".into()))
        .and_then(|e| e.snapshot.as_deref())
        .and_then(|s| s.workspaces.first())
        .expect("host-b lists a workspace");
    let target = crate::chrome::navigate::navigation_target(
        &app.projection.endpoints,
        &ClientEndpointId::Remote("host-b".into()),
        &remote.workspace_id,
    )
    .expect("host-b workspace is a navigation target");
    app.navigate_target = Some(target);

    let (creation, _) = app.workspace_creation().unwrap();
    assert_eq!(creation.params.on.as_deref(), Some("host-b"));
}

#[tokio::test]
async fn a_disconnected_machine_keeps_connect() {
    let mut app = app_multi(
        vec![spaced_term("t1", "work")],
        vec![machine("host-b", "unreachable")],
    );
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();

    let (labels, name, connected) =
        open_machine_menu(&mut app, ClientEndpointId::Remote("host-b".into()));
    assert!(labels.contains(&"Connect"), "menu: {labels:?}");
    assert!(!labels.contains(&"New workspace"), "menu: {labels:?}");
    assert_eq!(name.as_deref(), Some("host-b"));
    assert!(!connected, "an unreachable machine is not connected");
}
