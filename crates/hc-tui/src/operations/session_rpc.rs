//! Shared session RPC helpers: exact-record reads, label scans, the CAS
//! ledger notes, the fenced placement, and the authoritative view of the
//! owned document. The submit path lives in `session_run`; reconcile in
//! `session_settle`; existing-terminal placement in `session_place`.
use super::session::{Recoverable, SessionFacts, SessionRequest, SessionResult, SessionStatus};
use super::session_ledger::{Stage, WORKFLOW_LABEL, ledger};
use super::{Outcome, Written};
use hc_proto::{
    client::Client,
    doc::DocGetParams,
    terminal::{ListParams, Terminal, TerminalParams},
};
use std::collections::BTreeMap;

/// The exact identity of a terminal record under `request`.
pub(super) fn facts(record: &Terminal, request: &SessionRequest) -> SessionFacts {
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
pub(super) fn epoch_of(record: &Terminal) -> String {
    record
        .activity
        .as_ref()
        .map(|activity| activity.epoch.clone())
        .unwrap_or_default()
}

/// `terminal.get`, or `None` once the record is gone.
pub(super) async fn read(client: &Client, address: &str) -> Option<Terminal> {
    client
        .terminal_get(TerminalParams {
            terminal: address.to_owned(),
            caller: None,
        })
        .await
        .ok()
}

/// What one label scan established. Absence is only ever an answered
/// authoritative `terminal.list`: every failed or ambiguous read is
/// [`Observed::Unresolved`] and never becomes permission to launch beside.
pub(super) enum Observed {
    /// No record carries this request's label. The attempt is absent, so
    /// nothing was launched for it.
    Absent,
    /// The one label-carrying record that also proves this identity.
    Exact(Box<Terminal>),
    /// One or more label matches that prove no identity, or a failed read:
    /// an attempt cannot be ruled out and is never launched beside.
    Unresolved(String),
}

/// An exact match requires the full identity: this request's label, a local
/// address, a running program with a real pid and `created_ms`, an exact
/// screen, and — when `facts` are known — the same address, `created_ms` and
/// pid. A missing discriminator is never a wildcard.
pub(super) fn exact(record: &Terminal, request: &str, facts: Option<&SessionFacts>) -> bool {
    minted(record)
        && record.labels.get(WORKFLOW_LABEL) == Some(&request.to_owned())
        && facts.is_none_or(|facts| {
            facts.address == record.address
                && facts.created_ms == record.created_ms
                && facts.pid == record.pid
        })
}

/// The fields Core's contract requires of a live record before any client
/// treats it as a terminal it may act on.
fn minted(record: &Terminal) -> bool {
    !record.address.contains('/')
        && record.state == "live"
        && record.screen == "exact"
        && record.created_ms > 0
        && record.pid.is_some_and(|pid| pid > 0)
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

/// The label scan, confirmed by `terminal.get` under the same address and
/// incarnation. Cardinality is decided on every label-carrying record before
/// liveness, screen or incarnation is examined: exactly one match may proceed
/// to proof, and a second — finished, malformed or live — makes the whole
/// observation unresolved. Only an answered list with no match is
/// [`Observed::Absent`]; any failed list, failed get or absent discriminator
/// is [`Observed::Unresolved`].
pub(super) async fn scan(client: &Client, request: &str, facts: Option<&SessionFacts>) -> Observed {
    let listed = match client
        .terminal_list(ListParams {
            all: true,
            labels: BTreeMap::from([(WORKFLOW_LABEL.to_owned(), request.to_owned())]),
        })
        .await
    {
        Ok(listed) => listed,
        Err(e) => return Observed::Unresolved(format!("terminal.list failed: {e}")),
    };
    let mut labelled = listed
        .terminals
        .iter()
        .filter(|record| record.labels.get(WORKFLOW_LABEL) == Some(&request.to_owned()));
    let Some(candidate) = labelled.next() else {
        return Observed::Absent;
    };
    let matched = 1 + labelled.count();
    if matched > 1 {
        return Observed::Unresolved(format!(
            "{matched} terminals carry this request's label; none proves this identity"
        ));
    }
    if !minted(candidate) {
        return Observed::Unresolved(
            "the only label match does not prove a live identity".to_owned(),
        );
    }
    let confirmed = match read(client, &candidate.address).await {
        Some(confirmed) => confirmed,
        None => {
            return Observed::Unresolved("the matching record could not be read back".to_owned());
        }
    };
    if exact(
        &confirmed,
        request,
        Some(&facts_from_terminal(candidate, facts)),
    ) {
        Observed::Exact(Box::new(confirmed))
    } else {
        Observed::Unresolved("the read-back names another identity".to_owned())
    }
}

/// The owned document, freshly read.
pub(super) async fn refresh(client: &Client) -> Result<crate::structure::Document, String> {
    let current = client
        .doc_get(DocGetParams {
            name: "hc-tui".into(),
            on: None,
        })
        .await
        .map_err(|e| e.to_string())?;
    crate::structure::Document::decode(current.value)
}

/// What a fresh document says about a placement whose reply was uncertain.
pub(super) enum Landed {
    /// This request is `Placed` with exactly this terminal, core and route:
    /// the write landed.
    Confirmed(Written, Recoverable),
    /// This request is `Placed`, but its receipt names another identity.
    Different(Recoverable),
    /// The document read, but this request's row is not `Placed` (or is
    /// absent): this placement write did not land, so the caller's own
    /// unplaced status stands.
    Absent,
    /// The document could not be read or decoded. This proves nothing and is
    /// never reported as "not placed".
    Unreadable(String),
}

/// The one committed-receipt identity test shared by the first read and the
/// lost-acknowledgement read-back: the receipt proves exactly the observed
/// terminal (address, `created_ms` and pid), its origin epoch matches the one
/// retained for the attempt, and the row still names the originating core and
/// route and the reviewed placement (receipt excluded).
pub(super) fn same_receipt(
    record: &Recoverable,
    reviewed: Option<&super::session::Placement>,
    facts: &SessionFacts,
    epoch: &str,
) -> bool {
    if record.stage != Stage::Placed {
        return false;
    }
    if record.core() != facts.core
        || record.route() != &facts.route
        || record.request() != facts.request
    {
        return false;
    }
    if record.address.as_deref() != Some(facts.address.as_str())
        || record.created_ms != Some(facts.created_ms)
        || record.pid != facts.pid
    {
        return false;
    }
    let Some(stored) = record.placement() else {
        return false;
    };
    // The stored plan must still be the plan this caller reviewed: the same
    // reviewed placement minus its committed receipt, never a destination
    // rewritten under the same key.
    if let Some(reviewed) = reviewed
        && !same_plan(stored, reviewed)
    {
        return false;
    }
    let Some(receipt) = stored.receipt.as_ref() else {
        return false;
    };
    // The retained epoch is binding: a nonempty receipt epoch must equal the
    // epoch this attempt is fenced under, and a committed row that carries
    // its own epoch must agree with it too. Neither may be silently blank.
    if !record.epoch.is_empty() && record.epoch != epoch {
        return false;
    }
    receipt.address == facts.address
        && receipt.created_ms == facts.created_ms
        && receipt.pid == facts.pid
        && receipt.epoch == epoch
}

/// The placement a stored row carries, compared against the reviewed plan
/// without its committed receipt.
pub(super) fn same_plan(
    stored: &super::session::Placement,
    reviewed: &super::session::Placement,
) -> bool {
    stored.tab == reviewed.tab
        && stored.space == reviewed.space
        && stored.split == reviewed.split
        && stored.new_tab == reviewed.new_tab
}

/// Read back the owned document once after an uncertain placement write.
pub(super) async fn landed(
    client: &Client,
    key: &str,
    facts: &SessionFacts,
    epoch: &str,
    reviewed: Option<&super::session::Placement>,
) -> Landed {
    let current = match client
        .doc_get(DocGetParams {
            name: "hc-tui".into(),
            on: None,
        })
        .await
    {
        Ok(current) => current,
        Err(error) => return Landed::Unreadable(format!("the layout read failed: {error}")),
    };
    let document = match crate::structure::Document::decode(current.value) {
        Ok(document) => document,
        Err(error) => return Landed::Unreadable(format!("the layout did not decode: {error}")),
    };
    let mut records = match ledger(&document) {
        Ok(records) => records,
        Err(error) => return Landed::Unreadable(error),
    };
    let Some(record) = records.remove(key) else {
        return Landed::Absent;
    };
    // A row that is not `Placed` proves only that this placement write did
    // not land; it never names an acceptance to publish.
    if record.stage != Stage::Placed {
        return Landed::Absent;
    }
    if same_receipt(&record, reviewed, facts, epoch) {
        let written = Written {
            core: facts.core.clone(),
            document,
            version: current.version,
            created: None,
        };
        return Landed::Confirmed(written, record);
    }
    Landed::Different(record)
}

/// The store answer. The returned identity is always the stage the answer
/// actually proves: a `Ready` is `Placed` with the confirmed facts, an
/// `Unplaced` is `Created` with the observed facts, and an unconfirmed write
/// is never reported as placed.
pub(super) fn outcome(
    mut identity: Recoverable,
    status: SessionStatus,
    written: Option<Written>,
) -> Outcome {
    match &status {
        SessionStatus::Ready(facts) => {
            identity.stage = Stage::Placed;
            identity.address = Some(facts.address.clone());
            identity.created_ms = Some(facts.created_ms);
            identity.pid = facts.pid;
            identity.note.clear();
        }
        SessionStatus::Unplaced(facts) => {
            if identity.stage != Stage::Placed {
                identity.stage = Stage::Created;
            }
            identity.address = Some(facts.address.clone());
            identity.created_ms = Some(facts.created_ms);
            identity.pid = facts.pid;
        }
        SessionStatus::Denied(reason) | SessionStatus::Unknown(reason) => {
            identity.note = reason.clone();
        }
        SessionStatus::Pending => {}
        SessionStatus::Failed(_) => {}
    }
    Outcome::Session(Box::new(SessionResult {
        identity,
        status,
        written: written.map(Box::new),
    }))
}

/// The owned document as the watcher last read it, refusing to answer from a
/// failed read: a stale or empty copy is never coverage. Only a successful
/// read of the watched document counts, which also covers the case where the
/// document has never been written (an empty ledger is authoritative then).
pub(super) fn owned(view: &hc_proto::watch::View) -> Result<crate::structure::Document, String> {
    if view.link != hc_proto::watch::Link::Online || view.rpc != hc_proto::watch::Link::Online {
        return Err("The core is offline; attempts are unavailable".into());
    }
    if view.inventory.is_stale() {
        return Err("The core inventory is stale; attempts are unavailable".into());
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
