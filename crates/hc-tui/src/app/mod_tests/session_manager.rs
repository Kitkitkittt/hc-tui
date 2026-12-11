//! P0 keyboard view tests for the session manager: an empty online Core,
//! a reviewed shell draft, an explicit agent denial, and Esc without a
//! launch. Everything goes through `on_key`/`on_action`/`draw_to`; the
//! operation boundary is the RPC opener, so "no operation" means no
//! connection (and therefore no `terminal.run`) was ever attempted.
use super::*;
use crate::input::KeybindAction as A;
use crate::structure::Document;
use crate::testcore;
use hc_vt::{Action, Key, Mods};

fn insert_document(app: &mut App, document: Document) {
    app.view.documents_mut().insert(
        super::super::shared::key(),
        Arc::new(hc_proto::watch::Document {
            value: serde_json::to_value(&document).unwrap(),
            version: 1,
            ..Default::default()
        }),
    );
}

fn pending(app: &mut App) {
    app.open_attach = Arc::new(|_| Box::pin(std::future::pending()));
    app.pane = pane::Pane::new(app.pane_tx.clone(), app.open_attach.clone());
}

/// An online Core with no terminals: the draft's local target still
/// resolves through `connected_core_target`.
fn empty_online_app() -> App {
    let mut app = app_with_terms(vec![]);
    pending(&mut app);
    app.focused = None;
    insert_document(&mut app, Document::default());
    app.refresh_projection();
    app
}

/// The operation boundary: `rx` yields a fake Core only when the app tries
/// to open an RPC connection. No connection means no `terminal.run`.
fn operations(app: &mut App) -> mpsc::Receiver<testcore::FakeCore> {
    let (accepted, rx) = mpsc::channel(4);
    let (rpc, _sub) = testcore::openers(accepted);
    app.set_operations(rpc);
    app.view.core.as_mut().unwrap().id = "core-fake-1".into();
    rx
}

fn press(key: Key) -> input::TerminalKey {
    term_key(key, Mods::NONE, Action::Press)
}

fn screen(app: &mut App) -> String {
    screen_lines(&draw_to(app, 80, 24)).join("\n")
}

fn open_draft(app: &mut App) {
    app.on_action(A::OpenSessionManager, 80);
    app.on_key(term_key(Key::Char('n'), Mods::CTRL, Action::Press), 80);
}

#[tokio::test]
async fn draft_review_and_escape_close_without_a_launch() {
    let mut app = empty_online_app();
    let mut accepted = operations(&mut app);
    let focused_before = app.focused.clone();

    // Sessions header and its New row render over an empty Core.
    app.on_action(A::OpenSessionManager, 80);
    assert!(app.navigator.as_ref().is_some_and(|n| n.session_manager));
    let whole = screen(&mut app);
    assert!(whole.contains("Sessions"), "{whole}");
    assert!(whole.contains("+ New session"), "{whole}");

    // Ctrl+N opens the draft — no Core connection, no dispatch.
    app.on_key(term_key(Key::Char('n'), Mods::CTRL, Action::Press), 80);
    assert!(app.dialog.is_some(), "draft did not open");
    let whole = screen(&mut app);
    assert!(whole.contains("New session"), "{whole}");
    assert!(whole.contains("Program"), "{whole}");
    assert!(whole.contains("Shell"), "{whole}");
    assert!(whole.contains("Target"), "{whole}");
    assert!(whole.contains("Local"), "{whole}");
    assert!(whole.contains("Enter review"), "{whole}");
    assert_eq!(app.pending_actions, 0);

    // Enter displays the reviewed target and form.
    app.on_key(press(Key::Enter), 80);
    let whole = screen(&mut app);
    assert!(whole.contains("Create one shell?"), "{whole}");
    assert!(whole.contains("Local"), "{whole}");
    assert!(whole.contains("core-fake-1"), "{whole}");
    assert!(whole.contains("y create"), "{whole}");
    assert_eq!(app.pending_actions, 0);

    // Enter, and a repeated Enter, on the review are not consent.
    app.on_key(press(Key::Enter), 80);
    app.on_key(term_key(Key::Enter, Mods::NONE, Action::Repeat), 80);
    assert_eq!(app.pending_actions, 0);
    let whole = screen(&mut app);
    assert!(whole.contains("Create one shell?"), "{whole}");

    // Esc closes the review back to the session manager.
    app.on_key(press(Key::Escape), 80);
    assert!(app.dialog.is_none());
    assert!(app.navigator.as_ref().is_some_and(|n| n.session_manager));
    assert_eq!(app.focused, focused_before);
    assert!(app.pane.target().is_none(), "an attach was created");
    assert_eq!(app.pending_actions, 0);
    assert!(
        accepted.try_recv().is_err(),
        "an operation attempted a Core connection"
    );
    let whole = screen(&mut app);
    assert!(whole.contains("Sessions"), "{whole}");
    assert!(!whole.contains("Create one shell?"), "{whole}");
}

#[tokio::test]
async fn unavailable_agent_route_is_denied_without_dispatch() {
    let mut app = empty_online_app();
    let mut accepted = operations(&mut app);

    open_draft(&mut app);
    let whole = screen(&mut app);
    assert!(whole.contains("New session"), "{whole}");
    assert!(whole.contains("Shell"), "{whole}");

    // Program is the first field: an arrow selects the agent route.
    app.on_key(press(Key::ArrowRight), 80);
    let whole = screen(&mut app);
    assert!(whole.contains("Agent (no approved route)"), "{whole}");

    // Review refuses with the explicit denial and keeps the draft open.
    app.on_key(press(Key::Enter), 80);
    let whole = screen(&mut app);
    assert!(whole.contains("New session"), "{whole}");
    assert!(
        whole.contains("Agent creation blocked: no approved execution route"),
        "{whole}"
    );
    assert_eq!(app.pending_actions, 0);
    assert!(app.pane.target().is_none(), "an attach was created");
    assert!(
        accepted.try_recv().is_err(),
        "a denied agent route reached the Core"
    );
}

mod consent;
