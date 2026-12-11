//! Session manager on the real core: one explicitly reviewed shell, created
//! once, cancelled before its first submit, and detached without ending it.
//!
//! Opted in through the scratch XDG config (`herdr/config.toml`), never a
//! default: `session_manager` has no built-in binding. The default `hc-tui`
//! smoke never reads this file. Identity is Core's own — the reviewed
//! request's workflow label, resolved through `terminal.list` to one exact
//! address and `created_ms`.
//!
//! Covered: manager → form → review → Esc cancel with no launch (checked
//! against the all-record list, so a short-lived shell cannot be missed);
//! reopen → review → one `y` submit; exactly one new terminal carrying the
//! request label; the review card drawing the connected core id; synthetic
//! input typed at the TUI landing in exactly that incarnation; a clean
//! detach that leaves the created shell live on the same incarnation.
//!
//! Not claimed: an exact guarded reattach. The current protocol has no
//! expected-incarnation fence on `terminal.attach`, so the created shell is
//! only observed through Core's records here.

use super::*;

use std::fs;

use hc_proto::method;
use hc_proto::terminal::TerminalParams;
use hc_tui::operations::session;

/// The opt-in binding written under the fixture's own XDG config root.
/// `prefix+m` is unbound by default (the documented example).
const CONFIG: &str = "[keys]\nsession_manager = \"prefix+m\"\n";
/// The manager footer drawn while it owns the key stream.
const MANAGER: &str = "select · / search · enter inspect · ctrl+n new · esc close";
/// The manager's header while the owned document has not been read yet:
/// coverage is unknown, so a review could race the doc fetch.
const ATTEMPTS_UNKNOWN: &str = "Attempts unavailable";
/// The form's own hint line — only the creation form draws it.
const FORM: &str = "Tab field · ←/→ choice";
/// The review card's title and its single submit control.
const REVIEW: &str = "Create one shell?";
const CREATE: &str = "y create";

/// Open the manager with the scratch-opted binding.
const OPEN_MANAGER: &[u8] = b"\x02m";
/// Step onto the manager's first row (`+ New session`) and open it. The
/// manager starts with no selection, so one `j` selects that row.
const NEW_SESSION: &[u8] = b"j\r";
/// Form → review.
const REVIEW_FORM: &[u8] = b"\r";
/// Cancel before submission.
const BACK: &[u8] = b"\x1b";
/// The one explicit `y` that submits a reviewed shell.
const CONFIRM: &[u8] = b"y";

/// `$XDG_CONFIG_HOME/herdr/config.toml` under the fixture's own root.
fn write_opt_in(scratch: &ScratchCore) {
    let dir = scratch.root.join("config/herdr");
    fs::create_dir_all(&dir).expect("create scratch herdr config dir");
    fs::write(dir.join("config.toml"), CONFIG).expect("write scratch herdr config");
    assert!(
        dir.join("config.toml").is_file(),
        "the opt-in config was not written where hc-tui reads it"
    );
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
        .expect("terminal.list all")
        .terminals;
    terminals.sort_by(|a, b| a.address.cmp(&b.address));
    terminals
}

/// Live terminals carrying `label = value`.
async fn labelled(client: &Client, label: &str, value: &str) -> Vec<hc_proto::terminal::Terminal> {
    let mut terminals = client
        .terminal_list(ListParams {
            all: false,
            labels: BTreeMap::from([(label.to_owned(), value.to_owned())]),
        })
        .await
        .expect("terminal.list by label")
        .terminals;
    terminals.sort_by(|a, b| a.address.cmp(&b.address));
    terminals
}

/// Pump until `pred` holds on the emulated screen — always bounded.
async fn until_text(tui: &Tui, vt: &mut Vt, pred: impl Fn(&str) -> bool, what: &str) {
    until_screen(tui, vt, |v| pred(&screen(v)), what).await;
}

/// `<label>: "<value>"`: every session card field is drawn with `{:?}`.
fn quoted_field<'a>(screen: &'a str, label: &str) -> Option<&'a str> {
    let prefix = format!("{label}: ");
    let line = screen
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with(&prefix))?;
    line[prefix.len()..]
        .trim()
        .strip_prefix('"')?
        .strip_suffix('"')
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
        now.contains("+ New session"),
        "the manager does not offer a new session during its opt-in binding;\n{now}"
    );
}

#[tokio::test]
#[ignore = "needs HC_TUI_TEST_CORE: a real pinned herdr-core binary"]
async fn session_manager_shell_create() {
    let scratch = ScratchCore::spawn().await;
    write_opt_in(&scratch);
    let client = connect(&scratch).await;

    // Preconditions from the real fixture, asserted rather than assumed:
    // the reviewed-shell path needs `terminal.run` and the owned document
    // CAS, and the review needs a non-empty broker identity.
    let broker_id = client.core().id.clone();
    assert!(
        !broker_id.is_empty(),
        "the scratch core must name itself (`hello.core.id`)"
    );
    for required in [method::TERMINAL_RUN, method::DOC_GET, method::DOC_SET] {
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

    // The scratch core starts with no terminals: the review has no
    // placement anchor, so the shell is reviewed as its own new
    // workspace — the one placement that needs no focused terminal.
    assert!(
        records(&client).await.is_empty(),
        "the scratch core starts empty"
    );

    // 1. Manager → form → review → cancel: nothing is sent, and the
    // manager comes back.
    open_ready_manager(&tui, &mut vt).await;
    tui.type_keys(NEW_SESSION);
    until_text(&tui, &mut vt, |s| s.contains(FORM), "creation form").await;
    tui.type_keys(REVIEW_FORM);
    until_text(&tui, &mut vt, |s| s.contains(REVIEW), "review card").await;
    tui.type_keys(BACK);
    until_text(
        &tui,
        &mut vt,
        |s| s.contains(MANAGER),
        "manager after cancel",
    )
    .await;
    assert!(
        records(&client).await.is_empty(),
        "cancelling a review launched a terminal, even a short-lived one"
    );

    // 2. Reopen and review again: the card names the connected core and
    // has drawn its single submit.
    open_ready_manager(&tui, &mut vt).await;
    tui.type_keys(NEW_SESSION);
    until_text(&tui, &mut vt, |s| s.contains(FORM), "second creation form").await;
    tui.type_keys(REVIEW_FORM);
    until_text(
        &tui,
        &mut vt,
        |s| s.contains(REVIEW) && s.contains(CREATE),
        "review card and `y create`",
    )
    .await;
    let card = screen(&vt);
    assert_eq!(
        quoted_field(&card, "Core"),
        Some(broker_id.as_str()),
        "the review does not name the connected core;\n{card}"
    );
    assert!(
        quoted_field(&card, "Current pane").is_none(),
        "a review without a focused terminal invented an anchor;\n{card}"
    );
    assert_eq!(
        quoted_field(&card, "Directory"),
        Some("Core default"),
        "an unanchored review must leave the directory to Core;\n{card}"
    );
    assert_eq!(
        quoted_field(&card, "Placement"),
        Some("New workspace"),
        "without an anchor the review must place a new workspace;\n{card}"
    );

    // 3. The one explicit confirm — never retried.
    tui.type_keys(CONFIRM);
    until_text(
        &tui,
        &mut vt,
        |s| s.contains("Session ready"),
        "session notice",
    )
    .await;
    let notice = screen(&vt);
    assert!(
        !notice.contains(REVIEW),
        "the review stayed on screen after a confirmed submit;\n{notice}"
    );

    // Exactly one terminal record, live and carrying this request's label.
    let after = records(&client).await;
    assert_eq!(
        after.len(),
        1,
        "one review must leave exactly one terminal; got {:?}",
        after.iter().map(|t| &t.address).collect::<Vec<_>>()
    );
    let terminal = &after[0];
    assert_eq!(terminal.state, "live", "the created shell is not live");
    assert!(
        terminal.created_ms > 0,
        "the created terminal carries no completed created_ms"
    );
    let request = terminal
        .labels
        .get(session::WORKFLOW_LABEL)
        .expect("the created terminal carries no workflow label")
        .clone();
    assert!(
        !request.is_empty(),
        "the workflow label holds an empty request id"
    );
    let tagged = labelled(&client, session::WORKFLOW_LABEL, &request).await;
    assert_eq!(
        tagged
            .iter()
            .map(|t| (t.address.as_str(), t.created_ms))
            .collect::<Vec<_>>(),
        vec![(terminal.address.as_str(), terminal.created_ms)],
        "one request must label exactly one live terminal"
    );
    let record = client
        .terminal_get(TerminalParams {
            terminal: terminal.address.clone(),
            caller: None,
        })
        .await
        .expect("terminal.get");
    assert_eq!(
        (record.address.as_str(), record.created_ms, record.pid),
        (terminal.address.as_str(), terminal.created_ms, terminal.pid),
        "terminal.get and terminal.list disagree on the created identity"
    );

    // 4. The created shell is the incarnation the focused pane attached to:
    // the only terminal that can receive what this TUI types. The harness
    // retypes while a typing attach may still be opening, so this settles
    // rather than races; a wrong pane would keep the marker out of this
    // record for the whole bounded window.
    let address = record.address.clone();
    let landed = type_until_read(
        &tui,
        &mut vt,
        &client,
        &[address.as_str()],
        b"echo SESS1\r",
        "SESS1",
    )
    .await;
    assert_eq!(
        landed, address,
        "the TUI's input did not reach the created incarnation"
    );
    until_text(
        &tui,
        &mut vt,
        |s| s.contains("SESS1"),
        "typed marker in the focused pane",
    )
    .await;
    let shown = client
        .terminal_get(TerminalParams {
            terminal: address.clone(),
            caller: None,
        })
        .await
        .expect("terminal.get after typing");
    assert_eq!(
        (shown.address.as_str(), shown.created_ms, shown.pid),
        (record.address.as_str(), record.created_ms, record.pid),
        "typing reached a different incarnation than the reviewed one"
    );

    // 5. Detach: clean exit, restored modes, the created shell untouched.
    detach(&mut tui).await;
    let surviving = client
        .terminal_get(TerminalParams {
            terminal: record.address.clone(),
            caller: None,
        })
        .await
        .expect("terminal.get after detach");
    assert_eq!(
        (
            surviving.address.as_str(),
            surviving.created_ms,
            surviving.state.as_str(),
            surviving.pid
        ),
        (
            record.address.as_str(),
            record.created_ms,
            "live",
            record.pid
        ),
        "detach did not leave the created shell live on its own incarnation"
    );
    let remaining = records(&client).await;
    assert_eq!(
        remaining
            .iter()
            .map(|t| (t.address.as_str(), t.created_ms, t.state.as_str()))
            .collect::<Vec<_>>(),
        vec![(record.address.as_str(), record.created_ms, "live")],
        "detach started, ended or duplicated a terminal"
    );

    drop(client);
    drop(tui);
    scratch.finish().expect("scratch teardown");
}
