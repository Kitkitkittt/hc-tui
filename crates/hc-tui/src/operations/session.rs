//! Explicit session lifecycle: one reviewed shell or core-installed template
//! terminal, submitted once, cancellable before submission, and reconciled by
//! exact Core record after a lost or ambiguous acknowledgement — never by a
//! relaunch, a title, or an alias.
//!
//! **Identity.** [`SessionTarget::route`] is a raw stable machine id
//! (`machine.list`'s `MachineView::id`); a terminal address and
//! `terminal.run.on` live in this core's alias namespace. [`resolve_on`] is
//! the only conversion. An alias or a title is never identity.
//!
//! **Durability.** The intent ledger is an additive [`LEDGER`] member of the
//! existing owned `hc-tui` document — no second document and no watcher seam;
//! it is already watched, so [`recoverable`] enumerates unresolved attempts
//! from a fresh start. The intent is CAS-written before the launch.
//!
//! **Never replayed.** `terminal.run` is called once per request. A lost
//! reply, a lost layout acknowledgement, or a reopened store settles the
//! record from `terminal.get` or a workflow-label scan. A missing record is
//! `Unknown`, never a retry and never a failure claim.
//!
//! **Fail closed.** A remote start is refused: `terminal.run` targets a
//! machine by its mutable alias, and no conditional stable-id launch exists
//! in the current schema. Exact interactive resume needs an
//! expected-incarnation fence on `terminal.attach` that Core 0.1.23 and the
//! pinned schema lack. An approved agent route needs a verified Fabric grant.
//! Each is reported with nothing sent.
use super::*;
use crate::structure::Document;

use hc_proto::{machine::MachineView, watch::View};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The ledger member of the owned `hc-tui` document.
pub const LEDGER: &str = "sessions";

/// The label every launched terminal carries; a recovery scans for exactly
/// this value under this key. It holds the request id, never a title.
pub const WORKFLOW_LABEL: &str = "hc-tui.session";

/// Why an exact resume cannot be offered under the current protocol.
pub const RESUME_BLOCKED: &str = "exact resume unsupported: attach has no expected-incarnation fence, so a \
     replacement could receive input";

/// Why a remote start is refused under the current protocol.
pub const REMOTE_BLOCKED: &str = "remote start unsupported: terminal.run targets a machine by mutable alias \
     and offers no conditional stable-id launch";

/// Where the broker record lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Route {
    /// This core's own terminals (`t7`).
    Local,
    /// A machine this core added: its raw stable id, never its alias.
    Machine(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTarget {
    /// The connected core's permanent id (`hello.core.id`).
    pub core: String,
    pub route: Route,
}

impl SessionTarget {
    pub fn local(core: &str) -> Self {
        Self {
            core: core.to_owned(),
            route: Route::Local,
        }
    }
}

/// What may start: the machine's own shell, or a template the core installed.
/// A raw arbitrary program is not expressible, and `machine.exec` never
/// authorizes a launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Application {
    Shell,
    Template { name: String, task: Vec<String> },
}

impl Application {
    pub fn argv(&self) -> Vec<String> {
        match self {
            Self::Shell => Vec::new(),
            Self::Template { name, task } => {
                let mut argv = vec![name.clone()];
                argv.extend(task.iter().cloned());
                argv
            }
        }
    }
}

/// An accepted existing terminal, placed through the same seam as a submit.
#[derive(Clone)]
pub struct PlaceRequest {
    /// The accepted identity: its address and `created_ms` are the fence.
    pub facts: SessionFacts,
    pub request: SessionRequest,
}

/// One reviewed launch: the manager's reviewed [`Creation`] carried
/// verbatim plus its authoritative target and application.
#[derive(Clone)]
pub struct SessionRequest {
    /// A collision-resistant opaque id: the ledger key and label value.
    pub request: String,
    pub target: SessionTarget,
    pub application: Application,
    pub cwd: String,
    pub creation: Creation,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReviewDenied {
    /// Fix these fields and review again.
    Fix(Vec<(String, String)>),
    /// A live terminal already carries this request's label: offer it,
    /// never a New row.
    Existing(Box<SessionFacts>),
    /// A supported route the caller must take instead; nothing is sent.
    Blocked(String),
}

impl ReviewDenied {
    fn fix(reason: impl Into<String>) -> Self {
        Self::Fix(vec![("session".to_owned(), reason.into())])
    }
}

/// A launched terminal's exact identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFacts {
    pub core: String,
    pub route: Route,
    pub request: String,
    /// The core's public address (`t7`).
    pub address: String,
    pub created_ms: u64,
    pub pid: Option<u32>,
}

/// The ledger's timing for one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Stage {
    /// Written before `terminal.run`; the launch may not have reached it.
    Intent,
    /// The core returned the terminal (or a scan found it); not placed.
    Created,
    /// The structural edit is in the owned layout.
    Placed,
    /// No ambiguity remains; kept, never replayed.
    Settled,
}

/// One durable intent, stored and enumerated without a serialized
/// [`Creation`] (which is not a wire type).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recoverable {
    pub(crate) core: String,
    pub(crate) route: Route,
    pub(crate) request: String,
    pub(crate) stage: Stage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) created_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pid: Option<u32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) note: String,
    /// The reviewed working directory: part of the context fingerprint that
    /// keeps a blind identical re-create from being the default.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) cwd: String,
    /// The reviewed program (`argv`), likewise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) argv: Vec<String>,
    /// The origin process epoch the record was written under. A later
    /// observation on a different epoch means this core restarted, so the
    /// stored address/`created_ms`/pid can describe another incarnation.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) epoch: String,
    #[serde(flatten)]
    pub(crate) extra: BTreeMap<String, Value>,
}

impl Recoverable {
    pub fn core(&self) -> &str {
        &self.core
    }
    pub fn route(&self) -> &Route {
        &self.route
    }
    pub fn request(&self) -> &str {
        &self.request
    }
    pub fn note(&self) -> &str {
        &self.note
    }
    pub fn facts(&self) -> Option<SessionFacts> {
        Some(SessionFacts {
            core: self.core.clone(),
            route: self.route.clone(),
            request: self.request.clone(),
            address: self.address.clone()?,
            created_ms: self.created_ms?,
            pid: self.pid,
        })
    }
    /// The status this stored record supports, with no new information.
    pub fn status(&self) -> SessionStatus {
        match (self.stage, self.facts()) {
            (Stage::Settled, _) => SessionStatus::Failed(note_or(self, "settled")),
            (_, Some(facts)) if self.stage == Stage::Placed => SessionStatus::Ready(facts),
            (_, Some(facts)) => SessionStatus::Unplaced(facts),
            (Stage::Intent, None) => SessionStatus::Pending,
            _ => SessionStatus::Unknown(note_or(self, "awaiting core record")),
        }
    }
}

fn note_or(record: &Recoverable, fallback: &str) -> String {
    if record.note.is_empty() {
        fallback.to_owned()
    } else {
        record.note.clone()
    }
}

/// A submit's or a reconcile's status.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionStatus {
    Pending,
    /// Placed in the owned layout; `SessionResult::written` carries the
    /// confirmed document version for the UI's own fence.
    Ready(SessionFacts),
    /// The terminal exists but its structural edit is not confirmed: expose
    /// it for recovery, never create a replacement.
    Unplaced(SessionFacts),
    /// Refused before or by the core; nothing was launched.
    Denied(String),
    /// Attempted with no observable record yet; reconcile, never replay.
    Unknown(String),
    Failed(String),
}

/// One store answer: the durable identity plus the status.
pub struct SessionResult {
    pub identity: Recoverable,
    pub status: SessionStatus,
    /// Present only on `Ready`: the confirmed layout document and version.
    pub written: Option<Box<Written>>,
}

impl std::fmt::Debug for SessionResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionResult")
            .field("identity", &self.identity)
            .field("status", &self.status)
            .field("written", &self.written.as_ref().map(|w| w.version))
            .finish()
    }
}

/// A reviewed intent: submitting it is the only path to a launch, and it may
/// be consumed exactly once.
pub struct Review(SessionRequest);

impl Review {
    pub fn request(&self) -> &SessionRequest {
        &self.0
    }
    /// Submit exactly once.
    pub fn submit(self) -> Action {
        Action::CreateSession(Box::new(self.0))
    }
    /// Cancel before submission: nothing is written, sent or launched.
    pub fn cancel(self) {}
}

/// The alias a route must name for `terminal.run.on`. Remote starts are
/// refused outright — the alias is mutable and the schema has no
/// conditional stable-id launch.
pub fn resolve_on(
    route: &Route,
    _machines: Option<&[MachineView]>,
) -> Result<Option<String>, String> {
    match route {
        Route::Local => Ok(None),
        Route::Machine(_) => Err(REMOTE_BLOCKED.into()),
    }
}

/// The ledger stored in the owned document. Absent is empty; a present but
/// malformed member is a hard error — no prior intent may be dropped or
/// silently replaced.
pub(super) fn ledger(document: &Document) -> Result<BTreeMap<String, Recoverable>, String> {
    match document.extra.get(LEDGER) {
        None => Ok(BTreeMap::new()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|e| format!("malformed session ledger: {e}")),
    }
}

pub(super) fn set_ledger(document: &mut Document, records: &BTreeMap<String, Recoverable>) {
    if let Ok(value) = serde_json::to_value(records) {
        document.extra.insert(LEDGER.to_owned(), value);
    }
}

/// Unresolved attempts on this core, from the watched document — the
/// fresh-start enumeration. `Err` means the ledger could not be read (an
/// unsupported layout schema or a malformed member), so the caller must say
/// coverage is unknown rather than show an empty list.
pub fn recoverable(view: &View) -> Result<Vec<Recoverable>, String> {
    let Some(core) = view.core.as_ref().map(|c| c.id.clone()) else {
        return Ok(Vec::new());
    };
    // A failed or missing read is unknown coverage, never an empty list.
    let document = super::session_rpc::owned(view)?;
    // Only attempts whose terminal is not known placed are recoverable: a
    // placed session must never block or re-offer an explicit future one.
    let mut records: Vec<_> = ledger(&document)?
        .into_values()
        .filter(|record| {
            record.core == core && matches!(record.stage, Stage::Intent | Stage::Created)
        })
        .collect();
    records.sort_by(|a, b| a.request.cmp(&b.request));
    Ok(records)
}

/// Why an exact interactive resume of `identity` cannot be offered yet. It
/// is a refusal reason, not a launch: `terminal.attach` cannot fence the
/// expected incarnation, so a replacement could receive reviewed input.
pub fn resume_refusal(identity: &Recoverable) -> &'static str {
    let _ = identity;
    RESUME_BLOCKED
}

/// Adopt a terminal this core already runs into the owned layout, using the
/// same placement seam a submit uses. Nothing is launched and nothing is
/// inferred: the caller names the accepted address and incarnation, and the
/// placement is fenced against it before any structural edit. A refused or
/// lost placement reports `Denied`/`Unplaced` with no second launch.
pub fn place(
    request: SessionRequest,
    address: String,
    created_ms: u64,
    pid: Option<u32>,
) -> Result<Action, String> {
    if request.request.is_empty() {
        return Err("The request needs an opaque id".into());
    }
    if address.is_empty() || address.contains('/') {
        return Err("Only an exact local terminal of this core can be placed".into());
    }
    if let Err(reason) = resolve_on(&request.target.route, None) {
        return Err(reason);
    }
    // `created_ms` is the incarnation fence: absent is never promotable.
    if created_ms == 0 {
        return Err("The terminal has no observed incarnation".into());
    }
    Ok(Action::PlaceSession(Box::new(PlaceRequest {
        facts: SessionFacts {
            core: request.target.core.clone(),
            route: request.target.route.clone(),
            request: request.request.clone(),
            address,
            created_ms,
            pid,
        },
        request,
    })))
}

/// Reconcile a stored identity. It never launches.
pub fn settle(identity: Recoverable) -> Action {
    Action::ReconcileSession {
        identity: Box::new(identity),
    }
}

/// Review a form's intent against the live view. It reads the view and the
/// watched ledger only; nothing is sent.
pub fn review(view: &View, mut request: SessionRequest) -> Result<Review, ReviewDenied> {
    let core = view
        .core
        .as_ref()
        .map(|c| c.id.as_str())
        .unwrap_or_default();
    if core.is_empty() || core != request.target.core {
        return Err(ReviewDenied::fix("Core identity changed; review again"));
    }
    if view.link != Link::Online || view.rpc != Link::Online {
        return Err(ReviewDenied::fix("The core connection is not online"));
    }
    if let Err(reason) = resolve_on(&request.target.route, view.machines.as_deref()) {
        return Err(ReviewDenied::Blocked(reason));
    }
    if request.application.argv() != request.creation.params.argv
        || (request.creation.params.argv.is_empty()
            != matches!(request.application, Application::Shell))
    {
        return Err(ReviewDenied::Blocked(
            "the application does not match the reviewed program".into(),
        ));
    }
    if request.request.is_empty() {
        return Err(ReviewDenied::fix("The request needs an opaque id"));
    }
    request
        .creation
        .params
        .labels
        .insert(WORKFLOW_LABEL.to_owned(), request.request.clone());
    request
        .creation
        .params
        .labels
        .entry("herdr.seen".to_owned())
        .or_insert_with(|| "0".to_owned());
    if let Some(existing) = live_for(view, &request) {
        return Err(ReviewDenied::Existing(Box::new(existing)));
    }
    let document = crate::project::layout_document(view)
        .map_err(|e| ReviewDenied::fix(format!("Layout unavailable: {e}")))?;
    let records = ledger(&document).map_err(ReviewDenied::fix)?;
    let identity = record_for(&request);
    if records.contains_key(&request.request) {
        return Err(ReviewDenied::fix(
            "This request was already submitted; reconcile it instead",
        ));
    }
    // Any unresolved attempt on this core and route blocks every new
    // review: a reopened draft uses new request, tab and workspace
    // identities, and a changed placement name, cwd or program proves
    // nothing while the earlier launch's outcome is unknown.
    if let Some(open) = records
        .values()
        .find(|record| open_attempt(record, &identity))
    {
        return Err(ReviewDenied::Blocked(format!(
            "Session start is blocked until this core's unfinished attempt \
             ({}) is reconciled: create a replacement only after that \
             attempt is known",
            open.request
        )));
    }
    super::rpc::validate_creation(&request.creation, &document).map_err(ReviewDenied::fix)?;
    Ok(Review(request))
}

/// Any earlier record on this core and route whose outcome is not known yet
/// (`Intent` or `Created`). While an attempt is ambiguous nothing about it is
/// safe to compare: a reopened draft generates a new request id, a new tab
/// identity and a new workspace identity, and a different placement name is
/// not evidence that the earlier launch never happened. So the block is
/// route-wide and is lifted only by reconciling that attempt. A settled
/// record or a placed one is a completed session and never blocks.
pub(super) fn open_attempt(record: &Recoverable, identity: &Recoverable) -> bool {
    matches!(record.stage, Stage::Intent | Stage::Created)
        && record.core == identity.core
        && record.route == identity.route
}

/// The one live terminal already carrying this request's workflow label. Two
/// candidates are ambiguous and yield none: review then refuses on the
/// duplicate submit rather than promote either.
fn live_for(view: &View, request: &SessionRequest) -> Option<SessionFacts> {
    if request.target.route != Route::Local {
        return None;
    }
    let mut candidates = view.inventory.terminals().values().filter(|terminal| {
        terminal.state == "live"
            && terminal.labels.get(WORKFLOW_LABEL) == Some(&request.request)
            && !terminal.address.contains('/')
    });
    let terminal = candidates.next()?;
    candidates.next().is_none().then(|| SessionFacts {
        core: request.target.core.clone(),
        route: request.target.route.clone(),
        request: request.request.clone(),
        address: terminal.address.clone(),
        created_ms: terminal.created_ms,
        pid: terminal.pid,
    })
}

/// The ledger record a submit starts from, carrying the reviewed context so a
/// blind identical re-create is refused before and inside the write.
pub(super) fn record_for(request: &SessionRequest) -> Recoverable {
    Recoverable {
        core: request.target.core.clone(),
        route: request.target.route.clone(),
        request: request.request.clone(),
        stage: Stage::Intent,
        address: None,
        created_ms: None,
        pid: None,
        note: String::new(),
        cwd: request.cwd.clone(),
        argv: request.application.argv(),
        epoch: String::new(),
        extra: BTreeMap::new(),
    }
}
