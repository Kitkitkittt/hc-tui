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
//! **Durability.** The attempt ledger is an additive [`LEDGER`] member of the
//! existing owned `hc-tui` document — no second document and no watcher seam;
//! it is already watched, so [`recoverable`] enumerates unresolved attempts
//! from a fresh start. An attempt is `Reserved` (its reviewed identity,
//! cwd, program and canonical placement) through one CAS write, then claimed:
//! its original invocation sends `terminal.run` exactly once only after its
//! own successful claim reply. See `session_ledger` for the stages and
//! `session_rpc`/`session_settle` for the calls.
//!
//! **Never replayed.** A request id never launches again. A lost claim, run
//! or placement acknowledgement is `Unknown` and is reconciled from Core's
//! own records; a missing record proves nothing and is never a retry.
//!
//! **Explicit distinct consent.** An intentionally separate launch under an
//! unresolved attempt is refused unless every unresolved request id on this
//! core and route was acknowledged, and that exact set still matches inside
//! the reservation CAS. No lease, takeover or read-back-then-send exists.
//!
//! **Fail closed.** A remote start is refused: `terminal.run` targets a
//! machine by its mutable alias, and no conditional stable-id launch exists
//! in the current schema. Exact interactive resume needs an
//! expected-incarnation fence on `terminal.attach` that Core 0.1.23 and the
//! pinned schema lack. An approved agent route needs a verified Fabric grant.
//! Each is reported with nothing sent.
use super::*;
use hc_proto::{
    machine::MachineView,
    watch::{Link, View},
};
use serde::{Deserialize, Serialize};

pub use super::session_fence::{
    ManagedPlacement, ManagedRefused, ManagedSession, managed_at, managed_local,
};
pub use super::session_ledger::{
    Finished, LEDGER, NewTab, Placement, PlacementReceipt, Recoverable, SplitPlacement,
    WORKFLOW_LABEL, receipt, recent_receipts, recent_retirements, recoverable, unresolved,
};
pub(crate) use super::session_ledger::{Stage, ledger, unresolved_on};
pub use super::session_place::{PlacementProof, SplitAnchor};

/// Why an exact resume cannot be offered under the current protocol.
pub const RESUME_BLOCKED: &str = "exact resume unsupported: attach has no expected-incarnation fence, so a \
     replacement could receive input";

/// Why a legacy create is refused when the managed path cannot run it. The
/// reviewed `Review::submit()` path is the only launch; see the open
/// release blocker in `docs/progress.md`.
pub const UNMANAGED_BLOCKED: &str = "legacy creation unsupported: a new tab or split without a reviewed \
     session has no claimable request id, so nothing was sent";

/// Why a stored split reviewed before the anchor was persisted cannot be
/// recovered: its address alone cannot fence the incarnation behind it.
pub const LEGACY_SPLIT_BLOCKED: &str = "legacy split placement unsupported: the stored plan has only \
     the target address, and no reviewed incarnation that would prove the live terminal behind it";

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
    /// The exact identity of an existing split target, sampled from the live
    /// watch before review and carried into the persisted plan. It is never
    /// read again after the launch.
    pub split_anchor: Option<SplitAnchor>,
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

/// A reviewed launch: submitting it is the only path to a launch, and it
/// may be consumed exactly once. It carries the exact unresolved request ids
/// its confirmation acknowledged, compared again inside the reservation CAS.
pub struct Review {
    request: SessionRequest,
    /// The placement derived once, from the reviewed view's document. Submit
    /// carries it, so dispatch never re-derives the target tab from a later
    /// live read.
    placement: Placement,
    acknowledged: Vec<String>,
}

impl Review {
    pub fn request(&self) -> &SessionRequest {
        &self.request
    }
    /// The reviewed placement, as derived from the document at review time.
    pub fn placement(&self) -> &Placement {
        &self.placement
    }
    /// Submit exactly once.
    pub fn submit(self) -> Action {
        Action::CreateSession {
            request: Box::new(self.request),
            placement: Some(Box::new(self.placement)),
            acknowledged: self.acknowledged,
        }
    }

    /// Submit an ordinary form creation through the same reserved/claimed
    /// authority, carrying this review's placement and acknowledged set.
    pub fn submit_shell(self) -> Action {
        Action::CreateShell {
            request: Box::new(self.request),
            placement: Some(Box::new(self.placement)),
            acknowledged: self.acknowledged,
        }
    }
    /// The exact unresolved request ids on this core and route that the
    /// caller must show before submitting an intentionally separate launch.
    pub fn acknowledged(&self) -> &[String] {
        &self.acknowledged
    }

    /// Cancel before submission: nothing is written, sent or launched.
    pub fn cancel(self) {}
}

/// One reviewed retirement: the exact stored record the caller read, plus
/// the claimant token this invocation will write the retirement under.
pub struct SessionCancel {
    /// The exact record the caller read: its identity, stage and claimant are
    /// compared inside the CAS, so a claim or replacement in between refuses.
    pub recorded: Recoverable,
    /// This invocation's own token. Comparing it inside the CAS proves the
    /// record is still the exact reservation that was read.
    pub claimant: String,
}

/// Retire a stored, still-`Reserved` attempt without a launch: an exact CAS
/// to `NotDispatched`. It reads the live view only to prove the core this
/// attempt belongs to is the connected one, and never claims or sends.
pub fn retract(view: &View, identity: &Recoverable) -> Result<Action, ReviewDenied> {
    let core = view
        .core
        .as_ref()
        .map(|core| core.id.as_str())
        .unwrap_or_default();
    if core.is_empty() || core != identity.core {
        return Err(ReviewDenied::fix("Core identity changed; review again"));
    }
    if view.link != Link::Online || view.rpc != Link::Online {
        return Err(ReviewDenied::fix("The core connection is not online"));
    }
    if identity.stage != Stage::Reserved {
        return Err(ReviewDenied::Blocked(
            "Only an unclaimed reservation can be retired; reconcile this attempt instead".into(),
        ));
    }
    // The record must not already name a terminal: that would be a launch
    // this path must reconcile, not retire hopefully.
    if identity.address.is_some() || identity.created_ms.is_some() {
        return Err(ReviewDenied::Blocked(
            "This attempt already names a terminal; reconcile it instead".into(),
        ));
    }
    Ok(Action::CancelSession(Box::new(SessionCancel {
        recorded: identity.clone(),
        // Minted here, not read from the record: a reply-less write leaves
        // the attempt unretired and still named by its original id.
        claimant: fresh_request_id().map_err(ReviewDenied::fix)?,
    })))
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

/// Why an exact interactive resume of `identity` cannot be offered yet. It
/// is a refusal reason, not a launch: `terminal.attach` cannot fence the
/// expected incarnation, so a replacement could receive reviewed input.
pub fn resume_refusal(identity: &Recoverable) -> &'static str {
    let _ = identity;
    RESUME_BLOCKED
}

/// Read the stored placement and, for a split, observe the exact live anchor
/// on the current watch. This is disclosure only; it sends no RPC.
pub fn review_stored_placement(
    view: &View,
    identity: &Recoverable,
) -> Result<Option<SplitAnchor>, ReviewDenied> {
    let core = view
        .core
        .as_ref()
        .map(|c| c.id.as_str())
        .unwrap_or_default();
    if core.is_empty() || core != identity.core {
        return Err(ReviewDenied::fix("Core identity changed; review again"));
    }
    if view.link != Link::Online || view.rpc != Link::Online {
        return Err(ReviewDenied::fix("The core connection is not online"));
    }
    if let Err(reason) = resolve_on(&identity.route, view.machines.as_deref()) {
        return Err(ReviewDenied::Blocked(reason));
    }
    if identity.stage != Stage::Created {
        return Err(ReviewDenied::Blocked(
            "Only a created, unplaced attempt can be placed".into(),
        ));
    }
    if identity.facts().is_none() {
        return Err(ReviewDenied::Blocked(
            "This attempt has no exact terminal to place yet".into(),
        ));
    }
    let Some(placement) = identity.placement() else {
        return Err(ReviewDenied::Blocked(
            "This attempt has no reviewed placement to apply".into(),
        ));
    };
    if placement.split.is_some() == placement.new_tab.is_some() || placement.receipt.is_some() {
        return Err(ReviewDenied::Blocked(
            "The stored placement cannot be applied".into(),
        ));
    }
    // The stored tab must still be the document's canonical tab.
    let document = super::session_rpc::owned(view).map_err(ReviewDenied::fix)?;
    let (layout_tab, layout_space) =
        super::rebase::canonical(&document, &placement.tab, &placement.space);
    if layout_tab != placement.tab || layout_space != placement.space {
        return Err(ReviewDenied::fix(
            "The stored placement is no longer canonical",
        ));
    }
    let Some(split) = placement.split.as_ref() else {
        return Ok(None);
    };
    if split.target.contains('/') {
        return Err(ReviewDenied::fix(
            "The stored split target is not a local address",
        ));
    }
    // The reviewed identity was frozen with the plan. A record written before
    // it existed has only an address, which proves nothing about the live
    // terminal behind that address, so it is refused rather than completed
    // from the current watch.
    let Some(reviewed) = split.anchor.as_ref() else {
        return Err(ReviewDenied::Blocked(LEGACY_SPLIT_BLOCKED.into()));
    };
    if reviewed.address != split.target {
        return Err(ReviewDenied::fix(
            "The stored split anchor names another target; review again",
        ));
    }
    // The split is offered only when the durable tab root still holds the
    // reviewed target leaf: a rootless tab is never rebuilt from inventory.
    super::guarded_layout::recovered_split_root(
        &document,
        &placement.tab,
        &placement.space,
        &split.target,
    )
    .map_err(ReviewDenied::fix)?;
    // Disclosure is the persisted identity, and only when the live record is
    // still exactly that incarnation.
    let live = live_split_anchor(view, &split.target).map_err(|()| {
        ReviewDenied::fix("The stored split anchor is not live in the current view")
    })?;
    if &live != reviewed {
        return Err(ReviewDenied::fix(
            "The stored split anchor was replaced since review; the placement is refused",
        ));
    }
    Ok(Some(reviewed.clone()))
}

/// The exact anchor a *launch review* freezes from the live watch.
fn watched_split_anchor(view: &View, target: &str) -> Result<SplitAnchor, ReviewDenied> {
    live_split_anchor(view, target)
        .map_err(|()| ReviewDenied::fix("The exact split anchor is not live in the current view"))
}

/// What the live watch reports for `target`: the exact address, `created_ms`
/// and pid of a live local terminal. The caller decides what an absent one
/// means; the anchor is never assembled from anything but those values.
fn live_split_anchor(view: &View, target: &str) -> Result<SplitAnchor, ()> {
    if view.inventory.is_stale() || target.contains('/') {
        return Err(());
    }
    view.inventory
        .get(target)
        .filter(|terminal| terminal.address == target && terminal.state == "live")
        .and_then(|terminal| {
            let pid = terminal.pid?;
            (terminal.created_ms != 0 && pid != 0).then(|| SplitAnchor {
                address: terminal.address.clone(),
                created_ms: terminal.created_ms,
                pid,
            })
        })
        .ok_or(())
}

/// Confirm only the anchor disclosed by the review. The backend revalidates
/// both terminal identities before every document CAS attempt.
pub fn place_stored(
    view: &View,
    identity: &Recoverable,
    anchor: Option<SplitAnchor>,
) -> Result<Action, ReviewDenied> {
    if review_stored_placement(view, identity)? != anchor {
        return Err(ReviewDenied::fix("The split anchor changed; review again"));
    }
    let Some(anchor) = anchor else {
        // No split: a plain new-tab placement needs no live anchor.
        if identity
            .placement()
            .is_some_and(|placement| placement.split.is_some())
        {
            return Err(ReviewDenied::fix(
                "The stored split has no reviewed anchor; review again",
            ));
        }
        return Ok(Action::PlaceSession(Box::new(identity.clone())));
    };
    let facts = identity
        .facts()
        .ok_or_else(|| ReviewDenied::fix("This attempt has no exact terminal to place"))?;
    Ok(Action::PlaceProvenSession {
        identity: Box::new(identity.clone()),
        proof: Box::new(PlacementProof {
            request: identity.request().to_owned(),
            core: identity.core().to_owned(),
            route: identity.route().clone(),
            facts,
            anchor: Some(anchor),
        }),
    })
}

/// Reconcile a stored identity. It never launches.
pub fn settle(identity: Recoverable) -> Action {
    Action::ReconcileSession {
        identity: Box::new(identity),
    }
}

/// Review a launch against the live view. It reads the view and the watched
/// ledger only; nothing is sent. An unresolved attempt elsewhere does not
/// block the review: distinct consent is compared inside the reservation
/// CAS, against the exact ids this review shows.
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
    if request.creation.params.on.is_some() {
        return Err(ReviewDenied::Blocked(REMOTE_BLOCKED.into()));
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
    let document = super::session_rpc::owned(view).map_err(ReviewDenied::fix)?;
    let records = ledger(&document).map_err(ReviewDenied::fix)?;
    if records.contains_key(&request.request) {
        return Err(ReviewDenied::fix(
            "This request was already submitted; reconcile it instead",
        ));
    }
    // The split's exact incarnation is frozen from the current watch before
    // the plan is derived, so the persisted plan carries the identity this
    // review observed and never one read again later.
    if let Change::Split { target, .. } = &request.creation.edit.change {
        let anchor = watched_split_anchor(view, target)?;
        if request.creation.edit.incarnations.get(target) != Some(&anchor.created_ms) {
            return Err(ReviewDenied::fix("The split anchor changed; review again"));
        }
        request.split_anchor = Some(anchor);
    } else {
        request.split_anchor = None;
    }
    // The reviewed placement is derived once, here, and carried through
    // submit; a later live cwd never replaces it.
    let placement =
        super::session_launch::placement_of(&request, &document).map_err(ReviewDenied::fix)?;
    super::session_launch::validate_placement(&request, &placement, &document)
        .map_err(ReviewDenied::fix)?;
    // The exact unresolved ids: the caller shows these and, only if the
    // operator acknowledges each, submits with them in `acknowledged`.
    let mut acknowledged: Vec<String> =
        unresolved_on(&records, &request.target.core, &request.target.route)
            .keys()
            .map(|id| (*id).clone())
            .collect();
    acknowledged.sort();
    Ok(Review {
        request,
        placement,
        acknowledged,
    })
}

/// A collision-resistant opaque request id from the OS.
pub fn fresh_request_id() -> Result<String, String> {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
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
