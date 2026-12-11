//! The session launch and reconcile path. One `terminal.run` per request;
//! a lost reply, a lost layout acknowledgement or a fresh store settles the
//! record from the core's own records, never by launching again.
use super::session::{
    Application, Recoverable, SessionFacts, SessionRequest, SessionResult, SessionStatus, Stage,
    WORKFLOW_LABEL, ledger, record_for, resolve_on, set_ledger,
};
use super::{Change, Outcome, Written, rpc};
use hc_proto::{
    client::{CallError, Client},
    doc::DocGetParams,
    terminal::{ListParams, Terminal, TerminalParams},
};
use std::collections::BTreeMap;

/// A refusal the core answered before spawning anything.
fn refusal(error: &CallError) -> Option<String> {
    let reason = match error {
        CallError::Rpc(error) if error.is_kind("name_taken") => "a live terminal uses that name",
        CallError::Rpc(error) if error.is_kind("spawn_failed") => {
            "the core could not start the program"
        }
        CallError::Rpc(error) if error.is_kind("invalid_template") => {
            "the core lacks that template"
        }
        CallError::Rpc(error) if error.is_kind("machine_unknown") => "the machine is not connected",
        CallError::Rpc(error) if error.is_kind("config") => "the core refused the configuration",
        CallError::Unsupported { reason, .. } => return Some(reason.clone()),
        _ => return None,
    };
    Some(reason.to_owned())
}

fn facts(record: &Terminal, request: &SessionRequest) -> SessionFacts {
    SessionFacts {
        core: request.target.core.clone(),
        route: request.target.route.clone(),
        request: request.request.clone(),
        address: record.address.clone(),
        created_ms: record.created_ms,
        pid: record.pid,
    }
}

/// The origin process epoch a terminal's own record reports. Empty when the
/// core attaches no authority record yet; a stored epoch that no longer
/// matches means the core restarted since the record was written.
fn epoch_of(record: &Terminal) -> String {
    record
        .activity
        .as_ref()
        .map(|activity| activity.epoch.clone())
        .unwrap_or_default()
}

/// `terminal.get`, or `None` once the record is gone.
async fn read(client: &Client, address: &str) -> Option<Terminal> {
    client
        .terminal_get(TerminalParams {
            terminal: address.to_owned(),
            caller: None,
        })
        .await
        .ok()
}

/// An exact, live local record for `request`: the label value is this
/// request, it runs now with an exact screen, and (when `facts` are known)
/// its incarnation — `created_ms` and pid — is unchanged.
fn exact(record: &Terminal, request: &str, facts: Option<&SessionFacts>) -> bool {
    record.labels.get(WORKFLOW_LABEL) == Some(&request.to_owned())
        && !record.address.contains('/')
        && record.state == "live"
        && record.screen == "exact"
        && facts.is_none_or(|facts| {
            facts.address == record.address
                && facts.created_ms == record.created_ms
                && facts.pid == record.pid
        })
}

/// The one record carrying this request's label, confirmed by `terminal.get`
/// under the same address and incarnation. None, two candidates, an inexact
/// screen or a mismatch is `None` — never a guess.
async fn scan(client: &Client, request: &str, facts: Option<&SessionFacts>) -> Option<Terminal> {
    let listed = client
        .terminal_list(ListParams {
            all: true,
            labels: BTreeMap::from([(WORKFLOW_LABEL.to_owned(), request.to_owned())]),
        })
        .await
        .ok()?;
    let mut candidates = listed
        .terminals
        .into_iter()
        .filter(|record| exact(record, request, facts));
    let candidate = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    let confirmed = read(client, &candidate.address).await?;
    exact(
        &confirmed,
        request,
        Some(&facts_from_terminal(&candidate, facts)),
    )
    .then_some(confirmed)
}

/// The facts a listed candidate implies; a known identity keeps its values.
fn facts_from_terminal(record: &Terminal, known: Option<&SessionFacts>) -> SessionFacts {
    known.map_or_else(
        || SessionFacts {
            core: String::new(),
            route: super::session::Route::Local,
            request: String::new(),
            address: record.address.clone(),
            created_ms: record.created_ms,
            pid: record.pid,
        },
        |known| SessionFacts {
            address: record.address.clone(),
            created_ms: record.created_ms,
            pid: record.pid,
            ..known.clone()
        },
    )
}

/// The owned document, freshly read.
async fn refresh(client: &Client) -> Result<crate::structure::Document, String> {
    let current = client
        .doc_get(DocGetParams {
            name: "hc-tui".into(),
            on: None,
        })
        .await
        .map_err(|e| e.to_string())?;
    crate::structure::Document::decode(current.value)
}

/// Record an observed fact on the intent. A vanished intent or a failed write
/// is reported but never turns a known launch into a generic failure: the
/// caller's typed status stands, and reconcile can still find the terminal
/// by its label.
async fn mark(
    client: &Client,
    key: &str,
    stage: Stage,
    facts: Option<&SessionFacts>,
    epoch: Option<&str>,
    note: &str,
) -> Option<String> {
    let key = key.to_owned();
    let note = note.to_owned();
    let epoch = epoch.unwrap_or_default().to_owned();
    rpc::update(client, |document| {
        let mut records = ledger(document)?;
        let Some(entry) = records.get_mut(&key) else {
            return Err("Session intent disappeared; reconcile it from the core".into());
        };
        // A `Placed` receipt is immutable: its address, incarnation, epoch
        // and note are the confirmed layout identity, and a later note (or a
        // concurrent reconcile) can never rewrite them.
        if entry.stage == Stage::Placed {
            return Ok(());
        }
        // Monotone: an observed stage only moves forward.
        if stage > entry.stage {
            entry.stage = stage;
        }
        if let Some(facts) = facts {
            entry.address = Some(facts.address.clone());
            entry.created_ms = Some(facts.created_ms);
            entry.pid = facts.pid;
        }
        if !epoch.is_empty() {
            entry.epoch = epoch;
        }
        if !note.is_empty() {
            entry.note = note;
        }
        set_ledger(document, &records);
        Ok(())
    })
    .await
    .err()
}

/// Record the intent before any launch, refusing an already-recorded request
/// and an open attempt with the same reviewed context inside the CAS closure,
/// so two concurrent callers or clients cannot both launch.
async fn intend(client: &Client, identity: &Recoverable) -> Result<(), String> {
    let key = identity.request.clone();
    rpc::update(client, |document| {
        let mut records = ledger(document)?;
        if records.contains_key(&key) {
            return Err("This request was already submitted; reconcile it instead".into());
        }
        if let Some(open) = records
            .values()
            .find(|record| super::session::open_attempt(record, identity))
        {
            return Err(format!(
                "Session start is blocked until this core's unfinished attempt \
                 ({}) is reconciled: create a replacement only after that \
                 attempt is known",
                open.request
            ));
        }
        records.insert(key.clone(), identity.clone());
        set_ledger(document, &records);
        Ok(())
    })
    .await
    .map(|_| ())
}

/// Apply the reviewed structural edit and settle the ledger in one CAS write,
/// re-reading the latest document first. Any failure leaves the terminal
/// exposed as unplaced; it never replaces it.
async fn place(
    client: &Client,
    request: &SessionRequest,
    facts: &SessionFacts,
) -> Result<Written, String> {
    let mut edit = request.creation.edit.clone();
    match &mut edit.change {
        Change::Split { terminal, .. } | Change::NewTab { terminal, .. } => {
            *terminal = facts.address.clone();
        }
        _ => return Err("Invalid session placement".into()),
    }
    let is_new_tab = matches!(&edit.change, Change::NewTab { .. });
    let adoption = request.creation.space_adoption.clone();
    let order = request.creation.order.clone();
    let key = request.request.clone();
    let staged = super::session::record_for(request);
    rpc::update(client, |document| {
        let mut records = ledger(document)?;
        // Fence first: this CAS may replay over a document another client has
        // already changed. Only the exact staged identity may be promoted,
        // and nothing structural is applied on any other record.
        let Some(entry) = records.get(&key) else {
            return Err("Session intent disappeared; reconcile it from the core".into());
        };
        if entry.stage == Stage::Placed {
            return Err("Session is already placed; the placement was not applied".into());
        }
        // Only this submit's own observed terminal may be promoted.
        if entry.stage != Stage::Created
            || entry.address.as_deref() != Some(facts.address.as_str())
            || entry.created_ms != Some(facts.created_ms)
        {
            return Err("Session names another terminal than the reviewed one; \
                 the placement was not applied"
                .into());
        }
        if entry.core != staged.core
            || entry.route != staged.route
            || entry.cwd != staged.cwd
            || entry.argv != staged.argv
        {
            return Err("Session identity changed; the stored attempt stands".into());
        }
        edit.apply(document)?;
        if let Some(proposal) = &adoption {
            document
                .adoptions
                .entry(edit.space.clone())
                .or_insert_with(|| proposal.clone());
        }
        if is_new_tab {
            let list = document
                .order
                .entry(edit.space.clone())
                .or_insert_with(|| order.clone());
            for id in &order {
                if !list.contains(id) {
                    list.push(id.clone());
                }
            }
            if let Some(local) = super::edit::local_key(&edit.tab) {
                let local = local.to_owned();
                if !list.contains(&local) {
                    list.push(local);
                }
            }
        }
        let Some(entry) = records.get_mut(&key) else {
            return Err("Session intent disappeared; reconcile it from the core".into());
        };
        entry.stage = Stage::Placed;
        entry.address = Some(facts.address.clone());
        entry.created_ms = Some(facts.created_ms);
        entry.pid = facts.pid;
        entry.note.clear();
        set_ledger(document, &records);
        Ok(())
    })
    .await
}

/// The store answer; identity carries the status's note where it has one.
fn outcome(mut identity: Recoverable, status: SessionStatus, written: Option<Written>) -> Outcome {
    match &status {
        SessionStatus::Denied(reason) | SessionStatus::Unknown(reason) => {
            identity.note = reason.clone();
        }
        SessionStatus::Ready(_) => identity.note.clear(),
        SessionStatus::Unplaced(_) | SessionStatus::Pending | SessionStatus::Failed(_) => {}
    }
    Outcome::Session(Box::new(SessionResult {
        identity,
        status,
        written: written.map(Box::new),
    }))
}

/// Submit a reviewed session: adoption and placement are prepared and
/// validated against a fresh document before the intent is claimed, the
/// launch happens once, and every later write failure still reports the
/// typed outcome.
pub(super) async fn run(client: &Client, mut request: SessionRequest) -> Result<Outcome, String> {
    if !request.target.core.is_empty() && client.core().id != request.target.core {
        return Err("Core identity changed; review the session again".into());
    }
    if let Err(reason) = resolve_on(&request.target.route, None) {
        return Err(reason);
    }
    if request.application.argv() != request.creation.params.argv
        || (request.creation.params.argv.is_empty()
            != matches!(request.application, Application::Shell))
    {
        return Err("The application does not match the reviewed program".into());
    }
    // Every method the launch and its settlement need, checked before
    // anything is claimed: a core that cannot scan its own records is
    // refused up front rather than after an unobservable launch.
    for method in ["doc.get", "doc.set", "terminal.run", "terminal.list"] {
        if let Some(reason) = client.explain_unavailable(method) {
            return Err(reason);
        }
    }
    // The same agreement and validation an ordinary create performs, before
    // the intent is claimed: no launch on an unagreed or unplaceable edit.
    // The workflow label is set first so agreement keeps it on every path.
    request
        .creation
        .params
        .labels
        .insert(WORKFLOW_LABEL.to_owned(), request.request.clone());
    super::adoption::prepare(client, &mut request.creation).await?;
    let current = refresh(client).await?;
    super::rpc::validate_creation(&request.creation, &current)?;
    let identity = record_for(&request);
    if let Some(open) = ledger(&current)?
        .values()
        .find(|record| super::session::open_attempt(record, &identity))
    {
        return Err(format!(
            "An unfinished attempt already reviewed this session ({}); check it \
             before choosing a distinct session",
            open.request
        ));
    }
    let mut params = request.creation.params.clone();
    params.on = None;
    params
        .labels
        .entry("herdr.seen".to_owned())
        .or_insert_with(|| "0".to_owned());
    if let Some(existing) = scan(client, &request.request, None).await {
        return Ok(outcome(
            identity,
            SessionStatus::Denied(format!(
                "a live terminal already carries this request ({})",
                existing.address
            )),
            None,
        ));
    }
    intend(client, &identity).await?;
    let created = match client.terminal_run(params).await {
        Ok(result) => result.terminal,
        Err(error) => {
            if let Some(reason) = refusal(&error) {
                mark(
                    client,
                    &request.request,
                    Stage::Settled,
                    None,
                    None,
                    &reason,
                )
                .await;
                return Ok(outcome(identity, SessionStatus::Denied(reason), None));
            }
            let reason = format!("{error}; the launch outcome is unobservable");
            let mut identity = identity;
            if let Some(failure) =
                mark(client, &request.request, Stage::Intent, None, None, &reason).await
            {
                identity.note = format!("{reason}; ledger write failed: {failure}");
            }
            return Ok(outcome(identity, SessionStatus::Unknown(reason), None));
        }
    };
    let facts = facts(&created, &request);
    let epoch = epoch_of(&created);
    let note = mark(
        client,
        &request.request,
        Stage::Created,
        Some(&facts),
        Some(&epoch),
        "created; placing",
    )
    .await;
    let mut identity = identity;
    identity.epoch = epoch;
    if let Some(failure) = &note {
        identity.note = format!("ledger write failed: {failure}");
    }
    match place(client, &request, &facts).await {
        Ok(written) => Ok(outcome(
            identity,
            SessionStatus::Ready(facts),
            Some(written),
        )),
        Err(error) => {
            // The placement's write may have landed with only its reply lost.
            // A fresh read that shows this exact request placed with this
            // exact terminal is the confirmed placement — never a guess.
            match landed(client, &request, &facts).await {
                Some(Landed::Confirmed(written)) => Ok(outcome(
                    identity,
                    SessionStatus::Ready(facts),
                    Some(written),
                )),
                // The document holds a different placement for this request:
                // a concurrent client placed it elsewhere. The staged record
                // is never demoted to `Unplaced` (a row the recovery list
                // filters out), so report the conflict explicitly with both
                // identities and send nothing.
                Some(Landed::Different(record)) => {
                    let stored = record
                        .address
                        .clone()
                        .unwrap_or_else(|| "an unrecorded address".into());
                    let reason = format!(
                        "{error}; the layout already placed this request at {stored} \
                         with another incarnation, while this submit created {} ({} ms). \
                         The stored placement stands; this terminal is not placed and \
                         will not be launched again",
                        facts.address, facts.created_ms
                    );
                    let mut identity = identity;
                    identity.note = reason.clone();
                    Ok(outcome(identity, SessionStatus::Failed(reason), None))
                }
                None => {
                    let note = format!("created, not placed: {error}");
                    mark(
                        client,
                        &request.request,
                        Stage::Created,
                        Some(&facts),
                        None,
                        &note,
                    )
                    .await;
                    identity.note = note;
                    Ok(outcome(identity, SessionStatus::Unplaced(facts), None))
                }
            }
        }
    }
}

/// What a fresh document says about a placement whose reply was lost.
enum Landed {
    /// This request is `Placed` with exactly this terminal: the write landed.
    Confirmed(Written),
    /// This request is `Placed`, but with another address or incarnation.
    Different(Recoverable),
}

/// Read the owned document once after an uncertain placement write. `None`
/// means nothing placed this request, so the caller's own status stands —
/// including a document this read could not obtain.
async fn landed(client: &Client, request: &SessionRequest, facts: &SessionFacts) -> Option<Landed> {
    let current = client
        .doc_get(DocGetParams {
            name: "hc-tui".into(),
            on: None,
        })
        .await
        .ok()?;
    let document = crate::structure::Document::decode(current.value).ok()?;
    let record = ledger(&document).ok()?.remove(&request.request)?;
    if record.stage != Stage::Placed {
        return None;
    }
    if record.address.as_deref() == Some(facts.address.as_str())
        && record.created_ms == Some(facts.created_ms)
        && record
            .pid
            .is_none_or(|pid| facts.pid.is_none_or(|known| known == pid))
    {
        return Some(Landed::Confirmed(Written {
            core: request.target.core.clone(),
            document,
            version: current.version,
            created: None,
        }));
    }
    Some(Landed::Different(record))
}

/// Place an accepted existing terminal into the owned layout. It never
/// launches: the terminal is first re-read under the accepted address and
/// incarnation, then promoted through the same fenced CAS a submit uses.
pub(super) async fn place_existing(
    client: &Client,
    place: super::session::PlaceRequest,
) -> Result<Outcome, String> {
    let facts = &place.facts;
    if client.core().id != facts.core {
        return Err("Core identity changed; review the session again".into());
    }
    if let Err(reason) = resolve_on(&facts.route, None) {
        return Err(reason);
    }
    for method in ["doc.get", "doc.set", "terminal.get"] {
        if let Some(reason) = client.explain_unavailable(method) {
            return Err(reason);
        }
    }
    let identity = record_for(&place.request);
    let Some(record) = read(client, &facts.address).await else {
        return Ok(outcome(
            identity,
            SessionStatus::Denied(format!("{} is no longer on this core", facts.address)),
            None,
        ));
    };
    if !exact(&record, &facts.request, Some(facts)) {
        return Ok(outcome(
            identity,
            SessionStatus::Denied(format!(
                "{} is not the accepted incarnation of this request",
                facts.address
            )),
            None,
        ));
    }
    let staged = facts.clone();
    // Seed the record, then promote it through the fenced placement. The
    // seed never overwrites an existing record.
    let seed = identity.clone();
    rpc::update(client, |document| {
        let mut records = ledger(document)?;
        if records.contains_key(&seed.request) {
            return Ok(());
        }
        let mut record = seed.clone();
        record.stage = Stage::Created;
        record.address = Some(staged.address.clone());
        record.created_ms = Some(staged.created_ms);
        record.pid = staged.pid;
        records.insert(seed.request.clone(), record);
        set_ledger(document, &records);
        Ok(())
    })
    .await?;
    match place(client, &place.request, &staged).await {
        Ok(written) => {
            let mut identity = identity;
            identity.stage = Stage::Placed;
            identity.address = Some(staged.address.clone());
            identity.created_ms = Some(staged.created_ms);
            identity.pid = staged.pid;
            Ok(outcome(
                identity,
                SessionStatus::Ready(staged),
                Some(written),
            ))
        }
        Err(error) => {
            if let Some(Landed::Confirmed(written)) = landed(client, &place.request, &staged).await
            {
                return Ok(outcome(
                    identity,
                    SessionStatus::Ready(staged),
                    Some(written),
                ));
            }
            let mut identity = identity;
            identity.note = format!("not placed: {error}");
            Ok(outcome(identity, SessionStatus::Unplaced(staged), None))
        }
    }
}

/// The fresh ledger record for a stored identity, if the document still has
/// one. Reconcile trusts this, never an in-memory copy.
async fn freshen(client: &Client, identity: &Recoverable) -> Result<Option<Recoverable>, String> {
    let document = refresh(client).await?;
    Ok(ledger(&document)?.remove(&identity.request))
}

/// Reconcile a stored identity from the core's records. It never launches,
/// never promotes another incarnation, never demotes a placed record, and
/// leaves absence `Unknown`.
pub(super) async fn reconcile(client: &Client, identity: Recoverable) -> Result<Outcome, String> {
    if client.core().id != identity.core {
        return Err("Core identity changed; reconcile on the originating core".into());
    }
    let identity = freshen(client, &identity)
        .await?
        .ok_or("No session intent for this request on this core; nothing was launched again")?;
    let observed = match &identity.address {
        Some(address) => read(client, address)
            .await
            .filter(|record| exact(record, &identity.request, identity.facts().as_ref())),
        None => scan(client, &identity.request, None).await,
    };
    // A record whose origin epoch has changed cannot be told apart from a
    // replacement at the same address: report the fence, never adopt it.
    if let Some(record) = &observed
        && !identity.epoch.is_empty()
        && !epoch_of(record).is_empty()
        && epoch_of(record) != identity.epoch
    {
        let note = "The core restarted since this attempt; its stored address may \
                    name another terminal, so nothing was adopted"
            .to_owned();
        mark(client, &identity.request, identity.stage, None, None, &note).await;
        let mut identity = identity;
        identity.note = note.clone();
        return Ok(outcome(identity, SessionStatus::Unknown(note), None));
    }
    if identity.stage == Stage::Placed {
        // Already in the owned layout: report it as placed and stop. A lost
        // acknowledgement never demotes it.
        let Some(record) = observed else {
            return Ok(outcome(
                identity,
                SessionStatus::Failed(
                    "the placed terminal is gone; its layout tombstone stands".into(),
                ),
                None,
            ));
        };
        let facts = SessionFacts {
            core: identity.core.clone(),
            route: identity.route.clone(),
            request: identity.request.clone(),
            address: record.address.clone(),
            created_ms: record.created_ms,
            pid: record.pid,
        };
        return Ok(outcome(identity, SessionStatus::Ready(facts), None));
    }
    let Some(record) = observed else {
        if identity.stage == Stage::Settled {
            return Ok(outcome(identity.clone(), identity.status(), None));
        }
        let note = "no terminal carries this request; not replayed".to_owned();
        // The stage stands: only the observation is recorded, so a later
        // reconcile still reads the same intent.
        mark(client, &identity.request, identity.stage, None, None, &note).await;
        let mut identity = identity;
        identity.note = note.clone();
        return Ok(outcome(identity, SessionStatus::Unknown(note), None));
    };
    let facts = SessionFacts {
        core: identity.core.clone(),
        route: identity.route.clone(),
        request: identity.request.clone(),
        address: record.address.clone(),
        created_ms: record.created_ms,
        pid: record.pid,
    };
    let note = "found after a lost acknowledgement; not placed";
    mark(
        client,
        &identity.request,
        Stage::Created,
        Some(&facts),
        None,
        note,
    )
    .await;
    let mut identity = identity;
    identity.note = note.to_owned();
    Ok(outcome(identity, SessionStatus::Unplaced(facts), None))
}

/// The owned document as the watcher last read it, refusing to answer from a
/// failed read: a stale or empty copy is never coverage. Only a successful
/// read of the watched document counts, which also covers the case where the
/// document has never been written (an empty ledger is authoritative then).
pub fn owned(view: &hc_proto::watch::View) -> Result<crate::structure::Document, String> {
    if view.link != hc_proto::watch::Link::Online {
        return Err("The core inventory is offline; attempts are unavailable".into());
    }
    let key = hc_proto::watch::DocKey {
        machine: None,
        name: "hc-tui".into(),
    };
    let document = view
        .documents
        .get(&key)
        .ok_or("The layout document has not been read yet; attempts are unavailable")?;
    if let Some(error) = &document.error {
        return Err(format!("The layout document's last read failed: {error}"));
    }
    if document.fetching && document.version == 0 {
        return Err("The layout document is still being read; attempts are unavailable".into());
    }
    crate::structure::Document::decode_ref(&document.value)
}

/// Whether a durable record already names this request, so a blind re-create
/// is not the safe default. `Err` means coverage is unknown.
pub fn recorded(view: &hc_proto::watch::View, request: &str) -> Result<bool, String> {
    Ok(ledger(&owned(view)?)?.contains_key(request))
}
