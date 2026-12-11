use super::*;
use crate::app::dialogs::Target;
use crate::input::KeybindAction as A;
use crate::structure::{Adoption, Document, Tree};
use crate::testcore;
use hc_vt::{Action, Key, Mods};
use serde_json::json;
use std::collections::BTreeMap;

/// The exact result a fake core answers one `terminal.run` with: the shared
/// minimal record carrying the request's own labels plus the real
/// `created_ms` and pid an owned launch's record must prove, the spawned
/// address and the cwd the run asked for (nothing when it asked for none).
fn spawned_terminal(params: &serde_json::Value, address: &str) -> serde_json::Value {
    let mut terminal = testcore::minimal_terminal();
    terminal["address"] = json!(address);
    terminal["created_ms"] = json!(1_700_000_000_321u64);
    terminal["pid"] = json!(4_242);
    terminal["cwd"] = params.get("cwd").cloned().unwrap_or_else(|| json!(""));
    terminal["labels"] = params["labels"].clone();
    terminal
}

/// One shortcut launch served over `rx` in the frozen reviewed order —
/// `terminal.list`, reserve get/set, claim get/set, `terminal.run`, the exact
/// `terminal.get`, the Created mark get/set, the placement get, the second
/// exact `terminal.get` (plus the anchor get for a split) and the final
/// Placed `doc.set` — with one bounded deadline and a stop on that last
/// authoritative write. The spawned record's cwd echoes the run's, so a
/// launch that sent no cwd answers none.
async fn serve_with(
    mut rx: mpsc::Receiver<testcore::FakeCore>,
    address: &str,
    store: Vec<serde_json::Value>,
) -> (
    Vec<(String, serde_json::Value)>,
    serde_json::Value,
    Document,
) {
    let mut core = rx.recv().await.unwrap();
    core.read_hello().await;
    core.answer_hello(
        true,
        &[
            "doc.get",
            "doc.set",
            "terminal.run",
            "terminal.get",
            "terminal.list",
        ],
        &[],
    )
    .await;
    let mut calls: Vec<(String, serde_json::Value)> = Vec::new();
    let mut document = Document::default();
    let mut version = 0u64;
    let mut store = store;
    let mut spawned: Option<serde_json::Value> = None;
    let deadline = tokio::time::Instant::now() + testcore::DEADLINE;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "the launch did not finish: {calls:?}");
        let Ok(request) = tokio::time::timeout(remaining, core.read_request()).await else {
            panic!("the launch did not finish: {calls:?}");
        };
        let method = request["method"].as_str().unwrap().to_owned();
        let params = request["params"].clone();
        let result = match method.as_str() {
            "terminal.list" => json!({"terminals": store, "hidden_finished": 0}),
            "doc.get" => {
                json!({"value": serde_json::to_value(&document).unwrap(), "version": version})
            }
            "doc.set" => {
                document = Document::decode(params["value"].clone()).unwrap();
                version += 1;
                json!({"version": version})
            }
            "terminal.run" => {
                let terminal = spawned_terminal(&params, address);
                store.push(terminal.clone());
                spawned = Some(terminal.clone());
                terminal
            }
            "terminal.get" => {
                let asked = params["terminal"].as_str().unwrap();
                store
                    .iter()
                    .find(|record| record["address"] == json!(asked))
                    .cloned()
                    .unwrap_or(serde_json::Value::Null)
            }
            other => panic!("unexpected method {other}"),
        };
        core.reply(&request["id"], result).await;
        // The placement's own `Placed` write is the authoritative last word;
        // anything later (a receipt card refresh) is not this launch's.
        let placed = method == "doc.set"
            && document
                .extra
                .get(crate::operations::session::LEDGER)
                .and_then(|records| records.as_object())
                .is_some_and(|records| records.values().any(|row| row["stage"] == json!("placed")));
        calls.push((method, params));
        if placed {
            break;
        }
    }
    assert!(
        spawned.is_some(),
        "the launch never reached terminal.run: {calls:?}"
    );
    (calls, spawned.unwrap(), document)
}

/// Serve one launch against an empty terminal store, into a fresh workspace
/// with no anchor cwd.
pub(super) async fn serve_launch(
    rx: mpsc::Receiver<testcore::FakeCore>,
) -> (
    Vec<(String, serde_json::Value)>,
    serde_json::Value,
    Document,
) {
    serve_with(rx, "t9", Vec::new()).await
}

/// Serve one launch with `store` listed by the label scan.
pub(super) async fn serve_launch_with(
    rx: mpsc::Receiver<testcore::FakeCore>,
    store: Vec<serde_json::Value>,
) -> (
    Vec<(String, serde_json::Value)>,
    serde_json::Value,
    Document,
) {
    serve_with(rx, "t9", store).await
}

/// The single `terminal.run` params in a recorded call list.
pub(super) fn only_run(calls: &[(String, serde_json::Value)]) -> &serde_json::Value {
    let runs: Vec<&serde_json::Value> = calls
        .iter()
        .filter(|(method, _)| method == "terminal.run")
        .map(|(_, params)| params)
        .collect();
    assert_eq!(runs.len(), 1, "exactly one terminal.run: {calls:?}");
    runs[0]
}

/// The address the one placed pane names: the spawned terminal itself.
pub(super) fn placed_address(document: &Document, spawned: &str) -> String {
    let placed: Vec<String> = document
        .tabs
        .values()
        .filter_map(|tab| tab.root.as_ref())
        .flat_map(Tree::terminals)
        .collect();
    assert_eq!(placed, vec![spawned.to_owned()], "one placed pane");
    placed[0].clone()
}

/// The stage each `doc.set` in `calls` carried for `request` — the ledger
/// row's own request id, so the recorded order is that one attempt's.
pub(super) fn stages(calls: &[(String, serde_json::Value)], request: &str) -> Vec<String> {
    calls
        .iter()
        .filter(|(method, _)| method == "doc.set")
        .map(|(_, params)| {
            params["value"][crate::operations::session::LEDGER][request]["stage"]
                .as_str()
                .unwrap_or_else(|| panic!("no stage for {request} in {params}"))
                .to_owned()
        })
        .collect()
}

/// The request id the one run carries, from its workflow label.
pub(super) fn request_of(run: &serde_json::Value) -> String {
    run["labels"][crate::operations::session::WORKFLOW_LABEL]
        .as_str()
        .expect("a launch names its request")
        .to_owned()
}

/// The live record a store lists for a terminal that predates the launch, in
/// `space`'s `tab`, with a real incarnation, the folder it works in and no
/// workflow label of its own (the launch's request stays unique).
pub(super) fn live_store(address: &str, cwd: &str, space: &str, tab: &str) -> serde_json::Value {
    let mut record = testcore::minimal_terminal();
    record["address"] = json!(address);
    record["created_ms"] = json!(1_700_000_000_100u64);
    record["pid"] = json!(1_111);
    record["cwd"] = json!(cwd);
    record["labels"] = json!({
        "herdr.space": space,
        "herdr.tab": tab,
        "herdr.seen": "1",
    });
    record
}

/// The adoption the placement stored, keyed by the run's raw space label.
pub(super) fn adoption_of<'a>(document: &'a Document, run: &serde_json::Value) -> &'a Adoption {
    let raw = run["labels"]["herdr.space"].as_str().unwrap();
    let key = format!("0:/space:{}:{raw}", raw.len());
    document
        .adoptions
        .get(&key)
        .unwrap_or_else(|| panic!("no adoption at {key}: {:?}", document.adoptions))
}

fn pending(app: &mut App) {
    app.open_attach = Arc::new(|_| Box::pin(std::future::pending()));
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
}

fn empty_online_app() -> App {
    let mut app = app_with_terms(vec![]);
    pending(&mut app);
    app.focused = None;
    insert_document(&mut app, Document::default());
    app.refresh_projection();
    app
}

/// Publish `document` as the connected core's owned layout, the fact an
/// already-running client holds before it builds a shortcut action.
pub(super) fn insert_document(app: &mut App, document: Document) {
    app.view.documents_mut().insert(
        crate::app::shared::key(),
        Arc::new(hc_proto::watch::Document {
            value: serde_json::to_value(&document).unwrap(),
            version: 1,
            ..Default::default()
        }),
    );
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

/// The success notice a reviewed launch reports, or a panic naming the
/// refusal it carried instead.
fn ready(app: &App) -> String {
    let notice = app.notice.as_ref().expect("the launch reports its receipt");
    assert_eq!(notice.title, "Session ready", "{}", notice.body);
    notice.body.clone()
}

fn press(key: Key) -> input::TerminalKey {
    term_key(key, Mods::NONE, Action::Press)
}

#[tokio::test]
async fn new_workspace_on_an_empty_local_core_places_empty_adoption_and_follows_the_live_folder() {
    // No focused terminal: the launch names no cwd, keeps one request and
    // stores the reviewed (empty, non-custom) adoption. The visible name is
    // the live folder the spawned terminal reports.
    let mut app = empty_online_app();
    let rx = operations(&mut app);
    let server = tokio::spawn(serve_launch(rx));

    app.on_action(A::NewWorkspace, 80);
    assert_eq!(app.pending_actions, 1);
    settle(&mut app).await;
    assert_eq!(app.pending_actions, 0);
    // `Session ready` is the reviewed launch's success notice, not a failure.
    let body = ready(&app);
    assert!(
        body.contains("t9"),
        "the receipt names the placed terminal: {body}"
    );

    let (calls, spawned, document) = server.await.unwrap();
    let run = only_run(&calls);
    assert!(run["on"].is_null(), "a local launch names no remote alias");
    assert!(
        run.get("cwd").is_none(),
        "an anchorless shortcut sends no cwd: {run}"
    );
    // Reserve → Claimed → Created → Placed, then the one placement write.
    assert_eq!(
        stages(&calls, &request_of(run)),
        ["reserved", "claimed", "created", "placed"]
    );
    assert_eq!(calls.iter().filter(|(m, _)| m == "terminal.get").count(), 2);
    assert_eq!(
        calls.iter().filter(|(m, _)| m == "terminal.list").count(),
        1
    );
    assert_eq!(calls.iter().filter(|(m, _)| m == "terminal.run").count(), 1);
    assert_eq!(document.focus, None, "the placement activated shared focus");
    assert_eq!(document.focus_revision, 0);
    let adoption = adoption_of(&document, run);
    // The reviewed slot keeps its empty, non-custom label; its space is the
    // launch's own raw label.
    assert!(adoption.name.is_empty(), "{adoption:?}");
    assert!(!adoption.custom_label);
    assert_eq!(
        adoption.space,
        run["labels"]["herdr.space"].as_str().unwrap()
    );
    assert_eq!(adoption.machine, None);
    let address = spawned["address"].as_str().unwrap().to_owned();
    assert_eq!(placed_address(&document, &address), address);

    // The live terminal the run spawned lands in the inventory: the row is
    // the folder it works in, not the raw identity, and not a chosen name.
    let mut term = crate::sidebar::fixture::term(&address);
    term.cwd = "/home/user/dev".into();
    term.labels = serde_json::from_value(run["labels"].clone()).unwrap();
    let seq = app.view.inventory.seq() + 1;
    app.view.inventory_mut().replace(seq, vec![term]);
    app.reconcile_published_view();

    let rows = app.projection.snapshot.workspaces.clone();
    assert_eq!(
        rows.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
        vec!["dev"]
    );
    assert!(!rows[0].custom_label);
}

#[tokio::test]
async fn a_focused_terminal_supplies_the_launch_cwd_and_the_derived_name() {
    // A shortcut from a focused terminal carries its live folder as the
    // launch cwd, and the empty adoption still projects that folder's name.
    let mut term = crate::sidebar::fixture::term("t1");
    term.cwd = "/home/user/dev".into();
    let mut app = app_with_terms(vec![term]);
    app.open_attach = Arc::new(|_| Box::pin(std::future::pending()));
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
    app.focused = Some("t1".into());
    insert_document(&mut app, Document::default());
    app.refresh_projection();
    let (creation, suggested) = app.workspace_creation().unwrap();
    assert_eq!(creation.params.cwd.as_deref(), Some("/home/user/dev"));
    assert_eq!(suggested, "dev");

    let rx = operations(&mut app);
    let server = tokio::spawn(serve_launch_with(
        rx,
        vec![live_store("t1", "/home/user/dev", "work", "tab")],
    ));
    app.on_action(A::NewWorkspace, 80);
    settle(&mut app).await;
    ready(&app);

    let (calls, _, document) = server.await.unwrap();
    let run = only_run(&calls);
    assert_eq!(run["cwd"], "/home/user/dev");
    assert_eq!(
        stages(&calls, &request_of(run)),
        ["reserved", "claimed", "created", "placed"]
    );
    assert!(adoption_of(&document, run).name.is_empty());
    assert!(!adoption_of(&document, run).custom_label);
}

#[tokio::test]
async fn remote_endpoint_creation_targets_that_machine_and_the_shortcut_refuses() {
    // Creation on a remote endpoint names that machine in `on`, which the
    // reviewed authority refuses: a remote start cannot be fenced.
    let mut app = empty_online_app();
    app.focused = None;
    app.projection.active_endpoint_id = ClientEndpointId::Remote("host-a".into());

    let (creation, suggested) = app.workspace_creation().unwrap();
    assert_eq!(creation.params.on.as_deref(), Some("host-a"));
    assert_eq!(creation.params.cwd, None);
    assert_eq!(suggested, "workspace");
    let adoption = creation.space_adoption.as_ref().unwrap();
    assert_eq!(adoption.machine.as_deref(), Some("host-a"));
    assert!(adoption.name.is_empty());
    assert!(!adoption.custom_label);

    // The shortcut refuses with the Core's reason and never runs, never even
    // opening a connection to the Core.
    let mut accepted = operations(&mut app);
    app.on_action(A::NewWorkspace, 80);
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
    assert_eq!(app.pending_actions, 0);
    assert!(
        accepted.try_recv().is_err(),
        "a refused remote creation reached the Core"
    );
}

#[tokio::test]
async fn new_workspace_prompt_on_empty_core_keeps_a_custom_name_or_stores_the_empty_slot() {
    // A chosen name is the workspace's label. The terminal focus still
    // supplies the launch cwd here (t1 works in /home/user/dev).
    let mut term = crate::sidebar::fixture::term("t1");
    term.cwd = "/home/user/dev".into();
    let mut app = app_with_terms(vec![term]);
    app.open_attach = Arc::new(|_| Box::pin(std::future::pending()));
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
    app.focused = Some("t1".into());
    app.shell.prompt_new_workspace_name = true;
    insert_document(&mut app, Document::default());
    app.refresh_projection();
    let rx = operations(&mut app);
    let server = tokio::spawn(serve_launch_with(
        rx,
        vec![live_store("t1", "/home/user/dev", "work", "tab")],
    ));

    app.on_action(A::NewWorkspace, 80);
    app.insert_dialog_text("alpha");
    app.dialog_key(&press(Key::Enter));
    settle(&mut app).await;
    ready(&app);
    let (calls, _, document) = server.await.unwrap();
    assert_eq!(
        stages(&calls, &request_of(only_run(&calls))),
        ["reserved", "claimed", "created", "placed"]
    );
    let adoption = adoption_of(&document, only_run(&calls));
    assert!(adoption.custom_label);
    assert_eq!(adoption.name, "alpha");

    // Accepting the prefilled derived label keeps the reviewed automatic
    // slot: empty and non-custom, projecting the live folder.
    let mut app = empty_online_app();
    app.shell.prompt_new_workspace_name = true;
    let rx = operations(&mut app);
    let server = tokio::spawn(serve_launch(rx));

    app.on_action(A::NewWorkspace, 80);
    let dialog = app.dialog.as_ref().unwrap();
    let Target::NewWorkspace(creation, suggested) = &dialog.target else {
        panic!("expected NewWorkspace dialog");
    };
    assert_eq!(suggested, "workspace");
    assert_eq!(creation.params.cwd, None);
    let before_submit = creation.space_adoption.as_ref().unwrap();
    assert!(before_submit.name.is_empty());
    assert!(!before_submit.custom_label);

    app.dialog_key(&press(Key::Enter));
    settle(&mut app).await;
    ready(&app);
    let (calls, _, document) = server.await.unwrap();
    let adoption = adoption_of(&document, only_run(&calls));
    assert!(!adoption.custom_label);
    assert!(
        adoption.name.is_empty(),
        "an accepted default stores the reviewed empty slot, not a name"
    );
}

#[tokio::test]
async fn empty_spawned_cwd_falls_back_to_workspace_and_blank_adoption_never_blanks_label() {
    assert_eq!(super::super::creation::suggested_name(""), "workspace");
    assert_eq!(super::super::creation::suggested_name("/"), "workspace");

    // The empty-cwd case is an empty store: the launch sends no cwd and the
    // reviewed adoption stays empty; the row falls back to `workspace`.
    let mut app = empty_online_app();
    let rx = operations(&mut app);
    let server = tokio::spawn(serve_launch(rx));

    app.on_action(A::NewWorkspace, 80);
    settle(&mut app).await;
    ready(&app);
    let (calls, spawned, document) = server.await.unwrap();
    let run = only_run(&calls);
    assert!(run.get("cwd").is_none(), "nothing to send: {run}");
    assert_eq!(spawned["cwd"], "");
    assert!(adoption_of(&document, run).name.is_empty());

    let address = spawned["address"].as_str().unwrap().to_owned();
    let mut term = crate::sidebar::fixture::term(&address);
    term.cwd = String::new();
    term.labels = serde_json::from_value(run["labels"].clone()).unwrap();
    let seq = app.view.inventory.seq() + 1;
    app.view.inventory_mut().replace(seq, vec![term]);
    app.reconcile_published_view();
    let rows = app.projection.snapshot.workspaces.clone();
    assert_eq!(
        rows.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
        vec!["workspace"]
    );
    assert!(!rows[0].custom_label);

    // A blank adopted name never blanks a folder space's readable label.
    let mut term = crate::sidebar::fixture::term("t1");
    term.cwd = "/home/user/proj".into();
    let own = Document {
        adoptions: BTreeMap::from([(
            "0:/cwd:15:/home/user/proj".into(),
            Adoption {
                space: "ignored".into(),
                name: String::new(),
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let mut app = app_with_terms(vec![term]);
    app.view.documents_mut().insert(
        hc_proto::watch::DocKey {
            machine: None,
            name: "hc-tui".into(),
        },
        Arc::new(hc_proto::watch::Document {
            value: serde_json::to_value(&own).unwrap(),
            version: 1,
            ..Default::default()
        }),
    );
    app.refresh_projection();
    assert_eq!(app.projection.snapshot.workspaces[0].label, "proj");
}

#[tokio::test]
async fn stale_focus_or_unprojected_workspace_falls_back_cleanly() {
    let mut app = empty_online_app();
    app.focused = Some("gone".into());
    let (creation, suggested) = app.workspace_creation().unwrap();
    assert_eq!(creation.params.cwd, None);
    assert_eq!(suggested, "workspace");

    let mut term = crate::sidebar::fixture::term("t1");
    term.cwd = "/home/user/proj".into();
    let mut app = app_with_terms(vec![term]);
    app.focused = Some("t1".into());
    app.projection.snapshot.focused_workspace_id = None;
    let (creation, suggested) = app.workspace_creation().unwrap();
    assert_eq!(creation.params.cwd.as_deref(), Some("/home/user/proj"));
    assert_eq!(suggested, "proj");
}
