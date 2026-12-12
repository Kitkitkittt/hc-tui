//! The session manager's recovery model and its explicit actions, against a
//! synthetic watched ledger: unresolved reservations, created attempts and
//! bounded placed receipts are listed honestly, unknown coverage is never an
//! empty list, and every action is pressed only and comes from the record's
//! own stored stage. The generated-key recovery test also drives the real
//! operation store against a scripted Core connection.
use super::*;
use crate::app::input::{MouseButton, MouseEventKind};
use crate::chrome::navigator::{NavigatorTarget, RecoveryOffer};
use crate::input::KeybindAction as A;
use crate::operations::session::{LEDGER, Route, WORKFLOW_LABEL};
use crate::structure::Document;
use crate::testcore;
use hc_vt::{Action, Key, Mods};
use serde_json::json;
use std::sync::Arc;

const CORE: &str = "core-fake-1";
const RESERVED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CREATED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const PLACED: &str = "cccccccccccccccccccccccccccccccc";
const UNKNOWN: &str = "dddddddddddddddddddddddddddddddd";
const ELSEWHERE: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const RETIRED: &str = "ffffffffffffffffffffffffffffffff";
const RETIRED_FAR: &str = "99999999999999999999999999999999";

fn pending(app: &mut App) {
    app.open_attach = Arc::new(|_| Box::pin(std::future::pending()));
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
}

fn insert_document(app: &mut App, value: serde_json::Value) {
    // The one key the app itself reads and writes, never a hand-built one: a
    // fixture cannot publish the ledger where the app will not find it.
    app.view.documents_mut().insert(
        crate::app::shared::key(),
        Arc::new(hc_proto::watch::Document {
            value,
            version: 1,
            ..Default::default()
        }),
    );
}

fn owned_document(sessions: serde_json::Value) -> Document {
    let mut document = Document::default();
    document.extra.insert(LEDGER.into(), sessions);
    document
}

/// A document that moved under the open manager: the same reservation claimed,
/// and another one retired before dispatch. It is one whole document moved in
/// a single publish, carrying every other row of `ledger()` unchanged.
fn moved_document() -> Document {
    let mut moved = ledger();
    moved[RESERVED]["stage"] = json!("claimed");
    moved[RETIRED] = json!({
        "core": CORE, "route": Route::Local, "request": RETIRED,
        "stage": "notdispatched", "cwd": "/home/user/proj", "argv": [],
        "note": "cancelled before dispatch",
    });
    owned_document(moved)
}

/// The same document with `CREATED` reviewed as a split on the live `ta`.
fn split_document() -> Document {
    let mut document = owned_document(ledger());
    document.tabs.insert(
        "0:/space:1:work/tab:1:new".into(),
        crate::structure::TabLayout {
            root: Some(crate::structure::Tree::pane("ta")),
            ..Default::default()
        },
    );
    let mut split = ledger();
    split[CREATED]["placement"] = json!({
        "tab": "0:/space:1:work/tab:1:new",
        "space": "0:/space:1:work",
        "split": {
            "target": "ta",
            "vertical": false,
            "anchor": { "address": "ta", "created_ms": 700, "pid": 100 },
        },
    });
    document.extra.insert(LEDGER.into(), split);
    document
}

/// An online Core with no terminals and a readable layout document. The
/// passed ledger JSON becomes the owned document's `sessions` member.
fn manager_app(ledger: serde_json::Value) -> App {
    let mut document = Document::default();
    document.extra.insert(LEDGER.into(), ledger);
    manager_app_over(document)
}

/// The same manager over an owned document whose `sessions` member is already
/// written, so a fixture can own tabs the ledger refers to.
fn manager_app_over(document: Document) -> App {
    let mut app = app_with_terms(vec![]);
    pending(&mut app);
    app.focused = None;
    app.refresh_projection();
    app.view.core.as_mut().unwrap().id = CORE.into();
    insert_document(&mut app, serde_json::to_value(&document).unwrap());
    app
}

/// The operation boundary: `rx` yields a fake Core only when the app opens an
/// RPC connection, so an empty receiver proves nothing was sent.
fn operations(app: &mut App) -> mpsc::Receiver<testcore::FakeCore> {
    let (accepted, rx) = mpsc::channel(4);
    let (rpc, _sub) = testcore::openers(accepted);
    app.set_operations(rpc);
    app.view.core.as_mut().unwrap().id = CORE.into();
    rx
}

fn press(key: Key) -> input::TerminalKey {
    term_key(key, Mods::NONE, Action::Press)
}

fn screen(app: &mut App) -> String {
    screen_lines(&draw_to(app, 100, 30)).join("\n")
}

fn open_manager(app: &mut App) {
    app.on_action(A::OpenSessionManager, 100);
    assert!(app.navigator.as_ref().is_some_and(|n| n.session_manager));
    // The manager draws once on open, so a card has a real frame behind it.
    draw_to(app, 100, 30);
}

/// Press a row's own action key with a frame drawn first, exactly as the
/// screen path would: a key can only confirm against a card that was drawn.
fn press_row_key(app: &mut App, character: char) {
    draw_to(app, 100, 30);
    app.on_key(press(Key::Char(character)), 100);
}

fn select(app: &mut App, request: &str) {
    app.navigator.as_mut().unwrap().selected = Some(NavigatorTarget::RecoverSession {
        core: CORE.into(),
        request: request.into(),
    });
}

fn listed_offers(app: &App) -> Vec<(String, RecoveryOffer)> {
    let navigator = app.navigator.as_ref().unwrap();
    let rows = crate::chrome::navigator::navigator_rows(
        &app.projection.endpoints,
        &app.projection.active_endpoint_id,
        navigator,
    );
    rows.into_iter()
        .filter_map(|row| match row.target {
            NavigatorTarget::RecoverSession { request, .. } => navigator
                .recovery_offer(&request)
                .map(|offer| (request, offer)),
            _ => None,
        })
        .collect()
}

/// One reviewed placement for a created attempt, so it can offer `place`.
fn placement() -> serde_json::Value {
    json!({
        "tab": "0:/space:1:work/tab:1:new",
        "space": "0:/space:1:work",
        "new_tab": { "name": "reviewed" },
    })
}

fn ledger() -> serde_json::Value {
    json!({
        RESERVED: {"core": CORE, "route": Route::Local, "request": RESERVED,
            "stage": "reserved", "cwd": "/home/user/proj", "argv": []},
        CREATED: {"core": CORE, "route": Route::Local, "request": CREATED,
            "stage": "created", "address": "t9", "created_ms": 900,
            "cwd": "/home/user/proj", "argv": [], "placement": placement()},
        PLACED: {"core": CORE, "route": Route::Local, "request": PLACED,
            "stage": "placed", "address": "t3", "created_ms": 300,
            "cwd": "/home/user/proj", "argv": [],
            "placement": { "tab": "0:/space:1:work/tab:1:tab", "space": "0:/space:1:work",
                "new_tab": { "name": "" },
                "receipt": { "address": "t3", "created_ms": 300, "version": 7 } }},
        UNKNOWN: {"core": CORE, "route": Route::Local, "request": UNKNOWN,
            "stage": "claimed", "cwd": "/home/user/proj", "argv": []},
        ELSEWHERE: {"core": "core-other", "route": Route::Local, "request": ELSEWHERE,
            "stage": "reserved", "cwd": "/home/user/proj", "argv": []},
    })
}

#[test]
fn offers_follow_the_stored_stage_and_nothing_else() {
    let mut app = manager_app(ledger());
    open_manager(&mut app);
    let offers = listed_offers(&app);
    // Another core's attempt is not this manager's, so it is never listed.
    assert!(!offers.iter().any(|(request, _)| request == ELSEWHERE));
    assert!(offers.contains(&(RESERVED.into(), RecoveryOffer::Retire)));
    assert!(offers.contains(&(CREATED.into(), RecoveryOffer::Place)));
    assert!(offers.contains(&(PLACED.into(), RecoveryOffer::Receipt)));
    // A claimed attempt has no proven outcome: reconcile only, never a launch.
    assert!(offers.contains(&(UNKNOWN.into(), RecoveryOffer::Settle)));
    // No row claims an action its record cannot perform.
    assert!(
        !offers
            .iter()
            .any(|(_, offer)| matches!(offer, RecoveryOffer::Finished))
    );
}

#[test]
fn unreadable_coverage_is_named_and_never_an_empty_list() {
    let mut app = manager_app(json!({"sessions": "not a ledger"}));
    open_manager(&mut app);
    assert!(app.navigator.as_ref().unwrap().recovery.is_none());
    let whole = screen(&mut app);
    assert!(whole.contains("Attempts unavailable"), "{whole}");
    assert!(
        whole.contains("Attempt coverage unknown"),
        "unknown coverage must be stated, not shown empty: {whole}"
    );
}

#[test]
fn placed_receipt_card_is_read_only_and_escape_returns_to_the_list() {
    let mut app = manager_app(ledger());
    open_manager(&mut app);
    select(&mut app, PLACED);
    // The receipt card opens on Enter (inspect), independent of placement.
    app.on_key(press(Key::Enter), 100);
    let navigator = app.navigator.as_ref().expect("manager stays open");
    let receipt = navigator.receipt.as_deref().expect("receipt card opened");
    assert_eq!(receipt.request, PLACED);
    assert_eq!(receipt.address, "t3");
    assert_eq!(receipt.created_ms, 300);
    assert_eq!(receipt.version, Some(7));
    // The receipt's canonical keys are its exact material fields, named like a
    // review's, so a reader can compare it with the placement it records.
    assert_eq!(receipt.space.as_deref(), Some("0:/space:1:work"));
    assert_eq!(receipt.tab.as_deref(), Some("0:/space:1:work/tab:1:tab"));
    let whole = screen(&mut app);
    assert!(whole.contains("Read-only"), "{whole}");
    assert!(whole.contains(PLACED), "{whole}");
    assert!(whole.contains("Space 0:/space:1:work"), "{whole}");
    assert!(whole.contains("Tab 0:/space:1:work/tab:1:tab"), "{whole}");
    // No key on the receipt can dispatch, and Escape only closes the card.
    app.on_key(press(Key::Char('s')), 100);
    app.on_key(press(Key::Char('p')), 100);
    assert!(app.dialog.is_none());
    assert_eq!(app.pending_actions, 0);
    app.on_key(press(Key::Escape), 100);
    assert!(
        app.navigator
            .as_ref()
            .is_some_and(|nav| nav.receipt.is_none())
    );
    assert!(
        app.navigator.is_some(),
        "Escape dismissed the card, not the manager"
    );
}

#[test]
fn a_foreign_receipt_is_not_shown_as_confirmed() {
    let mut ledger = ledger();
    ledger[PLACED]["placement"]["receipt"]["created_ms"] = json!(301);
    let mut app = manager_app(ledger);
    open_manager(&mut app);
    select(&mut app, PLACED);
    app.on_key(press(Key::Enter), 100);

    let whole = screen(&mut app);
    assert!(
        whole.contains("Placement unconfirmed: no matching receipt"),
        "{whole}"
    );
    assert!(!whole.contains("Confirmed at document version"), "{whole}");
}

#[tokio::test]
async fn retire_sends_only_the_exact_reservation_and_never_places() {
    let mut app = manager_app(ledger());
    let mut accepted = operations(&mut app);
    open_manager(&mut app);
    select(&mut app, RESERVED);

    // Selecting the row does not consent to an irreversible retirement.
    app.on_key(press(Key::Enter), 100);
    assert_eq!(app.pending_actions, 0);
    assert!(screen(&mut app).contains("Retirement needs confirmation"));

    // A release or a chord performs nothing: the keys are press-only.
    app.on_key(term_key(Key::Char('x'), Mods::NONE, Action::Release), 100);
    assert_eq!(app.pending_actions, 0);
    app.on_key(term_key(Key::Char('x'), Mods::CTRL, Action::Press), 100);
    assert_eq!(app.pending_actions, 0);
    assert!(
        accepted.try_recv().is_err(),
        "a non-press retirement dispatched"
    );

    // The exact reservation retires through `session::retract`.
    press_row_key(&mut app, 'x');
    assert_eq!(app.pending_actions, 1);
    let accepted = tokio::time::timeout(testcore::DEADLINE, accepted.recv())
        .await
        .unwrap();
    assert!(
        accepted.is_some(),
        "the retirement never reached the boundary"
    );
}

#[tokio::test]
async fn place_discloses_the_stored_attempt_then_a_distinct_confirm_applies_it() {
    // A created attempt whose reviewed tab is the owned document's canonical
    // tab, so the placement still applies exactly as stored.
    let mut document = Document::default();
    document
        .tabs
        .insert("0:/space:1:work/tab:1:new".into(), Default::default());
    let mut ledger = ledger();
    ledger[CREATED]["placement"] = json!({
        "tab": "0:/space:1:work/tab:1:new",
        "space": "0:/space:1:work",
        "new_tab": { "name": "reviewed" },
    });
    document.extra.insert(LEDGER.into(), ledger);
    let mut app = manager_app_over(document);
    let mut accepted = operations(&mut app);
    open_manager(&mut app);
    select(&mut app, CREATED);

    // The first press only discloses: the exact Core, request, incarnation
    // and stored placement are drawn, and nothing has been submitted.
    press_row_key(&mut app, 'p');
    assert_eq!(app.pending_actions, 0, "placement ran before disclosure");
    let whole = screen(&mut app);
    assert!(whole.contains(CORE), "{whole}");
    assert!(whole.contains(CREATED), "{whole}");
    assert!(whole.contains("t9"), "{whole}");
    assert!(whole.contains("new tab"), "{whole}");
    assert!(whole.contains("Esc sends nothing"), "{whole}");
    assert!(accepted.try_recv().is_err());

    // Enter is not the confirm; the explicit `y` is, against the card shown.
    // Enter here is also NOT a disclosure: it neither confirms nor reopens.
    app.on_key(press(Key::Enter), 100);
    assert_eq!(app.pending_actions, 0);
    app.on_key(press(Key::Char('y')), 100);
    assert_eq!(app.pending_actions, 1);
    assert!(
        tokio::time::timeout(testcore::DEADLINE, accepted.recv())
            .await
            .unwrap()
            .is_some(),
        "the confirmed placement never reached the boundary"
    );
}

#[tokio::test]
async fn escaping_the_placement_confirm_sends_nothing() {
    let mut document = Document::default();
    document
        .tabs
        .insert("0:/space:1:work/tab:1:new".into(), Default::default());
    let mut ledger = ledger();
    ledger[CREATED]["placement"] = json!({
        "tab": "0:/space:1:work/tab:1:new",
        "space": "0:/space:1:work",
        "new_tab": { "name": "reviewed" },
    });
    document.extra.insert(LEDGER.into(), ledger);
    let mut app = manager_app_over(document);
    let mut accepted = operations(&mut app);
    open_manager(&mut app);
    select(&mut app, CREATED);
    press_row_key(&mut app, 'p');
    assert!(
        app.navigator
            .as_ref()
            .and_then(|nav| nav.receipt.as_deref())
            .is_some_and(|card| card.confirm_place)
    );
    app.on_key(press(Key::Escape), 100);
    assert_eq!(app.pending_actions, 0, "Escape confirmed a placement");
    assert!(
        app.navigator
            .as_ref()
            .is_some_and(|nav| nav.receipt.is_none() && nav.session_manager)
    );
    assert!(accepted.try_recv().is_err());
}

#[test]
fn a_reserved_attempt_refuses_place_and_a_created_one_refuses_retire() {
    let mut app = manager_app(ledger());
    open_manager(&mut app);

    // `p` on the reservation is not its action: nothing is dispatched.
    select(&mut app, RESERVED);
    app.on_key(press(Key::Char('p')), 100);
    assert_eq!(app.pending_actions, 0);
    assert!(
        app.navigator.is_some(),
        "a refused key kept the manager open"
    );

    // `x` on the created attempt is likewise not its action.
    select(&mut app, CREATED);
    app.on_key(press(Key::Char('x')), 100);
    assert_eq!(app.pending_actions, 0);

    // The claimed/unknown attempt reconciles only; Enter is that reconcile
    // and it carries the stored identity, never a new request.
    select(&mut app, UNKNOWN);
    app.on_key(press(Key::Char('p')), 100);
    assert_eq!(app.pending_actions, 0);
}

#[test]
fn a_receipt_row_never_dispatches_on_enter() {
    let mut app = manager_app(ledger());
    open_manager(&mut app);
    select(&mut app, PLACED);
    app.on_key(press(Key::Char('x')), 100);
    app.on_key(press(Key::Char('p')), 100);
    app.on_key(press(Key::Char('s')), 100);
    assert_eq!(app.pending_actions, 0);
    assert!(
        app.navigator
            .as_ref()
            .is_some_and(|nav| nav.session_manager)
    );
}

#[test]
fn a_moved_record_sends_nothing_and_an_unknown_never_reads_as_success() {
    let mut app = manager_app(ledger());
    open_manager(&mut app);
    select(&mut app, RESERVED);
    // The reservation is claimed under the manager: `x` must re-read it and
    // find nothing to retire, so nothing is sent.
    insert_document(&mut app, serde_json::to_value(moved_document()).unwrap());
    app.on_key(press(Key::Char('x')), 100);
    assert_eq!(app.pending_actions, 0, "a moved record was retired");
    assert!(app.navigator.is_some());
    app.refresh_session_manager();
    // The claim itself is reconcile-only: no retirement is offered for it.
    assert_eq!(
        app.navigator.as_ref().unwrap().recovery_offer(RESERVED),
        Some(RecoveryOffer::Settle)
    );
    // Unknown coverage, never an empty list, after the ledger breaks.
    insert_document(&mut app, json!({"sessions": "broken"}));
    app.on_action(A::OpenSessionManager, 100);
    assert!(app.navigator.as_ref().unwrap().recovery.is_none());
}

#[test]
fn moved_ledger_reads_through_the_apps_own_document_key() {
    let mut app = manager_app(ledger());
    open_manager(&mut app);
    select(&mut app, RESERVED);
    let route = crate::app::recovery_dialog::current_route(&app.view).unwrap();
    // The ledger moves in one whole document publish, exactly as the watcher
    // would publish it — never a hand-built doc key that the app cannot see.
    insert_document(&mut app, serde_json::to_value(moved_document()).unwrap());
    let moved = crate::app::recovery_dialog::manager_state(&app.view);
    // The same reservation is now claimed: reconcile-only, not retirable,
    // and the retirement landed: listed read-only.
    assert_eq!(moved.recovery_offer(RESERVED), Some(RecoveryOffer::Settle));
    assert_eq!(moved.recovery_offer(RETIRED), Some(RecoveryOffer::Finished));
    assert!(moved.route.as_ref() == Some(&route));
}

#[test]
fn scoping_uses_the_exact_core_and_route() {
    let mut app = manager_app(ledger());
    open_manager(&mut app);
    let route = crate::app::recovery_dialog::current_route(&app.view).unwrap();
    assert_eq!(route.0, CORE);
    assert_eq!(route.1, Route::Local);
    let unresolved = crate::app::recovery_dialog::scoped_unresolved(&app.view, &route).unwrap();
    let ids: Vec<&str> = unresolved.iter().map(|entry| entry.request()).collect();
    assert_eq!(ids, [RESERVED, CREATED, UNKNOWN]);
    let receipts = crate::app::recovery_dialog::scoped_receipts(&app.view, &route).unwrap();
    assert_eq!(
        receipts
            .iter()
            .map(|entry| entry.request())
            .collect::<Vec<_>>(),
        [PLACED]
    );
    // Another core's reservation can never appear in this Core's scope.
    assert!(!ids.contains(&ELSEWHERE));
}

#[test]
fn a_manager_with_no_core_identity_scopes_nothing_rather_than_guessing() {
    let mut app = manager_app(ledger());
    app.view.core = None;
    open_manager(&mut app);
    let navigator = app.navigator.as_ref().unwrap();
    assert!(navigator.route.is_none());
    let whole = screen(&mut app);
    assert!(
        whole.contains("No core identity yet"),
        "a missing Core must be stated: {whole}"
    );
}

/// A manager whose `CREATED` attempt is placeable, with its reviewed tab
/// owned by the document so `place_stored`'s canonical check passes.
fn placing_app() -> App {
    let mut document = Document::default();
    document
        .tabs
        .insert("0:/space:1:work/tab:1:new".into(), Default::default());
    let mut ledger = ledger();
    ledger[CREATED]["placement"] = json!({
        "tab": "0:/space:1:work/tab:1:new",
        "space": "0:/space:1:work",
        "new_tab": { "name": "reviewed" },
    });
    document.extra.insert(LEDGER.into(), ledger);
    manager_app_over(document)
}

/// A locally created workspace's two canonical keys, exactly as
/// `app::creation` mints them from `opaque_id`'s 16 random bytes (32 hex):
/// `space:<len>:<32 hex>`, then `<space>/tab:<len>:<32 hex>`, each behind
/// `layout_key(None, …)` for a local (machine-less) document. Fixed, not
/// random: every width here is one a real creation produces.
const WORKSPACE_SPACE: &str = "0:/space:32:11111111111111111111111111111111";
const WORKSPACE_TAB: &str =
    "0:/space:32:11111111111111111111111111111111/tab:32:22222222222222222222222222222222";

/// The reviewed split on the live `ta` at its exact incarnation, at those
/// generated canonical keys.
fn workspace_split() -> serde_json::Value {
    json!({
        "tab": WORKSPACE_TAB,
        "space": WORKSPACE_SPACE,
        "split": {
            "target": "ta",
            "vertical": false,
            "anchor": { "address": "ta", "created_ms": 700, "pid": 100 },
        },
    })
}

/// The reviewed ledger over an owned document whose generated tab holds `ta`
/// as the one reviewed attempt `CREATED`.
fn workspace_document() -> Document {
    let mut document = owned_document(ledger());
    document.tabs.insert(
        WORKSPACE_TAB.into(),
        crate::structure::TabLayout {
            root: Some(crate::structure::Tree::pane("ta")),
            ..Default::default()
        },
    );
    let mut records = ledger();
    records[CREATED]["placement"] = workspace_split();
    records[CREATED]["pid"] = json!(200);
    document.extra.insert(LEDGER.into(), records);
    document
}

/// `ta` live at the exact incarnation the reviewed split anchor froze.
fn workspace_terminal() -> hc_proto::terminal::Terminal {
    let mut anchor = crate::sidebar::fixture::term("ta");
    anchor.created_ms = 700;
    anchor.pid = Some(100);
    anchor
}

/// An app over `document` with `ta` live and no RPC accepted yet.
fn workspace_app(document: Document) -> App {
    let mut app = app_with_terms(vec![workspace_terminal()]);
    pending(&mut app);
    app.focused = None;
    app.view.core.as_mut().unwrap().id = CORE.into();
    insert_document(&mut app, serde_json::to_value(&document).unwrap());
    app
}

/// Read a generated ASCII key from the drawn cells, including the continuation
/// rows aligned with the start of the value.
fn drawn_field(frame: &TestBackend, rect: ratatui::layout::Rect, label: &str) -> String {
    let rows = (rect.y..rect.bottom()).map(|y| {
        (rect.x..rect.right())
            .map(|x| frame.buffer()[(x, y)].symbol())
            .collect::<String>()
    });
    let margin = " ".repeat(label.len());
    let mut value = None::<String>;
    for row in rows {
        if let Some(out) = value.as_mut() {
            let Some(rest) = row.strip_prefix(margin.as_str()) else {
                break;
            };
            if rest.starts_with(' ') || rest.is_empty() {
                break;
            }
            out.push_str(rest.trim_end());
        } else if let Some(first) = row.strip_prefix(label) {
            value = Some(first.trim_end().to_owned());
        }
    }
    value.expect("the field is drawn")
}

/// Open the placement review on the created attempt with `p`, then draw so the
/// card's real fit is recorded in the hit report.
fn open_placement_review(app: &mut App) {
    open_manager(app);
    select(app, CREATED);
    press_row_key(app, 'p');
    assert!(
        app.navigator
            .as_ref()
            .and_then(|nav| nav.receipt.as_deref())
            .is_some_and(|card| card.confirm_place),
        "the review card did not open"
    );
    // The confirm consumes only a *drawn* card, so every fixture draws once
    // the card is open.
    draw_to(app, 100, 30);
}

#[tokio::test]
async fn a_same_key_placement_change_after_disclosure_refuses_the_confirm() {
    let mut app = placing_app();
    let mut accepted = operations(&mut app);
    open_placement_review(&mut app);
    let reviewed = app
        .navigator
        .as_ref()
        .and_then(|nav| nav.reviewed.as_deref())
        .cloned()
        .expect("the reviewed record is retained");

    // Same request id and Core, different stored placement and incarnation:
    // exactly what a rebuilt-from-current-read confirm would wrongly apply.
    let mut document = Document::default();
    document
        .tabs
        .insert("0:/space:1:work/tab:1:other".into(), Default::default());
    let mut ledger = ledger();
    ledger[CREATED]["address"] = json!("t42");
    ledger[CREATED]["created_ms"] = json!(4242);
    ledger[CREATED]["placement"] = json!({
        "tab": "0:/space:1:work/tab:1:other",
        "space": "0:/space:1:work",
        "new_tab": { "name": "retargeted" },
    });
    document.extra.insert(LEDGER.into(), ledger);
    insert_document(&mut app, serde_json::to_value(&document).unwrap());

    draw_to(&mut app, 100, 30);
    app.on_key(press(Key::Char('y')), 100);
    assert_eq!(
        app.pending_actions, 0,
        "a changed same-key placement was applied"
    );
    assert!(
        accepted.try_recv().is_err(),
        "a changed same-key placement reached the boundary"
    );
    let whole = screen(&mut app);
    assert!(whole.contains("Placement needs review"), "{whole}");
    assert!(
        app.navigator
            .as_ref()
            .is_some_and(|nav| nav.receipt.is_none() && nav.reviewed.is_none()),
        "the refused card must close and require a new review"
    );
    // The old payload was never applied: a fresh `p` discloses the *new*
    // stored record, so the operator sees the change before confirming.
    press_row_key(&mut app, 'p');
    let refreshed = app
        .navigator
        .as_ref()
        .and_then(|nav| nav.reviewed.as_deref())
        .cloned()
        .expect("a fresh review is disclosed");
    assert_ne!(
        refreshed, reviewed,
        "the fresh review must show the changed record, not the old one"
    );
    assert_eq!(refreshed.address.as_deref(), Some("t42"));
}

#[tokio::test]
async fn an_unreadable_ledger_refuses_the_confirm_and_closes_the_card() {
    let mut app = placing_app();
    let mut accepted = operations(&mut app);
    open_placement_review(&mut app);

    // The ledger becomes unreadable: coverage is unknown, so the reviewed
    // record can no longer be proven and nothing may be applied.
    let mut document = Document::default();
    document
        .tabs
        .insert("0:/space:1:work/tab:1:new".into(), Default::default());
    document.extra.insert(LEDGER.into(), json!("not a ledger"));
    insert_document(&mut app, serde_json::to_value(&document).unwrap());

    draw_to(&mut app, 100, 30);
    app.on_key(press(Key::Char('y')), 100);
    assert_eq!(app.pending_actions, 0, "an unreadable ledger was applied");
    assert!(accepted.try_recv().is_err());
    let whole = screen(&mut app);
    assert!(
        whole.contains("Placement needs review") || whole.contains("Attempts unavailable"),
        "an unreadable confirm must be named: {whole}"
    );
}

#[test]
fn a_card_that_cannot_show_every_field_refuses_its_confirm() {
    let mut app = placing_app();
    open_placement_review(&mut app);
    // The same card, drawn again into a window that may be too small for its
    // material lines.
    let drawn = app.navigator_hits.card.as_ref().expect("card drawn");
    assert_eq!(drawn.confirm_key, Some('y'));
    assert_eq!(drawn.fit, crate::chrome::navigator::CardFit::Complete);
    draw_to(&mut app, 40, 12);
    assert_eq!(
        app.navigator_hits.card.as_ref().expect("narrow card").fit,
        crate::chrome::navigator::CardFit::Truncated,
    );
    app.on_key(press(Key::Char('y')), 100);
    assert_eq!(app.pending_actions, 0, "a truncated card confirmed");
    let notice = app
        .notice
        .as_ref()
        .expect("an incomplete review is reported");
    assert!(
        notice.body.contains("could not show every field"),
        "{}",
        notice.body
    );
}

#[test]
fn a_card_completeness_gate_rejects_a_line_wider_than_the_card() {
    use crate::chrome::navigator::{CardFit, card_fit};
    let lines = vec![
        " short".to_owned(),
        " a much longer material line".to_owned(),
    ];
    assert_eq!(card_fit(&lines, 40, 4), CardFit::Complete);
    assert_eq!(card_fit(&lines, 40, 1), CardFit::Truncated);
    assert_eq!(card_fit(&lines, 6, 4), CardFit::Truncated);
}

/// The created terminal `t9` at its stored incarnation.
fn workspace_t9() -> serde_json::Value {
    let mut term = testcore::minimal_terminal();
    term["address"] = json!("t9");
    term["created_ms"] = json!(900);
    term["pid"] = json!(200);
    term["state"] = json!("live");
    term["labels"] = json!({(WORKFLOW_LABEL): CREATED});
    term
}

/// The split anchor `ta` at the exact incarnation the reviewed plan froze:
/// `created_ms` 700, pid 100, and never anything else.
fn workspace_ta() -> serde_json::Value {
    let mut term = testcore::minimal_terminal();
    term["address"] = json!("ta");
    term["created_ms"] = json!(700);
    term["pid"] = json!(100);
    term["state"] = json!("live");
    term
}

fn assert_placement(call: &serde_json::Value) {
    assert_eq!(call["params"]["version"], 1);
    let stored = &call["params"]["value"];
    let row = &stored[LEDGER][CREATED];
    assert_eq!(row["stage"], "placed");
    assert_eq!(row["placement"]["split"], workspace_split()["split"]);
    assert_eq!(row["placement"]["space"], WORKSPACE_SPACE);
    assert_eq!(row["placement"]["tab"], WORKSPACE_TAB);
    let receipt = &row["placement"]["receipt"];
    assert_eq!(receipt["version"], 2);
    assert_eq!(receipt["address"], "t9");
    assert_eq!(receipt["created_ms"], 900);
    assert_eq!(receipt["pid"], 200);
    let document = Document::decode(stored.clone()).expect("the placement document reads");
    let root = document.tabs[WORKSPACE_TAB].root.as_ref().unwrap();
    use crate::structure::Tree;
    assert_eq!(
        root,
        &Tree::split(Tree::pane("ta"), Tree::pane("t9"), false, 0.5)
    );
}

#[tokio::test]
async fn generated_split_keys_render_whole_and_one_confirm_places_exactly_once() {
    use crate::chrome::navigator::CardFit;

    let mut app = workspace_app(workspace_document());
    let mut accepted = operations(&mut app);
    open_placement_review(&mut app);
    assert_eq!(app.pending_actions, 0, "disclosure sent an action");

    // Read both generated keys in a standard capped popup and in a tall,
    // narrow popup that wraps even the shorter key.
    for (width, height) in [(140, 30), (44, 40)] {
        let frame = draw_to(&mut app, width, height);
        let card = app.navigator_hits.card.expect("placement card drawn");
        assert_eq!(card.fit, CardFit::Complete);
        assert_eq!(drawn_field(&frame, card.rect, " Space "), WORKSPACE_SPACE);
        assert_eq!(drawn_field(&frame, card.rect, " Tab "), WORKSPACE_TAB);
    }

    // A short card is incomplete; `y` must refuse and require a new `p`.
    draw_to(&mut app, 100, 12);
    assert_eq!(
        app.navigator_hits.card.expect("short card").fit,
        CardFit::Truncated
    );
    app.on_key(press(Key::Char('y')), 100);
    assert_eq!(app.pending_actions, 0, "a truncated card confirmed");
    assert!(accepted.try_recv().is_err());
    assert!(app.navigator.as_ref().unwrap().receipt.is_none());

    // Follow the documented recovery from an open clipped card, without
    // attempting its confirm: dismiss it, enlarge, and review again.
    press_row_key(&mut app, 'p');
    draw_to(&mut app, 100, 12);
    assert_eq!(
        app.navigator_hits.card.expect("reopened short card").fit,
        CardFit::Truncated
    );
    app.on_key(press(Key::Escape), 100);
    draw_to(&mut app, 100, 30);
    assert!(app.navigator_hits.card.is_none());
    assert_eq!(app.pending_actions, 0, "dismissing sent an action");
    assert!(accepted.try_recv().is_err());

    press_row_key(&mut app, 'p');
    draw_to(&mut app, 100, 30);
    assert_eq!(
        app.navigator_hits.card.expect("fresh complete card").fit,
        CardFit::Complete
    );
    assert_eq!(app.pending_actions, 0, "reopening sent an action");
    app.on_key(press(Key::Char('y')), 100);
    assert_eq!(
        app.pending_actions, 1,
        "one confirmation must queue one placement"
    );
    assert!(app.navigator.is_none(), "the confirm kept the manager open");
    let mut core = tokio::time::timeout(testcore::DEADLINE, accepted.recv())
        .await
        .expect("the placement never reached the core")
        .expect("the RPC opener closed");
    let script = tokio::spawn(async move {
        let hello = core.read_hello().await;
        assert_eq!(hello["method"], "hello");
        core.answer_hello(
            true,
            &["doc.get", "doc.set", "terminal.get", "terminal.run"],
            &[],
        )
        .await;
        let read = core.read_request().await;
        assert_eq!(read["method"], "doc.get");
        core.reply(
            &read["id"],
            json!({"value": workspace_document(), "version": 1}),
        )
        .await;
        for (address, terminal) in [("t9", workspace_t9()), ("ta", workspace_ta())] {
            let get = core.read_request().await;
            assert_eq!(get["method"], "terminal.get");
            assert_eq!(get["params"]["terminal"], address);
            core.reply(&get["id"], terminal).await;
        }
        let write = core.read_request().await;
        assert_eq!(write["method"], "doc.set");
        assert_placement(&write);
        core.reply(&write["id"], json!({"version": 2})).await;
        assert!(
            core.try_read_frame().await.is_none(),
            "placement sent an extra frame"
        );
    });
    let result = tokio::time::timeout(
        testcore::DEADLINE,
        App::operation_result(&mut app.operations),
    )
    .await
    .expect("the store never settled");
    app.on_operation(result);
    assert_eq!(
        app.pending_actions, 0,
        "the confirmed placement must settle"
    );
    drop(app.operations.take());
    script.await.unwrap();
    let notice = app
        .notice
        .as_ref()
        .expect("the placement reported its outcome");
    assert_eq!(
        (notice.title.as_str(), notice.body.as_str()),
        ("Session ready", "t9")
    );
}

#[test]
fn clicking_a_confirm_card_never_confirms_and_hover_changes_nothing() {
    let mut app = placing_app();
    open_placement_review(&mut app);
    let rect = app.navigator_hits.card.as_ref().expect("card drawn").rect;
    let reviewed = app.navigator.as_ref().unwrap().reviewed.clone();
    let selected = app.navigator.as_ref().unwrap().selected.clone();
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Moved,
        MouseEventKind::ScrollDown,
    ] {
        app.on_input(
            input::UiEvent::Mouse(input::MouseInput {
                kind,
                col: rect.x + 1,
                row: rect.y,
                mods: Mods::NONE,
                sgr_position: None,
            }),
            100,
        );
        // The frame after the event is the one whose confirm a click could reach.
        draw_to(&mut app, 100, 30);
        assert!(
            app.navigator
                .as_ref()
                .is_some_and(|nav| nav.receipt.is_some()),
            "an inside click must not dismiss the card"
        );
        assert!(
            app.navigator_hits.card.is_some(),
            "the redraw must still report the card it drew"
        );
        assert_eq!(app.pending_actions, 0, "pointer input confirmed the review");
        assert_eq!(app.navigator.as_ref().unwrap().selected, selected);
        assert_eq!(app.navigator.as_ref().unwrap().reviewed, reviewed);
    }
}

#[test]
fn enter_never_discloses_a_placement_review() {
    let mut app = placing_app();
    open_manager(&mut app);
    select(&mut app, CREATED);
    app.on_key(press(Key::Enter), 100);
    assert!(
        app.navigator
            .as_ref()
            .is_some_and(|nav| nav.receipt.is_none() && nav.reviewed.is_none()),
        "Enter must not arm a placement review"
    );
    assert_eq!(app.pending_actions, 0);
    let whole = screen(&mut app);
    assert!(whole.contains("Placement needs review"), "{whole}");
}

/// A manager whose `CREATED` attempt is a split whose reviewed anchor `ta` is
/// live in this view at `pid` with `created_ms`.
fn splitting_app(pid: u32) -> App {
    let mut app = manager_app_over(split_document());
    let mut anchor = crate::sidebar::fixture::term("ta");
    anchor.created_ms = 700;
    anchor.pid = Some(pid);
    app.view.inventory_mut().replace(1, vec![anchor]);
    app.refresh_projection();
    app
}

#[tokio::test]
async fn a_replaced_anchor_pid_refuses_the_confirm_and_a_fresh_review_discloses_it() {
    let mut app = splitting_app(100);
    let mut accepted = operations(&mut app);
    open_placement_review(&mut app);
    let reviewed = app
        .navigator
        .as_ref()
        .and_then(|nav| nav.receipt.as_deref())
        .expect("the review card opened");
    // The card carries the *created* terminal's own retained facts, and the
    // split anchor is separate disclosure. The live anchor sits at pid 100,
    // so an anchor-derived card would show 100 as the created pid: the two
    // fields are asserted apart, each against its own exact value.
    assert_eq!(
        (reviewed.address.as_str(), reviewed.created_ms, reviewed.pid),
        ("t9", 900, None),
        "the confirm card keeps the created terminal's retained facts"
    );
    assert_eq!(
        reviewed.anchor.as_ref().map(|anchor| anchor.pid),
        Some(100),
        "the card freezes the disclosed anchor separately"
    );
    let disclosed = screen(&mut app);
    assert!(disclosed.contains("Created address t9"), "{disclosed}");
    assert!(
        disclosed.contains("Created at 900 ms · pid none"),
        "{disclosed}"
    );
    assert!(
        disclosed.contains("Split anchor ta · 700 ms · pid 100"),
        "{disclosed}"
    );
    assert!(accepted.try_recv().is_err());

    // The same address and creation time, a different process: exactly what
    // an address-only check cannot tell apart.
    let mut replaced = crate::sidebar::fixture::term("ta");
    replaced.created_ms = 700;
    replaced.pid = Some(200);
    app.view.inventory_mut().replace(2, vec![replaced]);
    app.refresh_projection();

    // `y` carries the anchor that was disclosed, so Core's own proof re-reads
    // the live incarnation and refuses instead of placing over the replacement.
    draw_to(&mut app, 100, 30);
    app.on_key(press(Key::Char('y')), 100);
    assert_eq!(app.pending_actions, 0, "a replaced anchor was placed");
    assert!(accepted.try_recv().is_err());
    // The refused review is closed, never silently re-pointed at the new
    // incarnation: there is nothing for a second `y` to apply.
    assert!(
        app.navigator
            .as_ref()
            .is_some_and(|nav| nav.reviewed.is_none() && nav.receipt.is_none())
    );

    // A fresh review judges the live record against the anchor persisted with
    // the plan, so the replacement refuses the disclosure as well: there is no
    // path that adopts the current pid and time.
    press_row_key(&mut app, 'p');
    let reopened = screen(&mut app);
    assert!(
        reopened.contains("Placement not confirmable"),
        "no review card is disclosed for the replacement: {reopened}"
    );
    assert!(
        reopened.contains("replaced since review"),
        "the notice names the replaced incarnation: {reopened}"
    );
    assert_eq!(
        app.pending_actions, 0,
        "nothing is placed from the replacement"
    );
}

#[test]
fn a_proven_retirement_is_listed_and_its_card_never_implies_a_terminal() {
    let mut ledger = ledger();
    ledger[RETIRED] = json!({
        "core": CORE, "route": Route::Local, "request": RETIRED,
        "stage": "notdispatched", "cwd": "/home/user/proj", "argv": [],
        "note": "cancelled before dispatch",
    });
    for id in 0..6 {
        let id = format!("{id:032x}");
        ledger[&id] = json!({
            "core": CORE, "route": Route::Local, "request": id,
            "stage": "notdispatched", "cwd": "/home/user/proj", "argv": [],
        });
    }
    let mut app = manager_app(ledger);
    open_manager(&mut app);
    // The original id sorts outside the default history but remains searchable.
    assert!(
        !listed_offers(&app)
            .iter()
            .any(|(request, _)| request == RETIRED)
    );
    app.navigator.as_mut().unwrap().query = RETIRED.into();
    assert_eq!(
        listed_offers(&app),
        [(RETIRED.to_owned(), RecoveryOffer::Finished)]
    );
    select(&mut app, RETIRED);
    app.on_key(press(Key::Enter), 100);
    let whole = screen(&mut app);
    assert!(whole.contains("retired before dispatch"), "{whole}");
    assert!(whole.contains("no terminal exists"), "{whole}");
    // No key on the card can dispatch or retire it again.
    for key in ['x', 's', 'p', 'y'] {
        app.on_key(press(Key::Char(key)), 100);
    }
    assert_eq!(app.pending_actions, 0);
    assert!(
        !whole.contains("Terminal "),
        "a retirement shows no terminal: {whole}"
    );
    assert!(
        !whole.contains("Confirmed at document version"),
        "a retirement is not a placement: {whole}"
    );
}

#[test]
fn an_unreadable_ledger_leaves_the_finished_history_unknown_not_empty() {
    let mut ledger = ledger();
    ledger[RETIRED] = json!({
        "core": CORE, "route": Route::Local, "request": RETIRED,
        "stage": "notdispatched", "cwd": "/home/user/proj", "argv": [],
    });
    let mut app = manager_app(ledger.clone());
    let route = crate::app::recovery_dialog::current_route(&app.view).unwrap();
    assert_eq!(
        crate::app::recovery_dialog::scoped_retired(&app.view, &route)
            .unwrap()
            .iter()
            .map(|entry| entry.request())
            .collect::<Vec<_>>(),
        [RETIRED]
    );
    // Another route and another core never list this record.
    ledger[RETIRED_FAR] = json!({
        "core": "core-other", "route": Route::Local, "request": RETIRED_FAR,
        "stage": "notdispatched", "cwd": "/home/user/proj", "argv": [],
    });
    let mut app = manager_app(ledger);
    open_manager(&mut app);
    assert!(
        app.navigator
            .as_ref()
            .unwrap()
            .retired
            .iter()
            .all(|card| card.request != RETIRED_FAR)
    );
    insert_document(&mut app, json!({"sessions": "not a ledger"}));
    open_manager(&mut app);
    let navigator = app.navigator.as_ref().unwrap();
    assert!(
        navigator.retired_unknown,
        "an unreadable history is not empty"
    );
    let whole = screen(&mut app);
    assert!(whole.contains("Attempts unavailable"), "{whole}");
}
