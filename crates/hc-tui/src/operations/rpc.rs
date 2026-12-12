use super::*;
use hc_proto::{
    client::{CallError, Client},
    doc::{DocGetParams, DocSetParams},
    terminal::TerminalParams,
};

pub(super) fn ordinary_shell(creation: &Creation) -> bool {
    creation.params.on.is_none()
        && creation.params.argv.is_empty()
        && creation.params.line.is_none()
        && creation.promotion.is_none()
}

/// Whether a failed CAS definitely did not write or lost its reply.
#[derive(Debug)]
pub(super) enum CasError {
    NotWritten(String),
    Unobserved(String),
}

impl std::fmt::Display for CasError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotWritten(reason) | Self::Unobserved(reason) => f.write_str(reason),
        }
    }
}

/// A fresh read on every attempt preserves opaque fields and unrelated
/// concurrent edits. A connection failure is never treated as a conflict.
pub(super) async fn update(
    client: &Client,
    apply: impl Fn(&mut Document) -> Result<(), String>,
) -> Result<Written, String> {
    update_typed(client, apply)
        .await
        .map_err(|error| error.to_string())
}

pub(super) async fn update_typed(
    client: &Client,
    mut apply: impl FnMut(&mut Document) -> Result<(), String>,
) -> Result<Written, CasError> {
    try_update(client, |document| apply(document).map(|()| true))
        .await?
        .ok_or_else(no_change)
}

/// The CAS loop over one document. An apply that reports `false` changed
/// nothing, so this returns `None` without storing an override or sending
/// `doc.set` — never a conflict, never a retry.
pub(super) async fn try_update(
    client: &Client,
    mut apply: impl FnMut(&mut Document) -> Result<bool, String>,
) -> Result<Option<Written>, CasError> {
    for _ in 0..8 {
        let current = client
            .doc_get(DocGetParams {
                name: "hc-tui".into(),
                on: None,
            })
            .await
            .map_err(|e| CasError::NotWritten(e.to_string()))?;
        let mut document = Document::decode(current.value).map_err(CasError::NotWritten)?;
        if !apply(&mut document).map_err(CasError::NotWritten)? {
            return Ok(None);
        }
        let value =
            serde_json::to_value(&document).map_err(|e| CasError::NotWritten(e.to_string()))?;
        if serde_json::to_vec(&value)
            .map_err(|e| CasError::NotWritten(e.to_string()))?
            .len()
            > 1024 * 1024
        {
            return Err(CasError::NotWritten(
                "Layout exceeds the core's document limit".into(),
            ));
        }
        match client
            .doc_set(DocSetParams {
                name: "hc-tui".into(),
                on: None,
                value,
                version: current.version,
            })
            .await
        {
            Ok(result) if current.version.checked_add(1) == Some(result.version) => {
                return Ok(Some(Written {
                    core: client.core().id.clone(),
                    document,
                    version: result.version,
                    created: None,
                }));
            }
            Ok(result) => {
                return Err(CasError::Unobserved(format!(
                    "Layout version {} was acknowledged after version {}; the write may have landed",
                    result.version, current.version
                )));
            }
            Err(CallError::Rpc(error))
                if error.is_kind(hc_proto::jsonrpc::error_kind::CONFLICT) =>
            {
                continue;
            }
            Err(
                error @ (CallError::Timeout
                | CallError::Closed
                | CallError::Protocol(_)
                | CallError::Shape(_)),
            ) => {
                return Err(CasError::Unobserved(format!(
                    "Layout write failed: {error}; the write may have landed"
                )));
            }
            Err(error) => {
                return Err(CasError::NotWritten(format!(
                    "Layout write failed: {error}; the write was not replayed"
                )));
            }
        }
    }
    Err(CasError::NotWritten(
        "Layout kept changing; retry the action".into(),
    ))
}

/// `update_typed`'s outcome for an apply that changed nothing. Every
/// unrelated caller's apply always writes, so this is unreachable there.
fn no_change() -> CasError {
    CasError::NotWritten("Nothing to write".into())
}

/// One fresh read of the owned document at its version.
pub(super) struct Snapshot {
    pub(super) document: Document,
    pub(super) version: u64,
}

/// The fresh read a caller stages its own CAS over, or `None` when the
/// document could not be read at all.
pub(super) async fn settle(client: &Client) -> Option<Snapshot> {
    let current = client
        .doc_get(DocGetParams {
            name: "hc-tui".into(),
            on: None,
        })
        .await
        .ok()?;
    let document = Document::decode(current.value).ok()?;
    Some(Snapshot {
        document,
        version: current.version,
    })
}

pub(super) async fn run(
    open: &OpenRpc,
    cached: &mut Option<Client>,
    request: Request,
) -> Result<Outcome, String> {
    if cached.as_ref().is_none_or(Client::is_closed) {
        *cached = Some(open().await.map_err(|e| e.to_string())?);
    }
    let client = cached.as_ref().expect("connected above");
    if request.core.is_empty() || client.core().id != request.core {
        return Err("Core identity changed; wait for the inventory to reconnect".into());
    }
    if matches!(&request.action, Action::Create(creation) if ordinary_shell(creation)) {
        return Err(super::session::UNMANAGED_BLOCKED.into());
    }
    if matches!(&request.action, Action::Create(_) | Action::Close { .. }) {
        if !client.capabilities().has_method("doc.set") {
            return Err("Core does not offer doc.set".into());
        }
        let current = client
            .doc_get(DocGetParams {
                name: "hc-tui".into(),
                on: None,
            })
            .await
            .map_err(|e| e.to_string())?;
        let document = Document::decode(current.value)?;
        if let Action::Create(creation) = &request.action {
            validate_creation(creation, &document)?;
        }
    }
    let machine_method = match &request.action {
        Action::Machine(MachineOp::Add { .. }) => "machine.add",
        Action::Machine(MachineOp::Connect { .. }) => "machine.connect",
        Action::Machine(MachineOp::Rename { .. }) => "machine.rename",
        Action::Machine(MachineOp::Remove { .. }) => "machine.rm",
        _ => "",
    };
    let required: &[&str] = match &request.action {
        Action::Create(creation) if creation.promotion.is_some() => &[
            "doc.get",
            "doc.set",
            "terminal.run",
            "terminal.label",
            "terminal.get",
            "terminal.keep",
        ],
        Action::Create(_) => &["doc.get", "doc.set", "terminal.run"],
        Action::Close { .. } => &["doc.get", "doc.set", "terminal.get", "terminal.kill"],
        Action::RenamePane { .. } => &["terminal.get", "terminal.label"],
        Action::Edit(_) | Action::RenameSpace { .. } | Action::Forget { .. } => {
            &["doc.get", "doc.set"]
        }
        Action::Machine(_) => &[machine_method],
        Action::SendLine { .. } => &["terminal.get", "terminal.send"],
        Action::Interrupt { .. } => &["terminal.get", "terminal.interrupt"],
        Action::Keep { .. } => &["terminal.get", "terminal.keep"],
        Action::Park { .. } => &["terminal.get", "terminal.label", "terminal.keep"],
        Action::Kill { .. } => &["terminal.get", "terminal.kill"],
        Action::Exec { .. } => &["machine.exec"],
        Action::RunPopup { .. } => &["terminal.run"],
        // `terminal.put` exists on every core hc-tui runs on; the pieces
        // path is chosen further in, so a core without `put_chunks`
        // still gets the whole-file upload rather than a refusal.
        Action::PutImage { .. } => &["terminal.get"],
        Action::PeekKeep { .. } => &[
            "terminal.get",
            "terminal.label",
            "doc.get",
            "doc.set",
            "terminal.keep",
        ],
        Action::CreateSession { .. } | Action::CreateShell { .. } => &[
            "doc.get",
            "doc.set",
            "terminal.run",
            "terminal.get",
            "terminal.list",
        ],
        Action::CancelSession(_) => &["doc.get", "doc.set"],
        Action::ReconcileSession { .. } => &["doc.get", "doc.set", "terminal.get", "terminal.list"],
        Action::PlaceSession(_) | Action::PlaceProvenSession { .. } => {
            &["doc.get", "doc.set", "terminal.get"]
        }
    };
    for method in required {
        if let Some(reason) = client.explain_unavailable(method) {
            return Err(reason);
        }
    }
    match request.action {
        Action::Edit(edit) => {
            // A no-op against the authoritative document — a resize with no
            // eligible split, for example — writes nothing: no stored tab
            // override, no `doc.set`, no failure. `try_update` re-reads and
            // re-applies after a conflict, so a conflict that turns the edit
            // into a no-op writes nothing either.
            try_update(client, |document| edit.apply(document))
                .await
                .map(|written| written.map_or(Outcome::Done, |w| Outcome::Written(Box::new(w))))
                .map_err(|error| error.to_string())
        }
        Action::Create(mut creation) => {
            super::adoption::prepare(client, &mut creation).await?;
            let current = client
                .doc_get(DocGetParams {
                    name: "hc-tui".into(),
                    on: None,
                })
                .await
                .map_err(|e| e.to_string())?;
            validate_creation(&creation, &Document::decode(current.value)?)?;
            let terminal = client
                .terminal_run(creation.params)
                .await
                .map_err(|e| format!("Creation failed: {e}; the request was not replayed"))?
                .terminal;
            if let Some(proposal) = &mut creation.space_adoption
                && !proposal.custom_label
                && proposal.name.is_empty()
            {
                let name = crate::app::creation::suggested_name(&terminal.cwd);
                proposal.name = if name.is_empty() {
                    "workspace".to_owned()
                } else {
                    name
                };
            }
            let created = creation.command_pane.map(|seq| CommandPaneReceipt {
                seq,
                terminal: terminal.address.clone(),
                created_ms: terminal.created_ms,
            });
            let mut edit = creation.edit;
            match &mut edit.change {
                Change::Split { terminal: id, .. } | Change::NewTab { terminal: id, .. } => {
                    *id = terminal.address
                }
                _ => return Err("Invalid creation placement".into()),
            }
            update(client, |document| {
                edit.apply_with_focus(document, creation.command_pane.unwrap_or_default() == 0)?;
                if let Some(proposal) = &creation.space_adoption {
                    document
                        .adoptions
                        .entry(edit.space.clone())
                        .or_insert_with(|| proposal.clone());
                }
                if matches!(&edit.change, Change::NewTab { .. }) {
                    let order = document
                        .order
                        .entry(edit.space.clone())
                        .or_insert_with(|| creation.order.clone());
                    for id in &creation.order {
                        if !order.contains(id) {
                            order.push(id.clone());
                        }
                    }
                    let id = edit::local_key(&edit.tab)
                        .ok_or("Invalid tab identity")?
                        .to_owned();
                    if !order.contains(&id) {
                        order.push(id);
                    }
                }
                Ok(())
            })
            .await
            .map(|mut written| {
                written.created = created;
                Outcome::Written(Box::new(written))
            })
        }
        Action::Forget {
            terminal,
            created_ms,
        } => {
            // A `pane` command's overlay terminal exited: drop it from the
            // layout — the split collapses and the saved focus returns,
            // like the reference's `restore_overlay_after_exit`.
            update(client, |document| {
                edit::hide(document, &terminal, created_ms);
                Ok(())
            })
            .await
            .map(|w| Outcome::Written(Box::new(w)))
        }
        Action::Close {
            terminals,
            memberships,
            fallback,
            next,
        } => {
            let mut last = None;
            // A confirmed group close can partially succeed. Persist each
            // successful close before proceeding, and surface any later error.
            for (terminal, created_ms) in terminals {
                let current = client
                    .terminal_get(TerminalParams {
                        terminal: terminal.clone(),
                        caller: None,
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                if current.created_ms != created_ms {
                    return Err("Close target was replaced; reopen the confirmation".into());
                }
                let expected = memberships
                    .get(&terminal)
                    .ok_or("Missing close membership")?;
                let machine = terminal.split_once('/').map(|(m, _)| m);
                let foreign = client
                    .doc_get(DocGetParams {
                        name: "herdr-app".into(),
                        on: machine.map(str::to_owned),
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                let spaces = crate::structure::read(&[&current], &foreign.value, machine);
                if !spaces.iter().any(|space| {
                    space.id == expected.0
                        && space.tabs.iter().any(|tab| {
                            tab.id == expected.1 && tab.root.terminals().contains(&terminal)
                        })
                }) {
                    return Err("Close target moved; reopen the confirmation".into());
                }
                match client
                    .terminal_kill(TerminalParams {
                        terminal: terminal.clone(),
                        caller: None,
                    })
                    .await
                {
                    Ok(_) => {}
                    Err(error) if error.is_not_found() => {}
                    Err(error) => return Err(error.to_string()),
                }
                rm_after_kill(client, &terminal).await?;
                last = Some(
                    update(client, |document| {
                        for (key, tab) in &fallback {
                            document
                                .tabs
                                .entry(key.clone())
                                .or_insert_with(|| tab.clone());
                        }
                        edit::hide(document, &terminal, created_ms);
                        // `hide` already published the surviving pane of the
                        // closed tab. Only an emptied workspace still needs
                        // the adjacent tab's focus, in this same CAS write.
                        if document.focus.is_none() {
                            document.publish_focus_after_close(next.clone());
                        }
                        Ok(())
                    })
                    .await?,
                );
            }
            Ok(last.map_or(Outcome::Done, |w| Outcome::Written(Box::new(w))))
        }
        Action::CreateSession {
            request,
            placement,
            acknowledged,
        }
        | Action::CreateShell {
            request,
            placement,
            acknowledged,
        } => {
            let Some(placement) = placement else {
                return Err("This launch was not reviewed; review it before submitting".into());
            };
            super::session_dispatch::run(
                client,
                *request,
                *placement,
                super::session_launch::Consent::acknowledging(acknowledged),
            )
            .await
        }
        // A retirement keeps its own identity and disposition: a lost
        // receipt is `Unknown`, never a generic success.
        Action::CancelSession(cancel) => super::session_cancel::cancel(client, &cancel).await,
        Action::ReconcileSession { identity } => {
            super::session_settle::reconcile(client, *identity).await
        }
        Action::PlaceSession(identity) => {
            super::session_place::place_stored(client, *identity).await
        }
        Action::PlaceProvenSession { identity, proof } => {
            super::session_place::place_proven(client, *identity, *proof).await
        }
        action => rpc_actions::run_action(client, action).await,
    }
}

/// The core's tombstone reply for a terminal it already removed.
pub(super) fn gone(error: &str) -> bool {
    error.contains("not_found") || error.contains("removed")
}

/// Best-effort `terminal.rm` after an explicit close/kill — removes the
/// finished record when the core offers the method. `not_found`,
/// `live` and tombstone races are clean; anything else propagates.
pub(super) async fn rm_after_kill(client: &Client, terminal: &str) -> Result<(), String> {
    if client
        .explain_unavailable(hc_proto::method::TERMINAL_RM)
        .is_some()
    {
        return Ok(());
    }
    match client
        .terminal_rm(TerminalParams {
            terminal: terminal.to_owned(),
            caller: None,
        })
        .await
    {
        Ok(_) => Ok(()),
        Err(error) if error.is_not_found() || error.is_kind("live") || gone(&error.to_string()) => {
            Ok(())
        }
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn validate_creation(creation: &Creation, document: &Document) -> Result<(), String> {
    let mut probe = document.clone();
    let mut edit = creation.edit.clone();
    match &mut edit.change {
        Change::Split { terminal, .. } => *terminal = "pending-created-terminal".into(),
        Change::NewTab { terminal, .. } => {
            let (tab, _) = super::rebase::canonical(document, &edit.tab, &edit.space);
            if document.tabs.get(&tab).is_some_and(|t| t.root.is_some()) {
                return Err("New tab identity already exists".into());
            }
            *terminal = "pending-created-terminal".into();
        }
        _ => return Err("Invalid creation placement".into()),
    }
    edit.apply(&mut probe).map(|_| ())
}
