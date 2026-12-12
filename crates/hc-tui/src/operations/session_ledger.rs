//! The durable session ledger: one additive member of the owned `hc-tui`
//! document. It stores each reviewed attempt's identity, stage and observed
//! facts, and enumerates the unresolved ones for a fresh start.
use super::session::{Route, SessionFacts, SessionStatus, SplitAnchor};
use crate::structure::Document;
use hc_proto::watch::View;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The ledger member of the owned `hc-tui` document.
pub const LEDGER: &str = "sessions";

/// The per-record claimant token a reservation is written under. It is an
/// additive member of the record's unknown-field map, not a new document.
const CLAIMANT: &str = "claimant";

/// The label every launched terminal carries; a recovery scans for exactly
/// this value under this key. It holds the request id, never a title.
pub const WORKFLOW_LABEL: &str = "hc-tui.session";

/// The ledger's timing for one request. `Reserved` is the only stage a
/// claimant may still send from; `Intended` is an older client's
/// pre-reservation write and never grants authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// Written before `terminal.run` by a client without reservations: no
    /// proof either way, so every read treats it as claimed-and-maybe-sent.
    #[serde(alias = "intent")]
    Intended,
    /// Reserved by this client; only its claimant may claim it through CAS.
    Reserved,
    /// The reservation was consumed: the original invocation may have sent.
    Claimed,
    /// Proven that no terminal ran: a pre-send failure or a retirement.
    #[serde(alias = "settled")]
    NotDispatched,
    /// The core returned the terminal (or an exact recovery found it).
    Created,
    /// The structural edit and its exact receipt are in the owned layout.
    Placed,
}

/// One durable attempt, stored and enumerated without a serialized
/// [`SessionRequest`](super::session::SessionRequest) (which is not a wire
/// type). Records written before `placement` existed keep their facts and
/// read as unresolved without placement authority.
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
    /// The reviewed working directory: part of the attempt's identity.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) cwd: String,
    /// The reviewed program (`argv`), likewise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) argv: Vec<String>,
    /// The reviewed canonical placement and, once `Placed`, its receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) placement: Option<Placement>,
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
    /// The reviewed placement and, once `Placed`, its exact receipt.
    pub fn placement(&self) -> Option<&Placement> {
        self.placement.as_ref()
    }
    /// The observed terminal's address, when any was recorded.
    pub(crate) fn address(&self) -> Option<&str> {
        self.address.as_deref()
    }
    /// The reviewed working directory: part of the attempt's immutable review.
    pub(crate) fn cwd(&self) -> &str {
        &self.cwd
    }
    /// The reviewed program, likewise immutable across a launch.
    pub(crate) fn argv(&self) -> &[String] {
        &self.argv
    }
    /// The claimant token the reservation was written under. Records from an
    /// older client carry none and are therefore unclaimable.
    pub(crate) fn claimant(&self) -> Option<&str> {
        self.extra.get(CLAIMANT).and_then(Value::as_str)
    }
    /// Stamp this record with the claimant token that may claim it.
    pub(crate) fn set_claimant(&mut self, claimant: &str) {
        self.extra
            .insert(CLAIMANT.to_owned(), Value::String(claimant.to_owned()));
    }
    /// Record the exact terminal this invocation's own claim produced:
    /// `Claimed` → `Created` with its facts, its origin epoch and no note.
    /// Refused when the row is not exactly `Claimed`, so a finalized or
    /// foreign row is never overwritten by an observation.
    pub(crate) fn accept(&mut self, facts: &SessionFacts, epoch: &str) -> Result<(), String> {
        if self.stage != Stage::Claimed {
            return Err(
                "Only this invocation's own claimed attempt may record a terminal".to_owned(),
            );
        }
        self.stage = Stage::Created;
        self.address = Some(facts.address.clone());
        self.created_ms = Some(facts.created_ms);
        self.pid = facts.pid;
        if !epoch.is_empty() {
            self.epoch = epoch.to_owned();
        }
        self.note.clear();
        Ok(())
    }

    /// Record a documented pre-spawn refusal on this invocation's own claim:
    /// `Claimed` → the older `NotDispatched` retirement, with its reason.
    /// Refused for any other stage: a finalized row is never revived.
    pub(crate) fn retire(&mut self, note: &str, epoch: &str) {
        debug_assert_eq!(self.stage, Stage::Claimed, "the caller fences the stage");
        self.stage = Stage::NotDispatched;
        if !epoch.is_empty() {
            self.epoch = epoch.to_owned();
        }
        if !note.is_empty() {
            self.note = note.to_owned();
        }
    }

    /// The committed version only when the receipt agrees with the stored terminal.
    pub(crate) fn confirmed_placement_version(&self, facts: &SessionFacts) -> Option<u64> {
        if !super::session_rpc::same_receipt(self, None, facts, &self.epoch) {
            return None;
        }
        self.placement
            .as_ref()?
            .receipt
            .as_ref()
            .map(|receipt| receipt.version)
    }

    /// The status this stored record supports, with no new information.
    pub fn status(&self) -> SessionStatus {
        match (self.stage, self.facts()) {
            (Stage::NotDispatched, _) => SessionStatus::Denied(note_or(self, "not dispatched")),
            (Stage::Placed, Some(facts)) if self.confirmed_placement_version(&facts).is_some() => {
                SessionStatus::Ready(facts)
            }
            (Stage::Placed, _) => {
                SessionStatus::Unknown("placed without a matching receipt".into())
            }
            (_, Some(facts)) => SessionStatus::Unplaced(facts),
            (Stage::Reserved, None) => SessionStatus::Pending,
            (Stage::Intended | Stage::Claimed, None) => SessionStatus::Unknown(note_or(
                self,
                "claimed without a matching record: it may have been sent",
            )),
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

/// The ledger stored in the owned document. Absent is empty; a present but
/// malformed member is a hard error — no prior intent may be dropped or
/// silently replaced.
pub(crate) fn ledger(document: &Document) -> Result<BTreeMap<String, Recoverable>, String> {
    match document.extra.get(LEDGER) {
        None => Ok(BTreeMap::new()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|e| format!("malformed session ledger: {e}")),
    }
}

pub(crate) fn set_ledger(document: &mut Document, records: &BTreeMap<String, Recoverable>) {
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
        .filter(|record| record.core == core && unresolved(record.stage))
        .collect();
    records.sort_by(|a, b| a.request.cmp(&b.request));
    Ok(records)
}

/// Whether a stored stage still leaves room for an unknown or pending
/// terminal. `Placed` and `NotDispatched` are finished.
pub fn unresolved(stage: Stage) -> bool {
    !matches!(stage, Stage::Placed | Stage::NotDispatched)
}

/// The exact stored record for `request` on this core, whatever its stage —
/// the lookup a lost placement acknowledgement needs, so a confirmed receipt
/// is never invisible merely because recovery lists only unresolved ones.
pub fn receipt(view: &View, request: &str) -> Result<Option<Recoverable>, String> {
    let document = super::session_rpc::owned(view)?;
    Ok(ledger(&document)?.remove(request))
}

/// The most recent confirmed receipts (`Placed` first), newest first and
/// bounded, for the manager to show what already exists. They are read-only
/// history: nothing here can launch or be adopted again.
pub fn recent_receipts(view: &View, limit: usize) -> Result<Vec<Recoverable>, String> {
    let document = super::session_rpc::owned(view)?;
    let mut records: Vec<_> = ledger(&document)?
        .into_values()
        .filter(|record| record.stage == Stage::Placed)
        .collect();
    records.sort_by(|a, b| {
        b.created_ms
            .cmp(&a.created_ms)
            .then_with(|| b.request.cmp(&a.request))
    });
    records.truncate(limit);
    Ok(records)
}

/// A finished attempt's exact disposition, as the stored ledger proves it.
/// Read-only: nothing derived here can launch, adopt, place or retire again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finished {
    /// A confirmed placement, whose receipt names the exact terminal.
    Placed,
    /// A proven pre-dispatch retirement. It names no terminal at all, so it
    /// must never be shown as a placed, live or attachable one.
    NotDispatched,
}

impl Finished {
    /// The disposition a stored record proves, or `None` while the attempt is
    /// still unresolved.
    pub fn of(record: &Recoverable) -> Option<Self> {
        match record.stage {
            Stage::Placed => Some(Self::Placed),
            Stage::NotDispatched => Some(Self::NotDispatched),
            _ => None,
        }
    }

    /// The disposition in words, for a read-only row or card.
    pub fn label(self) -> &'static str {
        match self {
            Self::Placed => "placed",
            Self::NotDispatched => "not dispatched",
        }
    }
}

/// The proven pre-dispatch retirements on exactly this core and route,
/// bounded. Placed receipts have their own window (`recent_receipts`), so they
/// are not repeated here and cannot crowd these out.
///
/// This is how a retirement whose acknowledgement was lost becomes visible at
/// all: the next reader sees whatever the ledger actually holds. A retirement
/// records no terminal time, so the order is by request id, and nothing here
/// writes, launches, adopts or changes which records count as one attempt.
pub fn recent_retirements(
    view: &View,
    core: &str,
    route: &Route,
    limit: usize,
) -> Result<Vec<Recoverable>, String> {
    let document = super::session_rpc::owned(view)?;
    let mut records: Vec<_> = ledger(&document)?
        .into_values()
        .filter(|record| {
            record.core == core && &record.route == route && record.stage == Stage::NotDispatched
        })
        .collect();
    records.sort_by(|a, b| a.request.cmp(&b.request));
    records.truncate(limit);
    Ok(records)
}

/// The number of finished (`Placed`/`NotDispatched`) attempts retained, when
/// the ledger holds any: those records carry no safety value and are the only
/// ones a full document may clear to make room.
#[cfg(test)]
pub(crate) fn finished_count(document: &Document) -> Option<usize> {
    let records = ledger(document).ok()?;
    let finished = records
        .values()
        .filter(|record| !unresolved(record.stage))
        .count();
    (finished > 0).then_some(finished)
}

/// The request ids of every unresolved attempt on this core and route. A
/// caller that intends an intentionally separate launch must compare exactly
/// this set inside its reservation CAS.
pub fn unresolved_on<'a>(
    records: &'a BTreeMap<String, Recoverable>,
    core: &str,
    route: &Route,
) -> BTreeMap<&'a String, &'a Recoverable> {
    records
        .iter()
        .filter(|(_, record)| {
            record.core == core && &record.route == route && unresolved(record.stage)
        })
        .collect()
}

/// The ledger record a reviewed launch starts from: `Reserved`, carrying the
/// reviewed identity, cwd, program and canonical placement. Nothing may run
/// until this exact record is claimed.
pub(crate) fn record_for(
    request: &super::session::SessionRequest,
    placement: Placement,
) -> Recoverable {
    Recoverable {
        core: request.target.core.clone(),
        route: request.target.route.clone(),
        request: request.request.clone(),
        stage: Stage::Reserved,
        address: None,
        created_ms: None,
        pid: None,
        note: String::new(),
        cwd: request.cwd.clone(),
        argv: request.application.argv(),
        placement: Some(placement),
        epoch: String::new(),
        extra: BTreeMap::new(),
    }
}

/// A placement exactly as it was reviewed: the canonical tab and space ids,
/// the new tab's reviewed name (absent expands to an ordinary unnamed tab),
/// the split target and direction, and — once launched — the exact terminal
/// it fenced. Every field is stored before the reservation and never
/// re-derived from a later live cwd.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    pub tab: String,
    pub space: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<SplitPlacement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_tab: Option<NewTab>,
    /// The exact acceptance once placed: the receipt's terminal identity and
    /// the document version its one CAS write was confirmed at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<PlacementReceipt>,
}

/// A split placement's reviewed target, direction and the target's exact
/// reviewed incarnation.
///
/// `anchor` is the one source of truth for which terminal the split was
/// reviewed against: it is frozen before the reservation and recovery compares
/// the live record against it, so a same-address replacement is refused rather
/// than adopted. A record written before this field (or a legacy plan that
/// never observed a live incarnation) has none, and a stored split without one
/// cannot be recovered from a fresh watch: its address alone proves nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitPlacement {
    pub target: String,
    pub vertical: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<SplitAnchor>,
}

/// A new tab's reviewed name and workspace, when the form named it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewTab {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// The reviewed workspace adoption, if the form created one first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adoption: Option<crate::structure::Adoption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
}

/// The exact placement acceptance a `Placed` record carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacementReceipt {
    pub address: String,
    pub created_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// The owned-document version the placement's CAS was confirmed at.
    pub version: u64,
    /// The terminal's own origin epoch, when the core reports one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub epoch: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use hc_proto::watch::{DocKey, Document as WatchDocument, Link};

    const CORE: &str = "core-fake-1";
    const RETIRED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const PLACED: &str = "cccccccccccccccccccccccccccccccc";

    /// One online Core whose owned document holds exactly `ledger`.
    fn view(ledger: Value) -> View {
        let mut document = Document::default();
        document.extra.insert(LEDGER.into(), ledger);
        let mut view = View::default();
        view.link = Link::Online;
        view.rpc = Link::Online;
        view.inventory = std::sync::Arc::new(hc_proto::inventory::Inventory::unfiltered());
        view.core = Some(hc_proto::hello::CoreInfo {
            id: CORE.into(),
            name: "fake".into(),
            hostname: None,
        });
        view.documents_mut().insert(
            DocKey {
                machine: None,
                name: "hc-tui".into(),
            },
            std::sync::Arc::new(WatchDocument {
                value: serde_json::to_value(document).unwrap(),
                version: 1,
                fetching: false,
                error: None,
            }),
        );
        view
    }

    /// The ledger a dropped retirement acknowledgement leaves: the CAS write
    /// landed, so the row is `NotDispatched` with no terminal of any kind.
    fn after_dropped_retirement() -> Value {
        serde_json::json!({
            RETIRED: {"core": CORE, "route": "Local", "request": RETIRED,
                "stage": "notdispatched", "cwd": "/home/user", "argv": [],
                "claimant": "retirement-invocation",
                "note": "cancelled before dispatch"},
            PLACED: {"core": CORE, "route": "Local", "request": PLACED,
                "stage": "placed", "address": "t3", "created_ms": 300,
                "cwd": "/home/user", "argv": []},
        })
    }

    #[test]
    fn a_dropped_retirement_reads_back_as_exact_not_dispatched() {
        let view = view(after_dropped_retirement());
        let route = Route::Local;
        // The fresh enumeration: the retired row is no longer unresolved.
        let open = recoverable(&view).unwrap();
        assert!(open.is_empty(), "a retirement is finished, not unresolved");
        // It is nonetheless visible, with its exact disposition.
        let listed = recent_retirements(&view, CORE, &route, 8).unwrap();
        let retired = listed
            .iter()
            .find(|record| record.request() == RETIRED)
            .expect("a retired attempt must be listed, never silently dropped");
        assert_eq!(Finished::of(retired), Some(Finished::NotDispatched));
        assert_eq!(Finished::of(retired).unwrap().label(), "not dispatched");
        // Not dispatched names no terminal: never a placed, live or
        // attachable one, and it is not in the placed receipt history.
        assert!(
            retired.facts().is_none(),
            "a retirement has no terminal facts"
        );
        assert!(retired.address.is_none());
        assert!(retired.created_ms.is_none());
        assert!(
            recent_receipts(&view, 8)
                .unwrap()
                .iter()
                .all(|record| record.request() != RETIRED),
            "a retirement is never a placed receipt"
        );
        // A placed attempt is a receipt, not a retirement, so the retirement
        // window never repeats or crowds it out.
        assert!(
            listed.iter().all(|record| record.request() != PLACED),
            "a placed attempt belongs to the receipt window"
        );
    }

    #[test]
    fn retirements_are_scoped_to_the_exact_core_and_route() {
        let mut ledger = after_dropped_retirement();
        ledger["elsewhere"] = serde_json::json!({
            "core": "core-other", "route": "Local", "request": "elsewhere",
            "stage": "notdispatched", "cwd": "/home/user", "argv": []});
        let view = view(ledger);
        let listed = recent_retirements(&view, CORE, &Route::Local, 8).unwrap();
        assert!(
            listed.iter().all(|record| record.core() == CORE),
            "another core's retirement is never listed here"
        );
        assert!(
            recent_retirements(&view, CORE, &Route::Machine("m1".into()), 8)
                .unwrap()
                .is_empty(),
            "another route's retirements are never listed here"
        );
        // The window is bounded.
        assert_eq!(
            recent_retirements(&view, CORE, &Route::Local, 1)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn an_unreadable_ledger_is_an_error_not_an_empty_retirement_history() {
        let view = view(serde_json::json!("not a ledger"));
        assert!(
            recent_retirements(&view, CORE, &Route::Local, 8).is_err(),
            "unknown coverage must never read as an empty retirement set"
        );
    }
}
