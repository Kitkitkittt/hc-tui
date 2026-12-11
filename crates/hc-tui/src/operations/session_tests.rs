//! Session lifecycle against the scripted fake core and the watched
//! document: review and cancel send nothing, one request launches once through
//! reserve → claim, a refusal or missing capability is `Denied` before any
//! terminal, a lost run or placement acknowledgement is `Unknown` and never
//! replayed, an unacknowledged unresolved attempt refuses the reservation, a
//! fresh store reconciles from the label without launching, and a replacement
//! or a restarted core is never adopted.
use super::session::{
    Application, REMOTE_BLOCKED, Recoverable, Route, SessionRequest, SessionStatus, Stage,
    WORKFLOW_LABEL, ledger, recoverable,
};
use super::session_ledger;
use super::session_place;
use super::tests::*;
use super::*;
use crate::testcore;
use hc_proto::watch::{DocKey, Document as WatchDocument, Link};
use serde_json::{Value, json};

const REQUEST: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90";

/// The placement the reviewed form derives, as `Review::submit()` carries it.
fn reviewed(session: &SessionRequest) -> Box<session::Placement> {
    Box::new(
        super::session_launch::placement_of(session, &crate::structure::Document::default())
            .expect("a reviewed ordinary placement"),
    )
}

/// `CreateSession` for a reviewed session on the fake core, with no
/// acknowledged attempts: an unresolved one refuses the reservation.
fn request(session: SessionRequest) -> Request {
    let placement = reviewed(&session);
    Request {
        core: "core-fake-1".into(),
        action: Action::CreateSession {
            request: Box::new(session),
            placement: Some(placement),
            acknowledged: vec![],
        },
    }
}

/// A review of a fresh tab placement (`tab_session`), as `Review::submit()`
/// would carry it. The reviewed adoption and order are fixed at review.
fn tab_review() -> (Box<session::Placement>, Vec<String>) {
    let document = crate::structure::Document::default();
    let mut request = tab_session();
    request.creation.space_adoption = Some(crate::structure::Adoption {
        space: "work".into(),
        name: "work".into(),
        ..Default::default()
    });
    request.creation.order = vec!["0:/space:4:work/tab:3:new".into()];
    let placement =
        super::session_launch::placement_of(&request, &document).expect("a reviewed new tab");
    (Box::new(placement), Vec::new())
}

/// The request a new-tab review submits.
fn tab_request(session: SessionRequest) -> Request {
    let (placement, acknowledged) = tab_review();
    let mut session = session;
    session.creation.space_adoption = placement.new_tab.as_ref().and_then(|t| t.adoption.clone());
    session.creation.order = placement
        .new_tab
        .as_ref()
        .map(|t| t.order.clone())
        .unwrap_or_default();
    Request {
        core: "core-fake-1".into(),
        action: Action::CreateSession {
            request: Box::new(session),
            placement: Some(placement),
            acknowledged,
        },
    }
}

/// One unresolved created attempt for `REQUEST` with the reviewed placement
/// and its exact facts (`t9`, 900 ms, pid 100) under a known origin epoch.
/// The reviewed program is kept, so a recorded attempt still matches its own
/// review.
fn created_attempt(placement: &session::Placement) -> session::Recoverable {
    let mut record = session_ledger::record_for(&tab_session(), placement.clone());
    record.stage = Stage::Created;
    record.address = Some("t9".into());
    record.created_ms = Some(900);
    record.pid = Some(100);
    record.epoch = "epoch-1".into();
    record
}

/// A reconcile request for a stored identity on the fake core.
fn reconcile(identity: Recoverable) -> Request {
    Request {
        core: "core-fake-1".into(),
        action: Action::ReconcileSession {
            identity: Box::new(identity),
        },
    }
}

/// The exact split-anchor identity `creation()` reviews: the shared fixture's
/// `t1` incarnation, before any launch.
const ANCHOR_PID: u32 = SPLIT_ANCHOR_PID;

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
        command_pane: None,
    }
}

/// A creation whose placement is a fresh tab at a fixed identity.
fn tab_creation() -> Creation {
    let mut creation = creation();
    creation.params.cwd = Some("/home/user".into());
    creation.edit.tab = "0:/space:4:work/tab:3:new".into();
    creation.edit.space = "0:/space:4:work".into();
    creation.edit.fallback = crate::structure::Tree::pane("t1");
    creation.edit.change = Change::NewTab {
        terminal: String::new(),
        name: "reviewed".into(),
    };
    creation
}

fn session() -> SessionRequest {
    SessionRequest {
        request: REQUEST.into(),
        target: session::SessionTarget::local("core-fake-1"),
        application: Application::Shell,
        cwd: "/home/user".into(),
        creation: creation(),
        // The exact anchor this ordinary split review observed: a split
        // request without it is refused before the launch.
        split_anchor: Some(session_place::SplitAnchor {
            address: SPLIT_ANCHOR.0.into(),
            created_ms: SPLIT_ANCHOR.1,
            pid: SPLIT_ANCHOR_PID,
        }),
    }
}

fn tab_session() -> SessionRequest {
    SessionRequest {
        creation: tab_creation(),
        // A new tab has no existing target to anchor.
        split_anchor: None,
        ..session()
    }
}

/// A JSON-RPC error reply for `request` (its id is reused).
async fn reply_error(core: &mut testcore::FakeCore, request: &Value, kind: &str) {
    let error = json!({"jsonrpc":"2.0","id":request["id"],
        "error":{"code":-32000,"message":kind,"data":{"kind":kind}}});
    core.send(&hc_proto::frame::Frame::data(0, serde_json::to_vec(&error).unwrap()).encode())
        .await;
}

/// A live record carrying this request's label: the identity its own label
/// claims, with the pid and `created_ms` the schema requires of a live record.
fn created(address: &str, created_ms: u64) -> Value {
    let mut terminal = testcore::minimal_terminal();
    terminal["address"] = json!(address);
    terminal["created_ms"] = json!(created_ms);
    // The shared fixture omits a pid; an owned launch must carry a real one.
    terminal["pid"] = json!(100);
    terminal["labels"] = json!({WORKFLOW_LABEL: REQUEST, "herdr.seen": "0"});
    terminal
}

/// The same record reporting an origin epoch: what a read-back of a live
/// terminal on the reviewed core carries.
fn in_epoch(mut record: Value, epoch: &str) -> Value {
    record["activity"] = json!({"core_id":"core-fake-1","epoch":epoch,
        "scope":1,"revision":1,"records":{}});
    record
}

/// A finished record still carrying the label: no pid, never a live identity.
fn finished(address: &str, created_ms: u64) -> Value {
    let mut terminal = created(address, created_ms);
    terminal["state"] = json!("finished");
    terminal["pid"] = Value::Null;
    terminal
}

/// The ledger as the last write left it: `(stage, address)` per request.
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

/// A stored `Placed` record with a receipt and its reviewed placement.
fn placed_record(address: &str, created_ms: u64) -> Value {
    json!({"core":"core-fake-1","route":"Local","request":REQUEST,
        "stage":"placed","cwd":"/home/user","argv":[],
        "address":address,"created_ms":created_ms,
        "placement":{"tab":"0:/space:4:work/tab:3:new","space":"0:/space:4:work",
            "new_tab":{"name":"reviewed"},
            "receipt":{"address":address,"created_ms":created_ms,"version":4}}})
}

/// A JSON-RPC reply for `call`, or a status for a failure message:
/// `SessionStatus` carries the Clone-only session request, so the tests never
/// require `Debug` on it.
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

/// The fresh read of the owned document; the version its next write must
/// name.
struct Doc {
    value: Value,
    version: u64,
}

impl Doc {
    fn new() -> Self {
        Self {
            value: json!({"schema":1}),
            version: 1,
        }
    }
    fn with(value: Value) -> Self {
        Self { value, version: 1 }
    }
}

fn recorded(document: &Doc) -> Value {
    json!({"value": document.value, "version": document.version})
}

async fn readback_doc(core: &mut testcore::FakeCore, document: &Doc) {
    let read = next(core, "doc.get").await;
    core.reply(&read["id"], recorded(document)).await;
}

/// The exact workflow-label scan: what live records carry this request now.
async fn scan(core: &mut testcore::FakeCore, terminals: Vec<Value>) {
    let list = next(core, "terminal.list").await;
    assert_eq!(list["params"]["all"], true);
    assert_eq!(list["params"]["labels"][WORKFLOW_LABEL], REQUEST);
    core.reply(
        &list["id"],
        json!({"terminals":terminals,"hidden_finished":0,"machines":[]}),
    )
    .await;
}

/// The list a scan answers with a transport error instead of a reply.
async fn scan_failed(core: &mut testcore::FakeCore) {
    let list = next(core, "terminal.list").await;
    reply_error(core, &list, "internal").await;
}

#[tokio::test(start_paused = true)]
async fn reservation_timeout_returns_original_attempt_and_sends_no_run() {
    let (mut store, mut core) = store();
    store.submit(tab_request(tab_session())).unwrap();
    hello(&mut core, METHODS).await;
    scan(&mut core, vec![]).await;
    readback_doc(&mut core, &Doc::new()).await;
    let write = next(&mut core, "doc.set").await;
    assert_eq!(stored(&write), [(Stage::Reserved, None)]);

    // Keep the connection open but never acknowledge the reservation.
    let response = tokio::time::timeout(
        testcore::DEADLINE + std::time::Duration::from_secs(1),
        store.results.recv(),
    )
    .await
    .unwrap()
    .unwrap();
    let result = outcome(response);
    assert_eq!(result.identity.request(), REQUEST);
    assert!(matches!(result.status, SessionStatus::Unknown(_)));
    assert!(result.written.is_none());
    assert!(core.try_read_frame().await.is_none());
}

/// One exact live record: the only shape a launch may call its own.
#[tokio::test]
async fn a_duplicate_label_blocks_the_launch_without_a_terminal() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        // Two records carry this request's label: one live identity and one
        // finished duplicate. Cardinality is decided before liveness, so the
        // finished record still makes the observation unresolved.
        scan(&mut core, vec![created("t9", 900), finished("t8", 800)]).await;
        // Nothing is reserved and nothing is run: the script ends here, and
        // any read, scan or write the client sent would fail it.
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Unknown(reason) if reason.contains("label")),
        "{}",
        show(&result.status)
    );
    // Nothing was written, so the answer carries no layout document at all.
    assert!(result.written.is_none());
    // This store sends nothing more, so no script waits on its disconnect.
    drop(store);
    server.await.unwrap();
}

#[tokio::test]
async fn an_inexact_or_unminted_match_blocks_the_launch_without_a_terminal() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        // The screen is inexact and `created_ms` is missing: a record that
        // cannot be an identity, so it is unresolved rather than absent.
        let mut inexact = created("t9", 0);
        inexact["screen"] = json!("inexact");
        scan(&mut core, vec![inexact]).await;
        // Nothing more may follow an unresolved label: the script ends here.
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Unknown(reason) if reason.contains("label")),
        "{}",
        show(&result.status)
    );
    drop(store);
    server.await.unwrap();
}

#[tokio::test]
async fn a_failed_label_scan_blocks_the_launch_without_a_terminal() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        // A list that never answers proves nothing about absence, so the
        // launch stops here: any reservation write would fail this script.
        scan_failed(&mut core).await;
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    // A list that never answered proves nothing about absence.
    assert!(
        matches!(&result.status, SessionStatus::Unknown(reason) if reason.contains("terminal.list")),
        "{}",
        show(&result.status)
    );
    drop(store);
    server.await.unwrap();
}

/// An unanswered list is not an answered absence either.
#[tokio::test]
async fn an_unreadable_match_blocks_the_launch_without_a_terminal() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        scan(&mut core, vec![created("t9", 900)]).await;
        let get = next(&mut core, "terminal.get").await;
        // The label match exists, but its identity cannot be read back:
        // nothing may be reserved, and the script ends here.
        reply_error(&mut core, &get, "internal").await;
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Unknown(reason) if reason.contains("read back")),
        "{}",
        show(&result.status)
    );
    assert!(result.written.is_none());
    drop(store);
    server.await.unwrap();
}

/// How long a scripted server watches for a call it does not expect. This is
/// a bounded observation, not an EOF: a test proving absence also asserts the
/// exact sequence it did answer, so nothing is claimed merely because the
/// window closed.
const OBSERVE: std::time::Duration = std::time::Duration::from_secs(2);

/// One channel-0 request: `None` once the client hung up, or when no call
/// arrived inside [`OBSERVE`].
async fn call_or_end(core: &mut testcore::FakeCore) -> Option<Value> {
    tokio::time::timeout(OBSERVE, async {
        match core.try_read_frame().await {
            Some(frame) => {
                assert_eq!(frame.channel, 0, "no stream frames on this path");
                serde_json::from_slice(&frame.payload).ok()
            }
            None => None,
        }
    })
    .await
    .unwrap_or(None)
}

/// Answer the client's reads and scans from `document` until it asks for
/// `method`, so a test never depends on how many reads a path performs. A
/// request is answered only as it arrives; a call the server never sees ends
/// on the transport's own timeout, never on a reply the client is not waiting
/// for.
async fn next_of(core: &mut testcore::FakeCore, document: &Doc, method: &str) -> Value {
    loop {
        let Some(call) = call_or_end(core).await else {
            panic!("the client went away before {method}");
        };
        let name = call["method"].as_str().unwrap_or_default().to_owned();
        if name == method {
            return call;
        }
        match &name[..] {
            "doc.get" => core.reply(&call["id"], recorded(document)).await,
            "terminal.list" => {
                assert_eq!(call["params"]["labels"][WORKFLOW_LABEL], REQUEST);
                core.reply(
                    &call["id"],
                    json!({"terminals":[],"hidden_finished":0,"machines":[]}),
                )
                .await;
            }
            other => panic!("unexpected call {other}"),
        }
    }
}

/// Answer reads and scans from `document` until a `doc.set` lands.
async fn next_write(core: &mut testcore::FakeCore, document: &Doc) -> Value {
    next_of(core, document, "doc.set").await
}

/// Preload the placement lines of one `doc.set` candidate and answer its
/// write, so it becomes the next fresh read.
async fn land_write(core: &mut testcore::FakeCore, document: &mut Doc, write: &Value) {
    document.value = write["params"]["value"].clone();
    document.version += 1;
    core.reply(&write["id"], json!({"version": document.version}))
        .await;
}

/// Answer every read and scan until the client hangs up; no write may appear.
async fn assert_no_write(core: &mut testcore::FakeCore, document: &Doc) {
    loop {
        let Some(call) = call_or_end(core).await else {
            return;
        };
        let method = call["method"].as_str().unwrap_or_default();
        assert_ne!(method, "doc.set", "no write is allowed on this path");
        assert_ne!(method, "terminal.run", "nothing may launch on this path");
        match method {
            "doc.get" => core.reply(&call["id"], recorded(document)).await,
            "terminal.list" => {
                core.reply(
                    &call["id"],
                    json!({"terminals":[],"hidden_finished":0,"machines":[]}),
                )
                .await;
            }
            other => panic!("unexpected call {other}"),
        }
    }
}

/// The reservation CAS and the claim CAS: the launch is claimed, nothing has
/// run yet.
async fn reserve_and_claim(core: &mut testcore::FakeCore, document: &mut Doc, stage: Stage) {
    let reserved = next_write(core, document).await;
    assert_eq!(stored(&reserved), [(Stage::Reserved, None)]);
    document.value = reserved["params"]["value"].clone();
    document.version += 1;
    core.reply(&reserved["id"], json!({"version": document.version}))
        .await;
    let claimed = next_write(core, document).await;
    assert_eq!(stored(&claimed), [(stage, None)]);
    document.value = claimed["params"]["value"].clone();
    document.version += 1;
    core.reply(&claimed["id"], json!({"version": document.version}))
        .await;
}

/// The claimed launch's accepted path up to the fresh read the placement CAS
/// stages over.
async fn launch_to_placement(core: &mut testcore::FakeCore, document: &mut Doc) {
    reserve_and_claim(core, document, Stage::Claimed).await;
    let run = next(core, "terminal.run").await;
    assert_eq!(run["params"]["labels"][WORKFLOW_LABEL], REQUEST);
    assert!(run["params"]["on"].is_null());
    // An empty argv is omitted from the wire, never sent as `[]`.
    assert!(run["params"].get("argv").is_none());
    core.reply(&run["id"], created("t9", 900)).await;
    // The launch is accepted only once this exact record reads back.
    let get = next(core, "terminal.get").await;
    assert_eq!(get["params"]["terminal"], "t9");
    core.reply(&get["id"], created("t9", 900)).await;
    let marked = next_write(core, document).await;
    assert_eq!(stored(&marked), [(Stage::Created, Some("t9".into()))]);
    document.value = marked["params"]["value"].clone();
    document.version += 1;
    core.reply(&marked["id"], json!({"version": document.version}))
        .await;
}

/// The fresh read the placement CAS stages over, answered from `document`.
async fn placement_snapshot(core: &mut testcore::FakeCore, document: &Doc) {
    let read = next(core, "doc.get").await;
    core.reply(&read["id"], recorded(document)).await;
}

/// A split request without its reviewed anchor never reaches the core: the
/// dispatch refuses before the label scan, so no `terminal.list`, `terminal.run`
/// or `doc.set` is sent, and nothing is launched from a post-launch guess.
#[tokio::test]
async fn a_split_request_without_a_reviewed_anchor_is_refused_before_any_call() {
    let (mut store, mut core) = store();
    let (mut request, placement) = split_review();
    request.split_anchor = None;
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        // The connection ends with the store: no call of any kind arrives.
        assert!(call_or_end(&mut core).await.is_none(), "no RPC is sent");
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::CreateSession {
                request: Box::new(request),
                placement: Some(placement),
                acknowledged: vec![],
            },
        })
        .unwrap();
    let error = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .err()
        .expect("a missing reviewed anchor is a refusal");
    assert!(error.contains("matching target identity"), "{error}");
    drop(store);
    server.await.unwrap();
}

/// A reviewed anchor that disagrees with the reviewed tree's incarnation is
/// refused the same way: identity comes from review, never from a live read.
#[tokio::test]
async fn a_split_request_whose_anchor_incarnation_disagrees_is_refused() {
    let (mut store, mut core) = store();
    let (mut request, placement) = split_review();
    request
        .creation
        .edit
        .incarnations
        .insert(ANCHOR.0.into(), ANCHOR.1 + 1);
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        assert!(call_or_end(&mut core).await.is_none(), "no RPC is sent");
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::CreateSession {
                request: Box::new(request),
                placement: Some(placement),
                acknowledged: vec![],
            },
        })
        .unwrap();
    let error = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .err()
        .expect("a disagreeing anchor incarnation is a refusal");
    assert!(error.contains("matching target identity"), "{error}");
    drop(store);
    server.await.unwrap();
}

/// The reservation validates with the same guarded placement the write will
/// use. The reviewed tree holds `t1`; the persisted canonical root of that tab
/// holds `t2` instead, so the split target is absent from the stored tab and
/// the reservation refuses before any `doc.set` or `terminal.run`.
#[tokio::test]
async fn a_split_reservation_refuses_a_stored_root_without_the_reviewed_leaf() {
    let (mut store, mut core) = store();
    let (request, placement) = split_review();
    let mut document = crate::structure::Document::default();
    document.tabs.insert(
        "0:/space:4:work/tab:3:tab".into(),
        crate::structure::TabLayout {
            root: Some(crate::structure::Tree::pane("t2")),
            ..Default::default()
        },
    );
    let doc = Doc::with(serde_json::to_value(&document).expect("the stored document"));
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        // Dispatch scans the label first; absence lets the reservation read
        // the stored root, whose guarded apply refuses the missing leaf.
        scan(&mut core, vec![]).await;
        readback_doc(&mut core, &doc).await;
        assert_no_write(&mut core, &doc).await;
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::CreateSession {
                request: Box::new(request),
                placement: Some(placement),
                acknowledged: vec![],
            },
        })
        .unwrap();
    let answer = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .expect("a refused reservation still answers with its identity");
    let Outcome::Session(result) = answer else {
        panic!("a refused reservation answers with its session identity");
    };
    assert!(
        matches!(&result.status, SessionStatus::Denied(_)),
        "the missing stored leaf refuses, got {}",
        show(&result.status)
    );
    assert!(result.written.is_none(), "nothing is written by a refusal");
    // This store sends nothing more: its connection ends with it, so the EOF
    // the script above waits for arrives now, not on a timer.
    drop(store);
    server.await.unwrap();
}

/// The split anchor the shared wire fixture reviews: the target leaf `t1`,
/// which this core reads back live at 700 ms. `session_place` proves it under
/// that reviewed incarnation *after* the observed terminal, so a split
/// placement answers two `terminal.get` calls in that order.
const ANCHOR: (&str, u64) = SPLIT_ANCHOR;

/// The exact live proof the placement reads before its CAS: `terminal.get`
/// under the observed address, answered with the same incarnation.
async fn prove_terminal(core: &mut testcore::FakeCore, address: &str, created_ms: u64) {
    let get = next(core, "terminal.get").await;
    assert_eq!(get["params"]["terminal"], address);
    core.reply(&get["id"], created(address, created_ms)).await;
}

/// The whole exact live proof of a split placement: the observed terminal
/// first, then the reviewed anchor at its reviewed incarnation. A recovered
/// attempt stores its origin epoch, so its read-back reports one.
async fn prove_split_in(core: &mut testcore::FakeCore, epoch: Option<&str>) {
    let record = created("t9", 900);
    let get = next(core, "terminal.get").await;
    assert_eq!(get["params"]["terminal"], "t9");
    core.reply(
        &get["id"],
        match epoch {
            Some(epoch) => in_epoch(record, epoch),
            None => record,
        },
    )
    .await;
    let get = next(core, "terminal.get").await;
    assert_eq!(get["params"]["terminal"], ANCHOR.0);
    core.reply(&get["id"], created(ANCHOR.0, ANCHOR.1)).await;
}

/// The immediate path's proof: the launch recorded no origin epoch of its own.
async fn prove_split(core: &mut testcore::FakeCore) {
    prove_split_in(core, None).await;
}

/// The split placement's fresh read, its exact live proof and the one write
/// that follow.
async fn split_placement(core: &mut testcore::FakeCore, document: &Doc) -> Value {
    placement_snapshot(core, document).await;
    prove_split(core).await;
    next_write(core, document).await
}

/// The reviewed ordinary split `session()` places. The reviewed tree carries
/// the anchor's incarnation and the request its reviewed `SplitAnchor`, the
/// exact identity every placement proof is fenced against.
fn split_review() -> (SessionRequest, Box<session::Placement>) {
    let session = session();
    let placement = reviewed(&session);
    (session, placement)
}

/// The launch request of that reviewed split.
fn split_request() -> Request {
    let (session, placement) = split_review();
    Request {
        core: "core-fake-1".into(),
        action: Action::CreateSession {
            request: Box::new(session),
            placement: Some(placement),
            acknowledged: vec![],
        },
    }
}

const METHODS: &[&str] = &[
    "doc.get",
    "doc.set",
    "terminal.get",
    "terminal.run",
    "terminal.list",
];

#[tokio::test]
async fn an_accepted_launch_is_placed_and_ready() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        launch_to_placement(&mut core, &mut document).await;
        // The placement CAS stages over one fresh read, proves the observed
        // terminal and then the reviewed anchor, then writes once.
        let place = split_placement(&mut core, &document).await;
        assert_eq!(place["params"]["version"], document.version);
        assert_eq!(stored(&place), [(Stage::Placed, Some("t9".into()))]);
        assert!(
            serde_json::to_string(&place["params"]["value"])
                .unwrap()
                .contains("\"receipt\""),
            "the placement writes its exact receipt"
        );
    });
    store.submit(split_request()).unwrap();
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
    assert_eq!(result.identity.stage, Stage::Placed);
    assert!(result.written.expect("the confirmed document").version > 4);
    server.await.unwrap();
}

/// Reconciliation never publishes a `Placed` row whose committed receipt does
/// not prove its own terminal: a row missing the receipt, or carrying one
/// for another incarnation, is `Unknown`, writes nothing and launches
/// nothing, under the original request id.
#[tokio::test]
async fn reconcile_of_a_placed_row_without_its_receipt_is_unknown() {
    for receipt in [None, Some(950)] {
        let (mut store, mut core) = store();
        let server = tokio::spawn(async move {
            hello(
                &mut core,
                &["doc.get", "doc.set", "terminal.get", "terminal.list"],
            )
            .await;
            let mut placed = stored_attempt();
            let row = placed.get_mut(REQUEST).expect("the request entry");
            row["stage"] = json!("placed");
            row["placement"]["receipt"] = receipt.map_or(Value::Null, |created_ms| {
                json!({"address":"t9","created_ms":created_ms,"pid":100,
                    "version":4,"epoch":"epoch-a"})
            });
            let document = Doc::with(json!({"schema":1,"sessions":placed}));
            let read = next(&mut core, "doc.get").await;
            core.reply(&read["id"], recorded(&document)).await;
            // A placed verdict is final: no scan, terminal read or write.
            assert!(core.try_read_frame().await.is_none(), "no follow-up RPC");
        });

        store.submit(reconcile(identity())).unwrap();
        let answer = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap()
            .expect("a placed row answers with its session identity");
        let Outcome::Session(result) = answer else {
            panic!("a reconcile answers with its session identity");
        };
        assert_eq!(
            result.identity.request(),
            REQUEST,
            "the original id is kept"
        );
        assert!(
            matches!(&result.status, SessionStatus::Unknown(_)),
            "a receipt that does not prove the row stays unknown, got {}",
            show(&result.status)
        );
        assert!(result.written.is_none(), "no placement is published");
        drop(store);
        server.await.unwrap();
    }
}

/// The live watch the reviewed split anchor is frozen from: the shared
/// fixture's target, live at its reviewed incarnation.
fn anchored_view() -> hc_proto::watch::View {
    anchored_view_over(with_document(&crate::structure::Document::default()))
}

/// [`anchored_view`] over an existing view, keeping its document and links.
fn anchored_view_over(mut view: hc_proto::watch::View) -> hc_proto::watch::View {
    let mut anchor = crate::sidebar::fixture::term(SPLIT_ANCHOR.0);
    anchor.created_ms = SPLIT_ANCHOR.1;
    anchor.pid = Some(SPLIT_ANCHOR_PID);
    view.inventory_mut().replace(1, vec![anchor]);
    view
}

#[test]
fn review_and_cancel_send_nothing() {
    // A review on an offline view is refused; nothing is written or sent.
    let mut view = with_document(&crate::structure::Document::default());
    view.rpc = Link::Stopped;
    assert!(session::review(&view, tab_session()).is_err());
    // A remote route is a blocked review, not a launch.
    let view = with_document(&crate::structure::Document::default());
    let mut remote = tab_session();
    remote.target.route = Route::Machine("a8f3".into());
    assert!(matches!(
        session::review(&view, remote),
        Err(session::ReviewDenied::Blocked(_))
    ));
    // With no unresolved attempt, a review shows an empty acknowledgement
    // set, and cancelling it consumes the only launch handle.
    let view = anchored_view();
    let review = session::review(&view, session()).expect("an offline-free review");
    assert!(
        review
            .request()
            .creation
            .params
            .labels
            .contains_key(WORKFLOW_LABEL)
    );
    review.cancel();
}

#[tokio::test]
async fn a_core_refusal_before_spawn_is_denied_and_settled() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        reserve_and_claim(&mut core, &mut document, Stage::Claimed).await;
        let run = next(&mut core, "terminal.run").await;
        // A definite pre-spawn rejection: the name is already live, so no
        // program started and the attempt is settled as not dispatched.
        reply_error(&mut core, &run, "name_taken").await;
        let settled = next_write(&mut core, &document).await;
        assert_eq!(stored(&settled), [(Stage::NotDispatched, None)]);
        land_write(&mut core, &mut document, &settled).await;
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Denied(reason) = &result.status else {
        panic!("expected Denied, got {}", show(&result.status));
    };
    assert!(reason.contains("uses that name"), "{reason}");
    assert_eq!(result.identity.stage, Stage::NotDispatched);
    assert!(result.written.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn an_unconfirmed_created_mark_leaves_the_original_claim_for_reconciliation() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        reserve_and_claim(&mut core, &mut document, Stage::Claimed).await;
        let run = next(&mut core, "terminal.run").await;
        core.reply(&run["id"], created("t9", 900)).await;
        prove_terminal(&mut core, "t9", 900).await;
        let mark = next_write(&mut core, &document).await;
        assert_eq!(stored(&mark), [(Stage::Created, Some("t9".into()))]);
        core.reply(&mark["id"], json!({"version": document.version}))
            .await;
        assert_no_write(&mut core, &document).await;
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(result.status, SessionStatus::Unknown(reason)
        if reason.contains("t9") && reason.contains("reconcile")));
    assert_eq!(result.identity.request(), REQUEST);
    assert_eq!(result.identity.stage, Stage::Claimed);
    assert!(result.identity.facts().is_none());
    assert!(result.written.is_none());
    // This store sends nothing more: its connection ends with it, so the EOF
    // the script above waits for arrives now, not on a timer.
    drop(store);
    server.await.unwrap();
}

#[tokio::test]
async fn a_lost_run_reply_is_unknown_and_never_replayed() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        reserve_and_claim(&mut core, &mut document, Stage::Claimed).await;
        // The launch reached the core; the reply is lost with the wire. No
        // second launch and no blind retry may follow.
        let run = next(&mut core, "terminal.run").await;
        assert_eq!(run["params"]["labels"][WORKFLOW_LABEL], REQUEST);
        assert!(run["params"]["on"].is_null());
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(result.status, SessionStatus::Unknown(_)));
    assert_eq!(result.identity.stage, Stage::Claimed);
    assert!(result.written.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn a_record_that_does_not_read_back_is_unknown_and_not_placed() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        reserve_and_claim(&mut core, &mut document, Stage::Claimed).await;
        let run = next(&mut core, "terminal.run").await;
        core.reply(&run["id"], created("t9", 900)).await;
        // The record now names another incarnation: no placement may follow.
        let get = next(&mut core, "terminal.get").await;
        core.reply(&get["id"], created("t9", 950)).await;
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(result.status, SessionStatus::Unknown(_)));
    assert!(result.written.is_none());
    assert_eq!(result.identity.stage, Stage::Claimed);
    server.await.unwrap();
}

#[tokio::test]
async fn a_lost_placement_ack_is_ready_when_the_fresh_document_shows_it_placed() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        launch_to_placement(&mut core, &mut document).await;
        // The split proof and its one write, exactly as the accepted path
        // runs them; only the write's acknowledgement is then lost.
        let place = split_placement(&mut core, &document).await;
        assert!(
            serde_json::to_string(&place["params"]["value"])
                .unwrap()
                .contains("\"placed\""),
            "the placement writes the placed receipt"
        );
        document.value = place["params"]["value"].clone();
        document.version += 1;
        reply_error(&mut core, &place, "internal").await;
        // The confirming read now shows the placed receipt.
        readback_doc(&mut core, &document).await;
    });
    store.submit(split_request()).unwrap();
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
    assert_eq!(result.identity.stage, Stage::Placed);
    assert!(result.written.expect("the confirmed document").version > 4);
    server.await.unwrap();
}

#[tokio::test]
async fn a_lost_placement_ack_stays_unknown_and_is_never_replayed() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        launch_to_placement(&mut core, &mut document).await;
        // The split proof and its one write, exactly as the accepted path
        // runs them; only the write's acknowledgement is then lost.
        let place = split_placement(&mut core, &document).await;
        assert!(
            serde_json::to_string(&place["params"]["value"])
                .unwrap()
                .contains("t9"),
            "the placement writes the core's exact address"
        );
        reply_error(&mut core, &place, "internal").await;
        // The read-back shows no matching receipt, but that does not fence
        // the uncertain write: the attempt stays `Unknown`, is never replayed,
        // and no second `doc.set` is sent.
        readback_doc(&mut core, &document).await;
        assert_no_write(&mut core, &document).await;
    });
    store.submit(split_request()).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Unknown(note) = &result.status else {
        panic!("expected Unknown, got {}", show(&result.status));
    };
    assert!(
        note.contains("may still land") && note.contains("do not replay"),
        "{note}"
    );
    assert_eq!(result.identity.stage, Stage::Created);
    let facts = result
        .identity
        .facts()
        .expect("the created terminal is known");
    assert_eq!((facts.address.as_str(), facts.created_ms), ("t9", 900));
    // This store sends nothing more: its connection ends with it, so the EOF
    // the script above waits for arrives now, not on a timer.
    drop(store);
    server.await.unwrap();
}

/// The first CAS attempt conflicts; the retry re-reads the layout and then
/// re-proves both identities. The anchor now reports the same `created_ms`
/// but another pid, so the retry refuses from its own fresh proof and sends
/// no second `doc.set`.
#[tokio::test]
async fn a_conflict_followed_by_a_same_ms_changed_pid_anchor_sends_no_second_cas() {
    let (mut store, mut core) = store();
    let (_, attempt) = recovered_split_attempt();
    let proof = split_proof(&attempt);
    let (stored_doc, _) = split_document(&attempt);
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::with(stored_doc);
        // The first attempt: its snapshot, its dual proof, then one CAS.
        placement_snapshot(&mut core, &document).await;
        prove_split_in(&mut core, Some("epoch-1")).await;
        let first = next_write(&mut core, &document).await;
        // Another writer advanced the layout before that write landed.
        document.version += 1;
        reply_error(&mut core, &first, "conflict").await;
        // The retry re-reads the row and re-proves; the anchor is the same
        // address and millisecond but a different live process.
        placement_snapshot(&mut core, &document).await;
        let get = next(&mut core, "terminal.get").await;
        assert_eq!(get["params"]["terminal"], "t9");
        core.reply(&get["id"], in_epoch(created("t9", 900), "epoch-1"))
            .await;
        let get = next(&mut core, "terminal.get").await;
        assert_eq!(get["params"]["terminal"], ANCHOR.0);
        let mut replaced = created(ANCHOR.0, ANCHOR.1);
        replaced["pid"] = json!(ANCHOR_PID + 1);
        core.reply(&get["id"], replaced).await;
        // No second `doc.set` may follow the refused proof.
        assert_no_write(&mut core, &document).await;
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::PlaceProvenSession {
                identity: Box::new(attempt),
                proof: Box::new(proof),
            },
        })
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Denied(reason) = &result.status else {
        panic!(
            "expected the replaced anchor to refuse, got {}",
            show(&result.status)
        );
    };
    assert!(reason.contains("replaced since review"), "{reason}");
    assert_eq!(result.identity.stage, Stage::Created);
    assert!(result.written.is_none(), "no layout write is claimed");
    drop(store);
    server.await.unwrap();
}

#[tokio::test]
async fn a_cas_replay_over_a_placed_record_applies_no_structural_edit() {
    let (mut store, mut core) = store();
    let (session, placement) = split_review();
    // Another client placed this request with the same reviewed split plan
    // but its own terminal, so only the receipt identity differs.
    let mut foreign = serde_json::to_value(&*placement).expect("the reviewed plan");
    foreign["receipt"] = json!({"address":"t8","created_ms":800,"pid":100,
        "version":5,"epoch":"epoch-1"});
    let placed = json!({"schema":1,"sessions":{REQUEST: {
        "core":"core-fake-1","route":"Local","request":REQUEST,
        "stage":"placed","cwd":"/home/user","argv":[],
        "address":"t8","created_ms":800,"pid":100,"epoch":"epoch-1",
        "placement":foreign}}});
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        launch_to_placement(&mut core, &mut document).await;
        // Another client placed this request first; our own CAS attempt still
        // stages the reviewed edit over the created row and conflicts.
        placement_snapshot(&mut core, &document).await;
        prove_split(&mut core).await;
        let place = next_write(&mut core, &document).await;
        assert_eq!(place["params"]["version"], document.version);
        reply_error(&mut core, &place, "conflict").await;
        // The conflict exposes a placed row. The retry re-proves both
        // identities, then reads the foreign receipt without another CAS.
        let document = Doc {
            value: placed,
            version: 9,
        };
        placement_snapshot(&mut core, &document).await;
        prove_split(&mut core).await;
        placement_snapshot(&mut core, &document).await;
        assert_no_write(&mut core, &document).await;
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::CreateSession {
                request: Box::new(session),
                placement: Some(placement),
                acknowledged: vec![],
            },
        })
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    // The receipt names another terminal: reported unknown, never written,
    // and its foreign identity is never published as this attempt.
    let SessionStatus::Unknown(reason) = &result.status else {
        panic!(
            "expected the foreign receipt to stay unknown, got {}",
            show(&result.status)
        );
    };
    assert!(reason.contains("t8"), "{reason}");
    assert_eq!(result.identity.stage, Stage::Created);
    assert!(result.written.is_none(), "no layout write is claimed");
    drop(store);
    server.await.unwrap();
}

#[tokio::test]
async fn an_acknowledged_unresolved_attempt_permits_one_reserved_launch() {
    let (mut store, mut core) = store();
    let earlier = json!({"schema":1,"sessions":{"earlier-request":
        {"core":"core-fake-1","route":"Local","request":"earlier-request",
         "stage":"created","cwd":"/home/user","argv":[],"address":"t8",
         "created_ms":800}}});
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::with(earlier);
        // The reservation compares exactly the acknowledged ids and, when
        // they still match, writes the new attempt beside the old one.
        let reserved = next_write(&mut core, &document).await;
        assert_eq!(
            stored(&reserved),
            [(Stage::Created, Some("t8".into())), (Stage::Reserved, None)]
        );
        document.value = reserved["params"]["value"].clone();
        document.version += 1;
        core.reply(&reserved["id"], json!({"version": document.version}))
            .await;
        // The claim is this invocation's own; only then does it send.
        let claimed = next_write(&mut core, &document).await;
        assert_eq!(
            stored(&claimed),
            [(Stage::Created, Some("t8".into())), (Stage::Claimed, None)]
        );
        document.value = claimed["params"]["value"].clone();
        document.version += 1;
        core.reply(&claimed["id"], json!({"version": document.version}))
            .await;
        let run = next(&mut core, "terminal.run").await;
        reply_error(&mut core, &run, "name_taken").await;
        let settled = next_write(&mut core, &document).await;
        assert_eq!(
            stored(&settled),
            [
                (Stage::Created, Some("t8".into())),
                (Stage::NotDispatched, None)
            ]
        );
        land_write(&mut core, &mut document, &settled).await;
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::CreateSession {
                request: Box::new(session()),
                placement: Some(reviewed(&session())),
                acknowledged: vec!["earlier-request".into()],
            },
        })
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(result.status, SessionStatus::Denied(_)));
    assert_eq!(result.identity.stage, Stage::NotDispatched);
    // The earlier attempt keeps its own identity and is untouched.
    assert_eq!(result.identity.address, None);
    server.await.unwrap();
}

#[tokio::test]
async fn an_unacknowledged_unresolved_attempt_refuses_before_any_write() {
    let (mut store, mut core) = store();
    let earlier = json!({"schema":1,"sessions":{"earlier-request":
        {"core":"core-fake-1","route":"Local","request":"earlier-request",
         "stage":"created","cwd":"/home/user","argv":[],"address":"t9",
         "created_ms":900}}});
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        // The reviewed set is empty, and the launch proves it against the
        // document: the exact label scan observes no live record, then the
        // reservation's one read finds an unresolved attempt review never
        // showed, so the apply refuses before any `doc.set`.
        scan(&mut core, vec![]).await;
        let document = Doc::with(earlier);
        readback_doc(&mut core, &document).await;
        // Nothing may follow: the next frame on this connection is the
        // store's own EOF, never a call. The deadline inside `try_read_frame`
        // fails the test if the client stays connected instead.
        assert!(
            core.try_read_frame().await.is_none(),
            "nothing follows the refusal"
        );
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    // The refusal is a typed denial naming the exact unacknowledged attempt,
    // not a transport failure and never a written reservation.
    assert!(
        matches!(&result.status, SessionStatus::Denied(reason)
            if reason.contains("appeared after review") && reason.contains("earlier-request")),
        "{}",
        show(&result.status)
    );
    assert!(result.written.is_none(), "the refusal writes nothing");
    // This store sends nothing more: its connection ends with it, so the EOF
    // the script above waits for arrives now, not on a timer.
    drop(store);
    server.await.unwrap();
}

#[tokio::test]
async fn an_attempt_that_appeared_after_review_blocks_the_reservation_without_a_write() {
    let (mut store, mut core) = store();
    let later = json!({"schema":1,"sessions":{"later-request":
        {"core":"core-fake-1","route":"Local","request":"later-request",
         "stage":"created","cwd":"/home/user","argv":[],"address":"t8",
         "created_ms":800}}});
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        // `CreateSession` bypasses the preflight read, so the launch's first
        // call is the exact label scan: it sees no live record. The
        // reservation's own CAS read is where the attempt that appeared after
        // review is found, so consent for the empty set does not cover it and
        // the write is refused.
        scan(&mut core, vec![]).await;
        let appeared = Doc::with(later);
        readback_doc(&mut core, &appeared).await;
        // No second read, no write and no launch: this connection's next
        // frame is its store's EOF. `try_read_frame`'s deadline fails the
        // test if the client holds on.
        assert!(
            core.try_read_frame().await.is_none(),
            "nothing follows the refusal"
        );
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::CreateSession {
                request: Box::new(session()),
                placement: Some(reviewed(&session())),
                acknowledged: Vec::new(),
            },
        })
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Denied(reason)
            if reason.contains("appeared after review") && reason.contains("later-request")),
        "{}",
        show(&result.status)
    );
    assert!(result.written.is_none(), "the refusal writes nothing");
    // This store sends nothing more: its connection ends with it, so the EOF
    // the script above waits for arrives now, not on a timer.
    drop(store);
    server.await.unwrap();
}

#[tokio::test]
async fn an_attempt_that_resolved_since_review_blocks_the_reservation_without_a_write() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        // Review acknowledged `earlier-request`; the scan observes no live
        // record, and the store no longer lists the attempt as unresolved, so
        // the reviewed set is not the live one and the write is refused.
        scan(&mut core, vec![]).await;
        let document = Doc::new();
        readback_doc(&mut core, &document).await;
        // Nothing follows the refusal on this connection but its EOF.
        assert!(
            core.try_read_frame().await.is_none(),
            "nothing follows the refusal"
        );
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::CreateSession {
                request: Box::new(session()),
                placement: Some(reviewed(&session())),
                acknowledged: vec!["earlier-request".into()],
            },
        })
        .unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Denied(reason)
            if reason.contains("finished since review") && reason.contains("earlier-request")),
        "{}",
        show(&result.status)
    );
    assert!(result.written.is_none(), "the refusal writes nothing");
    // The refused reservation's EOF is this store's own end.
    drop(store);
    server.await.unwrap();
}

/// The claim CAS read returns this request's record with another claimant.
async fn claim_reads(core: &mut testcore::FakeCore, record: Value) {
    let read = next(core, "doc.get").await;
    core.reply(&read["id"], json!({"value": record, "version": 3}))
        .await;
}

/// The document a doctored record lives in, for the claim CAS read.
fn doctored(extra: Value) -> Value {
    let mut record = json!({"core":"core-fake-1","route":"Local","request":REQUEST,
        "stage":"reserved","cwd":"/home/user","argv":[],
        "placement":{"tab":"0:/space:4:work/tab:3:new",
            "space":"0:/space:4:work","new_tab":{"name":"reviewed"}}});
    if let Some(claimant) = extra.as_str() {
        record["claimant"] = json!(claimant);
    }
    json!({"schema":1,"sessions":{REQUEST: record}})
}

/// Reserve succeeds, then the claim's read shows a record written by another
/// invocation: this invocation sends nothing.
async fn refused_at_claim(claimant: Option<&'static str>, expected: &'static str) {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        // This invocation's own reservation commits.
        let reserved = next_write(&mut core, &document).await;
        assert_eq!(stored(&reserved), [(Stage::Reserved, None)]);
        document.value = reserved["params"]["value"].clone();
        document.version += 1;
        core.reply(&reserved["id"], json!({"version": document.version}))
            .await;
        assert!(
            serde_json::to_string(&reserved["params"]["value"])
                .unwrap()
                .contains("claimant"),
            "the reservation stores its own claimant token"
        );
        // The claim's CAS read returns a record someone else wrote.
        claim_reads(&mut core, doctored(json!(claimant))).await;
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    // A reservation this invocation does not hold proves no terminal: the
    // attempt stands and may belong to another invocation.
    assert!(
        matches!(&result.status, SessionStatus::Unknown(reason) if reason.contains(expected)),
        "{}",
        show(&result.status)
    );
    assert_eq!(result.identity.stage, Stage::Reserved);
    server.await.unwrap();
}

#[tokio::test]
async fn a_second_invocation_cannot_claim_another_invocations_reservation() {
    refused_at_claim(Some("another-invocation"), "another invocation").await;
}

#[tokio::test]
async fn an_old_reservation_without_a_claimant_is_not_claimed() {
    refused_at_claim(None, "another invocation").await;
}

#[tokio::test]
async fn a_stored_reservation_refuses_a_second_submit_without_claiming() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        // The store the watch already holds answers this reservation: it sees
        // the existing record and writes nothing, so no request at all
        // follows, and the refusal is proved by the answer below.
        assert_eq!(
            call_or_end(&mut core).await,
            None,
            "nothing is written or sent"
        );
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::CreateSession {
                request: Box::new(session()),
                placement: Some(reviewed(&session())),
                acknowledged: vec![REQUEST.into()],
            },
        })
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

/// A launch that writes its reservation but never learns whether the write
/// landed reports the original request as unknown, and sends nothing. The
/// fake withholds the reply rather than dropping the connection, so this
/// observation is the production call deadline and stays an observation.
#[tokio::test]
async fn a_reservation_whose_reply_never_arrives_sends_no_terminal() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let document = Doc::new();
        let reserved = next_write(&mut core, &document).await;
        assert_eq!(stored(&reserved), [(Stage::Reserved, None)]);
        // Neither this invocation nor the store's next action may claim or
        // launch that attempt without its own claimant token, and nothing at
        // all may follow the unacknowledged write.
        assert_eq!(
            call_or_end(&mut core).await,
            None,
            "a lost reservation reply sends nothing"
        );
    });
    store.submit(request(session())).unwrap();
    let result = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap();
    // Whatever the store's own deadline does first, the answer is an unknown
    // disposition: either the reservation's lost reply, or the bounded action
    // ending without one. Neither is a dispatch, as `assert_no_write` proved.
    match result {
        Ok(Outcome::Session(result)) => {
            assert!(
                matches!(&result.status, SessionStatus::Unknown(reason)
                    if reason.contains("may have landed")),
                "{}",
                show(&result.status)
            );
            assert_eq!(result.identity.stage, Stage::Reserved);
        }
        Err(reason) => assert!(
            reason.contains("outcome may be unknown"),
            "a lost reservation reply is never a dispatch: {reason}"
        ),
        Ok(_) => panic!("a lost reservation reply returned a non-session outcome"),
    }
    server.await.unwrap();
}

#[tokio::test]
async fn a_claim_acknowledging_the_wrong_version_never_launches() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        let reserved = next_write(&mut core, &document).await;
        land_write(&mut core, &mut document, &reserved).await;
        let claimed = next_write(&mut core, &document).await;
        assert_eq!(stored(&claimed), [(Stage::Claimed, None)]);
        core.reply(&claimed["id"], json!({"version": document.version}))
            .await;
        // One CAS attempt only: a wrong acknowledgement is not replayed and
        // nothing follows it.
        assert_eq!(
            call_or_end(&mut core).await,
            None,
            "no second write follows"
        );
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(result.status, SessionStatus::Unknown(_)));
    assert_eq!(result.identity.request(), REQUEST);
    assert!(result.written.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn a_retirement_that_wins_before_a_delayed_claim_sends_no_terminal() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        let reserved = next_write(&mut core, &document).await;
        assert_eq!(stored(&reserved), [(Stage::Reserved, None)]);
        document.value = reserved["params"]["value"].clone();
        document.version += 1;
        core.reply(&reserved["id"], json!({"version": document.version}))
            .await;
        // A retraction wins between the two CAS writes: the claim's read now
        // shows the retired record, so this invocation sends nothing.
        let retired = json!({"schema":1,"sessions":{REQUEST:
            {"core":"core-fake-1","route":"Local","request":REQUEST,
             "stage":"notdispatched","cwd":"/home/user","argv":[],
             "claimant":"another-invocation","note":"cancelled before dispatch"}}});
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value": retired, "version": 3}))
            .await;
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Denied(reason)
            if reason.contains("retired")),
        "{}",
        show(&result.status)
    );
    server.await.unwrap();
}

#[tokio::test]
async fn a_missing_capability_refuses_before_any_write() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        // No `terminal.list`: the label scan cannot run, so nothing is sent.
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.run"],
        )
        .await;
    });
    store.submit(request(session())).unwrap();
    let error = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .err()
        .unwrap();
    assert!(error.contains("terminal.list"), "{error}");
    server.await.unwrap();
}

#[tokio::test]
async fn a_remote_target_is_refused_before_any_read_or_launch() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, &["doc.get", "doc.set", "terminal.run"]).await;
    });
    let mut remote = session();
    remote.target.route = Route::Machine("a8f3".into());
    store.submit(request(remote)).unwrap();
    let error = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .err()
        .unwrap();
    assert_eq!(error, REMOTE_BLOCKED);
    server.await.unwrap();
}

/// A reservation granted no run and belongs to the retiring path: reconcile
/// reports it pending without scanning, reading a terminal or writing.
#[tokio::test]
async fn reconcile_of_a_reserved_attempt_scans_nothing() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        // Every reconcile capability is declared, so the pending verdict must
        // come from the authoritative read alone.
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        let mut document = reconciling();
        document.value["sessions"][REQUEST]["stage"] = json!("reserved");
        readback_doc(&mut core, &document).await;
        // No terminal.list, no terminal.get and no write may follow.
        assert_no_write(&mut core, &document).await;
    });
    store.submit(reconcile(reserved_identity())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Pending),
        "{}",
        show(&result.status)
    );
    // This store sends nothing more: its connection ends with it, so the EOF
    // the script above waits for arrives now, not on a timer.
    drop(store);
    server.await.unwrap();
}

/// The epoch the record read inside the adoption CAS reports is compared to
/// the scan's: a restart that landed in between never adopts.
#[tokio::test]
async fn reconcile_refuses_an_epoch_change_inside_the_adoption_cas() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        let document = reconciling();
        readback_doc(&mut core, &document).await;
        scan(&mut core, vec![created("t9", 900)]).await;
        let get = next(&mut core, "terminal.get").await;
        core.reply(&get["id"], in_epoch(created("t9", 900), "epoch-a"))
            .await;
        // The adoption write's own read now reports another origin epoch.
        let mut moved = document;
        moved.value["sessions"][REQUEST]["epoch"] = json!("epoch-b");
        moved.version += 1;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], recorded(&moved)).await;
        // The refused write is never retried and nothing is written.
        assert_no_write(&mut core, &moved).await;
    });
    store.submit(reconcile(identity())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Unknown(reason) if reason.contains("not recorded")),
        "{}",
        show(&result.status)
    );
    // This store sends nothing more: its connection ends with it, so the EOF
    // the script above waits for arrives now, not on a timer.
    drop(store);
    server.await.unwrap();
}

/// A changed immutable identity read back after a refused write is `Err` even
/// when that other record is finalized: its verdict never stands in for this
/// attempt's.
#[tokio::test]
async fn reconcile_never_reports_another_finalized_record_as_its_own() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        let document = reconciling();
        readback_doc(&mut core, &document).await;
        scan(&mut core, vec![created("t9", 900)]).await;
        let get = next(&mut core, "terminal.get").await;
        core.reply(&get["id"], in_epoch(created("t9", 900), "epoch-a"))
            .await;
        // The adoption write's read shows a different reviewed attempt that
        // has meanwhile been retired: a finalized record for another id.
        let mut other = document;
        other.value["sessions"][REQUEST]["cwd"] = json!("/home/user/other");
        other.value["sessions"][REQUEST]["stage"] = json!("notdispatched");
        other.version += 1;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], recorded(&other)).await;
        assert_no_write(&mut core, &other).await;
    });
    store.submit(reconcile(identity())).unwrap();
    let error = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .err()
        .unwrap();
    assert!(error.contains("identity changed"), "{error}");
    drop(store);
    server.await.unwrap();
}

/// A retirement that lands between the scan and the adoption write wins: the
/// guarded CAS refuses without writing, and the retired verdict is reported.
#[tokio::test]
async fn reconcile_does_not_revive_a_retirement_that_lands_after_the_scan() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        let document = reconciling();
        readback_doc(&mut core, &document).await;
        scan(&mut core, vec![created("t9", 900)]).await;
        let get = next(&mut core, "terminal.get").await;
        core.reply(&get["id"], in_epoch(created("t9", 900), "epoch-a"))
            .await;
        // The adoption write's own read shows the retirement a cancel wrote
        // while this reconcile was in flight.
        let mut retired = document;
        retired.value["sessions"][REQUEST]["stage"] = json!("notdispatched");
        retired.version += 1;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], recorded(&retired)).await;
        // The refused write is never retried; only the verdict read follows,
        // and no second terminal call is made (a stray call would panic).
        assert_no_write(&mut core, &retired).await;
    });
    store.submit(reconcile(identity())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Denied(reason) if reason.contains("not dispatched")),
        "{}",
        show(&result.status)
    );
    // This store sends nothing more: its connection ends with it, so the EOF
    // the script above waits for arrives now, not on a timer.
    drop(store);
    server.await.unwrap();
}

/// The freshly read record — not the reviewed copy — is what reconcile re-
/// proves. A stored attempt whose immutable identity changed under the same
/// request id is refused before any scan or terminal call.
#[tokio::test]
async fn reconcile_refuses_a_changed_stored_identity_before_any_terminal() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        // The record under this id now names another cwd: a different
        // reviewed attempt, not an observation.
        let mut document = reconciling();
        document.value["sessions"][REQUEST]["cwd"] = json!("/home/user/other");
        readback_doc(&mut core, &document).await;
        // No scan, no read-back and no write may follow a refused identity.
        assert_no_write(&mut core, &document).await;
    });
    store.submit(reconcile(identity())).unwrap();
    let error = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
        .await
        .unwrap()
        .unwrap()
        .err()
        .unwrap();
    assert!(error.contains("identity changed"), "{error}");
    drop(store);
    server.await.unwrap();
}

/// A reservation retired before reconcile's authoritative read is not
/// revived: the retired verdict stands and nothing is scanned or adopted.
#[tokio::test]
async fn reconcile_of_a_retired_attempt_adopts_nothing() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        // Every reconcile capability is declared; the retired verdict must
        // settle it without ever calling `terminal.get` or writing.
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        // The authoritative read shows the retirement a cancel wrote.
        let mut document = reconciling();
        document.value["sessions"][REQUEST]["stage"] = json!("notdispatched");
        readback_doc(&mut core, &document).await;
        assert_no_write(&mut core, &document).await;
    });
    store.submit(reconcile(identity())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Denied(reason) if reason.contains("not dispatched")),
        "{}",
        show(&result.status)
    );
    // This store sends nothing more: its connection ends with it, so the EOF
    // the script above waits for arrives now, not on a timer.
    drop(store);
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
        let mut document = reconciling();
        readback_doc(&mut core, &document).await;
        scan(&mut core, vec![created("t9", 900)]).await;
        let get = next(&mut core, "terminal.get").await;
        assert_eq!(get["params"]["terminal"], "t9");
        // The stored epoch is `epoch-a`, so the read-back must report it: a
        // record without activity cannot prove this attempt survived.
        core.reply(&get["id"], in_epoch(created("t9", 900), "epoch-a"))
            .await;
        // The exact match is recorded as observed, never launched.
        let write = next_write(&mut core, &document).await;
        assert_eq!(stored(&write), [(Stage::Created, Some("t9".into()))]);
        // Acknowledge the write so the outcome is the recorded one.
        document.version += 1;
        core.reply(&write["id"], json!({"version": document.version}))
            .await;
    });
    store.submit(reconcile(identity())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Unplaced(f) if f.address == "t9"),
        "{}",
        show(&result.status)
    );
    server.await.unwrap();
}

#[tokio::test]
async fn reconcile_of_an_absent_record_stays_unknown_and_sends_no_launch() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        // The gate lists every reconcile method; these paths prove their
        // verdict from the scan without ever calling `terminal.get`.
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        let document = reconciling();
        readback_doc(&mut core, &document).await;
        scan(&mut core, vec![]).await;
    });
    store.submit(reconcile(identity())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(result.status, SessionStatus::Unknown(_)));
    server.await.unwrap();
}

/// Reconciliation reads the same verdict: an ambiguous or unreadable label
/// observation proves no identity and never becomes a launch or a write.
#[tokio::test]
async fn reconcile_of_an_ambiguous_label_adopts_nothing_and_writes_nothing() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        // The gate lists every reconcile method; these paths prove their
        // verdict from the scan without ever calling `terminal.get`.
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        let document = reconciling();
        readback_doc(&mut core, &document).await;
        // One finished duplicate beside a live record, and then a list that
        // fails: neither observation identifies this attempt.
        scan(&mut core, vec![created("t9", 900), finished("t8", 800)]).await;
        scan_failed(&mut core).await;
    });
    for _ in 0..2 {
        store.submit(reconcile(identity())).unwrap();
        let result = outcome(
            tokio::time::timeout(testcore::DEADLINE, store.results.recv())
                .await
                .unwrap()
                .unwrap(),
        );
        assert!(
            matches!(&result.status, SessionStatus::Unknown(_)),
            "{}",
            show(&result.status)
        );
    }
    server.await.unwrap();
}

/// A stored epoch is a discriminator, so a matching record that reports no
/// epoch at all cannot prove this attempt survived the core it was reserved on.
#[tokio::test]
async fn reconcile_of_a_record_without_an_epoch_adopts_nothing() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        let document = reconciling();
        readback_doc(&mut core, &document).await;
        // The record matches address and incarnation but carries no activity
        // record, so it reports no origin epoch.
        scan(&mut core, vec![created("t9", 900)]).await;
        let get = next(&mut core, "terminal.get").await;
        assert_eq!(get["params"]["terminal"], "t9");
        core.reply(&get["id"], created("t9", 900)).await;
    });
    store.submit(reconcile(identity())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Unknown(reason) if reason.contains("epoch")),
        "{}",
        show(&result.status)
    );
    server.await.unwrap();
}

#[tokio::test]
async fn reconcile_of_a_replaced_incarnation_adopts_nothing() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        let document = reconciling();
        readback_doc(&mut core, &document).await;
        // The address is live but names another incarnation than the stored
        // `t9`/900; adopting it would promote a terminal this attempt never
        // produced.
        scan(&mut core, vec![created("t9", 950)]).await;
        let get = next(&mut core, "terminal.get").await;
        assert_eq!(get["params"]["terminal"], "t9");
        core.reply(&get["id"], created("t9", 950)).await;
    });
    store.submit(reconcile(identity())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Unknown(reason)
            if reason.contains("incarnation")),
        "{}",
        show(&result.status)
    );
    server.await.unwrap();
}

#[tokio::test]
async fn reconcile_on_a_restarted_core_adopts_nothing() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        let document = reconciling();
        readback_doc(&mut core, &document).await;
        // The live record reports another origin epoch: the core restarted,
        // so the stored address can describe a different terminal now.
        let mut record = created("t9", 900);
        record["activity"] = json!({"core_id":"core-fake-1","epoch":"epoch-b",
            "scope":1,"revision":1,"records":{}});
        scan(&mut core, vec![record.clone()]).await;
        let get = next(&mut core, "terminal.get").await;
        assert_eq!(get["params"]["terminal"], "t9");
        core.reply(&get["id"], record).await;
    });
    store.submit(reconcile(identity())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        matches!(&result.status, SessionStatus::Unknown(reason)
            if reason.contains("restarted")),
        "{}",
        show(&result.status)
    );
    server.await.unwrap();
}

#[tokio::test]
async fn two_labelled_records_are_never_promoted() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        // The gate lists every reconcile method; these paths prove their
        // verdict from the scan without ever calling `terminal.get`.
        hello(
            &mut core,
            &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        )
        .await;
        let document = reconciling();
        readback_doc(&mut core, &document).await;
        scan(&mut core, vec![created("t9", 900), created("t8", 800)]).await;
    });
    store.submit(reconcile(identity())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(result.status, SessionStatus::Unknown(_)));
    server.await.unwrap();
}

#[test]
fn recoverable_lists_unresolved_records_of_this_core_only() {
    let mut document = crate::structure::Document::default();
    document.extra.insert(
        session::LEDGER.into(),
        json!({
            "open": {"core":"core-fake-1","route":"Local","request":"open","stage":"created"},
            "done": {"core":"core-fake-1","route":"Local","request":"done","stage":"notdispatched"},
            "placed": {"core":"core-fake-1","route":"Local","request":"placed",
                "stage":"placed","address":"t3","created_ms":300},
            "elsewhere": {"core":"core-other","route":"Local","request":"elsewhere",
                "stage":"reserved"}
        }),
    );
    let view = with_document(&document);
    let listed = recoverable(&view).unwrap();
    assert_eq!(
        listed.iter().map(|r| r.request()).collect::<Vec<_>>(),
        ["open"]
    );
    // A committed placement whose acknowledgement was lost stays findable by
    // its own request, and shows up as a recent receipt.
    let placed = session::receipt(&view, "placed").unwrap().unwrap();
    assert_eq!(placed.stage, Stage::Placed);
    let receipts = session::recent_receipts(&view, 8).unwrap();
    assert_eq!(
        receipts.iter().map(|r| r.request()).collect::<Vec<_>>(),
        ["placed"]
    );
    assert!(session::receipt(&view, "missing").unwrap().is_none());
}

#[test]
fn finished_attempts_are_named_when_the_document_is_full() {
    let mut document = crate::structure::Document::default();
    document.extra.insert(
        session::LEDGER.into(),
        json!({
            "done": {"core":"core-fake-1","route":"Local","request":"done","stage":"notdispatched"},
            "open": {"core":"core-fake-1","route":"Local","request":"open","stage":"created"}
        }),
    );
    assert_eq!(session_ledger::finished_count(&document), Some(1));
}

#[test]
fn a_placed_or_not_dispatched_record_never_blocks_a_new_explicit_session() {
    let mut document = crate::structure::Document::default();
    document.extra.insert(
        session::LEDGER.into(),
        json!({
            "placed": {"core":"core-fake-1","route":"Local","request":"placed",
                "stage":"placed","address":"t3","created_ms":300},
            "done": {"core":"core-fake-1","route":"Local","request":"done",
                "stage":"notdispatched"},
            "open": {"core":"core-fake-1","route":"Local","request":"open","stage":"created"},
            "other": {"core":"core-fake-1","route":"Local","request":"other","stage":"reserved"}
        }),
    );
    let view = anchored_view_over(with_document(&document));
    let review = session::review(&view, session()).expect("the view is online");
    // Only the unresolved attempts on this core and route are shown, sorted,
    // and each is required before the reservation accepts a fresh launch.
    assert_eq!(
        review.acknowledged(),
        ["open".to_owned(), "other".to_owned()]
    );
}

#[test]
fn an_explicit_distinct_launch_needs_every_exact_acknowledgement() {
    let mut document = crate::structure::Document::default();
    document.extra.insert(
        session::LEDGER.into(),
        json!({
            "open": {"core":"core-fake-1","route":"Local","request":"open","stage":"created"},
            "other": {"core":"core-fake-1","route":"Local","request":"other","stage":"reserved"}
        }),
    );
    let view = anchored_view_over(with_document(&document));
    let review = session::review(&view, session()).expect("the view is online");
    let Action::CreateSession { acknowledged, .. } = review.submit() else {
        panic!("expected a launch");
    };
    assert_eq!(acknowledged, ["open".to_owned(), "other".to_owned()]);
    // A request id with no acknowledgement carries an empty set, so the same
    // unresolved attempts refuse it inside the reservation CAS.
    let Action::CreateSession { acknowledged, .. } = request(session()).action else {
        panic!("expected a launch");
    };
    assert!(acknowledged.is_empty());
}

#[test]
fn a_legacy_ordinary_creation_is_refused_with_nothing_sent() {
    // A legacy create carries no reviewed id, request or consent: there is no
    // claimable attempt, so a launch for it is refused rather than run
    // unmanaged beside the ledger.
    assert!(super::rpc::ordinary_shell(&tab_creation()));
    let mut promoted = tab_creation();
    promoted.params.argv = vec!["nvim".into()];
    assert!(!super::rpc::ordinary_shell(&promoted));
}

#[test]
fn legacy_rejected_launches_do_not_hide_unresolved_attempts() {
    let mut document = crate::structure::Document::default();
    document.extra.insert(
        session::LEDGER.into(),
        json!({
            "prior": {"request":"prior","core":"core-fake-1","route":"Local","stage":"intent"},
            "refused": {"request":"refused","core":"core-fake-1","route":"Local","stage":"settled"},
        }),
    );
    let view = with_document(&document);
    let review = session::review(&view, tab_session()).unwrap();
    assert_eq!(review.acknowledged(), ["prior"]);
    assert!(matches!(
        session::receipt(&view, "refused")
            .unwrap()
            .unwrap()
            .status(),
        SessionStatus::Denied(_)
    ));
}

#[test]
fn a_malformed_ledger_is_an_error_not_an_empty_list() {
    let mut document = crate::structure::Document::default();
    document
        .extra
        .insert(session::LEDGER.into(), json!("broken"));
    assert!(ledger(&document).is_err());
    assert!(recoverable(&with_document(&document)).is_err());
    assert!(session::receipt(&with_document(&document), REQUEST).is_err());
}

/// A stored `Claimed` attempt under this request, at the canonical tab,
/// whose launch answered `t9` (900 ms, pid 100) under `epoch-a`.
fn identity() -> Recoverable {
    let mut probe = crate::structure::Document::default();
    probe.extra.insert(session::LEDGER.into(), stored_attempt());
    ledger(&probe).unwrap().remove(REQUEST).unwrap()
}

/// The ledger member an earlier client left: a claimed attempt under this
/// request at the canonical tab, whose launch answered `t9` (900 ms, pid 100)
/// and was written under `epoch-a`.
fn stored_attempt() -> Value {
    json!({REQUEST: {"core":"core-fake-1","route":"Local","request":REQUEST,
        "stage":"claimed","cwd":"/home/user","argv":[],"epoch":"epoch-a",
        "address":"t9","created_ms":900,"pid":100,
        "placement":{"tab":"0:/space:4:work/tab:3:new",
            "space":"0:/space:4:work","new_tab":{"name":"reviewed"}}}})
}

/// A fresh store's reconcile begins from the document the watch holds.
/// The same stored attempt before its reservation was claimed: no address,
/// incarnation or pid yet, stage `reserved`.
fn reserved_identity() -> Recoverable {
    let mut probe = crate::structure::Document::default();
    let mut record = stored_attempt();
    let entry = record.get_mut(REQUEST).expect("the request entry");
    entry["stage"] = json!("reserved");
    for field in ["address", "created_ms", "pid", "epoch"] {
        entry.as_object_mut().expect("an object").remove(field);
    }
    probe.extra.insert(session::LEDGER.into(), record);
    ledger(&probe).unwrap().remove(REQUEST).unwrap()
}

fn reconciling() -> Doc {
    Doc::with(json!({"schema":1,"sessions":stored_attempt()}))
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

#[test]
fn managed_local_returns_only_this_cores_placed_or_created_attempts() {
    let mut document = crate::structure::Document::default();
    document.extra.insert(
        session::LEDGER.into(),
        json!({
            "placed": {"core":"core-fake-1","route":"Local","request":"placed",
                "stage":"placed","address":"t3","created_ms":300,
                "placement":{"tab":"0:/space:4:work/tab:3:tab",
                    "space":"0:/space:4:work",
                    "receipt":{"address":"t3","created_ms":300,"version":2}}},
            "created": {"core":"core-fake-1","route":"Local","request":"created",
                "stage":"created","address":"t9","created_ms":900},
            "claimed": {"core":"core-fake-1","route":"Local","request":"claimed",
                "stage":"claimed"},
            "remote": {"core":"core-fake-1","route":{"Machine":"a8f3"},"request":"remote",
                "stage":"created","address":"a8f3/t1","created_ms":100},
            "elsewhere": {"core":"core-other","route":"Local","request":"elsewhere",
                "stage":"created","address":"t4","created_ms":400}
        }),
    );
    let view = with_document(&document);
    let managed = session::managed_local(&view).expect("the document is readable");
    assert_eq!(
        managed
            .iter()
            .map(|session| session.address())
            .collect::<Vec<_>>(),
        ["t3", "t9"]
    );
    // The placement state distinguishes a confirmed receipt from an exposed
    // created terminal; neither is presented as a bare address.
    assert_eq!(managed[0].placement, session::ManagedPlacement::Placed);
    assert_eq!(managed[1].placement, session::ManagedPlacement::Unplaced);
    assert_eq!(managed[1].request, "created");
    assert_eq!(managed[1].recovered.request(), "created");
    // A known address resolves to exactly that attempt, and only that one.
    let at = session::managed_at(&view, "t9").unwrap().unwrap();
    assert_eq!(at.request, "created");
    assert!(session::managed_at(&view, "t1").unwrap().is_none());
}

#[test]
fn managed_local_fails_closed_when_the_receipts_are_unknown() {
    // No core identity, an offline link, an unread document, a failed read
    // and a malformed ledger all refuse instead of reporting "unmanaged".
    let empty = crate::structure::Document::default();
    let mut view = with_document(&empty);
    view.core = None;
    assert!(matches!(
        session::managed_at(&view, "t9"),
        Err(session::ManagedRefused::Offline(_))
    ));
    let mut view = with_document(&empty);
    view.rpc = Link::Stopped;
    assert!(matches!(
        session::managed_at(&view, "t9"),
        Err(session::ManagedRefused::Offline(_))
    ));
    let mut view = with_document(&empty);
    view.documents_mut().clear();
    assert!(matches!(
        session::managed_at(&view, "t9"),
        Err(session::ManagedRefused::Unread(_))
    ));
    let mut view = with_document(&empty);
    let key = DocKey {
        machine: None,
        name: "hc-tui".into(),
    };
    // The document is shared through `Arc`: replace it rather than assigning
    // through the shared reference to record the failed read.
    view.documents_mut().insert(
        key,
        std::sync::Arc::new(WatchDocument {
            value: json!({"schema":1}),
            version: 1,
            fetching: false,
            error: Some("read failed".into()),
        }),
    );
    assert!(matches!(
        session::managed_at(&view, "t9"),
        Err(session::ManagedRefused::Unread(_))
    ));
    let mut broken = crate::structure::Document::default();
    broken.extra.insert(session::LEDGER.into(), json!("broken"));
    assert!(matches!(
        session::managed_at(&with_document(&broken), "t9"),
        Err(session::ManagedRefused::Incompatible(_))
    ));
    // Two records for one address are ambiguous, never a guessed identity.
    let mut twice = crate::structure::Document::default();
    twice.extra.insert(
        session::LEDGER.into(),
        json!({
            "one": {"core":"core-fake-1","route":"Local","request":"one",
                "stage":"created","address":"t9","created_ms":900},
            "two": {"core":"core-fake-1","route":"Local","request":"two",
                "stage":"created","address":"t9","created_ms":900}
        }),
    );
    assert!(matches!(
        session::managed_at(&with_document(&twice), "t9"),
        Err(session::ManagedRefused::Incompatible(_))
    ));
}

#[tokio::test]
async fn a_first_new_tab_is_placed_into_an_empty_document_without_focus() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        reserve_and_claim(&mut core, &mut document, Stage::Claimed).await;
        let run = next(&mut core, "terminal.run").await;
        core.reply(&run["id"], created("t9", 900)).await;
        let get = next(&mut core, "terminal.get").await;
        core.reply(&get["id"], created("t9", 900)).await;
        // The created observation is recorded, never reviving the claim.
        let marked = next_write(&mut core, &document).await;
        assert_eq!(stored(&marked), [(Stage::Created, Some("t9".into()))]);
        land_write(&mut core, &mut document, &marked).await;
        placement_snapshot(&mut core, &document).await;
        // A new tab has no split anchor: its whole exact live proof is the
        // observed terminal, then the one CAS write.
        prove_terminal(&mut core, "t9", 900).await;
        let place = next_write(&mut core, &document).await;
        assert_eq!(stored(&place), [(Stage::Placed, Some("t9".into()))]);
        let written = crate::structure::Document::decode(place["params"]["value"].clone())
            .expect("the placed document decodes");
        // Exactly one root at the reviewed identity, the reviewed name kept,
        // and no focus, active tab or focus revision published by placement.
        let layout = &written.tabs["0:/space:4:work/tab:3:new"];
        assert_eq!(layout.root, Some(crate::structure::Tree::pane("t9")));
        assert_eq!(layout.name.as_deref(), Some("reviewed"));
        assert_eq!(layout.focused, None);
        assert_eq!(layout.zoomed, None);
        assert_eq!(written.focus, None);
        assert_eq!(written.focus_revision, 0);
        assert!(written.active.is_empty());
    });
    store.submit(tab_request(tab_session())).unwrap();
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
    assert_eq!(result.identity.stage, Stage::Placed);
    server.await.unwrap();
}

#[tokio::test]
async fn a_lost_placement_ack_with_a_foreign_receipt_is_not_ready() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        launch_to_placement(&mut core, &mut document).await;
        // The placement's reply is lost, and the fresh read names a receipt
        // for another incarnation: nothing may be claimed Ready.
        let place = split_placement(&mut core, &document).await;
        // The same reviewed split plan, placed by another client with its own
        // terminal: only the receipt's identity differs.
        let mut foreign = serde_json::to_value(&*split_review().1).expect("the reviewed plan");
        foreign["receipt"] = json!({"address":"t8","created_ms":800,"pid":100,
            "version":9,"epoch":""});
        let foreign = json!({"schema":1,"sessions":{REQUEST: {
            "core":"core-fake-1","route":"Local","request":REQUEST,
            "stage":"placed","cwd":"/home/user","argv":[],
            "address":"t8","created_ms":800,"pid":100,
            "placement":foreign}}});
        reply_error(&mut core, &place, "internal").await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value": foreign, "version": 9}))
            .await;
    });
    store.submit(split_request()).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Unknown(reason) = &result.status else {
        panic!(
            "expected a foreign receipt to stay unknown, got {}",
            show(&result.status)
        );
    };
    assert!(reason.contains("t8"), "{reason}");
    assert!(
        result.written.is_none(),
        "a foreign receipt is never published"
    );
    assert_eq!(result.identity.stage, Stage::Created);
    server.await.unwrap();
}

#[tokio::test]
async fn a_recovered_new_tab_places_from_the_ledger_without_a_launch() {
    let (mut store, mut core) = store();
    let (placement, _) = tab_review();
    let attempt = created_attempt(&placement);
    let stored_doc = {
        let mut document = crate::structure::Document::default();
        let mut records = std::collections::BTreeMap::new();
        records.insert(REQUEST.to_owned(), attempt.clone());
        session_ledger::set_ledger(&mut document, &records);
        serde_json::to_value(&document).expect("the ledger serializes")
    };
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::with(stored_doc);
        placement_snapshot(&mut core, &document).await;
        let get = next(&mut core, "terminal.get").await;
        assert_eq!(get["params"]["terminal"], "t9");
        core.reply(&get["id"], in_epoch(created("t9", 900), "epoch-1"))
            .await;
        let place = next_write(&mut core, &document).await;
        assert_eq!(stored(&place), [(Stage::Placed, Some("t9".into()))]);
        // The CAS acknowledges the exact version. After it settles the
        // caller drops the store, so a replay would arrive instead of EOF.
        land_write(&mut core, &mut document, &place).await;
        assert!(core.try_read_frame().await.is_none());
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::PlaceSession(Box::new(attempt)),
        })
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
    assert_eq!(result.identity.stage, Stage::Placed);
    assert!(
        result.written.is_some(),
        "the confirmed document is published"
    );
    drop(store);
    server.await.unwrap();
}

#[tokio::test]
async fn a_recovered_split_is_refused_with_nothing_sent() {
    let (mut store, mut core) = store();
    let (_, attempt) = recovered_split_attempt();
    // The stored ledger names the created split and its durable target root,
    // so only the missing card proof can refuse it.
    let (stored_doc, _) = split_document(&attempt);
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        // A stored split without its card proof reads the document once and
        // then sends nothing at all: no proof, no write.
        let document = Doc::with(stored_doc);
        readback_doc(&mut core, &document).await;
        assert_no_write(&mut core, &document).await;
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::PlaceSession(Box::new(attempt)),
        })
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
    assert!(reason.contains("recovered split"), "{reason}");
    assert_eq!(result.identity.stage, Stage::Created);
    assert!(result.written.is_none());
    // This store sends nothing more: the EOF the script waits for arrives
    // now, not on a timer.
    drop(store);
    server.await.unwrap();
}

#[tokio::test]
async fn a_same_key_placement_replacement_after_confirm_is_refused() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        launch_to_placement(&mut core, &mut document).await;
        let place = split_placement(&mut core, &document).await;
        assert_eq!(stored(&place), [(Stage::Placed, Some("t9".into()))]);
        // Another writer advanced the document and rewrote this attempt's
        // reviewed destination under the same key. The retry re-reads the row
        // and re-proves both identities, and its own staged plan disagrees, so
        // it refuses before any second CAS.
        reply_error(&mut core, &place, "conflict").await;
        let mut replaced = document.value.clone();
        replaced["sessions"][REQUEST]["placement"]["tab"] = json!("0:/space:4:work/tab:3:other");
        document.version += 1;
        let read = next(&mut core, "doc.get").await;
        core.reply(
            &read["id"],
            json!({"value": replaced, "version": document.version}),
        )
        .await;
        prove_split(&mut core).await;
        assert_no_write(&mut core, &document).await;
    });
    store.submit(split_request()).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Denied(reason) = &result.status else {
        panic!("expected Denied, got {}", show(&result.status));
    };
    assert!(reason.contains("placement changed"), "{reason}");
    assert!(result.written.is_none());
    assert_eq!(result.identity.stage, Stage::Created);
    server.await.unwrap();
}

#[tokio::test]
async fn a_lost_placement_ack_whose_read_fails_is_unknown_not_unplaced() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        launch_to_placement(&mut core, &mut document).await;
        let place = split_placement(&mut core, &document).await;
        reply_error(&mut core, &place, "internal").await;
        // The one read-back fails: nothing proves the write did not land.
        let read = next(&mut core, "doc.get").await;
        reply_error(&mut core, &read, "internal").await;
    });
    store.submit(split_request()).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Unknown(reason) = &result.status else {
        panic!("expected Unknown, got {}", show(&result.status));
    };
    assert!(reason.contains("could not be read back"), "{reason}");
    assert!(result.written.is_none());
    assert_eq!(result.identity.stage, Stage::Created);
    server.await.unwrap();
}

#[tokio::test]
async fn a_lost_placement_ack_with_a_receipt_for_another_pid_and_core_is_not_ready() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        launch_to_placement(&mut core, &mut document).await;
        let place = split_placement(&mut core, &document).await;
        // The same reviewed split plan, placed by another client with its own
        // terminal: only the receipt's identity differs.
        let mut foreign = serde_json::to_value(&*split_review().1).expect("the reviewed plan");
        foreign["receipt"] = json!({"address":"t9","created_ms":900,"pid":101,
            "version":9,"epoch":"epoch-1"});
        let mismatched = json!({"schema":1,"sessions":{REQUEST: {
            "core":"core-fake-1","route":"Local","request":REQUEST,
            "stage":"placed","cwd":"/home/user","argv":[],
            "address":"t9","created_ms":900,"pid":100,
            "placement":foreign}}});
        reply_error(&mut core, &place, "internal").await;
        let read = next(&mut core, "doc.get").await;
        core.reply(&read["id"], json!({"value": mismatched, "version": 9}))
            .await;
    });
    store.submit(split_request()).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Unknown(_) = &result.status else {
        panic!(
            "expected a pid mismatch to stay unknown, got {}",
            show(&result.status)
        );
    };
    assert!(result.written.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn an_ambiguous_spawn_failure_stays_claimed_and_is_never_replayed() {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::new();
        reserve_and_claim(&mut core, &mut document, Stage::Claimed).await;
        let run = next(&mut core, "terminal.run").await;
        // The pinned core answers `spawn_failed` for a holder timeout or loss
        // with a kept `spawn_pending` record: nothing proves a start or an
        // absence. No write follows, and the task simply ends, so any further
        // `terminal.run` the store might send would fail this test.
        reply_error(&mut core, &run, "spawn_failed").await;
    });
    store.submit(request(session())).unwrap();
    let result = outcome(
        tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let SessionStatus::Unknown(reason) = &result.status else {
        panic!("expected Unknown, got {}", show(&result.status));
    };
    assert!(reason.contains("spawn_failed"), "{reason}");
    assert_eq!(result.identity.stage, Stage::Claimed);
    assert!(
        result.written.is_none(),
        "an ambiguous refusal writes nothing"
    );
    server.await.unwrap();
}

/// A stored `Created` split attempt whose reviewed tree records the anchor
/// incarnation recovery froze: `t1` at 700 ms, pid 100.
fn recovered_split_attempt() -> (SessionRequest, session::Recoverable) {
    let (request, attempt) = stored_split_attempt();
    (request, attempt)
}

/// A stored `Created` split attempt whose persisted plan keeps the original
/// reviewed identity `t1` at 700 ms, pid 100, whichever view later reads it.
fn stored_split_attempt() -> (SessionRequest, session::Recoverable) {
    let (mut request, placement) = split_review();
    let mut attempt = session_ledger::record_for(&request, *placement.clone());
    attempt.stage = Stage::Created;
    attempt.address = Some("t9".into());
    attempt.created_ms = Some(900);
    attempt.pid = Some(100);
    attempt.epoch = "epoch-1".into();
    request
        .creation
        .edit
        .incarnations
        .insert(ANCHOR.0.into(), ANCHOR.1);
    (request, attempt)
}

/// The card's frozen proof for `attempt`: exactly the reviewed target at the
/// live incarnation the watched inventory showed.
fn split_proof(attempt: &session::Recoverable) -> session_place::PlacementProof {
    let facts = attempt.facts().expect("exact facts");
    session_place::PlacementProof {
        request: attempt.request.clone(),
        core: attempt.core.clone(),
        route: attempt.route.clone(),
        facts,
        anchor: Some(session_place::SplitAnchor {
            address: ANCHOR.0.into(),
            created_ms: ANCHOR.1,
            pid: 100,
        }),
    }
}

/// The plan's own identity survives the reload: a fresh watch that shows the
/// same anchor incarnation is accepted, and the disclosure is the stored
/// anchor (pid 100), not one sampled now.
#[test]
fn recovery_discloses_the_persisted_split_anchor() {
    let (_, attempt) = stored_split_attempt();
    let document = split_document(&attempt).1;
    let mut view = with_document(&document);
    let mut anchor = crate::sidebar::fixture::term(ANCHOR.0);
    anchor.created_ms = ANCHOR.1;
    anchor.pid = Some(ANCHOR_PID);
    view.inventory_mut().replace(1, vec![anchor]);
    let disclosed = session::review_stored_placement(&view, &attempt).expect("a live exact anchor");
    assert_eq!(
        disclosed,
        Some(session_place::SplitAnchor {
            address: ANCHOR.0.into(),
            created_ms: ANCHOR.1,
            pid: ANCHOR_PID,
        })
    );
}

/// The plan's identity survives the reload even when a different live
/// terminal has appeared: the confirm still uses the persisted anchor for
/// `t1`, never whatever the current watch reports first.
#[test]
fn recovery_confirms_the_persisted_anchor_not_the_current_watch() {
    let (_, attempt) = stored_split_attempt();
    let document = split_document(&attempt).1;
    let mut view = with_document(&document);
    // The reviewed anchor is live as stored, with an unrelated live terminal
    // beside it: neither one stands in for the other.
    let mut anchor = crate::sidebar::fixture::term(ANCHOR.0);
    anchor.created_ms = ANCHOR.1;
    anchor.pid = Some(ANCHOR_PID);
    let mut other = crate::sidebar::fixture::term("o2");
    other.created_ms = ANCHOR.1 + 1;
    other.pid = Some(ANCHOR_PID + 7);
    view.inventory_mut().replace(1, vec![anchor, other]);
    let disclosed = session::review_stored_placement(&view, &attempt).expect("a live exact anchor");
    let Some(session_place::SplitAnchor {
        address,
        created_ms,
        pid,
    }) = disclosed
    else {
        panic!("a split disclosure names its anchor");
    };
    assert_eq!(
        (address.as_str(), created_ms, pid),
        (ANCHOR.0, ANCHOR.1, ANCHOR_PID)
    );
    // The confirm builds the proven placement from that stored anchor: the
    // only other live terminal never becomes it.
    let action = session::place_stored(
        &view,
        &attempt,
        Some(session_place::SplitAnchor {
            address,
            created_ms,
            pid,
        }),
    )
    .expect("the stored anchor confirms");
    let Action::PlaceProvenSession { proof, .. } = action else {
        panic!("a disclosed split confirms as a proven placement");
    };
    assert_eq!(
        proof.anchor.map(|anchor| (anchor.address, anchor.pid)),
        Some((ANCHOR.0.to_owned(), ANCHOR_PID)),
        "the confirm carries the persisted anchor"
    );
}

/// The same address at the same `created_ms`, replaced by another process
/// before recovery opens: the persisted anchor still names pid 100, so the
/// recovery is refused and nothing is disclosed or sent.
#[test]
fn recovery_refuses_a_same_ms_changed_pid_anchor() {
    let (_, attempt) = stored_split_attempt();
    let document = split_document(&attempt).1;
    let mut view = with_document(&document);
    let mut replaced = crate::sidebar::fixture::term(ANCHOR.0);
    replaced.created_ms = ANCHOR.1;
    replaced.pid = Some(ANCHOR_PID + 1);
    view.inventory_mut().replace(1, vec![replaced]);
    let refused = session::review_stored_placement(&view, &attempt)
        .err()
        .expect("a replacement refuses the recovery");
    assert!(
        matches!(refused, session::ReviewDenied::Fix(_)),
        "{refused:?}"
    );
    // Even the replacement's own incarnation cannot be confirmed: the review
    // is the only source of a disclosure, and it refused.
    let borrowed = Some(session_place::SplitAnchor {
        address: ANCHOR.0.into(),
        created_ms: ANCHOR.1,
        pid: ANCHOR_PID + 1,
    });
    assert!(session::place_stored(&view, &attempt, borrowed).is_err());
}

/// A split stored before the anchor was persisted has only an address, which
/// proves nothing about the live terminal behind it: recovery refuses with
/// the specific reason rather than borrowing the observed pid and time.
#[test]
fn recovery_refuses_a_legacy_address_only_split() {
    let (_, mut attempt) = stored_split_attempt();
    let (_, document) = split_document(&attempt);
    let split = attempt
        .placement
        .as_mut()
        .and_then(|placement| placement.split.as_mut())
        .expect("the stored split");
    split.anchor = None;
    let mut view = with_document(&document);
    let mut anchor = crate::sidebar::fixture::term(ANCHOR.0);
    anchor.created_ms = ANCHOR.1;
    anchor.pid = Some(ANCHOR_PID);
    view.inventory_mut().replace(1, vec![anchor]);
    let refused = session::review_stored_placement(&view, &attempt)
        .err()
        .expect("an address-only split cannot be recovered");
    assert!(
        matches!(&refused, session::ReviewDenied::Blocked(reason)
            if reason == session::LEGACY_SPLIT_BLOCKED),
        "{refused:?}"
    );
    // The observed incarnation is not a substitute: confirming it refuses.
    let borrowed = Some(session_place::SplitAnchor {
        address: ANCHOR.0.into(),
        created_ms: ANCHOR.1,
        pid: ANCHOR_PID,
    });
    assert!(session::place_stored(&view, &attempt, borrowed).is_err());
    assert!(session::place_stored(&view, &attempt, None).is_err());
}

/// An existing `Placed` receipt is still read: a legacy address-only split
/// record that has already been placed stays a readable finished identity and
/// is never treated as a recovery.
#[test]
fn a_placed_legacy_split_receipt_stays_readable() {
    let (_, attempt) = stored_split_attempt();
    let (_, document) = split_document(&attempt);
    let mut records = session_ledger::ledger(&document).expect("the ledger reads");
    let entry = records.get_mut(REQUEST).expect("the stored attempt");
    entry.stage = Stage::Placed;
    // The receipt names the terminal the row actually placed, under the row's
    // own origin epoch, exactly as the placement write stamps it.
    let facts = entry.facts().expect("the created terminal's facts");
    let epoch = entry.epoch.clone();
    let placement = entry.placement.as_mut().expect("the stored plan");
    placement.split.as_mut().expect("the stored split").anchor = None;
    placement.receipt = Some(session_ledger::PlacementReceipt {
        address: facts.address.clone(),
        created_ms: facts.created_ms,
        pid: facts.pid,
        version: 5,
        epoch,
    });
    let placed_identity = records[REQUEST].clone();
    let mut placed = document.clone();
    session_ledger::set_ledger(&mut placed, &records);
    let view = with_document(&placed);
    // Not unresolved, so no recovery card is offered for it.
    let listed = session::recoverable(&view).expect("the ledger reads");
    assert!(listed.is_empty(), "a placed attempt is not unresolved");
    let receipts = session::recent_receipts(&view, 5).expect("the receipt is readable");
    let receipt = receipts
        .iter()
        .find(|entry| entry.address() == Some("t9"))
        .expect("the existing receipt stays readable");
    assert_eq!(
        receipt.confirmed_placement_version(&receipt.facts().expect("the placed terminal")),
        Some(5),
        "the address-only legacy plan still has a readable receipt"
    );
    // Placement of an already placed row is refused, never re-applied.
    assert!(
        session::review_stored_placement(&view, &placed_identity).is_err(),
        "a placed row is not a recovery"
    );
}

/// A tab whose durable root already holds the reviewed anchor leaf.
fn split_document(attempt: &session::Recoverable) -> (Value, crate::structure::Document) {
    let mut document = crate::structure::Document::default();
    document.tabs.insert(
        "0:/space:4:work/tab:3:tab".into(),
        crate::structure::TabLayout {
            root: Some(crate::structure::Tree::pane(ANCHOR.0)),
            ..Default::default()
        },
    );
    let records = std::collections::BTreeMap::from([(REQUEST.to_owned(), attempt.clone())]);
    session_ledger::set_ledger(&mut document, &records);
    (
        serde_json::to_value(&document).expect("the ledger serializes"),
        document,
    )
}

#[tokio::test]
async fn a_proven_recovered_split_places_from_the_stored_root_without_a_launch() {
    let (mut store, mut core) = store();
    let (_, attempt) = recovered_split_attempt();
    let proof = split_proof(&attempt);
    let (stored_doc, _) = split_document(&attempt);
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let mut document = Doc::with(stored_doc);
        // The fresh row read comes first, then its one dual proof.
        placement_snapshot(&mut core, &document).await;
        prove_split_in(&mut core, Some("epoch-1")).await;
        let place = next_write(&mut core, &document).await;
        assert_eq!(stored(&place), [(Stage::Placed, Some("t9".into()))]);
        // No `terminal.run` is possible here: the task ends with the ACK.
        land_write(&mut core, &mut document, &place).await;
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::PlaceProvenSession {
                identity: Box::new(attempt),
                proof: Box::new(proof),
            },
        })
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
    assert_eq!(result.identity.stage, Stage::Placed);
    assert!(
        result.written.is_some(),
        "the confirmed document is published"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn a_proven_split_with_a_replaced_anchor_refuses_and_writes_nothing() {
    let (mut store, mut core) = store();
    let (_, attempt) = recovered_split_attempt();
    let proof = split_proof(&attempt);
    let (stored_doc, _) = split_document(&attempt);
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        let document = Doc::with(stored_doc);
        placement_snapshot(&mut core, &document).await;
        // The anchor address now names a newer incarnation.
        let get = next(&mut core, "terminal.get").await;
        assert_eq!(get["params"]["terminal"], "t9");
        core.reply(&get["id"], in_epoch(created("t9", 900), "epoch-1"))
            .await;
        let get = next(&mut core, "terminal.get").await;
        assert_eq!(get["params"]["terminal"], ANCHOR.0);
        core.reply(&get["id"], created(ANCHOR.0, 750)).await;
        // No write may follow a refused anchor.
        assert_no_write(&mut core, &document).await;
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::PlaceProvenSession {
                identity: Box::new(attempt),
                proof: Box::new(proof),
            },
        })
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
    assert!(reason.contains("replaced since review"), "{reason}");
    assert_eq!(result.identity.stage, Stage::Created);
    assert!(result.written.is_none(), "a replaced anchor writes nothing");
    // This store sends nothing more: its connection ends with it, so the EOF
    // the script above waits for arrives now, not on a timer.
    drop(store);
    server.await.unwrap();
}

#[tokio::test]
async fn a_proven_split_for_another_attempt_refuses_and_sends_no_write() {
    let (mut store, mut core) = store();
    let (_, attempt) = recovered_split_attempt();
    let mut proof = split_proof(&attempt);
    proof.request = "another-request".into();
    assert_eq!(proof.anchor.as_ref().map(|a| a.pid), Some(100));
    let (stored_doc, _) = split_document(&attempt);
    let server = tokio::spawn(async move {
        hello(&mut core, METHODS).await;
        // The attempt proof is judged from one successful fresh read: the
        // proof names another request, so it refuses before either
        // `terminal.get` and nothing is written.
        let document = Doc::with(stored_doc);
        placement_snapshot(&mut core, &document).await;
        assert_no_write(&mut core, &document).await;
    });
    store
        .submit(Request {
            core: "core-fake-1".into(),
            action: Action::PlaceProvenSession {
                identity: Box::new(attempt),
                proof: Box::new(proof),
            },
        })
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
    assert!(reason.contains("names another attempt"), "{reason}");
    assert!(result.written.is_none());
    // This store sends nothing more: its connection ends with it, so the EOF
    // the script above waits for arrives now, not on a timer.
    drop(store);
    server.await.unwrap();
}
