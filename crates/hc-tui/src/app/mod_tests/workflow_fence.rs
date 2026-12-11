//! The managed-shell creation gate, end to end over the app's fake attach
//! transport: a shell whose durable session receipt names its terminal is
//! never opened as Active or as a size holder, is shown read-only only once
//! the publish proves the exact recorded incarnation, and an ordinary pane
//! is untouched. Covers inventory-before-document, document-before-
//! inventory, address replacement and reconnect, an offline/stale publish,
//! and a sized-but-unplaced attempt.
use super::*;
use hc_proto::watch::{DocKey, Document};
use serde_json::json;

use crate::app::workflow_fence::Verdict;
use crate::testcore;

/// Record each request when the spawned attach task calls the opener, then
/// negotiate `hello` and `terminal.attach` against the fixture Core.
fn recorder(
    log: std::sync::Arc<std::sync::Mutex<Vec<(String, bool)>>>,
    served: hc_proto::terminal::Terminal,
) -> OpenAttach {
    Arc::new(move |params: hc_proto::terminal::AttachParams| {
        log.lock()
            .unwrap()
            .push((params.terminal.clone(), params.observe));
        let served = served.clone();
        Box::pin(async move {
            let (mut core, read, write) = testcore::pair(64 * 1024);
            tokio::spawn(async move {
                core.serve_attach(testcore::attach_result(
                    7,
                    serde_json::to_value(served).unwrap(),
                    true,
                ))
                .await;
                // Keep the wire open for the pane's lifetime.
                std::future::pending::<()>().await;
            });
            hc_proto::client::Attach::open(read, write, None, &params).await
        })
    })
}

/// An app whose focused pane opens through `open`, on a fixture with no
/// terminals: the test publishes the view itself.
fn app_with_opener(open: OpenAttach) -> App {
    let mut app = app();
    app.open_attach = open;
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
    app
}

/// Why an open was not allowed: the applied spec is refused, or its pane
/// parked `Gone`.
fn refused(app: &App) -> bool {
    verdict_of(app, "t3").is_some_and(|verdict| matches!(verdict, Verdict::Refuse { .. }))
        || app
            .pane
            .status_label(Instant::now())
            .contains("stays read-only")
}

fn opens(seen: &std::sync::Arc<std::sync::Mutex<Vec<(String, bool)>>>) -> Vec<(String, bool)> {
    seen.lock().unwrap().clone()
}

/// Observe the next attach event before inspecting its captured request.
async fn attach_opened(app: &mut App) {
    let event = tokio::time::timeout(testcore::DEADLINE, app.pane_rx.recv())
        .await
        .expect("attach event deadline")
        .expect("pane event channel");
    assert!(
        matches!(event, PaneEv::Opened { .. }),
        "attach did not open"
    );
    app.pane_event(event, Instant::now());
}

fn publish(app: &mut App) {
    app.reconcile_published_view();
}

/// The view is online with the fake Core the ledger names, and the app
/// tracks machines (an unfetched list hides every pane).
fn online(app: &mut App) {
    app.view.link = hc_proto::watch::Link::Online;
    app.view.rpc = hc_proto::watch::Link::Online;
    app.view.core = Some(hc_proto::hello::CoreInfo {
        id: "core-fake-1".into(),
        name: "fake".into(),
        hostname: None,
    });
    app.view.machines = Some(vec![]);
}

/// The owned `hc-tui` document, published on the watched view.
fn document(app: &mut App, value: serde_json::Value) {
    app.view.documents_mut().insert(
        DocKey {
            machine: None,
            name: "hc-tui".into(),
        },
        std::sync::Arc::new(Document {
            value,
            version: 1,
            ..Default::default()
        }),
    );
}

/// The ledger's `Placed` record for `address` with an exact receipt.
fn placed(address: &str, created_ms: u64, pid: Option<u32>) -> serde_json::Value {
    json!({
        address: {"core":"core-fake-1","route":"Local","request":address,
            "stage":"placed","cwd":"/home/user","argv":["sh"],
            "address":address,"created_ms":created_ms,"pid":pid,"epoch":"epoch-a",
            "placement":{"tab":"0:w","space":"0:w",
                "receipt":{"address":address,"created_ms":created_ms,
                    "pid":pid,"version":3,"epoch":"epoch-a"}}}
    })
}

/// A shell row the projection lists: a plain workspace label plus whatever
/// the test adds.
fn shell_row(address: &str, created_ms: u64, pid: u32) -> hc_proto::terminal::Terminal {
    let mut term = crate::sidebar::fixture::term(address);
    term.created_ms = created_ms;
    term.pid = Some(pid);
    term.labels.insert("herdr.space".into(), "work".into());
    term
}

/// The same row, carrying the launch label and the origin epoch the
/// receipt recorded — what a published managed terminal looks like.
fn proven_row(address: &str, created_ms: u64, pid: u32) -> hc_proto::terminal::Terminal {
    let mut term = shell_row(address, created_ms, pid);
    term.labels.insert(
        crate::operations::session::WORKFLOW_LABEL.into(),
        address.into(),
    );
    term.activity = Some(hc_proto::terminal::Activity {
        core_id: "core-fake-1".into(),
        epoch: "epoch-a".into(),
        scope: 1,
        revision: 1,
        records: Default::default(),
    });
    term
}

/// Replace the inventory and publish it.
fn inventory(app: &mut App, terms: Vec<hc_proto::terminal::Terminal>) {
    let seq = app.view.inventory.seq() + 1;
    app.view.inventory_mut().replace(seq, terms);
    publish(app);
}

/// The reply record a fake Core answers an attach with. On the pinned Core
/// the reply is the record's public form, so it carries the workflow label
/// (the request id, here the address) and the origin epoch the receipt
/// records — the exact facts the pre-paint check compares.
fn served(address: &str, created_ms: u64, pid: u32) -> hc_proto::terminal::Terminal {
    let mut term = crate::sidebar::fixture::term(address);
    term.created_ms = created_ms;
    term.pid = Some(pid);
    term.labels.insert(
        crate::operations::session::WORKFLOW_LABEL.into(),
        address.into(),
    );
    term.activity = Some(hc_proto::terminal::Activity {
        core_id: "core-fake-1".into(),
        epoch: "epoch-a".into(),
        scope: 1,
        revision: 1,
        records: Default::default(),
    });
    term
}

/// The published management verdict for `address`.
fn verdict_of(app: &App, address: &str) -> Option<Verdict> {
    app.fence.as_ref().map(|fence| fence.verdict(address))
}

#[test]
fn inventory_label_before_document_opens_nothing_then_observes_only() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = recorder(seen.clone(), served("t3", 300, 31));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut app = app_with_opener(open);
        online(&mut app);

        // Inventory first: the launched shell already carries its workflow
        // label, but its receipt is not stored yet.
        let mut labelled = shell_row("t3", 300, 31);
        labelled.labels.insert(
            crate::operations::session::WORKFLOW_LABEL.into(),
            "t3".into(),
        );
        app.focused = Some("t3".into());
        inventory(&mut app, vec![labelled]);

        // No receipt: not attachable at all, and never as Active.
        assert_eq!(app.desired_spec().unwrap().role, Role::Observe);
        assert!(refused(&app), "an unproven managed terminal is refused");
        assert!(!app.pane.accepts_route(app.pane.generation()));
        assert!(opens(&seen).is_empty());
        assert_eq!(app.size_leases.len(), 0, "no lease may hold size");

        // The receipt lands, but the row is republished without its label:
        // the verdict stays Refuse — not a guess from the receipt alone.
        document(
            &mut app,
            json!({"schema":1,"sessions": placed("t3", 300, Some(31))}),
        );
        inventory(&mut app, vec![shell_row("t3", 300, 31)]);
        assert!(refused(&app), "the receipt alone is no proof");
        assert!(!app.pane.accepts_route(app.pane.generation()));
        assert!(opens(&seen).is_empty());
        assert_eq!(app.size_leases.len(), 0);

        // The row republishes the exact label and origin epoch: the
        // recorded incarnation is shown read-only — still zero non-observe
        // opens, and the one wire it opened is a real observe attach.
        inventory(&mut app, vec![proven_row("t3", 300, 31)]);
        assert_eq!(verdict_of(&app, "t3"), Some(Verdict::ObserveOnly));
        attach_opened(&mut app).await;
        assert_eq!(opens(&seen), vec![("t3".to_owned(), true)]);
        assert_eq!(app.size_leases.len(), 0);
    });
}

#[test]
fn document_before_inventory_never_opens_on_absent_facts() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = recorder(seen.clone(), served("t3", 300, 31));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut app = app_with_opener(open);
        online(&mut app);

        // The receipt is stored before the inventory row lands: the focused
        // address it names must not attach on an absent row.
        document(
            &mut app,
            json!({"schema":1,"sessions": placed("t3", 300, Some(31))}),
        );
        app.focused = Some("t3".into());
        inventory(&mut app, vec![]);
        assert_eq!(app.desired_spec().unwrap().role, Role::Observe);
        assert!(refused(&app));
        assert!(opens(&seen).iter().all(|(_, observe)| *observe));
        assert_eq!(app.size_leases.len(), 0);

        // The row arrives unlabeled: still refused, though the receipt is
        // stored.
        inventory(&mut app, vec![shell_row("t3", 300, 31)]);
        assert!(refused(&app), "the receipt alone is no proof");
        assert_eq!(app.size_leases.len(), 0);

        // The exact row is published: presented observe-only.
        inventory(&mut app, vec![proven_row("t3", 300, 31)]);
        attach_opened(&mut app).await;
        assert_eq!(opens(&seen), vec![("t3".to_owned(), true)]);
        assert_eq!(app.size_leases.len(), 0);

        // A replacement at the same address (new incarnation, and the label
        // still names the old session) is not the recorded one: its live
        // wire is torn down, not kept.
        inventory(&mut app, vec![proven_row("t3", 900, 90)]);
        app.pane.on_view(&app.view.clone());
        assert!(refused(&app), "the replacement is withheld");
        assert!(opens(&seen).iter().all(|(_, observe)| *observe));
        assert_eq!(app.size_leases.len(), 0);
    });
}

#[test]
fn offline_and_stale_publishes_keep_a_proven_shell_read_only() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = recorder(seen.clone(), served("t3", 300, 31));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut app = app_with_opener(open);
        online(&mut app);
        document(
            &mut app,
            json!({"schema":1,"sessions": placed("t3", 300, Some(31))}),
        );
        app.focused = Some("t3".into());
        inventory(&mut app, vec![proven_row("t3", 300, 31)]);
        assert_eq!(verdict_of(&app, "t3"), Some(Verdict::ObserveOnly));

        // An offline link is no proof of the incarnation either.
        app.view.link = hc_proto::watch::Link::Offline {
            attempt: 1,
            error: "down".into(),
        };
        publish(&mut app);
        app.pane.on_view(&app.view.clone());
        assert!(refused(&app), "an offline publish is no proof");
        assert_eq!(app.desired_spec().unwrap().role, Role::Observe);
        assert!(opens(&seen).iter().all(|(_, observe)| *observe));
        assert_eq!(app.size_leases.len(), 0);
    });
}

#[test]
fn unplaced_attempt_and_ambiguous_receipts_never_open() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = recorder(seen.clone(), served("t3", 300, 31));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut app = app_with_opener(open);
        online(&mut app);
        // Sized but not placed: the terminal exists; its placement is not
        // confirmed. Never attached, never Active.
        document(
            &mut app,
            json!({"schema":1,"sessions":{
                "t3": {"core":"core-fake-1","route":"Local","request":"t3",
                    "stage":"created","address":"t3","created_ms":300,"pid":31}
            }}),
        );
        app.focused = Some("t3".into());
        inventory(&mut app, vec![proven_row("t3", 300, 31)]);
        assert!(refused(&app), "an unplaced attempt is not attachable");
        assert_eq!(app.desired_spec().unwrap().role, Role::Observe);
        assert!(opens(&seen).iter().all(|(_, observe)| *observe));
        assert_eq!(app.size_leases.len(), 0);
    });
}

#[test]
fn an_ordinary_pane_keeps_its_active_attach() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = recorder(seen.clone(), served("t5", 50, 5));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut app = app_with_opener(open);
        online(&mut app);
        // No label, readable and empty ledger: the safe lane is unused.
        document(&mut app, json!({"schema":1}));
        let plain = shell_row("t5", 50, 5);
        app.focused = Some("t5".into());
        inventory(&mut app, vec![plain]);

        assert_eq!(app.desired_spec().unwrap().role, Role::Active);
        assert!(
            !app.fence.as_ref().is_some_and(|fence| fence.active()),
            "no managed terminal, so the safe lane is unused"
        );
        attach_opened(&mut app).await;
        assert_eq!(opens(&seen), vec![("t5".to_owned(), false)]);
    });
}

#[test]
fn placed_without_a_matching_receipt_never_opens() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = recorder(seen.clone(), served("t3", 300, 31));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut app = app_with_opener(open);
        online(&mut app);
        app.focused = Some("t3".into());
        let mut sessions = placed("t3", 300, Some(31));
        sessions["t3"]["placement"]["receipt"]["created_ms"] = json!(301);
        document(&mut app, json!({"schema":1,"sessions":sessions}));
        inventory(&mut app, vec![proven_row("t3", 300, 31)]);
        assert!(refused(&app), "a foreign receipt is not proof");
        assert!(!app.pane.accepts_route(app.pane.generation()));

        sessions["t3"]["placement"]
            .as_object_mut()
            .unwrap()
            .remove("receipt");
        document(&mut app, json!({"schema":1,"sessions":sessions}));
        inventory(&mut app, vec![shell_row("t3", 300, 31)]);
        assert!(
            refused(&app),
            "a malformed placement still pins the address"
        );
        assert!(!app.pane.accepts_route(app.pane.generation()));
        assert!(opens(&seen).is_empty());
    });
}

#[test]
fn a_legacy_attach_switches_to_observe_once_the_label_lands() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = recorder(seen.clone(), served("t7", 70, 7));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut app = app_with_opener(open);
        online(&mut app);
        // First publish: no label, readable empty ledger — a normal Active.
        document(&mut app, json!({"schema":1}));
        let plain = shell_row("t7", 70, 7);
        app.focused = Some("t7".into());
        inventory(&mut app, vec![plain.clone()]);
        attach_opened(&mut app).await;
        assert_eq!(opens(&seen), vec![("t7".to_owned(), false)]);

        // The same terminal turns out to be a managed shell (its label
        // appears with no receipt): the live size/input wire is cancelled
        // at the next publish, never kept, and nothing reopens Active.
        let mut labelled = plain;
        labelled.labels.insert(
            crate::operations::session::WORKFLOW_LABEL.into(),
            "t7".into(),
        );
        inventory(&mut app, vec![labelled]);
        assert!(refused(&app), "the managed wire was revoked");
        assert_eq!(app.desired_spec().unwrap().role, Role::Observe);
        assert!(!app.pane.accepts_route(app.pane.generation()));
        assert_eq!(opens(&seen), vec![("t7".to_owned(), false)]);
        document(
            &mut app,
            json!({"schema":1,"sessions": placed("t7", 70, Some(7))}),
        );
        inventory(&mut app, vec![proven_row("t7", 70, 7)]);
        attach_opened(&mut app).await;
        assert_eq!(
            opens(&seen),
            vec![("t7".to_owned(), false), ("t7".to_owned(), true)]
        );
        assert_eq!(app.size_leases.len(), 0);
    });
}

/// A proven managed address is never downgraded on its own Core: it stays
/// managed (read-only at most, never `Unmanaged` and never Active) across
/// an unreadable publication, a publication with no row for it, a label
/// removed or made whitespace-only/padded, a publish with no Core
/// identity, and a switch away — with no release path at all, since Core
/// advertises no retirement protocol. A *different* Core's publish of the
/// same address is ordinary because its own pin set is empty; switching
/// back re-reads the first Core's pins.
#[test]
fn a_proven_managed_address_is_never_downgraded_while_unproven() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = recorder(seen.clone(), served("t3", 300, 31));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut app = app_with_opener(open);
        online(&mut app);
        app.focused = Some("t3".into());

        // 1. Proven: exact label, exact receipt, live exact row, epoch.
        document(
            &mut app,
            json!({"schema":1,"sessions": placed("t3", 300, Some(31))}),
        );
        inventory(&mut app, vec![proven_row("t3", 300, 31)]);
        assert_eq!(verdict_of(&app, "t3"), Some(Verdict::ObserveOnly));
        assert_eq!(app.desired_spec().unwrap().role, Role::Observe);
        assert!(opens(&seen).iter().all(|(_, observe)| *observe));

        // 2. Unreadable ledger (the owned document is gone) and the row no
        //    longer carries the label. Absence is not a negative.
        app.view.documents_mut().remove(&DocKey {
            machine: None,
            name: "hc-tui".into(),
        });
        inventory(&mut app, vec![shell_row("t3", 300, 31)]);
        assert!(
            refused(&app),
            "unreadable ledger must refuse, not downgrade"
        );
        app.pane.on_view(&app.view.clone());

        // 3. The row disappears entirely while the ledger stays unreadable.
        inventory(&mut app, vec![]);
        assert!(refused(&app), "a missing row is not a release");
        app.pane.on_view(&app.view.clone());

        // 4. A publish with no Core identity: still known managed, and no
        //    fresh open is allowed on the last Core's online facts.
        let core = app.view.core.take();
        inventory(&mut app, vec![proven_row("t3", 300, 31)]);
        assert!(refused(&app), "a missing Core identity is no online proof");
        assert_eq!(app.desired_spec().unwrap().role, Role::Observe);
        assert!(opens(&seen).iter().all(|(_, observe)| *observe));

        // 5. A different Core reuses the address string for an unrelated
        //    ordinary terminal: the switch releases the pin.
        app.view.core = core;
        app.view.core.as_mut().unwrap().id = "core-other".into();
        document(&mut app, json!({"schema":1}));
        let mut other = shell_row("t3", 9000, 90);
        other.activity = Some(hc_proto::terminal::Activity {
            core_id: "core-other".into(),
            epoch: "epoch-z".into(),
            scope: 1,
            revision: 1,
            records: Default::default(),
        });
        inventory(&mut app, vec![other]);
        assert_eq!(
            verdict_of(&app, "t3"),
            Some(Verdict::Unmanaged),
            "a new Core's ordinary address is not carried over"
        );

        // 6. A present but whitespace-only or padded label is unproven, not
        //    ordinary, on the new Core too.
        for label in ["", "   ", " t3"] {
            let mut blank = shell_row("t3", 9000, 90);
            blank.labels.insert(
                crate::operations::session::WORKFLOW_LABEL.into(),
                label.into(),
            );
            inventory(&mut app, vec![blank]);
            assert!(
                refused(&app),
                "label {label:?} must be present-but-unproven"
            );
        }
        assert_eq!(app.desired_spec().unwrap().role, Role::Observe);
        assert!(opens(&seen).iter().all(|(_, observe)| *observe));

        // 7. No release on this Core: a label that landed, even briefly, is
        //    a learned same-Core address and stays managed — the earlier
        //    label-only publish pinned it, so the unlabelled republish
        //    refuses rather than turning ordinary. Core has no retirement
        //    protocol to prove it unmanaged again.
        inventory(&mut app, vec![shell_row("t3", 9000, 90)]);
        assert!(
            refused(&app),
            "a learned label is a same-Core pin: absence is not a negative"
        );
        app.pane.on_view(&app.view.clone());
        assert!(opens(&seen).iter().all(|(_, observe)| *observe));
    });
}

/// The publish installs its gate on the app's own pane, so a later attach
/// on that pane cannot open on facts the publish refused.
#[test]
fn the_publish_installs_its_gate_on_the_owned_pane() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = recorder(seen.clone(), served("t3", 300, 31));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut app = app_with_opener(open);
        online(&mut app);
        document(
            &mut app,
            json!({"schema":1,"sessions": placed("t3", 300, Some(31))}),
        );
        app.focused = Some("t3".into());
        inventory(&mut app, vec![proven_row("t3", 300, 31)]);
        assert_eq!(verdict_of(&app, "t3"), Some(Verdict::ObserveOnly));

        // The row no longer proves its incarnation, yet the pane is asked
        // for an Active wire anyway: `set_fence` revokes it at once.
        inventory(&mut app, vec![shell_row("t3", 300, 31)]);
        app.pane.want(Some(Spec {
            terminal: "t3".into(),
            role: Role::Active,
        }));
        assert!(
            opens(&seen).iter().all(|(_, observe)| *observe),
            "a wire opened past the publish's gate: {:?}",
            opens(&seen)
        );
        app.pane.on_view(&app.view.clone());
        assert!(refused(&app));
    });
}

/// The retained pins are keyed by Core: a stranger reusing the address
/// never inherits them, and the last Core's pins survive a publish that
/// names no Core at all.
#[test]
fn retained_pins_follow_the_core_and_survive_a_nameless_publish() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = recorder(seen.clone(), served("t3", 300, 31));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut app = app_with_opener(open);
        online(&mut app);
        app.focused = Some("t3".into());
        document(
            &mut app,
            json!({"schema":1,"sessions": placed("t3", 300, Some(31))}),
        );
        inventory(&mut app, vec![proven_row("t3", 300, 31)]);
        assert_eq!(verdict_of(&app, "t3"), Some(Verdict::ObserveOnly));

        // A publish naming no Core keeps the pin: the address cannot turn
        // ordinary through a gap in the identity evidence.
        let core = app.view.core.take();
        app.view.documents_mut().remove(&DocKey {
            machine: None,
            name: "hc-tui".into(),
        });
        inventory(&mut app, vec![shell_row("t3", 300, 31)]);
        assert!(refused(&app), "a nameless publish must keep the pin");

        // The same Core again, but the republish never carries a negative:
        // no release path exists, so the learned pin still refuses — even
        // beside a readable document that no longer names it.
        app.view.core = core;
        document(&mut app, json!({"schema":1}));
        inventory(&mut app, vec![shell_row("t3", 300, 31)]);
        assert!(
            refused(&app),
            "a readable empty ledger is no release without a retirement protocol"
        );

        // A pin recorded on one Core is never carried to another Core that
        // publishes the same address with neither label nor receipt.
        app.fence_retained.insert(
            "core-fake-1".into(),
            std::collections::BTreeSet::from(["t3".to_owned()]),
        );
        let mut stranger = shell_row("t3", 9000, 90);
        stranger.activity = Some(hc_proto::terminal::Activity {
            core_id: "core-other".into(),
            epoch: "epoch-z".into(),
            scope: 1,
            revision: 1,
            records: Default::default(),
        });
        app.view.core.as_mut().unwrap().id = "core-other".into();
        inventory(&mut app, vec![stranger]);
        assert_eq!(
            verdict_of(&app, "t3"),
            Some(Verdict::Unmanaged),
            "pins must not cross a change of authority"
        );

        // Switching back to the first Core re-derives its own pin from the
        // per-Core map instead of releasing it through the gap.
        app.view.core.as_mut().unwrap().id = "core-fake-1".into();
        inventory(&mut app, vec![shell_row("t3", 300, 31)]);
        assert!(
            refused(&app),
            "the first Core's address is still managed after switching back"
        );
    });
}

/// A validated layout write re-derives the gate from the retained pins
/// before any pane may attach on the new structure.
#[test]
fn a_landed_layout_reinstalls_the_gate() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = recorder(seen.clone(), served("t3", 300, 31));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut app = app_with_opener(open);
        online(&mut app);
        app.focused = Some("t3".into());
        document(
            &mut app,
            json!({"schema":1,"sessions": placed("t3", 300, Some(31))}),
        );
        // The bound is retained although this publish cannot prove it.
        inventory(&mut app, vec![shell_row("t3", 300, 31)]);
        assert!(refused(&app));
        app.pane.want(None);

        app.accept_layout_write(crate::operations::Written {
            core: "core-fake-1".into(),
            document: crate::structure::Document::default(),
            version: 2,
            created: None,
        });
        app.pane.want(Some(Spec {
            terminal: "t3".into(),
            role: Role::Active,
        }));
        assert!(
            opens(&seen).iter().all(|(_, observe)| *observe),
            "a layout write must not unlock a managed address: {:?}",
            opens(&seen)
        );
    });
}

/// The reviewed P1 route: an independent watcher publishes the label
/// first, then an absent or unlabelled row beside an older readable (empty)
/// ledger. A learned same-Core address is never released by either gap —
/// there is no retirement protocol to guess — and a replacement row at the
/// same address (the old incarnation's label still attached) stays withheld.
#[test]
fn label_first_then_empty_ledger_and_missing_row_never_release_the_pin() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = recorder(seen.clone(), served("t3", 300, 31));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut app = app_with_opener(open);
        online(&mut app);
        app.focused = Some("t3".into());

        // 1. Label first, older readable empty ledger: no receipt yet.
        document(&mut app, json!({"schema":1}));
        let mut labelled = shell_row("t3", 300, 31);
        labelled.labels.insert(
            crate::operations::session::WORKFLOW_LABEL.into(),
            "t3".into(),
        );
        inventory(&mut app, vec![labelled]);
        assert!(refused(&app), "the label alone is no proof");
        assert!(opens(&seen).iter().all(|(_, observe)| *observe));

        // 2. The row vanishes while the older empty ledger remains: the
        //    learned address stays managed — a missing row is no negative.
        inventory(&mut app, vec![]);
        assert!(
            refused(&app),
            "a missing row is not a release of a learned same-Core address"
        );
        assert!(opens(&seen).iter().all(|(_, observe)| *observe));

        // 3. The row returns without its label: still managed, never
        //    downgraded to ordinary by the label's absence.
        inventory(&mut app, vec![shell_row("t3", 300, 31)]);
        assert!(
            refused(&app),
            "an unlabelled row beside an empty ledger does not release the pin"
        );
        assert!(opens(&seen).iter().all(|(_, observe)| *observe));

        // 4. A replacement at the same address (new incarnation, old
        //    label retained, no receipt) is not the recorded one and is
        //    withheld — the label still binds but the incarnation differs
        //    once the receipt lands.
        document(
            &mut app,
            json!({"schema":1,"sessions": placed("t3", 300, Some(31))}),
        );
        inventory(&mut app, vec![proven_row("t3", 900, 90)]);
        assert!(
            refused(&app),
            "the replacement's incarnation is not the receipt's"
        );
        assert!(opens(&seen).iter().all(|(_, observe)| *observe));

        let mut wrong_origin = proven_row("t3", 300, 31);
        wrong_origin.activity.as_mut().unwrap().core_id = "core-other".into();
        inventory(&mut app, vec![wrong_origin]);
        assert!(refused(&app), "matching epoch is not origin authority");

        // 5. Only the exact recorded row is shown, once, observe-only.
        inventory(&mut app, vec![proven_row("t3", 300, 31)]);
        attach_opened(&mut app).await;
        assert_eq!(opens(&seen), vec![("t3".to_owned(), true)]);
        assert_eq!(app.size_leases.len(), 0);
    });
}
