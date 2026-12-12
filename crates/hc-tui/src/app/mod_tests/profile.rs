//! Saved layout profiles and transient zoom, exercised through the real
//! projection: preference persistence, classic fallback, per-workspace
//! restore, and a zoom that never survives a relaunch.
use super::*;
use crate::layout::LayoutProfile;
use crate::structure::Tree;
use hc_proto::watch::DocKey;
use hc_vt::{Action, Key, Mods};
use serde_json::json;

fn pending(app: &mut App) {
    app.open_attach = Arc::new(|_| Box::pin(std::future::pending()));
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
}

/// Two panes of one space, saved as an uneven split so the manual ratio is
/// observable across a profile swap.
fn split_app() -> App {
    let mut app = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();
    let tab = app.projection.snapshot.focused_tab_id.clone().unwrap();
    let key = crate::project::layout_key(None, &tab);
    let split = Tree::split(Tree::pane("t1"), Tree::pane("t2"), true, 0.25);
    doc(&mut app, json!({"schema":1,"tabs":{key:{"root":split}}}), 1);
    app
}

fn doc(app: &mut App, value: serde_json::Value, version: u64) {
    app.view.documents_mut().insert(
        DocKey {
            machine: None,
            name: "hc-tui".into(),
        },
        Arc::new(hc_proto::watch::Document {
            value,
            version,
            ..Default::default()
        }),
    );
    app.reconcile_published_view();
}

fn project_rects(app: &App, area: ratatui::layout::Rect) -> Vec<(String, ratatui::layout::Rect)> {
    let tab = app.projection.snapshot.focused_tab_id.as_ref().unwrap();
    let root = app.projection.layouts[tab].view_root().cloned().unwrap();
    let (layout, ids) = root.layout(app.focused.as_deref());
    layout
        .panes(area)
        .into_iter()
        .map(|pane| (ids[&pane.id].clone(), pane.rect))
        .collect()
}

#[tokio::test]
async fn unset_and_classic_workspaces_keep_the_published_tree_and_manual_ratio() {
    let mut app = split_app();
    let area = ratatui::layout::Rect::new(0, 0, 100, 40);
    // Unset: the projection carries no presentation, so geometry is canonical.
    let tab = app.projection.snapshot.focused_tab_id.clone().unwrap();
    assert!(app.projection.layouts[&tab].presentation.is_none());
    assert_eq!(app.current_layout_profile(), LayoutProfile::Classic);
    let rects = project_rects(&app, area);
    assert_eq!(rects[0].1.height, 10, "0.25 manual ratio survives");
    assert_eq!(rects[1].1.height, 30);

    // An explicit Classic is byte-identical to the unset workspace.
    let key = crate::project::layout_key(None, &tab);
    let workspace = app
        .projection
        .snapshot
        .focused_workspace_id
        .clone()
        .unwrap();
    let space_key = crate::project::layout_key(None, &workspace);
    doc(
        &mut app,
        json!({"schema":1,"profiles":{space_key:"classic"},"tabs":{key:{"root":
            {"type":"split","vertical":true,"ratio":0.25,
             "first":{"type":"pane","terminal":"t1"},
             "second":{"type":"pane","terminal":"t2"}}}}}),
        2,
    );
    assert!(app.projection.layouts[&tab].presentation.is_none());
    assert_eq!(project_rects(&app, area), rects);
}

#[tokio::test]
async fn a_named_profile_derives_a_presentation_over_the_same_identities() {
    let mut app = split_app();
    let tab = app.projection.snapshot.focused_tab_id.clone().unwrap();
    let workspace = app
        .projection
        .snapshot
        .focused_workspace_id
        .clone()
        .unwrap();
    let key = crate::project::layout_key(None, &tab);
    let space_key = crate::project::layout_key(None, &workspace);
    let split = json!({"type":"split","vertical":true,"ratio":0.25,
        "first":{"type":"pane","terminal":"t1"},
        "second":{"type":"pane","terminal":"t2"}});
    doc(
        &mut app,
        json!({"schema":1,"profiles":{space_key:"minimal"},"tabs":{key:{"root":split.clone()}}}),
        2,
    );
    // Minimal draws only the focused pane, but the canonical tree keeps both.
    let layout = &app.projection.layouts[&tab];
    assert_eq!(layout.profile, LayoutProfile::Minimal);
    assert_eq!(layout.view_root().unwrap().terminals(), ["t1"]);
    assert_eq!(
        layout.root.as_ref().unwrap().terminals(),
        ["t1", "t2"],
        "canonical membership is untouched"
    );
}

#[tokio::test]
async fn profile_roundtrip_and_focus_restore_keep_preference_and_previous_panes() {
    let mut app = split_app();
    let area = ratatui::layout::Rect::new(0, 0, 100, 40);
    let tab = app.projection.snapshot.focused_tab_id.clone().unwrap();
    let workspace = app
        .projection
        .snapshot
        .focused_workspace_id
        .clone()
        .unwrap();
    let key = crate::project::layout_key(None, &tab);
    let space_key = crate::project::layout_key(None, &workspace);
    let split = json!({"type":"split","vertical":true,"ratio":0.25,
        "first":{"type":"pane","terminal":"t1"},
        "second":{"type":"pane","terminal":"t2"}});
    doc(
        &mut app,
        json!({"schema":1,"profiles":{space_key:"dwindle"},"tabs":{(key.as_str()):{"root":split}}}),
        2,
    );
    // Both identities survive the swap, in the derived presentation.
    let layout = app.projection.layouts[&tab].clone();
    let mut drawn = layout.view_root().unwrap().terminals();
    drawn.sort();
    assert_eq!(drawn, ["t1", "t2"]);
    // The canonical manual ratio still feeds an edit: the presentation did
    // not rewrite `root`.
    let root = layout.root.as_ref().unwrap();
    let (canonical, _) = root.layout(app.focused.as_deref());
    assert_eq!(canonical.panes(area)[0].rect.height, 10);

    // Switching back to Classic returns to that exact manual geometry.
    doc(
        &mut app,
        json!({"schema":1,"tabs":{key:{"root":
            {"type":"split","vertical":true,"ratio":0.25,
             "first":{"type":"pane","terminal":"t1"},
             "second":{"type":"pane","terminal":"t2"}}}}}),
        3,
    );
    assert!(app.projection.layouts[&tab].presentation.is_none());
    assert_eq!(project_rects(&app, area)[0].1.height, 10);
}
#[tokio::test]
async fn transient_zoom_covers_one_pane_and_never_touches_the_document() {
    let mut app = split_app();
    app.set_zoom_policy(super::super::shell_state::ZoomPolicy::Transient);
    app.set_layout_zoom("t2");
    assert_eq!(app.effective_zoom(), Some("t2"));
    assert_eq!(app.pane.target(), Some("t2"));
    // Geometry reflects the overlay, not the stored document.
    let infos =
        super::super::pane_geometry::pane_infos(&app, ratatui::layout::Rect::new(0, 0, 80, 24));
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].id, "t2");
    // Toggling it off restores the two-pane geometry exactly.
    app.toggle_zoom("t2".into());
    assert_eq!(app.effective_zoom(), None);
    assert_eq!(app.pane.target(), Some("t1"));
    assert_eq!(
        super::super::pane_geometry::pane_infos(&app, ratatui::layout::Rect::new(0, 0, 80, 24))
            .len(),
        2
    );
    // A zoom armed for a tab that is not the focused one never draws: a
    // switch drops it rather than covering an unrelated workspace.
    assert!(app.set_layout_zoom("t2"));
    app.view.core.as_mut().unwrap().id = "other-core".into();
    app.refresh_projection();
    assert_eq!(app.effective_zoom(), None);
}

#[tokio::test]
async fn late_command_receipt_never_zooms_after_leaving_its_tab() {
    let mut app = app_with_spaces(&[("t1", "work"), ("t2", "other")]);
    pending(&mut app);
    app.set_zoom_policy(super::super::shell_state::ZoomPolicy::Transient);
    app.focused = Some("t1".into());
    app.refresh_projection();
    let seq = app.request_created_zoom(Instant::now()).unwrap();
    app.focused = Some("t2".into());
    app.refresh_projection();
    app.focused = Some("t1".into());
    app.zoom_command_receipt(&crate::operations::CommandPaneReceipt {
        seq,
        terminal: "t9".into(),
        created_ms: 9,
    });
    let mut t9 = crate::sidebar::fixture::term("t9");
    t9.created_ms = 9;
    t9.pid = Some(1);
    t9.labels.insert("herdr.space".into(), "work".into());
    t9.labels.insert("herdr.tab".into(), "tab".into());
    let mut inventory = app
        .view
        .inventory
        .terminals()
        .values()
        .cloned()
        .collect::<Vec<_>>();
    inventory.push(t9);
    app.view.inventory_mut().replace(2, inventory);
    app.reconcile_published_view();
    assert_eq!(app.focused.as_deref(), Some("t1"));
    assert_eq!(app.effective_zoom(), None);
}

#[tokio::test]
async fn minimal_keeps_thin_tab_navigation_at_wide_and_narrow_widths() {
    use super::super::pane_geometry::shell_layout;
    use ratatui::layout::Rect;

    let mut app = split_app();
    let workspace = app
        .projection
        .snapshot
        .focused_workspace_id
        .clone()
        .unwrap();
    let key = crate::project::layout_key(None, &workspace);
    let mut document = crate::project::layout_document(&app.view).unwrap();
    document.profiles.insert(key, LayoutProfile::Minimal);
    doc(&mut app, serde_json::to_value(&document).unwrap(), 2);

    for (cols, rows) in [(120, 40), (40, 24)] {
        let layout = shell_layout(&app, cols, rows);
        assert_eq!(layout.sidebar.width, 0);
        assert_eq!(layout.mobile_header, Rect::default());
        assert_eq!(layout.tab_bar, Rect::new(0, 0, cols, 1));
        assert_eq!(layout.pane_surface, Rect::new(0, 1, cols, rows - 1));
    }
    document.profiles.clear();
    doc(&mut app, serde_json::to_value(&document).unwrap(), 3);
    let layout = shell_layout(&app, 40, 24);
    assert_eq!(layout.mobile_header, Rect::new(0, 0, 40, 2));
    assert_eq!(layout.pane_surface, Rect::new(0, 2, 40, 22));
}
#[tokio::test]
async fn grid_collapses_after_pane_chrome_at_the_cutoff_and_restores_on_widening() {
    // Two equal Grid lanes. Auto borders give each lane a full frame, so the
    // decision is made on the content rect (`pane_inner_rect`), not the lane:
    // 68 columns makes two 34-wide lanes with 32 columns of content, while 66
    // makes two 33-wide lanes whose content is 31 and must collapse.
    let mut app = split_app();
    let tab = app.projection.snapshot.focused_tab_id.clone().unwrap();
    let workspace = app
        .projection
        .snapshot
        .focused_workspace_id
        .clone()
        .unwrap();
    let key = crate::project::layout_key(None, &tab);
    let space_key = crate::project::layout_key(None, &workspace);
    let split = json!({"type":"split","vertical":true,"ratio":0.25,
        "first":{"type":"pane","terminal":"t1"},
        "second":{"type":"pane","terminal":"t2"}});
    doc(
        &mut app,
        json!({"schema":1,"profiles":{space_key:"grid"},"tabs":{key:{"root":split}}}),
        2,
    );
    assert!(
        app.shell.pane_borders.shows_borders(true),
        "the default frames each lane, so content is narrower than the rect"
    );
    let ids = |app: &App, width: u16| {
        super::super::pane_geometry::pane_infos(app, ratatui::layout::Rect::new(0, 0, width, 24))
            .into_iter()
            .map(|info| (info.id, info.rect))
            .collect::<Vec<_>>()
    };

    // 68 columns: two 34-wide lanes, 32 columns of content each — tiled.
    assert_eq!(
        ids(&app, 68),
        [
            ("t1".to_owned(), ratatui::layout::Rect::new(0, 0, 34, 24)),
            ("t2".to_owned(), ratatui::layout::Rect::new(34, 0, 34, 24)),
        ]
    );
    // 66 columns: two 33-wide lanes, 31 columns of content — collapsed.
    let collapsed = ids(&app, 66);
    assert_eq!(collapsed.len(), 1, "one post-chrome lane is too narrow");
    assert_eq!(collapsed[0].0, "t1", "the focused pane is the survivor");
    assert_eq!(collapsed[0].1, ratatui::layout::Rect::new(0, 0, 66, 24));
    // The collapse is a drawing decision: no zoom, canonical tree intact.
    assert_eq!(app.effective_zoom(), None);
    assert_eq!(
        app.projection.layouts[&tab]
            .root
            .as_ref()
            .unwrap()
            .terminals(),
        ["t1", "t2"]
    );
    // Widening restores the same tiles with no state change in between.
    let restored = ids(&app, 68);
    assert_eq!(restored.len(), 2);
    assert_eq!(restored[1].0, "t2");
    // Classic keeps the operator's manual split: it never collapses.
    let key = crate::project::layout_key(None, &tab);
    doc(
        &mut app,
        json!({"schema":1,"tabs":{key:{"root":
            {"type":"split","vertical":true,"ratio":0.25,
             "first":{"type":"pane","terminal":"t1"},
             "second":{"type":"pane","terminal":"t2"}}}}}),
        3,
    );
    assert_eq!(ids(&app, 66).len(), 2);
}

#[tokio::test]
async fn previewing_another_tabs_layout_does_not_change_focus() {
    use hc_vt::{Action, Key, Mods};
    use ratatui::layout::Rect;

    let mut app = app_with_tabs(&[("t1", "work", "first"), ("t2", "work", "second")]);
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();
    let second = app
        .projection
        .snapshot
        .panes
        .iter()
        .find(|pane| pane.pane_id == "t2")
        .unwrap();
    app.hit_map
        .tabs
        .push((Rect::new(5, 0, 12, 1), second.tab_id.clone()));
    app.context_menu_press((6, 0));
    let menu = app.menu.as_mut().unwrap();
    menu.highlighted = menu
        .items()
        .iter()
        .position(|item| item.action == crate::chrome::menu::ContextMenuAction::LayoutProfile)
        .unwrap();
    app.menu_key(&term_key(Key::Enter, Mods::NONE, Action::Press));
    assert!(matches!(
        app.dialog.as_ref().map(|dialog| &dialog.body),
        Some(super::super::dialogs::Body::Profiles(_))
    ));
    assert_eq!(app.focused.as_deref(), Some("t1"));
    app.dialog_key(&term_key(Key::Escape, Mods::NONE, Action::Press));
    assert!(app.dialog.is_none());
    assert_eq!(app.focused.as_deref(), Some("t1"));
}

#[tokio::test]
async fn persisted_focus_is_followed_once_and_not_replayed_by_a_profile_write() {
    // Start B: the tab already holds t1 and t2, B is focused, and A edits the
    // document last so `focus` names A.
    let mut app = split_app();
    let tab = app.projection.snapshot.focused_tab_id.clone().unwrap();
    let workspace = app
        .projection
        .snapshot
        .focused_workspace_id
        .clone()
        .unwrap();
    let key = crate::project::layout_key(None, &tab);
    let space_key = crate::project::layout_key(None, &workspace);
    let split = json!({"type":"split","vertical":true,"ratio":0.25,
        "first":{"type":"pane","terminal":"t1"},
        "second":{"type":"pane","terminal":"t2"}});
    doc(
        &mut app,
        json!({"schema":1,"focus":"t1","tabs":{(key.as_str()):{"root":split}}}),
        2,
    );
    // The follower applies A once, then B takes over locally.
    assert_eq!(app.focused.as_deref(), Some("t1"));
    app.focused = Some("t2".into());
    app.refresh_projection();

    // A panel on another machine now saves a profile: the version moves while
    // the published focus stays exactly the revision-less target B already
    // adopted (a preference-only write never advances it), so nothing may
    // drag B back to A.
    app.view.documents_mut().insert(
        DocKey {
            machine: None,
            name: "hc-tui".into(),
        },
        Arc::new(hc_proto::watch::Document {
            value: json!({"schema":1,"focus":"t1",
                "profiles":{(space_key.as_str()):"grid"},"tabs":{(key.as_str()):{"root":split}}}),
            version: 3,
            ..Default::default()
        }),
    );
    app.reconcile_published_view();
    assert_eq!(
        app.focused.as_deref(),
        Some("t2"),
        "a preference-only write never replays the stale persisted focus"
    );
    // The preference still landed, and the drawn tree is the profile's.
    let layout = &app.projection.layouts[&tab];
    assert_eq!(layout.profile, LayoutProfile::Grid);
    assert_eq!(layout.view_root().unwrap().terminals(), ["t1", "t2"]);

    // A real focus write from another client is still followed.
    app.view.documents_mut().insert(
        DocKey {
            machine: None,
            name: "hc-tui".into(),
        },
        Arc::new(hc_proto::watch::Document {
            value: json!({"schema":1,"focus":"t1","focus_revision":2,
                "profiles":{space_key:"grid"},"tabs":{key:{"root":split}}}),
            version: 4,
            ..Default::default()
        }),
    );
    app.reconcile_published_view();
    assert_eq!(app.focused.as_deref(), Some("t1"));
}

/// Local `t1` and host-a `host-a/t1` both live in a workspace literally named
/// `work` (the reader keys both `space:4:work`). The active endpoint owns the
/// drawn snapshot, so a profile picked on its tab must persist under that
/// endpoint's machine prefix — never the local key a first-match
/// `workspace_machine` used to return.
#[tokio::test]
async fn a_profile_picked_on_a_remote_tab_persists_under_that_endpoints_key() {
    let mut app = super::endpoint_nav::app_multi(
        vec![
            super::endpoint_nav::spaced_term("t1", "work"),
            super::endpoint_nav::spaced_term("host-a/t1", "work"),
        ],
        vec![crate::sidebar::fixture::machine("host-a", "connected")],
    );
    pending(&mut app);
    app.view.core.as_mut().unwrap().id = "core-fake-1".into();
    app.focused = Some("host-a/t1".into());
    app.refresh_projection();
    assert_eq!(
        app.projection.active_endpoint_id,
        ClientEndpointId::Remote("host-a".into())
    );
    let works = |app: &App, endpoint: &ClientEndpointId| {
        app.projection
            .endpoints
            .iter()
            .find(|e| &e.endpoint_id == endpoint)
            .and_then(|e| e.snapshot.as_deref())
            .map(|s| {
                s.workspaces
                    .iter()
                    .filter(|w| w.workspace_id == "space:4:work")
                    .count()
            })
    };
    // The same-named local workspace exists on the inactive endpoint to bait
    // the old first-match lookup; the drawn tab is the remote one.
    assert_eq!(works(&app, &ClientEndpointId::Local), Some(1));
    let tab = app
        .projection
        .snapshot
        .tabs
        .iter()
        .find(|tab| tab.workspace_id == "space:4:work")
        .expect("the active endpoint publishes a work tab")
        .tab_id
        .clone();
    assert!(tab.ends_with("/tab:3:tab"));

    // Route through the drawn tab row's context menu, as the UI does.
    draw_to(&mut app, 120, 40);
    let hit = app
        .hit_map
        .tabs
        .iter()
        .find(|(_, id)| id == &tab)
        .map(|(rect, _)| *rect)
        .expect("the remote tab has a clickable hit");
    app.context_menu_press((hit.x, hit.y));
    let Some(menu) = app.menu.as_mut() else {
        panic!("the tab row opens a context menu")
    };
    menu.highlighted = menu
        .items()
        .iter()
        .position(|item| item.action == crate::chrome::menu::ContextMenuAction::LayoutProfile)
        .expect("the tab menu offers Choose layout");
    app.menu_key(&term_key(Key::Enter, Mods::NONE, Action::Press));
    assert!(matches!(
        app.dialog.as_ref().map(|dialog| &dialog.body),
        Some(super::super::dialogs::Body::Profiles(_))
    ));
    assert_eq!(
        app.projection.active_endpoint_id,
        ClientEndpointId::Remote("host-a".into()),
        "opening the chooser never switches endpoints"
    );
    // Grid sits two rows below the saved Classic, and the delivered write is
    // only the preference, under the active remote endpoint's keys.
    let write = serve_one_layout_write(&mut app, 2).await;
    assert_eq!(write["method"], "doc.set");
    let value = &write["params"]["value"];
    assert_eq!(value["profiles"]["6:host-a/space:4:work"], "grid");
    assert_eq!(
        value["profiles"]["0:/space:4:work"],
        json!(null),
        "the same-named local workspace is never written"
    );
    assert_eq!(
        value["focus"],
        json!(null),
        "the pick never publishes focus"
    );
    assert!(value["tabs"].as_object().is_none_or(|tabs| tabs.is_empty()));
}

/// Routes one layout action at a fake core answering as `core-fake-1`, draws
/// the chooser so its Apply control exists, moves the selection `downs` rows
/// and applies with Enter. Returns the `doc.set` the UI sent.
async fn serve_one_layout_write(app: &mut App, downs: usize) -> serde_json::Value {
    use hc_vt::{Action, Key, Mods};
    let (accepted, mut rx) = mpsc::channel(4);
    let (rpc, _sub) = crate::testcore::openers(accepted);
    app.set_operations(rpc);
    let server = tokio::spawn(async move {
        let mut core = rx.recv().await.unwrap();
        core.read_hello().await;
        core.answer_hello(true, &["doc.get", "doc.set"], &[]).await;
        let read = core.read_request().await;
        core.reply(&read["id"], json!({"value":null,"version":0}))
            .await;
        let write = core.read_request().await;
        core.reply(&write["id"], json!({"version":1})).await;
        write
    });
    // `save_dialog` only fires once the chooser has drawn its Apply control.
    draw_to(app, 120, 40);
    for _ in 0..downs {
        app.dialog_key(&term_key(Key::Char('j'), Mods::NONE, Action::Press));
    }
    app.dialog_key(&term_key(Key::Enter, Mods::NONE, Action::Press));
    assert!(app.dialog.is_none(), "Apply closes the chooser");
    let result = tokio::time::timeout(
        crate::testcore::DEADLINE,
        App::operation_result(&mut app.operations),
    )
    .await
    .unwrap();
    app.on_operation(result);
    server.await.unwrap()
}
