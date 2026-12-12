//! Input selected against a ready watcher update must see that update's fence.

use super::*;
use crate::operations::session::WORKFLOW_LABEL;
use crate::testcore;
use hc_proto::frame::Kind;
use serde_json::json;

#[tokio::test]
async fn a_ready_managed_label_blocks_paste_on_the_old_active_wire() {
    let (sub_accepted, mut sub_rx) = mpsc::channel(1);
    let (_, sub) = testcore::openers(sub_accepted);
    let (rpc_accepted, rpc_rx) = mpsc::channel(1);
    let (rpc, _) = testcore::openers(rpc_accepted);
    let _rpc = testcore::spawn_fake(rpc_rx, |core, _| Box::pin(testcore::serve_rpc(core)));
    let watcher = Watcher::with_openers(rpc, sub, Default::default());

    let (attach_tx, mut attach_rx) = mpsc::channel(4);
    let open: OpenAttach = Arc::new(move |params| {
        let attach_tx = attach_tx.clone();
        Box::pin(async move {
            let (core, read, write) = testcore::pair(64 * 1024);
            attach_tx.send(core).await.unwrap();
            hc_proto::client::Attach::open(read, write, None, &params).await
        })
    });
    let config = crate::config::Config::default();
    let shell = crate::chrome::ClientShellConfig::from_config(
        &config,
        None,
        None,
        std::path::PathBuf::new(),
    );
    let mut app = App::new(
        watcher,
        open,
        config.live_keybinds(),
        shell,
        Arc::new(Probe::default()),
    );

    let mut row = testcore::minimal_terminal();
    row["address"] = json!("t1");
    row["pid"] = json!(42);
    row["labels"] = json!({"herdr.space": "work", "herdr.tab": "tab-a"});
    let mut subscription = tokio::time::timeout(testcore::DEADLINE, sub_rx.recv())
        .await
        .unwrap()
        .unwrap();
    subscription.read_hello().await;
    testcore::serve_subscribe(&mut subscription, json!({"seq": 1, "terminals": [row]})).await;
    testcore::await_view(&app.watcher, |view| {
        matches!(view.link, hc_proto::watch::Link::Online)
            && matches!(view.rpc, hc_proto::watch::Link::Online)
            && view.machines.is_some()
    })
    .await;
    app.on_view();

    const CHANNEL: u32 = 7;
    let mut wire = tokio::time::timeout(testcore::DEADLINE, attach_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let request = wire
        .serve_attach(testcore::attach_result(CHANNEL, row.clone(), true))
        .await;
    assert_eq!(request["params"]["terminal"], "t1");
    assert_ne!(request["params"]["observe"], true, "ordinary input wire");
    wire.send_stream(CHANNEL, Kind::Data, b"\x1b[?9001h$ ")
        .await;
    tokio::time::timeout(testcore::DEADLINE, async {
        while app.pane.painted_active_attach().is_none() {
            let event = app.pane_rx.recv().await.unwrap();
            app.pane_event(event, Instant::now());
        }
    })
    .await
    .expect("ordinary pane paints before the replay");
    app.dispatch_input(UiEvent::Paste(b"before".to_vec()));
    loop {
        let frame = wire.read_stream(CHANNEL).await;
        if frame.kind == Kind::Data {
            assert_eq!(frame.payload, b"before");
            break;
        }
    }

    // The watcher has applied the label, but the app has not handled its
    // wake. Dispatch the queued paste at the same boundary as `run`.
    let paste = UiEvent::Paste(b"withhold".to_vec());
    subscription
        .notify(
            "event",
            json!({"seq": 2, "type": "labels", "terminal": "t1",
                "data": {"labels": {"herdr.space": "work", "herdr.tab": "tab-a",
                    (WORKFLOW_LABEL): "request-1"}}}),
        )
        .await;
    testcore::await_view(&app.watcher, |view| {
        view.inventory
            .get("t1")
            .is_some_and(|row| row.labels.contains_key(WORKFLOW_LABEL))
    })
    .await;
    assert!(app.pane.painted_active_attach().is_some());
    app.dispatch_input(paste);
    assert!(app.pane.painted_active_attach().is_none());
    assert!(!app.pane.pending_has_paste());
    drop(app);
    while let Some(frame) = wire.try_read_frame().await {
        assert_ne!(frame.kind, Kind::Data, "no paste after the managed label");
    }
}
