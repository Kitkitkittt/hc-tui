use super::*;
use hc_proto::watch::{DocKey, Document};
use serde_json::json;

fn pending(app: &mut App) {
    app.open_attach = Arc::new(|_| Box::pin(std::future::pending()));
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
}

#[tokio::test]
async fn two_views_follow_shared_focus_zoom_and_split_geometry() {
    let mut a = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    let mut b = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    pending(&mut a);
    pending(&mut b);
    a.focused = Some("t1".into());
    a.refresh_projection();
    let key =
        crate::project::layout_key(None, a.projection.snapshot.focused_tab_id.as_ref().unwrap());
    let value = json!({"schema":1,"focus":"t2","tabs":{key:{"root":{"type":"split","vertical":true,"ratio":0.25,"first":{"type":"pane","terminal":"t1"},"second":{"type":"pane","terminal":"t2"}},"zoomed":"t2"}}});
    for app in [&mut a, &mut b] {
        app.view.documents_mut().insert(
            DocKey {
                machine: None,
                name: "hc-tui".into(),
            },
            Arc::new(Document {
                value: value.clone(),
                version: 2,
                ..Default::default()
            }),
        );
        app.reconcile_published_view();
        assert_eq!(app.focused.as_deref(), Some("t2"));
        assert_eq!(app.visible_panes(), ["t2"]);
        // t2 rides its active wire; only the covered t1 keeps an observer.
        assert_eq!(app.observers.len(), 1);
        let infos =
            super::super::pane_geometry::pane_infos(app, ratatui::layout::Rect::new(0, 0, 80, 24));
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].rect.width, 80);
    }
}

#[tokio::test]
async fn recent_observers_keep_their_wire_and_evict_the_oldest_off_tab() {
    let ids = (1..=36).map(|n| format!("t{n}")).collect::<Vec<_>>();
    let refs = ids.iter().map(String::as_str).collect::<Vec<_>>();
    let mut app = app_with(&refs);
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();
    app.sync_observers();
    let route = app.observers["t1"].generation();
    for id in &ids[1..33] {
        app.focused = Some(id.clone());
        app.refresh_projection();
        app.sync_observers();
    }
    assert_eq!(app.observers.len(), 33);
    assert_eq!(app.observers["t1"].generation(), route);
    app.focused = Some("t34".into());
    app.refresh_projection();
    app.sync_observers();
    assert_eq!(app.observers.len(), 33);
    assert!(!app.observers.contains_key("t1"));
    assert!(app.observers.contains_key("t2"));
}

#[tokio::test]
async fn cached_observer_keeps_one_shot_cursor_and_palette_across_switching() {
    use crate::testcore;
    use hc_proto::{client::Attach, frame::Kind};
    let mut app = app_with(&["t1", "t2"]);
    let (accepted, mut requests) = mpsc::channel(4);
    app.open_attach = Arc::new(move |params| {
        let accepted = accepted.clone();
        Box::pin(async move {
            let (core, read, write) = testcore::pair(65536);
            accepted.send((core, params.clone())).await.unwrap();
            Attach::open(read, write, None, &params).await
        })
    });
    app.focused = Some("t1".into());
    app.refresh_projection();
    app.sync_observers();
    let (mut core, params) = tokio::time::timeout(testcore::DEADLINE, requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(params.observe);
    let terminal = serde_json::to_value(crate::sidebar::fixture::term("t1")).unwrap();
    core.serve_attach(testcore::attach_result(7, terminal, true))
        .await;
    core.send_stream(
        7,
        Kind::Data,
        b"\x1b[?9001l\x1b[5 q\x1b]12;#123456\x07\x1b]4;1;#345678\x07\x1b[31mcache",
    )
    .await;
    tokio::time::timeout(testcore::DEADLINE, async {
        while !app.observers["t1"].has_fresh_paint() {
            let event = app.pane_rx.recv().await.unwrap();
            app.pane_event(event, Instant::now());
        }
    })
    .await
    .unwrap();
    let before = app
        .observers
        .get_mut("t1")
        .unwrap()
        .vt()
        .unwrap()
        .frame(0)
        .unwrap();
    let route = app.observers["t1"].generation();
    app.focused = Some("t2".into());
    app.refresh_projection();
    app.sync_observers();
    app.focused = Some("t1".into());
    app.refresh_projection();
    app.sync_observers();
    assert_eq!(app.observers["t1"].generation(), route);
    let after = app
        .displayed_pane_mut("t1")
        .unwrap()
        .vt()
        .unwrap()
        .frame(0)
        .unwrap();
    assert_eq!(before.cursor.shape, hc_vt::CursorShape::Bar);
    assert_eq!(after.cursor.shape, before.cursor.shape);
    assert_eq!(after.colors.cursor, before.colors.cursor);
    assert_eq!(after.colors.palette[1], before.colors.palette[1]);
    // Cached observers can grant output credit, but never input, focus, facts
    // or a resize, even after a program asks for a response.
    core.send_stream(7, Kind::Data, b"\x1b[c").await;
    let event = tokio::time::timeout(testcore::DEADLINE, app.pane_rx.recv())
        .await
        .unwrap()
        .unwrap();
    app.pane_event(event, Instant::now());
    while let Ok(Some(frame)) =
        tokio::time::timeout(std::time::Duration::from_millis(20), core.try_read_frame()).await
    {
        assert_eq!(frame.kind, Kind::Credit);
    }
}

#[tokio::test]
async fn shared_focus_follows_exact_revision_once_and_never_by_document_version() {
    // Two panes on one tab; this client holds t2 while another client's
    // document may name t1.
    let mut app = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    pending(&mut app);
    app.focused = Some("t1".into());
    app.refresh_projection();
    let tab = app.projection.snapshot.focused_tab_id.clone().unwrap();
    let key = crate::project::layout_key(None, &tab);
    let split = json!({"type":"split","vertical":true,"ratio":0.25,
        "first":{"type":"pane","terminal":"t1"},
        "second":{"type":"pane","terminal":"t2"}});
    let publish = |app: &mut App, focus: &str, revision: u64, version: u64| {
        let mut tabs = serde_json::Map::new();
        tabs.insert(key.clone(), json!({ "root": &split }));
        let mut value = json!({"schema":1,"focus":focus,"focus_revision":revision});
        value["tabs"] = serde_json::Value::Object(tabs);
        app.view.documents_mut().insert(
            DocKey {
                machine: None,
                name: "hc-tui".into(),
            },
            Arc::new(Document {
                value,
                version,
                ..Default::default()
            }),
        );
        app.reconcile_published_view();
    };

    // A legacy document (no revision) still follows its target change.
    publish(&mut app, "t1", 0, 3);
    assert_eq!(
        app.focused.as_deref(),
        Some("t1"),
        "a legacy target change is still followed"
    );
    app.focused = Some("t2".into());

    // An explicit re-focus of the same target advances the revision, so it
    // lands once even though the address did not change.
    publish(&mut app, "t1", 1, 4);
    assert_eq!(app.focused.as_deref(), Some("t1"));
    app.focused = Some("t2".into());

    // A newer publication that keeps the same revision and target (an
    // unrelated tree or profile write) never replays the adopted focus.
    publish(&mut app, "t1", 1, 9);
    assert_eq!(
        app.focused.as_deref(),
        Some("t2"),
        "a newer unrelated publication never replays the same revision"
    );
}

// Opposite-edge resize uses the existing split even with no left neighbor.
#[tokio::test]
async fn classic_side_by_side_resize_left_writes_the_shrunk_ratio() {
    use crate::{input::KeybindAction, structure::Tree, testcore};
    use hc_vt::{Action, Key, Mods};
    let mut app = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    app.view.core.as_mut().unwrap().id = "core-fake-1".into();
    pending(&mut app);
    app.area = (120, 40);
    app.focused = Some("t1".into());
    app.refresh_projection();
    let tab = app.projection.snapshot.focused_tab_id.as_ref().unwrap();
    let tab_key = crate::project::layout_key(None, tab);
    let split = |ratio| Tree::split(Tree::pane("t1"), Tree::pane("t2"), false, ratio);
    let saved = json!({"schema": 1, "tabs": {(tab_key.as_str()): {"root": split(0.5)}}});
    let doc_key = super::super::shared::key();
    app.view.documents_mut().insert(
        doc_key.clone(),
        Arc::new(Document {
            value: saved.clone(),
            version: 1,
            ..Default::default()
        }),
    );
    app.reconcile_published_view();

    let (accepted, mut rx) = mpsc::channel(4);
    let (rpc, _) = testcore::openers(accepted);
    app.set_operations(rpc);
    let tab_key_for_core = tab_key.clone();
    let server = tokio::spawn(async move {
        let mut core = rx.recv().await.unwrap();
        core.read_hello().await;
        core.answer_hello(true, &["doc.get", "doc.set"], &[]).await;
        let read = core.read_request().await;
        assert_eq!(read["method"], "doc.get");
        core.reply(&read["id"], json!({"value": saved, "version": 1}))
            .await;
        let write = core.read_request().await;
        assert_eq!(write["method"], "doc.set");
        assert_eq!(write["params"]["version"], 1);
        let stored = crate::structure::Document::decode_ref(&write["params"]["value"]).unwrap();
        assert_eq!(stored.tabs[&tab_key_for_core].root, Some(split(0.45)));
        core.reply(&write["id"], json!({"version": 2})).await;
    });

    app.on_action(KeybindAction::EnterResizeMode, 120);
    app.on_input(
        UiEvent::Key(term_key(Key::ArrowLeft, Mods::NONE, Action::Press)),
        120,
    );
    let result = tokio::time::timeout(
        testcore::DEADLINE,
        App::operation_result(&mut app.operations),
    )
    .await
    .expect("resize-left submits a layout edit even at the outer edge");
    app.on_operation(result);

    let persisted = &app.view.documents[&doc_key];
    assert_eq!(persisted.version, 2);
    let layout = crate::structure::Document::decode_ref(&persisted.value).unwrap();
    assert_eq!(layout.tabs[&tab_key].root, Some(split(0.45)));
    server.await.unwrap();
}

// A horizontal two-pane tab has no vertical split, so Up (and its opposite
// edge) can move nothing: the edit must read the document, write no override
// and raise no notice, while the saved version stays put.
#[tokio::test]
async fn resize_up_without_a_vertical_split_never_writes() {
    use crate::{input::KeybindAction, structure::Tree, testcore};
    use hc_vt::{Action, Key, Mods};
    let mut app = app_with_spaces(&[("t1", "work"), ("t2", "work")]);
    app.view.core.as_mut().unwrap().id = "core-fake-1".into();
    pending(&mut app);
    app.area = (120, 40);
    app.focused = Some("t1".into());
    app.refresh_projection();
    let tab = app.projection.snapshot.focused_tab_id.as_ref().unwrap();
    let tab_key = crate::project::layout_key(None, tab);
    let split = Tree::split(Tree::pane("t1"), Tree::pane("t2"), false, 0.5);
    let saved = json!({"schema": 1, "tabs": {(tab_key.as_str()): {"root": split}}});
    let doc_key = super::super::shared::key();
    app.view.documents_mut().insert(
        doc_key.clone(),
        Arc::new(Document {
            value: saved.clone(),
            version: 1,
            ..Default::default()
        }),
    );
    app.reconcile_published_view();

    let (accepted, mut rx) = mpsc::channel(4);
    let (rpc, _) = testcore::openers(accepted);
    app.set_operations(rpc);
    let server = tokio::spawn(async move {
        let mut core = rx.recv().await.unwrap();
        core.read_hello().await;
        core.answer_hello(true, &["doc.get", "doc.set"], &[]).await;
        let read = core.read_request().await;
        assert_eq!(read["method"], "doc.get");
        core.reply(&read["id"], json!({"value": saved, "version": 1}))
            .await;
        // The peer observes no further request: a write here would be next.
        assert!(core.try_read_frame().await.is_none());
    });

    app.on_action(KeybindAction::EnterResizeMode, 120);
    app.on_input(
        UiEvent::Key(term_key(Key::ArrowUp, Mods::NONE, Action::Press)),
        120,
    );
    let result = tokio::time::timeout(
        testcore::DEADLINE,
        App::operation_result(&mut app.operations),
    )
    .await
    .expect("a no-op resize still settles its action");
    assert!(matches!(result, Some(Ok(crate::operations::Outcome::Done))));
    app.on_operation(result);

    assert_eq!(app.view.documents[&doc_key].version, 1);
    assert!(app.layout_confirmed.is_none(), "no override was stored");
    assert!(app.notice.is_none(), "a no-op resize raises no failure");
    drop(app);
    server.await.unwrap();
}
