//! The managed-shell gate on a pane that already holds a wire: an Active or
//! SizeLease attach in flight when the publish proves the address managed
//! must not finish owning — it is cancelled and reopened observe-only, or
//! refused — and no queued input outlives the downgrade. Fake wires only.
use super::*;
use hc_proto::watch::{DocKey, Document};
use serde_json::json;

use crate::app::workflow_fence as WorkflowFence;

/// A managed fence whose only receipt is `t7` at `(created_ms, pid)`, with
/// a live inventory row carrying the workflow label and that incarnation.
fn managed_view(with_label: bool) -> View {
    let mut term = crate::sidebar::fixture::term("t7");
    term.created_ms = 700;
    if with_label {
        term.labels.insert(
            crate::operations::session::WORKFLOW_LABEL.into(),
            "s7".into(),
        );
    }
    let mut view = View {
        link: hc_proto::watch::Link::Online,
        rpc: hc_proto::watch::Link::Online,
        core: Some(hc_proto::hello::CoreInfo {
            id: "core-fake-1".into(),
            name: "fake".into(),
            hostname: None,
        }),
        machines: Some(vec![]),
        ..Default::default()
    };
    // The receipt records pid 100 under epoch `e1`, so the row publishes
    // the same pid and origin epoch: only then is it the proven record.
    term.pid = Some(100);
    term.activity = Some(hc_proto::terminal::Activity {
        core_id: "core-fake-1".into(),
        epoch: "e1".into(),
        scope: 1,
        revision: 1,
        records: Default::default(),
    });
    view.inventory_mut().replace(1, vec![term]);
    view.documents_mut().insert(
        DocKey {
            machine: None,
            name: "hc-tui".into(),
        },
        std::sync::Arc::new(Document {
            value: json!({"schema":1,"sessions":{
                "s7": {"core":"core-fake-1","route":"Local","request":"s7",
                    "stage":"placed","cwd":"/home/user","argv":["sh"],
                    "address":"t7","created_ms":700,"pid":100,"epoch":"e1",
                    "placement":{"tab":"0:w","space":"0:w",
                        "receipt":{"address":"t7","created_ms":700,"pid":100,
                            "version":3,"epoch":"e1"}}}
            }}),
            version: 1,
            ..Default::default()
        }),
    );
    view
}

#[tokio::test]
async fn an_in_flight_active_attach_is_cancelled_and_reopened_observe() {
    let (ev_tx, _ev_rx) = mpsc::channel(64);
    let (acc_tx, mut acc_rx) = mpsc::channel(8);
    let open: OpenAttach = Arc::new(move |params: hc_proto::terminal::AttachParams| {
        let acc = acc_tx.clone();
        Box::pin(async move {
            acc.send(params.clone()).await.expect("accept");
            // The first attempt never answers: it is the attach "in
            // flight" when the managed publish lands.
            std::future::pending::<()>().await;
            unreachable!()
        })
    });
    let mut pane = Pane::new(ev_tx, open);
    // Open Ownership before any fence: a normal Active attach in flight.
    pane.want(Some(Spec {
        terminal: "t7".into(),
        role: Role::Active,
    }));
    let deadline = crate::testcore::DEADLINE;
    let params = tokio::time::timeout(deadline, acc_rx.recv())
        .await
        .expect("first open")
        .expect("first params");
    assert!(!params.observe, "the pre-publish open is Active");
    let stale_route = pane.generation();

    // The publish proves t7 managed: the in-flight Active attach cannot
    // finish owning. It is cancelled and reopened observe-only.
    let view = managed_view(true);
    pane.set_fence(Arc::new(WorkflowFence::Fence::of(
        &view,
        Default::default(),
    )));
    pane.on_view(&view);
    let params = tokio::time::timeout(deadline, acc_rx.recv())
        .await
        .expect("reopen")
        .expect("reopen params");
    assert!(params.observe, "the reopened attach is observe-only");
    assert_ne!(pane.generation(), stale_route);
    // The cancelled route accepts no input, and nothing is queued for it.
    assert!(!pane.accepts_route(stale_route));
    assert!(!pane.pending_has_paste());

    // A later, separately-proven publish (the same Core, exact receipt)
    // reuses the current gate rather than reopening a fresh Active wire.
    let opening = pane.generation();
    pane.on_view(&view);
    assert_eq!(pane.generation(), opening, "no churn on an unchanged gate");
}

#[tokio::test]
async fn a_refused_managed_publish_cancels_the_opening_wire() {
    let (ev_tx, _ev_rx) = mpsc::channel(64);
    let (acc_tx, mut acc_rx) = mpsc::channel(8);
    let open: OpenAttach = Arc::new(move |params: hc_proto::terminal::AttachParams| {
        let acc = acc_tx.clone();
        Box::pin(async move {
            acc.send(params.clone()).await.expect("accept");
            std::future::pending::<()>().await;
            unreachable!()
        })
    });
    let mut pane = Pane::new(ev_tx, open);
    pane.want(Some(Spec {
        terminal: "t7".into(),
        role: Role::Active,
    }));
    let _ = tokio::time::timeout(crate::testcore::DEADLINE, acc_rx.recv())
        .await
        .expect("first open");

    // A label-only row with no readable receipt is refused: the opening
    // wire is cancelled, not allowed to finish Active.
    let mut view = managed_view(true);
    view.documents_mut().remove(&DocKey {
        machine: None,
        name: "hc-tui".into(),
    });
    let fence = WorkflowFence::Fence::of(&view, Default::default());
    pane.set_fence(Arc::new(fence));
    pane.on_view(&view);
    assert!(
        matches!(pane.state, State::Gone { .. }),
        "withheld, not live"
    );
    assert_eq!(pane.target(), Some("t7"));
    assert!(!pane.pending_has_paste());
}

/// A closing drain belongs to the terminal it served; a managed publish
/// revokes it by that terminal even when the pane's current spec names
/// another one, and the cancellation lands in the same publish (set_fence
/// enforces before the next frame).
#[tokio::test]
async fn a_managed_publish_cancels_a_closing_drain_with_no_managed_spec() {
    let (ev_tx, mut ev_rx) = mpsc::channel(64);
    let open: OpenAttach = Arc::new(|_| Box::pin(std::future::pending()));
    let mut pane = Pane::new(ev_tx, open);
    // The pane currently shows an ordinary terminal.
    pane.want(Some(Spec {
        terminal: "t5".into(),
        role: Role::Observe,
    }));
    let writer = tokio::spawn(std::future::pending::<Result<(), String>>());
    let writer_abort = writer.abort_handle();
    let reader = tokio::spawn(std::future::pending::<()>());
    let reader_abort = reader.abort_handle();
    let done = tokio::spawn(std::future::pending::<Result<(), String>>());
    let done_abort = done.abort_handle();
    // The drain served a terminal the next publish proves managed.
    pane.closing.push(Closing {
        route: 41,
        terminal: "t7".into(),
        done,
        writer_abort: writer_abort.clone(),
        reader_abort: reader_abort.clone(),
    });

    let view = managed_view(true);
    pane.set_fence(Arc::new(WorkflowFence::Fence::of(
        &view,
        Default::default(),
    )));

    // Same publish: none of the drain's owned work survives.
    assert!(
        timeout(crate::testcore::DEADLINE, async {
            while !writer_abort.is_finished()
                || !reader_abort.is_finished()
                || !done_abort.is_finished()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .is_ok(),
        "the unmanaged drain was not cancelled in the same publish"
    );
    assert!(pane.closing.is_empty(), "the managed drain was revoked");
    // The ordinary current wire is untouched.
    assert_eq!(pane.target(), Some("t5"));
    // Further pane events for the revoked route find nothing to deliver.
    while let Ok(ev) = ev_rx.try_recv() {
        pane.on_event(ev, Instant::now());
    }
    assert_eq!(pane.target(), Some("t5"));
}

/// Drive the pane's own event channel until `done` holds or the deadline
/// passes, delivering each event the way the app loop would. Returns the
/// last observed status label for assertion messages.
async fn settle(
    pane: &mut Pane,
    rx: &mut tokio::sync::mpsc::Receiver<PaneEv>,
    mut done: impl FnMut(&Pane) -> bool,
) -> bool {
    let deadline = tokio::time::Instant::now() + crate::testcore::DEADLINE;
    loop {
        while let Ok(ev) = rx.try_recv() {
            pane.on_event(ev, Instant::now());
        }
        if done(pane) {
            return true;
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(ev)) => pane.on_event(ev, Instant::now()),
            _ => {
                while let Ok(ev) = rx.try_recv() {
                    pane.on_event(ev, Instant::now());
                }
                return done(pane);
            }
        }
    }
}

/// The attach reply is the last authoritative fact before paint: a Core
/// that answers with a different incarnation than the publish proved is
/// refused, and the pane never becomes Live on it.
#[tokio::test]
async fn a_reply_for_another_incarnation_never_becomes_live() {
    let (ev_tx, mut ev_rx) = mpsc::channel(64);
    let open = attach_serving("t7", 700, 999);
    let mut pane = Pane::new(ev_tx, open);

    // The publish proves t7 as incarnation (700, 100).
    let view = managed_view(true);
    pane.set_fence(Arc::new(WorkflowFence::Fence::of(
        &view,
        Default::default(),
    )));
    pane.on_view(&view);
    pane.want(Some(Spec {
        terminal: "t7".into(),
        role: Role::Active,
    }));

    let settled = settle(&mut pane, &mut ev_rx, |pane| {
        !matches!(pane.state, State::Opening { .. })
    })
    .await;
    assert!(settled, "the attach settled");
    assert!(
        matches!(pane.state, State::Gone { .. }),
        "a reply for another incarnation is refused, not Live: {}",
        pane.status_label(Instant::now())
    );
    assert!(
        pane.status_label(Instant::now())
            .contains("stays read-only"),
        "the refusal is on screen: {}",
        pane.status_label(Instant::now())
    );
}

/// An ordinary address is never checked: the reply's record is the wire's
/// own identity, whatever it says.
#[tokio::test]
async fn an_unmanaged_reply_is_taken_as_answered() {
    let (ev_tx, mut ev_rx) = mpsc::channel(64);
    let open = attach_serving("t5", 500, 5);
    let mut pane = Pane::new(ev_tx, open);
    // A readable, empty ledger and no label: the safe lane is unused.
    let mut view = managed_view(true);
    view.documents_mut().insert(
        DocKey {
            machine: None,
            name: "hc-tui".into(),
        },
        std::sync::Arc::new(Document {
            value: json!({"schema":1}),
            version: 1,
            ..Default::default()
        }),
    );
    view.inventory_mut()
        .replace(2, vec![crate::sidebar::fixture::term("t5")]);
    pane.set_fence(Arc::new(WorkflowFence::Fence::of(
        &view,
        Default::default(),
    )));
    pane.on_view(&view);
    pane.want(Some(Spec {
        terminal: "t5".into(),
        role: Role::Active,
    }));
    let settled = settle(&mut pane, &mut ev_rx, |pane| {
        !matches!(pane.state, State::Opening { .. })
    })
    .await;
    assert!(settled);
    assert!(
        matches!(pane.state, State::Live(_)),
        "an ordinary attach stays Live: {}",
        pane.status_label(Instant::now())
    );
}

/// An opener that answers `terminal` with the given incarnation, over the
/// fake Core, and keeps the wire open. The reply carries the label and
/// origin epoch the receipt records, so it is the exact record.
fn attach_serving(address: &str, created_ms: u64, pid: u32) -> OpenAttach {
    attach_serving_reply("core-fake-1", address, created_ms, pid, Some(("s7", "e1")))
}

/// The same, on a fake Core that introduces itself as `core` — the
/// identity the reply's own `hello` carries. `origin` is the reply's
/// workflow label and origin epoch: `None` omits both (birth/idle or an
/// older lineage), `Some` publishes them as given.
fn attach_serving_reply(
    core: &str,
    address: &str,
    created_ms: u64,
    pid: u32,
    origin: Option<(&str, &str)>,
) -> OpenAttach {
    let core = core.to_owned();
    let address = address.to_owned();
    let origin = origin.map(|(label, epoch)| (label.to_owned(), epoch.to_owned()));
    Arc::new(move |params: hc_proto::terminal::AttachParams| {
        let core = core.clone();
        let address = address.clone();
        let origin = origin.clone();
        Box::pin(async move {
            let (mut fake, read, write) = crate::testcore::pair(64 * 1024);
            let mut served = crate::sidebar::fixture::term(&address);
            served.created_ms = created_ms;
            served.pid = Some(pid);
            if let Some((label, epoch)) = origin {
                served
                    .labels
                    .insert(crate::operations::session::WORKFLOW_LABEL.into(), label);
                served.activity = Some(hc_proto::terminal::Activity {
                    core_id: core.clone(),
                    epoch,
                    scope: 1,
                    revision: 1,
                    records: Default::default(),
                });
            }
            tokio::spawn(async move {
                let hello = fake.read_hello().await;
                assert_eq!(hello["method"], "hello");
                fake.reply_line(
                    &hello["id"],
                    json!({
                        "generation": 1, "version": "fake-core 0.0", "framed": true,
                        "core": {"id": core, "name": "fake-core"},
                        "methods": crate::testcore::METHODS,
                        "features": [
                            hc_proto::hello::feature::AUTOMATIC_INPUT,
                            hc_proto::hello::feature::RESIZE_NOTIFICATIONS,
                        ],
                    }),
                )
                .await;
                let req = fake.read_request().await;
                assert_eq!(req["method"], "terminal.attach");
                fake.reply(
                    &req["id"],
                    crate::testcore::attach_result(7, serde_json::to_value(served).unwrap(), true),
                )
                .await;
                std::future::pending::<()>().await;
            });
            hc_proto::client::Attach::open(read, write, None, &params).await
        })
    })
}

/// A same-address, same-incarnation reply from a different Core is not
/// the terminal the receipt placed: the reply's own `hello` must name the
/// watched Core before anything paints.
#[tokio::test]
async fn a_reply_from_another_core_is_refused_before_paint() {
    let (ev_tx, mut ev_rx) = mpsc::channel(64);
    // The exact watched incarnation (700, 100) — but answered by another
    // Core's identity.
    let open = attach_serving_reply("core-other", "t7", 700, 100, Some(("s7", "e1")));
    let mut pane = Pane::new(ev_tx, open);

    let view = managed_view(true);
    pane.set_fence(Arc::new(WorkflowFence::Fence::of(
        &view,
        Default::default(),
    )));
    pane.on_view(&view);
    pane.want(Some(Spec {
        terminal: "t7".into(),
        role: Role::Active,
    }));

    let settled = settle(&mut pane, &mut ev_rx, |pane| {
        !matches!(pane.state, State::Opening { .. })
    })
    .await;
    assert!(settled, "the attach settled");
    assert!(
        matches!(pane.state, State::Gone { .. }),
        "a same-incarnation reply from another Core is refused, not Live: {}",
        pane.status_label(Instant::now())
    );
    // The refusal is a Core-identity refusal, not the incarnation check:
    // the reply's record is the published one, so only the mismatch of the
    // reply's own `hello` Core can withhold it.
    assert!(
        pane.status_label(Instant::now())
            .contains("Core core-other, not the watched core-fake-1"),
        "the reply's own hello Core is what refuses it: {}",
        pane.status_label(Instant::now())
    );
    let label = pane.status_label(Instant::now());
    assert!(
        label.contains("stays read-only"),
        "the refusal is on screen: {label}"
    );
    assert!(
        label.contains("core-other") && label.contains("core-fake-1"),
        "the refusal names both Core identities: {label}"
    );
    assert!(
        vt_text(&mut pane).trim().is_empty(),
        "nothing from another Core's grid painted: {:?}",
        vt_text(&mut pane)
    );
}

/// The same reply from the watched Core is accepted: equality, not mere
/// presence, is the only difference between this and the refusal above.
#[tokio::test]
async fn a_reply_from_the_watched_core_is_taken_as_answered() {
    let (ev_tx, mut ev_rx) = mpsc::channel(64);
    let open = attach_serving_reply("core-fake-1", "t7", 700, 100, Some(("s7", "e1")));
    let mut pane = Pane::new(ev_tx, open);
    let view = managed_view(true);
    pane.set_fence(Arc::new(WorkflowFence::Fence::of(
        &view,
        Default::default(),
    )));
    pane.on_view(&view);
    pane.want(Some(Spec {
        terminal: "t7".into(),
        role: Role::Active,
    }));
    let settled = settle(&mut pane, &mut ev_rx, |pane| {
        !matches!(pane.state, State::Opening { .. })
    })
    .await;
    assert!(settled);
    assert!(
        matches!(pane.state, State::Live(_)),
        "the watched Core's exact reply is Live: {}",
        pane.status_label(Instant::now())
    );
}

/// A reply with the right address, Core and incarnation but a *wrong*
/// workflow label is contradictory, not weaker: it is withheld before
/// paint. Same for an exact label but a contradicting origin epoch — the
/// reply reports origin facts this Core is bound by the receipt to check.
#[tokio::test]
async fn a_contradictory_reply_is_refused_before_paint() {
    for (label, epoch) in [("s-other", "e1"), ("s7", "e2")] {
        let (ev_tx, mut ev_rx) = mpsc::channel(64);
        let open = attach_serving_reply("core-fake-1", "t7", 700, 100, Some((label, epoch)));
        let mut pane = Pane::new(ev_tx, open);
        let view = managed_view(true);
        pane.set_fence(Arc::new(WorkflowFence::Fence::of(
            &view,
            Default::default(),
        )));
        pane.on_view(&view);
        pane.want(Some(Spec {
            terminal: "t7".into(),
            role: Role::Active,
        }));
        let settled = settle(&mut pane, &mut ev_rx, |pane| {
            !matches!(pane.state, State::Opening { .. })
        })
        .await;
        assert!(settled, "label {label:?} epoch {epoch:?} settled");
        assert!(
            matches!(pane.state, State::Gone { .. }),
            "a contradictory reply (label {label:?}, epoch {epoch:?}) is refused, not Live: {}",
            pane.status_label(Instant::now())
        );
        assert!(
            pane.status_label(Instant::now())
                .contains("stays read-only"),
            "the contradiction is on screen: {}",
            pane.status_label(Instant::now())
        );
        assert!(
            vt_text(&mut pane).trim().is_empty(),
            "a contradictory reply painted nothing: {:?}",
            vt_text(&mut pane)
        );
    }
}

/// On the pinned Core the reply carries the record's public form with its
/// labels, so a reply that omits the workflow label is missing evidence,
/// not an unproven-but-accepted reply: it is refused before paint.
#[tokio::test]
async fn a_reply_missing_its_workflow_label_is_refused() {
    let (ev_tx, mut ev_rx) = mpsc::channel(64);
    let open = attach_serving_reply("core-fake-1", "t7", 700, 100, None);
    let mut pane = Pane::new(ev_tx, open);
    let view = managed_view(true);
    pane.set_fence(Arc::new(WorkflowFence::Fence::of(
        &view,
        Default::default(),
    )));
    pane.on_view(&view);
    pane.want(Some(Spec {
        terminal: "t7".into(),
        role: Role::Active,
    }));
    let settled = settle(&mut pane, &mut ev_rx, |pane| {
        !matches!(pane.state, State::Opening { .. })
    })
    .await;
    assert!(settled);
    assert!(
        matches!(pane.state, State::Gone { .. }),
        "a reply without its label is refused: {}",
        pane.status_label(Instant::now())
    );
    assert!(
        pane.status_label(Instant::now())
            .contains("no session label"),
        "the missing label is what refuses it: {}",
        pane.status_label(Instant::now())
    );
}
