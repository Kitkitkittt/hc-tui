//! Session manager on a real core: manager → form → review → cancel leaves
//! nothing behind, then one explicitly confirmed submit — exactly once — and a
//! detach that leaves the created shell running.
//!
//! Opted in through the scratch XDG config (`herdr/config.toml`), never a
//! default: `session_manager` has no built-in binding anywhere, so plain
//! `cargo test` never reaches this path.
//!
//! - Screen: footer, New row, form hint and the review card's `y create` are
//!   each asserted drawn before the next key is sent.
//! - Cancel: Esc returns to the manager with no terminal record at all and no
//!   owned-layout write — the all-record list, so even a brief launch fails.
//! - One creation: the open review accepts only `y`, sent once and never
//!   retyped; then exactly one record, never two.
//! - Identity: the live record carrying the request's workflow label is read
//!   from Core, and `terminal.get` agrees with `terminal.list` on address,
//!   `created_ms` and pid — that is the exact creation.
//! - Placement: the notice names that address and the layout CAS records the
//!   incarnation in exactly one tab at `placed`; the layout's `focus` and
//!   `active` maps are never published by a placement, so the cancelled and
//!   placed flows both leave them exactly as seeded (empty).
//! - Not claimed: any interactive attach or typed marker into the managed
//!   shell — the workflow fence opens it observe-only, so no input can land
//!   and none is attempted. Exact guarded reattach is also not claimed
//!   (attach has no expected-incarnation fence in the current protocol).
//! - Detach: clean exit with restored modes, and that incarnation is still the
//!   only record, still live.

use super::*;

use std::collections::BTreeMap;
use std::fs;

use hc_proto::doc::DocGetParams;
use hc_proto::method;
use hc_proto::terminal::TerminalParams;
use hc_tui::operations::session;
use hc_tui::structure::Document;

/// The opt-in binding written under the fixture's own XDG config root.
/// `prefix+m` is unbound by default (the documented example).
const CONFIG: &str = "[keys]\nsession_manager = \"prefix+m\"\n";
/// The manager footer drawn while it owns the key stream.
const MANAGER: &str = "enter open · x retire · p place · s reconcile · ctrl+n new · esc close";
/// The manager's header while the owned document has not been read yet:
/// coverage is unknown, so a review could race the doc fetch.
const ATTEMPTS_UNKNOWN: &str = "Attempts unavailable";
/// The manager's New row; the opt-in binding paints it.
const NEW_ROW: &str = "+ New session";
/// The form's own hint line — only the creation form draws it.
const FORM: &str = "Tab field · ←/→ choice";
/// The review card's title and its single submit control.
const REVIEW: &str = "Create one shell?";
const CREATE: &str = "y create";
/// The submit's outcomes, as `session_manager.rs` titles them; only `READY`
/// passes this happy-path smoke.
const READY: &str = "Session ready";
const OUTCOMES: [&str; 8] = [
    READY,
    "Session exists; placement unconfirmed",
    "Session disposition pending",
    "Session disposition unknown",
    "Session denied",
    "Session failed",
    "Session creation unavailable",
    "Action failed",
];

/// Open the manager with the scratch-opted binding.
const OPEN_MANAGER: &[u8] = b"\x02m";
/// The reviewed-new-shell entry: documented as `Ctrl+N`, no row selection.
const NEW_SESSION: &[u8] = b"\x0e";
/// Form → review.
const REVIEW_FORM: &[u8] = b"\r";
/// Cancel before submission.
const BACK: &[u8] = b"\x1b";
/// The one explicit `y` that submits a reviewed shell.
const CONFIRM: &[u8] = b"y";
/// The doc name the app's owned layout lives under (`session_rpc`).
const LAYOUT_DOC: &str = "hc-tui";
/// The ledger's `placed` stage word (`Stage` is `serde(rename_all =
/// "lowercase")`) — committed layout evidence, not an attach.
const PLACED: &str = "placed";

/// `$XDG_CONFIG_HOME/herdr/config.toml` under the fixture's own root.
fn write_opt_in(scratch: &ScratchCore) {
    let dir = scratch.root.join("config/herdr");
    fs::create_dir_all(&dir).expect("create scratch herdr config dir");
    fs::write(dir.join("config.toml"), CONFIG).expect("write scratch herdr config");
}

/// Every terminal record, finished ones included: a shell that existed even
/// briefly is not missed by the live-only default.
async fn records(client: &Client) -> Vec<hc_proto::terminal::Terminal> {
    let mut terminals = client
        .terminal_list(ListParams {
            all: true,
            ..ListParams::default()
        })
        .await
        .expect("terminal.list")
        .terminals;
    // The fixture's list order is not part of the contract; sort so an
    // equality below means "the same set", never the same order.
    terminals.sort_by(|a, b| a.address.cmp(&b.address));
    terminals
}

/// Live terminals carrying `label = value`.
async fn labelled(client: &Client, label: &str, value: &str) -> Vec<hc_proto::terminal::Terminal> {
    let mut terminals = client
        .terminal_list(ListParams {
            labels: BTreeMap::from([(label.to_owned(), value.to_owned())]),
            ..ListParams::default()
        })
        .await
        .expect("terminal.list")
        .terminals;
    terminals.sort_by(|a, b| a.address.cmp(&b.address));
    terminals
}

/// `until_screen` over the rendered text, so every predicate here reads the
/// same `String` the assertions below do.
async fn until_text(tui: &Tui, vt: &mut Vt, pred: impl Fn(&str) -> bool, what: &str) {
    until_screen(tui, vt, |v| pred(&screen(v)), what).await;
}

/// The owned layout document as Core holds it now — read straight from the
/// core, not from the TUI's cached copy.
async fn layout_document(client: &Client) -> Document {
    read_layout_document(client).await.0
}

async fn read_layout_document(client: &Client) -> (Document, u64) {
    let stored = client
        .doc_get(DocGetParams {
            name: LAYOUT_DOC.into(),
            on: None,
        })
        .await
        .expect("doc.get hc-tui");
    (
        Document::decode(stored.value).expect("the owned layout document decodes"),
        stored.version,
    )
}

/// `<label>: "<value>"` as the card draws it inside its bordered frame: the
/// frame glyph and indent precede the label, and more chrome can follow the
/// closing quote, so only the quoted span is returned — and only from a row
/// where that label stands alone, never one spelled inside another value.
fn quoted_field<'a>(screen: &'a str, label: &str) -> Option<&'a str> {
    let prefix = format!("{label}: ");
    for line in screen.lines() {
        let Some(at) = line.find(&prefix) else {
            continue;
        };
        if line[..at].ends_with(char::is_alphanumeric) {
            continue;
        }
        let rest = line[at + prefix.len()..].strip_prefix('"')?;
        return rest.find('"').map(|end| &rest[..end]);
    }
    None
}

/// Open the manager and wait until its attempt ledger is readable: the
/// footer paints immediately, so only the header proves the owned document
/// arrived and a review cannot race its fetch.
async fn open_ready_manager(tui: &Tui, vt: &mut Vt) {
    tui.type_keys(OPEN_MANAGER);
    until_text(
        tui,
        vt,
        |s| s.contains(MANAGER) && !s.contains(ATTEMPTS_UNKNOWN),
        "session manager with a readable attempt ledger",
    )
    .await;
    let now = screen(vt);
    assert!(
        now.contains(NEW_ROW),
        "the manager does not offer a new session during its opt-in binding;\n{now}"
    );
}

/// Open the form from the visible manager and confirm the read-only review.
async fn review_shell(tui: &Tui, vt: &mut Vt, what: &str) {
    tui.type_keys(NEW_SESSION);
    until_text(tui, vt, |s| s.contains(FORM), what).await;
    tui.type_keys(REVIEW_FORM);
    until_text(
        tui,
        vt,
        |s| s.contains(REVIEW) && s.contains(CREATE),
        "review card and `y create`",
    )
    .await;
}

/// README-style assertion text for the create's exact facts.
fn identity(term: &hc_proto::terminal::Terminal) -> (&str, u64, Option<u32>) {
    (term.address.as_str(), term.created_ms, term.pid)
}

#[tokio::test]
#[ignore = "needs HC_TUI_TEST_CORE: a real pinned herdr-core binary"]
async fn session_manager_shell_create() {
    let scratch = ScratchCore::spawn().await;
    write_opt_in(&scratch);
    let client = connect(&scratch).await;

    // Runtime preconditions from the real fixture, asserted rather than
    // assumed: the reviewed-shell path needs `terminal.run`, the owned
    // document CAS, the label scan and the readback, and the review needs
    // a non-empty broker identity.
    let broker_id = client.core().id.clone();
    assert!(
        !broker_id.is_empty(),
        "the scratch core must name itself (`hello.core.id`)"
    );
    for required in [
        method::TERMINAL_RUN,
        method::DOC_GET,
        method::DOC_SET,
        method::TERMINAL_GET,
        method::TERMINAL_LIST,
    ] {
        assert!(
            client.capabilities().has_method(required),
            "the pinned core must offer {required}"
        );
    }

    let mut tui = spawn_tui(&scratch);
    let mut vt = Vt::new(COLS, ROWS, 4096);
    // Warm screen: normal chrome, so the opt-in file parsed instead of
    // reporting a config diagnostic.
    until_text(&tui, &mut vt, |s| s.contains("agents"), "initial UI render").await;

    // The scratch core starts empty, so the review has no placement anchor
    // and reviews the shell as its own new workspace — the one placement
    // that needs no focused terminal.
    assert!(
        records(&client).await.is_empty() && layout_document(&client).await == Document::default(),
        "the scratch core starts empty, with no owned layout"
    );

    // 1. Manager → form → review → cancel: nothing is sent, and the
    // manager comes back.
    open_ready_manager(&tui, &mut vt).await;
    review_shell(&tui, &mut vt, "creation form").await;
    tui.type_keys(BACK);
    until_text(
        &tui,
        &mut vt,
        |s| s.contains(MANAGER),
        "manager after cancel",
    )
    .await;
    assert!(
        records(&client).await.is_empty() && layout_document(&client).await == Document::default(),
        "cancelling a review launched a terminal or wrote the owned layout"
    );

    // 2. Review again from the restored manager: the card names the connected
    // Core, uses its default directory, and places a new workspace without
    // inferring an anchor from a terminal that does not exist.
    review_shell(&tui, &mut vt, "second creation form").await;
    let card = screen(&vt);
    assert_eq!(
        (
            quoted_field(&card, "Core"),
            quoted_field(&card, "Directory"),
            quoted_field(&card, "Placement"),
            quoted_field(&card, "Current pane"),
        ),
        (
            Some(broker_id.as_str()),
            Some("Core default"),
            Some("New workspace"),
            None
        ),
        "the unanchored review card is not the reviewed shell;\n{card}"
    );

    // 3. Submit exactly once. An open review accepts only `y`, so no other
    // key can start work, and nothing here retries the key.
    tui.type_keys(CONFIRM);
    tui.pump(&mut vt);
    until_text(
        &tui,
        &mut vt,
        |s| OUTCOMES.iter().any(|title| s.contains(*title)),
        "the submit's own notice",
    )
    .await;
    let outcome = screen(&vt);
    assert!(
        outcome.contains(READY),
        "expected a placed shell;\n{outcome}"
    );

    // 4. One creation, never two: a resent submit, a retry or a recovery
    // would leave a second record or a second incarnation.
    let after = records(&client).await;
    assert_eq!(
        after.len(),
        1,
        "one confirmed review must leave exactly one terminal; got {:?}",
        after.iter().map(&identity).collect::<Vec<_>>()
    );
    let created = &after[0];
    assert_eq!(
        (created.state.as_str(), created.created_ms > 0),
        ("live", true),
        "the one record is not a live program with a completed created_ms: {created:?}"
    );
    let request = created
        .labels
        .get(session::WORKFLOW_LABEL)
        .expect("the created terminal carries no workflow label")
        .clone();
    assert!(
        !request.is_empty(),
        "the workflow label holds an empty request id"
    );
    // The label scan agrees with the record: exactly one live incarnation.
    let tagged = labelled(&client, session::WORKFLOW_LABEL, &request).await;
    assert_eq!(
        tagged.iter().map(&identity).collect::<Vec<_>>(),
        vec![identity(created)],
        "one request must label exactly one live terminal"
    );
    // `terminal.get` agrees with `terminal.list` on address, creation stamp
    // and pid — the exact incarnation.
    let record = client
        .terminal_get(TerminalParams {
            terminal: created.address.clone(),
            caller: None,
        })
        .await
        .expect("terminal.get");
    assert_eq!(
        identity(&record),
        identity(created),
        "terminal.get and terminal.list disagree on the created identity"
    );

    // 5. Placement proves a structural change, not a focus or size claim.
    assert!(
        outcome.contains(&created.address),
        "the ready notice does not name {};\n{outcome}",
        created.address
    );
    let (document, version) = read_layout_document(&client).await;
    let entry = &document.extra[session::LEDGER][&request];
    assert_eq!(entry["stage"], PLACED);
    let placement: session::Placement = serde_json::from_value(entry["placement"].clone())
        .expect("the ledger records the reviewed destination");
    let receipt = placement.receipt.as_ref().expect("the committed receipt");
    assert_eq!(
        (receipt.address.as_str(), receipt.created_ms, receipt.pid),
        identity(created),
        "the receipt must name this exact terminal incarnation"
    );
    assert_eq!(
        receipt.version, version,
        "the receipt names the placement CAS"
    );
    let placed = document.tabs[&placement.tab]
        .root
        .as_ref()
        .expect("the reviewed tab root");
    assert_eq!(placed.terminals(), [created.address.as_str()]);
    assert_eq!(
        document.tabs.len(),
        1,
        "the scratch layout has only the reviewed tab"
    );
    let adoption = &document.adoptions[&placement.space];
    assert_eq!(created.labels.get("herdr.space"), Some(&adoption.space));
    assert_eq!(
        created.labels.get("herdr.tab"),
        adoption.tabs.get(&placement.tab)
    );
    // A placement never publishes focus or an active tab: the document's
    // `focus` and `active` maps are exactly the seeded empty ones. (The
    // structural edit is `Change::NewTab`; its own `apply` leaves both
    // untouched, so this fixture asserts exactly that.)
    assert!(
        document.focus.is_none() && document.active.is_empty(),
        "placing the reviewed shell published focus or an active tab;\n{document:?}"
    );

    // 6. Detach: clean exit, restored modes, the created shell untouched.
    detach(&mut tui).await;
    let surviving = client
        .terminal_get(TerminalParams {
            terminal: created.address.clone(),
            caller: None,
        })
        .await
        .expect("terminal.get after detach");
    assert_eq!(
        (surviving.state.as_str(), identity(&surviving)),
        ("live", identity(created)),
        "detach did not leave the created shell live on its own incarnation: {surviving:?}"
    );
    let remaining = records(&client).await;
    assert_eq!(
        remaining
            .iter()
            .map(|t| (t.state.as_str(), identity(t).0, identity(t).1))
            .collect::<Vec<_>>(),
        vec![("live", created.address.as_str(), created.created_ms)],
        "detach started, ended or duplicated a terminal"
    );

    drop(client);
    drop(tui);
    scratch.finish().expect("scratch teardown");
}
