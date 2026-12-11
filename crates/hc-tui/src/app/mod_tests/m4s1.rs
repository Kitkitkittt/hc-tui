use super::empty_core_workspace::{
    adoption_of, insert_document, live_store, only_run, placed_address, request_of,
    serve_launch_with, stages,
};
use super::*;
use crate::app::input::{MouseButton, MouseEventKind};
use crate::chrome::menu::{ContextMenuAction, ContextMenuTarget};
use crate::chrome::render::{ClientMobileTarget, MachineHit, PaneHit};
use crate::input::KeybindAction as A;
use crate::testcore;
use hc_vt::{Action, Key, Mods};
use ratatui::layout::Rect;
use serde_json::json;

fn pending(app: &mut App) {
    app.open_attach = Arc::new(|_| Box::pin(std::future::pending()));
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
}

/// Routes layout actions at a fake core answering as `core-fake-1`.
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

fn press(key: Key) -> input::TerminalKey {
    term_key(key, Mods::NONE, Action::Press)
}

fn clear_rename(app: &mut App) {
    app.dialog_key(&term_key(Key::Char('c'), Mods::CTRL, Action::Press));
}

#[tokio::test]
async fn a_workspace_right_click_opens_the_reference_menu_and_rename_writes_the_adoption() {
    let mut app = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    pending(&mut app);
    draw_to(&mut app, 120, 40);
    let hit = app
        .hit_map
        .workspaces
        .iter()
        .find(|h| h.endpoint_id == ClientEndpointId::Local)
        .unwrap()
        .clone();
    app.context_menu_press((hit.rect.x, hit.rect.y));
    let Some(menu) = &app.menu else {
        panic!("the workspace row opens a context menu")
    };
    let ContextMenuTarget::Workspace { workspace_id, .. } = &menu.target else {
        panic!("the menu targets the clicked workspace")
    };
    assert_eq!(workspace_id, &hit.workspace_id);
    let labels: Vec<_> = app
        .menu
        .as_ref()
        .unwrap()
        .items()
        .iter()
        .map(|i| i.label)
        .collect();
    assert_eq!(labels[..2], ["Rename", "Close"]);
    let mut rx = operations(&mut app);
    let server = tokio::spawn(async move {
        let mut core = rx.recv().await.unwrap();
        core.read_hello().await;
        core.answer_hello(true, &["doc.get", "doc.set"], &[]).await;
        let read = core.read_request().await;
        core.reply(&read["id"], json!({"value":null,"version":0}))
            .await;
        let write = core.read_request().await;
        assert_eq!(write["method"], "doc.set");
        let adoption = &write["params"]["value"]["adoptions"]["0:/space:4:work"];
        assert_eq!(adoption["name"], "renamed");
        assert_eq!(adoption["custom_label"], true);
        core.reply(&write["id"], json!({"version":1})).await;
    });
    // Item 0 is "Rename": Enter opens the rename dialog.
    app.menu_key(&press(Key::Enter));
    let Some(dialog) = &app.dialog else {
        panic!("rename opens a dialog")
    };
    let super::super::dialogs::Target::Workspace { .. } = dialog.target else {
        panic!("the dialog persists a workspace adoption")
    };
    clear_rename(&mut app);
    app.insert_dialog_text("renamed");
    app.dialog_key(&press(Key::Enter));
    settle(&mut app).await;
    assert_eq!(app.pending_actions, 0);
    assert!(app.notice.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn a_machine_connect_activation_reaches_the_wire_without_a_dialog() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    pending(&mut app);
    app.hit_map.machines.push(MachineHit {
        rect: Rect::new(0, 0, 12, 1),
        status_badge: Rect::default(),
        collapse_toggle: Rect::default(),
        endpoint_id: ClientEndpointId::Remote("host-b".into()),
    });
    app.context_menu_press((1, 0));
    let Some(menu) = &app.menu else {
        panic!("the machine row opens a context menu")
    };
    let ContextMenuTarget::Machine { name, .. } = &menu.target else {
        panic!("the menu targets the machine")
    };
    assert_eq!(name.as_deref(), Some("host-b"));
    let actions: Vec<_> = app
        .menu
        .as_ref()
        .unwrap()
        .items()
        .iter()
        .map(|i| i.action)
        .collect();
    assert_eq!(
        actions,
        [
            ContextMenuAction::MachineConnect,
            ContextMenuAction::MachineRename,
            ContextMenuAction::MachineRemove,
        ]
    );
    let mut rx = operations(&mut app);
    let server = tokio::spawn(async move {
        let mut core = rx.recv().await.unwrap();
        core.read_hello().await;
        core.answer_hello(true, &["machine.connect"], &[]).await;
        let req = core.read_request().await;
        assert_eq!(req["method"], "machine.connect");
        assert_eq!(req["params"]["machine"], "host-b");
        core.reply(&req["id"], json!({})).await;
    });
    app.menu_key(&press(Key::Enter));
    assert!(app.menu.is_none());
    settle(&mut app).await;
    assert_eq!(app.pending_actions, 0);
    assert!(app.notice.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn machine_dialogs_submit_add_rename_and_remove() {
    use super::super::dialogs::Target;
    for (open, method, params) in [
        ("add", "machine.add", json!({"target": "alice@host-b"})),
        (
            "rename",
            "machine.rename",
            json!({"machine": "host-b", "new_name": "build-box"}),
        ),
        ("remove", "machine.rm", json!({"machine": "host-b"})),
    ] {
        let mut app = app_with_spaces(&[("t1", "work")]);
        pending(&mut app);
        let mut rx = operations(&mut app);
        let server = tokio::spawn(async move {
            let mut core = rx.recv().await.unwrap();
            core.read_hello().await;
            core.answer_hello(true, &[method], &[]).await;
            let req = core.read_request().await;
            assert_eq!(req["method"], method);
            assert_eq!(req["params"], params);
            core.reply(&req["id"], json!({})).await;
        });
        match open {
            "add" => {
                app.machine_add();
                assert!(matches!(
                    app.dialog.as_ref().unwrap().target,
                    Target::MachineAdd
                ));
                app.insert_dialog_text("alice@host-b");
            }
            "rename" => {
                app.machine_rename("host-b".into());
                assert!(matches!(
                    app.dialog.as_ref().unwrap().target,
                    Target::MachineRename { .. }
                ));
                // The prefilled name is selected: typing replaces it.
                app.insert_dialog_text("build-box");
            }
            _ => {
                app.machine_remove("host-b".into());
                assert!(matches!(
                    app.dialog.as_ref().unwrap().target,
                    Target::MachineRemove { .. }
                ));
            }
        }
        app.dialog_key(&press(Key::Enter));
        settle(&mut app).await;
        assert_eq!(app.pending_actions, 0, "{open}");
        assert!(app.notice.is_none(), "{open}");
        server.await.unwrap();
    }
}

#[tokio::test]
async fn new_workspace_reserves_claims_runs_once_and_places_in_the_frozen_order() {
    let mut app = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    pending(&mut app);
    app.focused = Some("t1".into());
    insert_document(&mut app, crate::structure::Document::default());
    app.refresh_projection();
    let rx = operations(&mut app);
    let server = tokio::spawn(serve_launch_with(
        rx,
        vec![live_store("t1", "/home/user/proj", "work", "tab")],
    ));

    app.on_action(A::NewWorkspace, 80);
    assert_eq!(app.pending_actions, 1);
    settle(&mut app).await;
    assert_eq!(app.pending_actions, 0);
    // `Session ready` is the success notice; a refusal would carry a title.
    let notice = app.notice.as_ref().expect("the launch reports its receipt");
    assert_eq!(notice.title, "Session ready");

    let (calls, spawned, document) = server.await.unwrap();
    let run = only_run(&calls);
    assert_eq!(run["keep"], true);
    assert_eq!(run["no_parent"], true);
    assert_eq!(run["no_notify"], true);
    assert_eq!(run["labels"]["herdr.seen"], "0");
    assert!(
        !run["labels"]["herdr.space"].as_str().unwrap().is_empty(),
        "a workspace launch names its own raw space label"
    );
    assert_eq!(run["cwd"], "/home/user/proj", "it opens where t1 works");
    // Frozen order: scan, reserve, claim, run, exact read, Created mark,
    // placement read, the placement's own read of the spawned record, and
    // one final Placed write. One request, one run, two reads of the shell.
    assert_eq!(
        stages(&calls, &request_of(run)),
        ["reserved", "claimed", "created", "placed"]
    );
    assert_eq!(
        calls.iter().filter(|(m, _)| m == "terminal.list").count(),
        1
    );
    assert_eq!(calls.iter().filter(|(m, _)| m == "terminal.run").count(), 1);
    assert_eq!(calls.iter().filter(|(m, _)| m == "terminal.get").count(), 2);
    let address = spawned["address"].as_str().unwrap().to_owned();
    let reads: Vec<String> = calls
        .iter()
        .filter(|(m, _)| m == "terminal.get")
        .map(|(_, params)| params["terminal"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(reads, vec![address.clone(), address.clone()]);
    assert_eq!(document.adoptions.len(), 1);
    let adoption = adoption_of(&document, run);
    assert!(
        adoption.name.is_empty(),
        "the reviewed slot stores the empty, non-custom label"
    );
    assert!(!adoption.custom_label);
    assert_eq!(placed_address(&document, &address), address);
}

#[tokio::test]
async fn the_mobile_new_workspace_target_suspends_the_switcher_and_dispatches() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    pending(&mut app);
    app.focused = Some("t1".into());
    app.mode = Mode::Navigate;
    insert_document(&mut app, crate::structure::Document::default());
    app.refresh_projection();
    let rx = operations(&mut app);
    let server = tokio::spawn(serve_launch_with(
        rx,
        vec![live_store("t1", "/home/user/proj", "work", "tab")],
    ));

    app.on_mobile_target(&ClientMobileTarget::NewWorkspace);
    assert!(app.mobile_switcher_suspended);
    settle(&mut app).await;
    assert_eq!(app.pending_actions, 0);
    app.resume_mobile_switcher_if_ready();
    assert!(!app.mobile_switcher_suspended);
    let (calls, spawned, document) = server.await.unwrap();
    let run = only_run(&calls);
    assert_eq!(run["cwd"], "/home/user/proj");
    assert_eq!(
        stages(&calls, &request_of(run)),
        ["reserved", "claimed", "created", "placed"]
    );
    let address = spawned["address"].as_str().unwrap().to_owned();
    assert_eq!(placed_address(&document, &address), address);
}

#[tokio::test]
async fn escape_and_an_outside_press_close_the_menu() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    pending(&mut app);
    app.hit_map.panes.push(PaneHit {
        rect: Rect::new(0, 0, 20, 10),
        inner_rect: Rect::new(0, 0, 20, 10),
        scrollbar_rect: None,
        scroll: None,
        pane_id: "t1".into(),
    });
    app.context_menu_press((2, 2));
    assert!(app.menu.is_some());
    app.menu_key(&press(Key::Escape));
    assert!(app.menu.is_none());
    app.context_menu_press((2, 2));
    assert!(app.menu.is_some());
    app.menu_mouse(input::MouseInput {
        kind: MouseEventKind::Down(MouseButton::Left),
        col: 60,
        row: 20,
        mods: Mods::NONE,
        sgr_position: None,
    });
    assert!(app.menu.is_none());
}

#[tokio::test]
async fn the_passthrough_toggle_round_trips_through_the_menu() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();
    app.hit_map.panes.push(PaneHit {
        rect: Rect::new(0, 0, 20, 10),
        inner_rect: Rect::new(0, 0, 20, 10),
        scrollbar_rect: None,
        scroll: None,
        pane_id: "t1".into(),
    });
    app.context_menu_press((2, 2));
    let items = app.menu.as_ref().unwrap().items();
    let toggle = items
        .iter()
        .position(|i| i.action == ContextMenuAction::ToggleRightClickPassthrough)
        .unwrap();
    assert_eq!(items[toggle].label, "Send right-clicks to pane");
    for _ in 0..toggle {
        app.menu_key(&press(Key::ArrowDown));
    }
    app.menu_key(&press(Key::Enter));
    assert!(app.right_click_panes.contains("t1"));
    app.context_menu_press((2, 2));
    let items = app.menu.as_ref().unwrap().items();
    let toggle = items
        .iter()
        .position(|i| i.action == ContextMenuAction::ToggleRightClickPassthrough)
        .unwrap();
    assert_eq!(items[toggle].label, "Use Herdr right-click menu");
}

/// An unproven shortcut — a stale inventory here — reports the refusal
/// without running anything or activating shared focus.
#[tokio::test]
async fn an_unproven_shortcut_refuses_without_a_launch_or_a_focus_change() {
    let mut app = app_with_spaces(&[("t1", "work")]);
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();
    app.view
        .inventory_mut()
        .heartbeat(&hc_proto::events::HeartbeatParams { seq: 9 });
    assert!(app.view.inventory.is_stale());
    let mut accepted = operations(&mut app);

    app.on_action(A::NewWorkspace, 80);
    let notice = app.notice.as_ref().expect("a stale inventory is refused");
    assert_eq!(notice.title, "Session creation unavailable");
    assert_eq!(app.pending_actions, 0);
    assert_eq!(
        app.focused.as_deref(),
        Some("t1"),
        "the shortcut moved focus"
    );
    assert!(
        accepted.try_recv().is_err(),
        "the shortcut reached the Core"
    );
}

/// A shortcut whose derived creation names a remote machine (`on`) refuses
/// with the Core's reason; the operation boundary proves nothing was sent.
#[tokio::test]
async fn a_remote_shortcut_refuses_instead_of_running_on_that_machine() {
    let mut app = app_with_spaces(&[("host-a/t3", "work")]);
    pending(&mut app);
    app.view.machines = Some(vec![crate::sidebar::fixture::machine(
        "host-a",
        "connected",
    )]);
    app.focused = Some("host-a/t3".into());
    app.refresh_projection();
    let (creation, _) = app.workspace_creation().unwrap();
    assert_eq!(creation.params.on.as_deref(), Some("host-a"));
    let mut accepted = operations(&mut app);

    app.on_action(A::NewWorkspace, 80);
    let notice = app.notice.as_ref().expect("a remote shortcut is refused");
    assert_eq!(notice.title, "Session creation unavailable");
    assert!(
        notice.body.contains("remote start unsupported"),
        "{}",
        notice.body
    );
    assert_eq!(app.pending_actions, 0);
    assert!(
        accepted.try_recv().is_err(),
        "a remote shortcut reached the Core"
    );
}

/// An unlabelled folder space needs a promotion pass first; the ordinary
/// reviewed shell path refuses it rather than run a terminal whose
/// placement it cannot prove.
#[tokio::test]
async fn a_promotion_shortcut_refuses_before_running() {
    let mut term = crate::sidebar::fixture::term("t1");
    term.cwd = "/home/user/proj".into();
    let mut app = app_with_terms(vec![term]);
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();
    let split = app
        .creation(Some(true), false)
        .expect("a split is possible");
    assert!(
        split.promotion.is_some(),
        "the folder space is promoted by a split"
    );
    let mut accepted = operations(&mut app);

    app.on_action(A::SplitVertical, 80);
    let notice = app.notice.as_ref().expect("a promotion split is refused");
    assert_eq!(notice.title, "Session creation unavailable");
    assert!(
        notice
            .body
            .contains("requires changing existing terminal ownership"),
        "{}",
        notice.body
    );
    assert_eq!(app.pending_actions, 0);
    assert!(
        accepted.try_recv().is_err(),
        "a promotion shortcut reached the Core"
    );
}
