//! The distinct-launch review card: the backend review is taken once, when
//! the form becomes the card, and every unresolved id it carries is drawn in
//! full, under a plainly distinct label, across pages when the list is long.
//! Confirmation is offered only once every id was actually drawn under the
//! reviewed facts; a changed watch/Core, a moved id set or a card that cannot
//! draw a page whole refuses rather than confirming a subset.
//!
//! Everything runs through `on_action`/`on_key`/`draw_to`; the operation
//! boundary is the RPC opener, so an empty receiver proves nothing reached
//! the Core.
use super::*;
use crate::operations::session::{LEDGER, Route};

fn card_app() -> App {
    empty_online_app()
}

/// The 32-hex request ids the ledger and the backend spell.
const FIRST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECOND: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn unresolved(document: &mut Document, id: &str, core: &str) {
    let mut ledger = document
        .extra
        .remove(LEDGER)
        .unwrap_or_else(|| serde_json::json!({}));
    ledger[id] = serde_json::json!({
        "core": core,
        "route": Route::Local,
        "request": id,
        "stage": "reserved",
        "cwd": "/home/user/proj",
        "argv": [],
    });
    document.extra.insert(LEDGER.into(), ledger);
}

/// Open the manager, Ctrl+N its form, and Enter the review card.
fn open_review(app: &mut App) {
    app.on_action(A::OpenSessionManager, 80);
    app.on_key(term_key(Key::Char('n'), Mods::CTRL, Action::Press), 80);
    screen(app);
    app.on_key(press(Key::Enter), 80);
}

#[tokio::test]
async fn review_card_opens_on_the_backend_review_taken_once() {
    let mut app = card_app();
    let mut accepted = operations(&mut app);

    open_review(&mut app);
    let whole = screen(&mut app);
    assert!(whole.contains("Create one shell?"), "{whole}");
    // No unresolved attempt: the ordinary empty-set confirmation.
    assert!(whole.contains("y create"), "{whole}");
    assert!(!whole.contains("y create distinct"), "{whole}");
    assert!(!whole.contains(FIRST), "{whole}");
    assert_eq!(app.pending_actions, 0);
    assert!(accepted.try_recv().is_err(), "the review reached the Core");

    // Esc declines: nothing is sent and no second review is taken.
    app.on_key(press(Key::Escape), 80);
    assert!(app.dialog.is_none());
    assert!(app.navigator.as_ref().is_some_and(|n| n.session_manager));
    assert_eq!(app.pending_actions, 0);
    assert!(accepted.try_recv().is_err());
}

#[tokio::test]
async fn distinct_card_names_every_unresolved_id_and_submits_that_review() {
    let mut app = card_app();
    let mut ledger = Document::default();
    unresolved(&mut ledger, FIRST, "core-fake-1");
    unresolved(&mut ledger, SECOND, "core-fake-1");
    insert_document(&mut app, ledger);
    let mut accepted = operations(&mut app);

    open_review(&mut app);
    let whole = screen(&mut app);
    // The card is plainly distinct, and every id is drawn in full.
    assert!(whole.contains("Distinct (not a resume)"), "{whole}");
    assert!(whole.contains("Distinct launch"), "{whole}");
    assert!(whole.contains(FIRST), "{whole}");
    assert!(whole.contains(SECOND), "{whole}");
    assert!(whole.contains("y create distinct"), "{whole}");
    assert_eq!(app.pending_actions, 0);

    // Enter and a repeat are not the consent this card asks for.
    app.on_key(press(Key::Enter), 80);
    app.on_key(term_key(Key::Enter, Mods::NONE, Action::Repeat), 80);
    assert_eq!(app.pending_actions, 0);
    assert!(accepted.try_recv().is_err(), "a non-`y` key launched");

    // `y` submits exactly that stored review, so the launch reaches the
    // operation boundary carrying the ids the card showed.
    app.on_key(press(Key::Char('y')), 80);
    assert!(app.dialog.is_none());
    assert_eq!(app.pending_actions, 1, "`y` did not submit the review");
    assert!(
        tokio::time::timeout(testcore::DEADLINE, accepted.recv())
            .await
            .unwrap()
            .is_some(),
        "the stored review never reached the operation boundary"
    );
}

#[tokio::test]
async fn a_publish_with_the_same_ids_submits_the_same_review() {
    let mut app = card_app();
    let mut ledger = Document::default();
    unresolved(&mut ledger, FIRST, "core-fake-1");
    insert_document(&mut app, ledger);
    let mut accepted = operations(&mut app);

    open_review(&mut app);
    assert!(screen(&mut app).contains(FIRST));

    // A publish that leaves the reviewed facts and the exact id set alone
    // does not invalidate consent, and it never regenerates the review: the
    // stored one is submitted unchanged.
    app.view.version += 1;
    app.on_key(press(Key::Char('y')), 80);
    assert!(app.dialog.is_none(), "the reviewed card stayed up");
    assert_eq!(
        app.pending_actions, 1,
        "the stored review was not submitted"
    );
    assert!(
        tokio::time::timeout(testcore::DEADLINE, accepted.recv())
            .await
            .unwrap()
            .is_some(),
        "the stored review never reached the operation boundary"
    );
}

#[tokio::test]
async fn a_moved_id_set_reopens_and_sends_nothing() {
    let mut app = card_app();
    let mut ledger = Document::default();
    unresolved(&mut ledger, FIRST, "core-fake-1");
    insert_document(&mut app, ledger.clone());
    let _accepted = operations(&mut app);

    open_review(&mut app);
    assert!(screen(&mut app).contains(FIRST));

    // A new unresolved attempt appears after the review: the exact set the
    // card showed no longer holds, so `y` fails closed.
    unresolved(&mut ledger, SECOND, "core-fake-1");
    insert_document(&mut app, ledger);
    app.on_key(press(Key::Char('y')), 80);
    assert!(app.dialog.is_none());
    assert_eq!(app.pending_actions, 0, "a widened set was launched");
}

#[tokio::test]
async fn a_changed_target_reopens_and_sends_nothing() {
    let mut app = card_app();
    let mut ledger = Document::default();
    unresolved(&mut ledger, FIRST, "core-fake-1");
    insert_document(&mut app, ledger);
    let _accepted = operations(&mut app);

    open_review(&mut app);
    assert!(screen(&mut app).contains(FIRST));
    // The connected Core changes under the card, so the reviewed target is
    // no longer the current one and nothing may be sent.
    app.view.core.as_mut().unwrap().id = "core-fake-2".into();
    app.on_key(press(Key::Char('y')), 80);
    assert!(app.dialog.is_none());
    assert!(
        app.navigator
            .as_ref()
            .is_some_and(|nav| nav.session_manager)
    );
    assert_eq!(app.pending_actions, 0, "a changed target launched");
}

#[tokio::test]
async fn a_reconnect_to_the_same_core_requires_new_consent() {
    let mut app = card_app();
    let mut ledger = Document::default();
    unresolved(&mut ledger, FIRST, "core-fake-1");
    insert_document(&mut app, ledger);
    let _accepted = operations(&mut app);

    open_review(&mut app);
    assert!(screen(&mut app).contains(FIRST));
    app.view.generation += 1;
    app.on_key(press(Key::Char('y')), 80);
    assert!(app.dialog.is_none());
    assert_eq!(
        app.pending_actions, 0,
        "a stale review launched after reconnect"
    );
}

#[tokio::test]
async fn a_long_distinct_list_pages_until_every_id_was_drawn() {
    let ids: Vec<String> = (0..20u8).map(|i| format!("{i:032x}")).collect();
    let mut app = card_app();
    let mut ledger = Document::default();
    for id in &ids {
        unresolved(&mut ledger, id, "core-fake-1");
    }
    insert_document(&mut app, ledger);
    let mut accepted = operations(&mut app);

    open_review(&mut app);
    let first = screen(&mut app);
    // The list is paged, not truncated: page one is plainly distinct, names
    // its page count and offers no confirmation yet.
    assert!(first.contains("Distinct launch"), "{first}");
    assert!(first.contains("Page 1/"), "{first}");
    assert!(first.contains(&ids[0]), "{first}");
    assert!(!first.contains(&ids[19]), "{first}");
    assert!(!first.contains("y create distinct"), "{first}");
    app.on_key(press(Key::Char('y')), 80);
    assert_eq!(app.pending_actions, 0, "page one confirmed unseen ids");
    assert!(accepted.try_recv().is_err());

    // Every page is turned and read in full; only then may `y` consent.
    let mut seen = first;
    let mut pages = 1;
    while !seen.contains("y create distinct") {
        pages += 1;
        assert!(pages < 40, "paging never confirmed the drawn set: {seen}");
        app.on_key(press(Key::ArrowRight), 80);
        seen = screen(&mut app);
        assert!(seen.contains("Distinct launch"), "{seen}");
    }
    assert!(seen.contains(&ids[19]), "{seen}");
    assert!(seen.contains(&format!("Page {pages}/{pages}")), "{seen}");

    app.on_key(press(Key::Char('y')), 80);
    assert!(app.dialog.is_none());
    assert_eq!(app.pending_actions, 1, "a fully drawn card did not submit");
    assert!(
        tokio::time::timeout(testcore::DEADLINE, accepted.recv())
            .await
            .unwrap()
            .is_some(),
        "the stored review never reached the operation boundary"
    );
}

#[tokio::test]
async fn y_without_its_confirmation_control_is_never_consent() {
    let mut app = card_app();
    let mut ledger = Document::default();
    unresolved(&mut ledger, FIRST, "core-fake-1");
    insert_document(&mut app, ledger);
    let mut accepted = operations(&mut app);

    open_review(&mut app);
    // A `y` before the card ever drew its confirmation is not consent.
    app.on_key(press(Key::Char('y')), 80);
    assert_eq!(app.pending_actions, 0, "an undrawn card confirmed");
    assert!(accepted.try_recv().is_err());

    // Once the card drew its control, the same key submits that review.
    assert!(screen(&mut app).contains("y create distinct"));
    app.on_key(press(Key::Char('y')), 80);
    assert_eq!(app.pending_actions, 1);
    assert!(
        tokio::time::timeout(testcore::DEADLINE, accepted.recv())
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn turning_after_every_page_drawn_needs_the_new_page_drawn() {
    let ids: Vec<String> = (0..20u8).map(|i| format!("{i:032x}")).collect();
    let mut app = card_app();
    let mut ledger = Document::default();
    for id in &ids {
        unresolved(&mut ledger, id, "core-fake-1");
    }
    insert_document(&mut app, ledger);
    let mut accepted = operations(&mut app);

    open_review(&mut app);
    // Read every page until the whole set is drawn and confirmed.
    let mut seen = screen(&mut app);
    let mut pages = 1;
    while !seen.contains("y create distinct") {
        pages += 1;
        assert!(pages < 40, "paging never confirmed the drawn set: {seen}");
        app.on_key(press(Key::ArrowRight), 80);
        seen = screen(&mut app);
    }
    // Turn once more: the previous page's hit rectangle must not consent to
    // a page that has not been drawn yet, and the card must still draw.
    app.on_key(press(Key::ArrowRight), 80);
    app.on_key(press(Key::Char('y')), 80);
    assert_eq!(app.pending_actions, 0, "a stale hit rect confirmed");
    assert!(accepted.try_recv().is_err());
    let redrawn = screen(&mut app);
    assert!(redrawn.contains("Distinct launch"), "{redrawn}");
    assert!(redrawn.contains("y create distinct"), "{redrawn}");
    app.on_key(press(Key::Char('y')), 80);
    assert_eq!(app.pending_actions, 1, "the redrawn page did not submit");
    assert!(
        tokio::time::timeout(testcore::DEADLINE, accepted.recv())
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_resized_card_starts_its_pages_over() {
    let ids: Vec<String> = (0..20u8).map(|i| format!("{i:032x}")).collect();
    let mut app = card_app();
    let mut ledger = Document::default();
    for id in &ids {
        unresolved(&mut ledger, id, "core-fake-1");
    }
    insert_document(&mut app, ledger);
    let _accepted = operations(&mut app);

    open_review(&mut app);
    assert!(screen(&mut app).contains("Page 1/"));
    // Read every page: the card confirms its whole set.
    let mut seen = screen(&mut app);
    let mut pages = 1;
    while !seen.contains("y create distinct") {
        pages += 1;
        assert!(pages < 40, "paging never confirmed the drawn set: {seen}");
        app.on_key(press(Key::ArrowRight), 80);
        seen = screen(&mut app);
    }
    // A different body is a different card: it starts at page one again and
    // the confirmation waits for the pages it has not drawn yet.
    let resized = screen_lines(&draw_to(&mut app, 60, 16)).join("\n");
    assert!(resized.contains("Distinct launch"), "{resized}");
    assert!(!resized.contains("y create distinct"), "{resized}");
    app.on_key(press(Key::Char('y')), 80);
    assert_eq!(app.pending_actions, 0, "a resized card kept old consent");
}

#[tokio::test]
async fn a_meaningful_change_after_paging_refuses_a_stale_confirmation() {
    let ids: Vec<String> = (0..20u8).map(|i| format!("{i:032x}")).collect();
    let mut app = card_app();
    let mut ledger = Document::default();
    for id in &ids {
        unresolved(&mut ledger, id, "core-fake-1");
    }
    insert_document(&mut app, ledger.clone());
    let _accepted = operations(&mut app);

    open_review(&mut app);
    let mut seen = screen(&mut app);
    let mut pages = 1;
    while !seen.contains("y create distinct") {
        pages += 1;
        assert!(pages < 40, "paging never confirmed the drawn set: {seen}");
        app.on_key(press(Key::ArrowRight), 80);
        seen = screen(&mut app);
        assert!(seen.contains("Distinct launch"), "paging left the card");
    }

    // A new attempt on the same core and route moves the reviewed set: the
    // consent these pages earned no longer holds.
    let extra = format!("{:032x}", 255u8);
    unresolved(&mut ledger, &extra, "core-fake-1");
    insert_document(&mut app, ledger);
    app.on_key(press(Key::Char('y')), 80);
    assert!(app.dialog.is_none());
    assert_eq!(app.pending_actions, 0, "a stale set launched");
}

#[tokio::test]
async fn workspace_shortcut_with_an_unresolved_attempt_waits_for_distinct_consent() {
    let mut app = card_app();
    let mut ledger = Document::default();
    unresolved(&mut ledger, FIRST, "core-fake-1");
    insert_document(&mut app, ledger);
    let mut accepted = operations(&mut app);

    app.on_action(A::NewWorkspace, 80);
    let whole = screen(&mut app);
    assert!(whole.contains(FIRST), "{whole}");
    assert!(whole.contains("y create distinct"), "{whole}");
    app.on_key(press(Key::Enter), 80);
    assert_eq!(app.pending_actions, 0);
    assert!(accepted.try_recv().is_err());

    app.on_key(press(Key::Char('y')), 80);
    assert_eq!(app.pending_actions, 1);
    assert!(
        tokio::time::timeout(testcore::DEADLINE, accepted.recv())
            .await
            .unwrap()
            .is_some()
    );
}
