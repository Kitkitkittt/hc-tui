//! Session lifecycle against the scripted fake core: one launch per request,
//! a recorded request refuses a second submit, ambiguous replies are never
//! replayed, a lost placement is exposed, and a fresh store reconciles the
//! durable ledger without launching.
use super::session::{
    Application, REMOTE_BLOCKED, Recoverable, Route, SessionRequest, SessionStatus, Stage,
    WORKFLOW_LABEL, ledger, recoverable,
};
use super::tests::*;
use super::*;
use crate::testcore;
use hc_proto::watch::{DocKey, Document as WatchDocument, Link};
use serde_json::{Value, json};

const REQUEST: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90";

fn creation() -> Creation {
    Creation {
        params: RunParams {
            cwd: Some("/home/user".into()),
            no_parent: true,
            no_notify: true,
            keep: true,
            ..Default::default()
        },
        edit: edit(Change::Split {
            target: "t1".into(),
            terminal: String::new(),
            vertical: false,
            zoomed: false,
        }),
        promotion: None,
        space_adoption: None,
        order: vec![],
        report_created: false,
    }
}

fn session() -> SessionRequest {
    SessionRequest {
        request: REQUEST.into(),
        target: session::SessionTarget::local("core-fake-1"),
        application: Application::Shell,
        cwd: "/home/user".into(),
        creation: creation(),
    }
}

/// A JSON-RPC error reply for `request` (its id is reused).
async fn reply_error(core: &mut testcore::FakeCore, request: &Value, kind: &str) {
    let error = json!({"jsonrpc":"2.0","id":request["id"],
        "error":{"code":-32000,"message":kind,"data":{"kind":kind}}});
    core.send(&hc_proto::frame::Frame::data(0, serde_json::to_vec(&error).unwrap()).encode())
        .await;
}

fn created(address: &str, created_ms: u64) -> Value {
    let mut terminal = testcore::minimal_terminal();
    terminal["address"] = json!(address);
    terminal["created_ms"] = json!(created_ms);
    terminal["labels"] = json!({WORKFLOW_LABEL: REQUEST, "herdr.seen": "0"});
    terminal
}

/// The ledger as the last `doc.set` left it: `(stage, address)` per request.
fn stored(write: &Value) -> Vec<(Stage, Option<String>)> {
    let value = write["params"]["value"].clone();
    let mut probe = crate::structure::Document::default();
    probe.extra = value
        .as_object()
        .expect("document object")
        .iter()
        .filter(|(key, _)| *key != "schema")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let mut listed = ledger(&probe)
        .expect("ledger decodes")
        .into_values()
        .map(|record| (record.stage, record.facts().map(|facts| facts.address)))
        .collect::<Vec<_>>();
    listed.sort();
    listed
}

fn identity() -> Recoverable {
    let mut probe = crate::structure::Document::default();
    let value = json!({REQUEST: {"core":"core-fake-1","route":"Local","request":REQUEST,
        "stage":"intent","cwd":"/home/user","argv":[]}});
    probe.extra.insert(session::LEDGER.into(), value);
    ledger(&probe).unwrap().remove(REQUEST).unwrap()
}

/// A status for a failure message: `SessionStatus` carries the Clone-only
/// session request, so the tests never require `Debug` on it.
fn show(status: &SessionStatus) -> String {
    match status {
        SessionStatus::Ready(facts) => format!("Ready {}", facts.address),
        SessionStatus::Unplaced(facts) => format!("Unplaced {}", facts.address),
        SessionStatus::Pending => "Pending".into(),
        SessionStatus::Denied(reason) => format!("Denied({reason})"),
        SessionStatus::Unknown(reason) => format!("Unknown({reason})"),
        SessionStatus::Failed(reason) => format!("Failed({reason})"),
    }
}

fn outcome(result: Result<Outcome, String>) -> session::SessionResult {
    match result.expect("no transport failure") {
        Outcome::Session(result) => *result,
        _ => panic!("expected a session outcome"),
    }
}

/// The pre-flight an accepted launch performs before it launches: a fresh
/// document, the label scan, and the intent's CAS write.
async fn preflight(core: &mut crate::testcore::FakeCore, version: u64, next_version: u64) {
    let read = next(core, "doc.get").await;
    core.reply(&read["id"], json!({"value":{"schema":1},"version":version}))
        .await;
    let list = next(core, "terminal.list").await;
    assert_eq!(list["params"]["labels"][WORKFLOW_LABEL], REQUEST);
    core.reply(
        &list["id"],
        json!({"terminals":[],"hidden_finished":0,"machines":[]}),
    )
    .await;
    let read = next(core, "doc.get").await;
    core.reply(&read["id"], json!({"value":{"schema":1},"version":version}))
        .await;
    let intent = next(core, "doc.set").await;
    assert_eq!(stored(&intent), [(Stage::Intent, None)]);
    core.reply(&intent["id"], json!({"version":next_version}))
        .await;
}

#[tokio::test]
async fn a_lost_placement_ack_is_ready_when_the_fresh_document_shows_it_placed() {
    let (mut store, mut core) = store();
    let placed = json!({"schema":1,"sessions":{REQUEST:
        {"core":"core-fake-1","route":"Local","request":REQUEST,"stage":"placed",
         "cwd":"/home/user","argv":[],"address":"t9","created_ms":900}}});
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.run", "terminal.list"],
        )
        .await;
        preflight(&mut core, 1, 2).await;
        let run = next(&mut core, "terminal.run").await;
        let mut record = created("t9", 900);
        record["pid"] = json!(4242);
        core.reply(&run["id"], record).await;
        let created = next(&mut core, "doc.set").await;
        assert_eq!(stored(&created), [(Stage::Created, Some("t9".into()))]);
        core.reply(&created["id"], json!({"version":3})).await;
        // The placement's write landed; only its acknowledgement was lost
        // (the core answered the call with an error). A fresh read shows this
        // exact request placed with this exact incarnation.
        let place = next(&mut core, "doc.set").await;
        reply_error(&mut core, &place, "internal").await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value": placed, "version":4}))
            .await;
    });
    store
        .submit(Action::CreateSession(Box::new(session())))
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Ready(facts) = &result.status else {
        panic!("expected Ready, got {}", show(&result.status));
    };
    assert_eq!((facts.address.as_str(), facts.created_ms), ("t9", 900));
    assert_eq!(result.written.expect("the confirmed document").version, 4);
    server.await.unwrap();
}

#[tokio::test]
async fn a_lost_run_reply_is_unknown_and_never_replayed() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.run", "terminal.list"],
        )
        .await;
        preflight(&mut core, 4, 5).await;
        let run = next(&mut core, "terminal.run").await;
        assert_eq!(run["params"]["labels"][WORKFLOW_LABEL], REQUEST);
        assert!(run["params"]["on"].is_null());
        assert!(run["params"]["argv"].as_array().unwrap().is_empty());
        // The launch reached the core; the reply is lost with the wire. No
        // second launch and no blind retry may follow.
    });
    store
        .submit(Action::CreateSession(Box::new(session())))
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(result.status, SessionStatus::Unknown(_)));
    assert_eq!(result.identity.stage, Stage::Intent);
    assert!(result.written.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn a_lost_placement_ack_exposes_the_created_terminal() {
    let (mut store, mut core) = store();
    let unplaced = json!({"schema":1,"sessions":{REQUEST:
        {"core":"core-fake-1","route":"Local","request":REQUEST,"stage":"created",
         "cwd":"/home/user","argv":[],"address":"t9","created_ms":900}}});
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.run", "terminal.list"],
        )
        .await;
        preflight(&mut core, 1, 2).await;
        let run = next(&mut core, "terminal.run").await;
        core.reply(&run["id"], created("t9", 900)).await;
        let created = next(&mut core, "doc.set").await;
        core.reply(&created["id"], json!({"version":3})).await;
        let place = next(&mut core, "doc.set").await;
        assert!(
            serde_json::to_string(&place["params"]["value"])
                .unwrap()
                .contains("t9"),
            "the placement writes the core's exact address"
        );
        reply_error(&mut core, &place, "internal").await;
        // Nothing placed this request: the confirming read still shows the
        // record unplaced, so the created terminal is exposed for recovery.
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value": unplaced.clone(), "version":3}))
            .await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value": unplaced.clone(), "version":3}))
            .await;
        let note = next(&mut core, "doc.set").await;
        assert_eq!(stored(&note), [(Stage::Created, Some("t9".into()))]);
        core.reply(&note["id"], json!({"version":4})).await;
    });
    store
        .submit(Action::CreateSession(Box::new(session())))
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Unplaced(facts) = &result.status else {
        panic!("expected Unplaced, got {}", show(&result.status));
    };
    assert_eq!((facts.address.as_str(), facts.created_ms), ("t9", 900));
    assert_eq!(result.identity.stage, Stage::Created);
    server.await.unwrap();
}

#[tokio::test]
async fn placing_an_existing_terminal_verifies_its_incarnation_and_launches_nothing() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.run"],
        )
        .await;
        let get = next(&mut core, "terminal.get").await;
        assert_eq!(get["params"]["terminal"], "t9");
        core.reply(&get["id"], created("t9", 900)).await;
        let seed = next(&mut core, "doc.set").await;
        assert_eq!(stored(&seed), [(Stage::Created, Some("t9".into()))]);
        core.reply(&seed["id"], json!({"version":2})).await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value":{"schema":1},"version":2}))
            .await;
        let place = next(&mut core, "doc.set").await;
        assert_eq!(stored(&place), [(Stage::Placed, Some("t9".into()))]);
        core.reply(&place["id"], json!({"version":3})).await;
    });
    let action = super::session::place(session(), "t9".into(), 900, Some(4242)).unwrap();
    store.submit(action).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Ready(facts) = &result.status else {
        panic!("expected Ready, got {}", show(&result.status));
    };
    assert_eq!((facts.address.as_str(), facts.created_ms), ("t9", 900));
    assert_eq!(result.written.expect("the placement").version, 3);
    server.await.unwrap();
}

#[tokio::test]
async fn placing_a_replaced_incarnation_is_denied_without_a_launch() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, &["doc.get", "doc.set", "terminal.get"]).await;
        let get = next(&mut core, "terminal.get").await;
        // The address now names a different incarnation.
        core.reply(&get["id"], created("t9", 950)).await;
        assert!(
            core.try_read_frame().await.is_none(),
            "an inexact incarnation is denied before any write or launch"
        );
    });
    let action = super::session::place(session(), "t9".into(), 900, None).unwrap();
    store.submit(action).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Denied(reason) if reason.contains("t9")),
        "{}",
        show(&result.status)
    );
    assert!(result.written.is_none());
    server.await.unwrap();
}

#[test]
fn a_placement_without_an_incarnation_is_refused() {
    assert!(super::session::place(session(), "t9".into(), 0, None).is_err());
    assert!(super::session::place(session(), "m1/t9".into(), 900, None).is_err());
    assert!(super::session::place(session(), "t9".into(), 900, None).is_ok());
}

#[tokio::test]
async fn a_cas_replay_over_a_placed_record_applies_no_structural_edit() {
    let (mut store, mut core) = store();
    let placed = json!({"schema":1,"sessions":{REQUEST:
        {"core":"core-fake-1","route":"Local","request":REQUEST,"stage":"placed",
         "cwd":"/home/user","argv":[],"address":"t8","created_ms":800}}});
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.run", "terminal.list"],
        )
        .await;
        preflight(&mut core, 1, 2).await;
        let run = next(&mut core, "terminal.run").await;
        core.reply(&run["id"], created("t9", 900)).await;
        let created = next(&mut core, "doc.set").await;
        core.reply(&created["id"], json!({"version":3})).await;
        // Another client placed this request first; our CAS attempt sees it.
        let place = next(&mut core, "doc.set").await;
        assert_eq!(place["params"]["version"], 3);
        reply_error(&mut core, &place, "conflict").await;
        // The retry re-reads, then refuses before any structural edit: no
        // write follows and the placed receipt is never rewritten.
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value": placed.clone(), "version":4}))
            .await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value": placed, "version":4}))
            .await;
        assert!(
            core.try_read_frame().await.is_none(),
            "a placed receipt is immutable and no structural edit is applied"
        );
    });
    store
        .submit(Action::CreateSession(Box::new(session())))
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Failed(reason) = &result.status else {
        panic!("expected a conflict, got {}", show(&result.status));
    };
    assert!(reason.contains("t8"), "{reason}");
    assert!(result.written.is_none(), "no layout write is claimed");
    server.await.unwrap();
}

#[tokio::test]
async fn a_recorded_request_refuses_a_second_launch() {
    let (mut store, mut core) = store();
    let initial = json!({"schema":1,"sessions":{REQUEST:
        {"core":"core-fake-1","route":"Local","request":REQUEST,"stage":"intent",
         "cwd":"/home/user","argv":[]}}});
    let server = tokio::spawn(async move {
        hello(&mut core, &["doc.get", "doc.set", "terminal.run"]).await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value":initial,"version":3}))
            .await;
        assert!(
            core.try_read_frame().await.is_none(),
            "a recorded request writes nothing and launches nothing"
        );
    });
    store
        .submit(Action::CreateSession(Box::new(session())))
        .unwrap();
    let error = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .err()
        .unwrap();
    assert!(error.contains("already submitted"), "{error}");
    server.await.unwrap();
}

#[tokio::test]
async fn a_fresh_store_reconciles_by_label_without_launching() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value":{"schema":1},"version":1}))
            .await;
        let list = next(&mut core, "terminal.list").await;
        assert_eq!(list["params"]["all"], true);
        assert_eq!(list["params"]["labels"][WORKFLOW_LABEL], REQUEST);
        core.reply(
            &list["id"],
            json!({"terminals":[created("t9", 900)],"hidden_finished":0,"machines":[]}),
        )
        .await;
        let get = next(&mut core, "terminal.get").await;
        assert_eq!(get["params"]["terminal"], "t9");
        core.reply(&get["id"], created("t9", 900)).await;
        let write = next(&mut core, "doc.set").await;
        assert_eq!(stored(&write), [(Stage::Created, Some("t9".into()))]);
        core.reply(&write["id"], json!({"version":2})).await;
    });
    store
        .submit(Action::ReconcileSession {
            identity: Box::new(identity()),
        })
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(&result.status, SessionStatus::Unplaced(f) if f.address == "t9"));
    server.await.unwrap();
}

#[tokio::test]
async fn reconcile_of_an_absent_record_stays_unknown_and_sends_no_launch() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, &["doc.get", "doc.set", "terminal.list"]).await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value":{"schema":1},"version":1}))
            .await;
        let list = next(&mut core, "terminal.list").await;
        core.reply(
            &list["id"],
            json!({"terminals":[],"hidden_finished":0,"machines":[]}),
        )
        .await;
        let write = next(&mut core, "doc.set").await;
        assert_eq!(stored(&write), [(Stage::Intent, None)]);
        core.reply(&write["id"], json!({"version":2})).await;
    });
    store
        .submit(Action::ReconcileSession {
            identity: Box::new(identity()),
        })
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(result.status, SessionStatus::Unknown(_)));
    server.await.unwrap();
}

#[tokio::test]
async fn two_labelled_records_are_never_promoted() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, &["doc.get", "doc.set", "terminal.list"]).await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value":{"schema":1},"version":1}))
            .await;
        let list = next(&mut core, "terminal.list").await;
        core.reply(
            &list["id"],
            json!({"terminals":[created("t9", 900), created("t8", 800)],
                "hidden_finished":0,"machines":[]}),
        )
        .await;
        let write = next(&mut core, "doc.set").await;
        assert_eq!(stored(&write), [(Stage::Intent, None)]);
        core.reply(&write["id"], json!({"version":2})).await;
    });
    store
        .submit(Action::ReconcileSession {
            identity: Box::new(identity()),
        })
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(result.status, SessionStatus::Unknown(_)));
    server.await.unwrap();
}

#[tokio::test]
async fn a_remote_target_is_refused_before_any_read_or_launch() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, &["doc.get", "doc.set", "terminal.run"]).await;
        assert!(
            core.try_read_frame().await.is_none(),
            "a refused remote start reads, writes and launches nothing"
        );
    });
    let mut remote = session();
    remote.target.route = Route::Machine("a8f3".into());
    store
        .submit(Action::CreateSession(Box::new(remote)))
        .unwrap();
    let error = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .err()
        .unwrap();
    assert_eq!(error, REMOTE_BLOCKED);
    server.await.unwrap();
}

#[test]
fn recoverable_lists_unresolved_records_of_this_core_only() {
    let mut document = crate::structure::Document::default();
    document.extra.insert(
        session::LEDGER.into(),
        json!({
            "open": {"core":"core-fake-1","route":"Local","request":"open","stage":"created"},
            "done": {"core":"core-fake-1","route":"Local","request":"done","stage":"settled"},
            "placed": {"core":"core-fake-1","route":"Local","request":"placed","stage":"placed"},
            "elsewhere": {"core":"core-other","route":"Local","request":"elsewhere",
                "stage":"intent"}
        }),
    );
    let view = with_document(&document);
    let listed = recoverable(&view).unwrap();
    assert_eq!(
        listed.iter().map(|r| r.request()).collect::<Vec<_>>(),
        ["open"]
    );
}

#[tokio::test]
async fn a_core_refusal_before_spawn_is_denied_and_settled() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.run", "terminal.list"],
        )
        .await;
        preflight(&mut core, 1, 2).await;
        let run = next(&mut core, "terminal.run").await;
        reply_error(&mut core, &run, "spawn_failed").await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value":{"schema":1},"version":2}))
            .await;
        let settled = next(&mut core, "doc.set").await;
        assert_eq!(stored(&settled), [(Stage::Settled, None)]);
        core.reply(&settled["id"], json!({"version":3})).await;
    });
    store
        .submit(Action::CreateSession(Box::new(session())))
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Denied(reason) = &result.status else {
        panic!("expected Denied, got {}", show(&result.status));
    };
    assert!(reason.contains("could not start"), "{reason}");
    assert_eq!(result.identity.stage, Stage::Settled);
    assert!(result.written.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn an_unresolved_attempt_blocks_a_different_form_on_the_same_core() {
    let (mut store, mut core) = store();
    let initial = json!({"schema":1,"sessions":{"earlier":
        {"core":"core-fake-1","route":"Local","request":"earlier","stage":"intent",
         "cwd":"/home/user","argv":[]}}});
    let server = tokio::spawn(async move {
        hello(&mut core, &["doc.get", "doc.set", "terminal.run"]).await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value":initial,"version":3}))
            .await;
        assert!(
            core.try_read_frame().await.is_none(),
            "an unresolved attempt blocks the launch before any write"
        );
    });
    store
        .submit(Action::CreateSession(Box::new(session())))
        .unwrap();
    let error = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .err()
        .unwrap();
    assert!(error.contains("unfinished attempt"), "{error}");
    server.await.unwrap();
}

#[test]
fn a_placed_or_settled_record_never_blocks_a_new_explicit_session() {
    let reviewed = identity();
    let staged = |stage| {
        let mut record = reviewed.clone();
        record.stage = stage;
        record
    };
    for stage in [Stage::Placed, Stage::Settled] {
        assert!(
            !session::open_attempt(&staged(stage), &reviewed),
            "{stage:?}"
        );
    }
    assert!(session::open_attempt(&staged(Stage::Created), &reviewed));
    // Route-wide: another cwd, program or placement is still this core's
    // unfinished attempt, so it cannot license a second launch.
    let mut other_cwd = reviewed.clone();
    other_cwd.cwd = "/home/other".into();
    assert!(session::open_attempt(&other_cwd, &reviewed));
    let mut other_argv = reviewed.clone();
    other_argv.argv = vec!["nvim".into()];
    assert!(session::open_attempt(&other_argv, &reviewed));
    // A foreign route is a different target and never blocks this one.
    let mut remote = reviewed.clone();
    remote.route = Route::Machine("m1".into());
    assert!(!session::open_attempt(&remote, &reviewed));
}

/// A reopened draft: a freshly generated opaque request plus a new tab and
/// workspace identity and a changed placement name.
fn reopened_draft() -> SessionRequest {
    let mut draft = session();
    draft.request = "ffffffffffffffffffffffffffffffff".into();
    draft.cwd = "/home/other".into();
    draft.creation.edit.tab = "0:/space:9:scratch/tab:4:next".into();
    draft.creation.edit.space = "0:/space:9:scratch".into();
    draft.creation.edit.change = Change::NewTab {
        terminal: String::new(),
        name: "renamed".into(),
    };
    draft
}

#[tokio::test]
async fn a_reopened_draft_cannot_issue_a_second_launch_while_an_attempt_is_unresolved() {
    let (mut store, mut core) = store();
    let earlier = json!({"schema":1,"sessions":{"earlier-request":
        {"core":"core-fake-1","route":"Local","request":"earlier-request",
         "stage":"created","cwd":"/home/user","argv":[],"address":"t9",
         "created_ms":900}}});
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.run", "terminal.list"],
        )
        .await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value": earlier, "version": 5}))
            .await;
        assert!(
            core.try_read_frame().await.is_none(),
            "an unresolved attempt blocks the launch before any write or terminal.run"
        );
    });
    store
        .submit(Action::CreateSession(Box::new(reopened_draft())))
        .unwrap();
    let error = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .err()
        .unwrap();
    assert!(error.contains("unfinished attempt"), "{error}");
    assert!(error.contains("earlier-request"), "{error}");
    server.await.unwrap();
}

#[test]
fn a_malformed_ledger_is_an_error_not_an_empty_list() {
    let mut document = crate::structure::Document::default();
    document
        .extra
        .insert(session::LEDGER.into(), json!("broken"));
    assert!(ledger(&document).is_err());
    assert!(recoverable(&with_document(&document)).is_err());
}

fn with_document(document: &crate::structure::Document) -> hc_proto::watch::View {
    let mut view = hc_proto::watch::View::default();
    view.link = Link::Online;
    view.rpc = Link::Online;
    view.core = Some(hc_proto::hello::CoreInfo {
        id: "core-fake-1".into(),
        name: "fake".into(),
        hostname: None,
    });
    view.documents_mut().insert(
        DocKey {
            machine: None,
            name: "hc-tui".into(),
        },
        std::sync::Arc::new(WatchDocument {
            value: serde_json::to_value(document).unwrap(),
            version: 1,
            fetching: false,
            error: None,
        }),
    );
    view
}
