//! The reserve → claim → dispatch authority that every ordinary local shell
//! launches through. One owned `hc-tui.sessions` CAS write reserves the
//! reviewed identity, cwd, program and canonical placement; a second CAS
//! claims that exact still-`Reserved` record with this invocation's claimant
//! token; only the invocation whose own claim reply succeeded sends
//! `terminal.run`, once. Retirement, exact recovery and a lost reply never
//! resend.
//!
//! The same request id never launches again. An intentionally separate
//! launch under unresolved attempts is refused unless the caller
//! acknowledged each of those request ids, compared inside the reservation CAS.
use super::session::{
    NewTab, Placement, SessionFacts, SessionRequest, SessionStatus, SplitPlacement,
};
use super::session_ledger::{Recoverable, Stage, ledger, record_for, set_ledger, unresolved_on};
use super::{Change, Outcome, rpc};
use hc_proto::client::Client;

/// The most unresolved request ids a refusal names before eliding the rest.
const NAMED: usize = 4;

/// A reviewed placement from the form's `Creation`: canonical tab and space
/// ids, the split target and direction, or the new tab's reviewed name,
/// adoption and order. A creation that would relabel or re-keep a running
/// terminal is refused rather than treated as harmless preparation.
pub(super) fn placement_of(
    request: &SessionRequest,
    document: &crate::structure::Document,
) -> Result<Placement, String> {
    if request.creation.promotion.is_some()
        || !request.creation.params.keep
        || request.creation.params.labels.contains_key("herdr.title")
    {
        return Err("Only an ordinary reviewed shell is launched by this path".into());
    }
    let (tab, space) = super::rebase::canonical(
        document,
        &request.creation.edit.tab,
        &request.creation.edit.space,
    );
    let mut placement = Placement {
        tab,
        space,
        split: None,
        new_tab: None,
        receipt: None,
    };
    match &request.creation.edit.change {
        Change::Split {
            target, vertical, ..
        } => {
            // The exact reviewed identity is the request's own frozen anchor,
            // sampled from the live watch before this plan is derived; it is
            // persisted with the plan so recovery compares against it rather
            // than an address read later.
            placement.split = Some(SplitPlacement {
                target: target.clone(),
                vertical: *vertical,
                anchor: request.split_anchor.clone(),
            });
        }
        Change::NewTab { name, .. } => {
            placement.new_tab = Some(NewTab {
                name: name.clone(),
                adoption: request.creation.space_adoption.clone(),
                order: request.creation.order.clone(),
            });
        }
        _ => return Err("Invalid session placement".into()),
    }
    Ok(placement)
}

/// Review and reservation stage exactly the edit placement will make. In
/// particular, a saved tree cannot acquire a missing leaf from the fallback.
pub(super) fn validate_placement(
    request: &SessionRequest,
    placement: &Placement,
    document: &crate::structure::Document,
) -> Result<(), String> {
    let mut probe = document.clone();
    super::guarded_layout::apply(
        &mut probe,
        placement,
        "pending-created-terminal",
        Some((
            &request.creation.edit.fallback,
            &request.creation.edit.incarnations,
        )),
    )
}

/// The typed answer of a reservation, a claim, a cancellation or a lost run.
#[derive(Debug, Clone, PartialEq)]
pub enum LaunchStatus {
    /// A live terminal already carries this request's workflow label.
    Existing(SessionFacts),
    /// Created, but its structural edit is not confirmed.
    Unplaced(SessionFacts),
    /// Placed; `SessionResult::written` carries the confirmed version.
    Ready(SessionFacts),
    /// A lost claim or run acknowledgement: reconcile, never resend.
    Unknown(String),
    /// Nothing ran; the attempt is finished and its request id is spent.
    Denied(String),
}

/// The refusal when the live unresolved set is not exactly the reviewed one.
fn consent_changed(appeared: &[&str], resolved: &[&str]) -> String {
    let mut parts = Vec::new();
    if !appeared.is_empty() {
        parts.push(format!(
            "attempts appeared after review: {}",
            named(appeared)
        ));
    }
    if !resolved.is_empty() {
        parts.push(format!(
            "acknowledged attempts finished since review: {}",
            named(resolved)
        ));
    }
    format!(
        "{}; review the session again against the current attempts. Opening another shell \
         needs explicit consent for exactly those attempts",
        parts.join("; ")
    )
}

/// Up to [`NAMED`] ids, then a count of the rest.
fn named(ids: &[&str]) -> String {
    let more = ids.len().saturating_sub(NAMED);
    let rest = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    format!(
        "{}{rest}",
        ids.iter()
            .take(NAMED)
            .copied()
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// A caller's explicit consent for an intentionally separate launch: the
/// exact unresolved request ids it was shown and acknowledged.
#[derive(Clone, Debug, Default)]
pub struct Consent {
    acknowledged: std::collections::BTreeSet<String>,
}

impl Consent {
    pub fn acknowledging(ids: impl IntoIterator<Item = String>) -> Self {
        Self {
            acknowledged: ids.into_iter().collect(),
        }
    }

    fn set(&self) -> std::collections::BTreeSet<&str> {
        self.acknowledged.iter().map(String::as_str).collect()
    }
}

/// This invocation's own claim over the reservation it wrote. It is minted by
/// [`reserve`] and consumed by [`claim`], and never derived from a request:
/// a second invocation holding the same request id cannot claim this record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reservation {
    claimant: String,
}

impl Reservation {
    /// The exact token this invocation's claim was written under.
    pub(super) fn claimant(&self) -> &str {
        &self.claimant
    }
}

/// A 128-bit claimant token, read once from the OS.
fn new_claimant() -> Result<String, String> {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The reservation CAS: one write that records the reviewed attempt under
/// this invocation's claimant token, after proving the live unresolved set is
/// exactly the reviewed one. Nothing is launched here.
pub(super) async fn reserve(
    client: &Client,
    request: &SessionRequest,
    placement: Placement,
    consent: &Consent,
) -> Result<Reservation, super::rpc::CasError> {
    let key = request.request.clone();
    let core = request.target.core.clone();
    let route = request.target.route.clone();
    let claimant = new_claimant().map_err(super::rpc::CasError::NotWritten)?;
    let token = claimant.clone();
    let reviewed = consent.set();
    rpc::update_typed(client, |document| {
        let mut records = ledger(document)?;
        if records.contains_key(&key) {
            return Err("This request was already submitted; reconcile it instead".into());
        }
        // The review contract is set equality: an attempt that appeared after
        // review, or one that finished since, invalidates that consent.
        let now = unresolved_on(&records, &core, &route);
        let live: std::collections::BTreeSet<&str> = now.keys().map(|id| id.as_str()).collect();
        if live != reviewed {
            let appeared: Vec<&str> = live.difference(&reviewed).copied().collect();
            let resolved: Vec<&str> = reviewed.difference(&live).copied().collect();
            return Err(consent_changed(&appeared, &resolved));
        }
        // The reviewed placement is the caller's own, canonical for this
        // document; reservation never re-derives it from the live cwd.
        let (tab, space) = super::rebase::canonical(document, &placement.tab, &placement.space);
        if (tab, space) != (placement.tab.clone(), placement.space.clone()) {
            return Err("The reviewed placement is no longer canonical; review again".into());
        }
        validate_placement(request, &placement, document)?;
        // A slot already reserved by another unresolved attempt refuses the
        // new reservation before anything is sent: distinct consent authorizes
        // a separate launch, never overwriting a slot another attempt could
        // still fill.
        if let Some(other) =
            super::guarded_layout::reserved_slot(document, &records, &placement, &key)
        {
            return Err(format!(
                "Attempt {other} already reserved this vacant tab; review the session again"
            ));
        }
        let mut record = record_for(request, placement.clone());
        record.set_claimant(&token);
        records.insert(key.clone(), record);
        set_ledger(document, &records);
        Ok(())
    })
    .await?;
    Ok(Reservation { claimant })
}

/// What a claim CAS proved. Only `Ours` may send; the others are definite and
/// differ in whether the stored attempt is finished or still standing.
#[derive(Debug)]
pub(super) enum Claimed {
    /// This invocation's own reservation moved to `Claimed` in a reply it read.
    Ours,
    /// The attempt is finished (`NotDispatched`): its id is spent.
    Retired,
    /// The attempt stands and this invocation does not hold the claim.
    NotClaimed(String),
}

/// The claim CAS: only this invocation's acknowledged reservation may move
/// to `Claimed`, and only a successful reply lets it send.
pub(super) async fn claim(
    client: &Client,
    request: &SessionRequest,
    reservation: &Reservation,
) -> Result<Claimed, super::rpc::CasError> {
    let key = request.request.clone();
    let core = request.target.core.clone();
    let route = request.target.route.clone();
    let claimant = reservation.claimant.clone();
    // A refusal aborts the write before it is attempted, so it can never be
    // confused with a possibly-landed `doc.set`.
    let mut refusal = None;
    let mut refused = |verdict: Claimed| {
        refusal = Some(verdict);
        Err(String::new())
    };
    let written = rpc::update_typed(client, |document| {
        let mut records = ledger(document)?;
        match records.get(&key) {
            None => return refused(Claimed::Retired),
            Some(entry) if entry.stage == Stage::NotDispatched => {
                return refused(Claimed::Retired);
            }
            Some(entry) if entry.stage != Stage::Reserved => {
                return refused(Claimed::NotClaimed(
                    "Another invocation claimed this attempt; it is not sent again".into(),
                ));
            }
            Some(entry) if entry.core != core || entry.route != route => {
                return refused(Claimed::NotClaimed(
                    "The reserved attempt names another core or route".into(),
                ));
            }
            // Only the invocation that wrote this exact record may claim it. A
            // request id is reconstructible; the claimant token is not.
            Some(entry) if entry.claimant() != Some(claimant.as_str()) => {
                return refused(Claimed::NotClaimed(
                    "This reservation belongs to another invocation; it is not claimed here".into(),
                ));
            }
            Some(_) => {}
        }
        let Some(entry) = records.get_mut(&key) else {
            return refused(Claimed::Retired);
        };
        entry.stage = Stage::Claimed;
        entry.note.clear();
        set_ledger(document, &records);
        Ok(())
    })
    .await;
    match written {
        // This invocation's own claim, read back: the only outcome that sends.
        Ok(_) => Ok(Claimed::Ours),
        // The write was never attempted: the verdict stands as the answer, and
        // any other pre-write error keeps its own reason.
        Err(super::rpc::CasError::NotWritten(reason)) => {
            Ok(refusal.unwrap_or(Claimed::NotClaimed(reason)))
        }
        // The claim may have landed; the caller must reconcile, never resend.
        Err(unobserved) => Err(unobserved),
    }
}

/// Build a `SessionResult` from a typed launch answer.
pub(super) fn launch_outcome(
    identity: Recoverable,
    status: LaunchStatus,
    written: Option<Box<super::Written>>,
) -> Outcome {
    super::session_rpc::outcome(identity, final_status(status), written.map(|w| *w))
}

/// The store status a typed launch answer reports.
pub(super) fn final_status(status: LaunchStatus) -> SessionStatus {
    match status {
        LaunchStatus::Existing(facts) => SessionStatus::Denied(format!(
            "a live terminal already carries this request ({})",
            facts.address
        )),
        LaunchStatus::Unplaced(facts) => SessionStatus::Unplaced(facts),
        LaunchStatus::Ready(facts) => SessionStatus::Ready(facts),
        LaunchStatus::Unknown(reason) => SessionStatus::Unknown(reason),
        LaunchStatus::Denied(reason) => SessionStatus::Denied(reason),
    }
}
