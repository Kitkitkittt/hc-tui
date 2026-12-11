//! Saved layout profiles and transient zoom, exercised through the real
//! projection: preference persistence, classic fallback, per-workspace
//! restore, and a zoom that never survives a relaunch.
use super::*;
use crate::layout::LayoutProfile;
use crate::structure::Tree;
use hc_proto::watch::DocKey;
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

#[test]
fn unset_and_classic_workspaces_keep_the_published_tree_and_manual_ratio() {
    let mut app = split_app();
    let area = ratatui::layout::Rect::new(0, 0, 100, 40);
    // Unset: the projection carries no presentation, so geometry is canonical.
    let tab = app.projection.snapshot.focused_tab_id.clone().unwrap();
    assert!(app.projection.layouts[&tab].presentation.is_none());
    assert_eq!(app.current_layout_profile(), LayoutProfile::Classic);
    let rects = project_rects(&app, area);
    assert_eq!(rects[0].1.height, 10, "0.25 manual ratio survives");
    assert_eq!(rects[1].1.height, 32);

    // An explicit Classic is byte-identical to the unset workspace.
    let key = crate::project::layout_key(None, &tab);
    let workspace = app.projection.snapshot.focused_workspace_id.clone().unwrap();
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

#[test]
fn a_named_profile_derives_a_presentation_over_the_same_identities() {
    let mut app = split_app();
    let tab = app.projection.snapshot.focused_tab_id.clone().unwrap();
    let workspace = app.projection.snapshot.focused_workspace_id.clone().unwrap();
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

#[test]
fn profile_roundtrip_and_focus_restore_keep_preference_and_previous_panes() {
    let mut app = split_app();
    let area = ratatui::layout::Rect::new(0, 0, 100, 40);
    let tab = app.projection.snapshot.focused_tab_id.clone().unwrap();
    let workspace = app.projection.snapshot.focused_workspace_id.clone().unwrap();
    let key = crate::project::layout_key(None, &tab);
    let space_key = crate::project::layout_key(None, &workspace);
    let split = json!({"type":"split","vertical":true,"ratio":0.25,
        "first":{"type":"pane","terminal":"t1"},
        "second":{"type":"pane","terminal":"t2"}});
    doc(
        &mut app,
        json!({"schema":1,"profiles":{space_key:"dwindle"},"tabs":{key:{"root":split}}}),
        2,
    );
    // Both identities survive the swap, in the derived presentation.
    let layout = app.projection.layouts[&tab].clone();
    let mut drawn = layout.view_root().unwrap().terminals();
    drawn.sort();
    assert_eq!(drawn, ["t1", "t2"]);
    // The canonical manual ratio still feeds an edit: the presentation did
    // not rewrite `root`.
    assert_eq!(project_rects(&app, area)[0].1, ratatui::layout::Rect::new(0, 0, 100, 10));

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
#[test]
fn transient_zoom_covers_one_pane_and_never_touches_the_document() {
    let mut app = split_app();
    app.set_layout_zoom("t2");
    assert_eq!(app.shell_state.zoom.as_ref().unwrap().terminal, "t2");
    // Geometry reflects the overlay, not the stored document.
    let infos =
        super::super::pane_geometry::pane_infos(&app, ratatui::layout::Rect::new(0, 0, 80, 24));
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].id, "t2");
    // Toggling it off restores the two-pane geometry exactly.
    app.toggle_zoom("t2".into());
    assert!(app.shell_state.zoom.is_none());
    assert_eq!(
        super::super::pane_geometry::pane_infos(&app, ratatui::layout::Rect::new(0, 0, 80, 24))
            .len(),
        2
    );
    // A zoom armed for a tab that is not the focused one never draws: a
    // switch drops it rather than covering an unrelated workspace.
    app.shell_state.zoom = Some(super::super::shell_state::TransientZoom {
        tab: "another-tab".into(),
        terminal: "t2".into(),
    });
    app.refresh_projection();
    assert!(app.shell_state.zoom.is_none());
}

#[test]
fn pending_zoom_arms_only_when_its_terminal_lands_in_the_focused_tab() {
    let mut app = split_app();
    // A created terminal that has not been published yet stays pending.
    app.set_layout_zoom("t9");
    assert!(app.shell_state.pending_zoom.is_some());
    assert!(app.shell_state.zoom.is_none());

    // Once it appears in the focused tab's membership, it arms.
    let tab = app.projection.snapshot.focused_tab_id.clone().unwrap();
    let key = crate::project::layout_key(None, &tab);
    let root = json!({"type":"split","vertical":false,"ratio":0.5,
        "first":{"type":"split","vertical":true,"ratio":0.25,
                 "first":{"type":"pane","terminal":"t1"},
                 "second":{"type":"pane","terminal":"t2"}},
        "second":{"type":"pane","terminal":"t9"}});
    let mut t9 = crate::sidebar::fixture::term("t9");
    t9.labels.insert("herdr.space".into(), "work".into());
    t9.labels.insert("herdr.tab".into(), "tab".into());
    t9.created_ms = 9;
    let mut inventory = vec![
        crate::sidebar::fixture::term("t1"),
        crate::sidebar::fixture::term("t2"),
        t9,
    ];
    for term in &mut inventory {
        term.pid = Some(1);
        term.labels.insert("herdr.space".into(), "work".into());
        term.labels.insert("herdr.tab".into(), "tab".into());
    }
    app.view.inventory_mut().replace(2, inventory);
    doc(&mut app, json!({"schema":1,"tabs":{key:{"root":root}}}), 4);
    assert_eq!(
        app.shell_state.zoom.as_ref().map(|zoom| zoom.terminal.as_str()),
        Some("t9")
    );
    assert!(app.shell_state.pending_zoom.is_none());
}
