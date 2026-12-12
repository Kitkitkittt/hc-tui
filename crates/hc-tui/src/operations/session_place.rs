//! The one placement transaction, shared by the immediate submit and the
//! recovery path. It launches nothing, relabels nothing and changes no
//! `keep`: the ledger record's core, route, stage, address, `created_ms`,
//! pid, epoch and reviewed placement are re-checked inside the CAS write, and
//! the structural edit itself goes through the guarded operation
//! (`guarded_layout`), which re-derives the canonical tab and refuses a
//! closed, occupied or absent target. A lost acknowledgement is read back and
//! trusted only as a receipt that names exactly the observed terminal.
use super::session::{Placement, Recoverable, SessionFacts, SessionResult, SessionStatus};
use super::session_ledger::{Stage, ledger, set_ledger};
use super::session_rpc::{Landed, epoch_of, exact, landed, outcome, read, same_receipt};
use super::{Outcome, rpc};
use hc_proto::{
    client::{CallError, Client},
    doc::DocSetParams,
};
use serde::{Deserialize, Serialize};

/// The one race this transaction cannot close. The split anchor is reviewed
/// and persisted as its exact address, `created_ms` and pid, and every CAS
/// attempt re-reads the live record and refuses any mismatch. Core's pinned
/// API still has no expected-incarnation field on `doc.set` and no
/// atomic-promote call, so the final `terminal.get` that proves the anchor and
/// the `doc.set` that writes the layout are two calls: a replacement that
/// reused the anchor's address *between that read and that write* is
/// indistinguishable from the reviewed terminal. Nothing here claims
/// otherwise; a legacy record that never stored the incarnation is refused
/// outright rather than placed from its address.
const ANCHOR_CAVEAT: &str = "every attempt re-reads the split anchor and refuses a changed \
     created_ms or pid, but Core has no expected-incarnation field on doc.set, so a replacement \
     that reused the anchor's address between the final terminal.get and the layout write is \
     indistinguishable from the reviewed terminal";

/// Every method a stored placement needs. A missing one is a refusal.
const REQUIRED: &[&str] = &["doc.get", "doc.set", "terminal.get"];

/// The reviewed tree and member incarnations an immediate placement may use
/// for a tab with no durable root. A recovered placement never has one.
pub(super) type Fallback<'a> = Option<(
    &'a crate::structure::Tree,
    &'a std::collections::BTreeMap<String, u64>,
)>;

/// The exact split anchor a review sampled from the reviewed target on the
/// live watch, frozen into the stored plan and the request alike.
/// `created_ms` and `pid` are the incarnation: identity is never derived from
/// a title, cwd or alias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitAnchor {
    pub address: String,
    pub created_ms: u64,
    pub pid: u32,
}

/// What a recovery card froze before `PlaceSession` may write: the attempt,
/// its exact terminal facts and, for a split, the live anchor incarnation.
///
/// The card discloses the plan's own persisted anchor and keeps exactly it
/// across its confirm; a proof for another attempt, route, core or anchor
/// refuses instead of being rebuilt. The document CAS fences the layout only: Core
/// has no atomic terminal fence, so a replacement that reused the anchor
/// address inside this window is indistinguishable and stays a stated race.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacementProof {
    pub request: String,
    pub core: String,
    pub route: super::session::Route,
    pub facts: SessionFacts,
    pub anchor: Option<SplitAnchor>,
}

impl PlacementProof {
    /// Whether `anchor` is a live incarnation worth freezing.
    pub fn live_anchor(anchor: &SplitAnchor) -> bool {
        !anchor.address.is_empty() && anchor.created_ms > 0 && anchor.pid > 0
    }
}

/// Place a just-created attempt at its reviewed placement.
pub(super) async fn place(
    client: &Client,
    identity: Recoverable,
    observed: &SessionFacts,
    fallback: Fallback<'_>,
    split_anchor: Option<&SplitAnchor>,
) -> Result<SessionResult, String> {
    let placed = place_from(client, identity, observed, fallback, split_anchor, None).await?;
    let Outcome::Session(result) = placed else {
        return Err("Placement answered another kind of outcome".into());
    };
    Ok(*result)
}

/// Place a recovered `Created` attempt with the proof its recovery card froze.
/// The same one CAS, no reviewed tree and no launch; a proof that names
/// another attempt, route, core, terminal or anchor refuses instead of being
/// rebuilt.
pub(super) async fn place_proven(
    client: &Client,
    identity: Recoverable,
    proof: PlacementProof,
) -> Result<Outcome, String> {
    place_from(client, identity, &proof.facts, None, None, Some(&proof)).await
}

/// Place a stored attempt with no proof: a reviewed new tab only. A stored
/// split is refused here and must go through [`place_proven`] with the exact
/// anchor its recovery card observed, so nothing is rebuilt from inventory.
pub(super) async fn place_stored(
    client: &Client,
    identity: Recoverable,
) -> Result<Outcome, String> {
    let Some(observed) = identity.facts() else {
        return Ok(denied(
            identity,
            "This attempt has no exact terminal to place",
        ));
    };
    place_from(client, identity, &observed, None, None, None).await
}

/// The one placement: gates, exact live proof, then the fenced CAS.
async fn place_from(
    client: &Client,
    identity: Recoverable,
    observed: &SessionFacts,
    fallback: Fallback<'_>,
    split_anchor: Option<&SplitAnchor>,
    proof: Option<&PlacementProof>,
) -> Result<Outcome, String> {
    if client.core().id != identity.core {
        return Err("Core identity changed; review the session again".into());
    }
    super::session::resolve_on(&identity.route, None)?;
    if let Some(reason) = REQUIRED
        .iter()
        .find_map(|method| client.explain_unavailable(method))
    {
        return Err(reason);
    }
    // The caller's own reviewed plan, captured before the live row replaces
    // the record: it is the fence this invocation places.
    let reviewed = identity;
    let Some(pinned) = reviewed.placement.clone() else {
        return Ok(denied(
            reviewed,
            "This attempt has no reviewed placement to apply",
        ));
    };
    let Some(snapshot) = rpc::settle(client).await else {
        return Ok(outcome(
            reviewed,
            SessionStatus::Unknown(
                "The layout document could not be read; nothing was placed".into(),
            ),
            None,
        ));
    };
    let fresh = ledger(&snapshot.document)
        .map_err(|error| error.to_string())?
        .remove(&reviewed.request);
    let Some(fresh) = fresh else {
        return Ok(denied(
            reviewed,
            "Session attempt disappeared; reconcile it from the core",
        ));
    };
    if !same_reviewed(&fresh, &reviewed) {
        return Ok(denied(
            reviewed,
            "The stored attempt's reviewed identity changed; review the session again",
        ));
    }
    // Every answer reports the durable row's own copy.
    let reviewed = fresh;
    // The retained origin epoch of the row this placement fences.
    let epoch = reviewed.epoch.clone();
    if reviewed.stage == Stage::Placed {
        // The same committed-receipt identity the lost-ack read-back uses.
        if same_receipt(&reviewed, Some(&pinned), observed, &epoch) {
            return Ok(outcome(
                reviewed,
                SessionStatus::Ready(observed.clone()),
                None,
            ));
        }
        return Ok(denied(
            reviewed,
            "This attempt is placed with a receipt for another terminal or plan; \
             it is not this review's acceptance",
        ));
    }
    if reviewed
        .placement
        .as_ref()
        .and_then(|stored| stored.receipt.as_ref())
        .is_some()
    {
        // A receipt on a row that is not `Placed` is inconsistent: fail closed
        // rather than write a second acceptance over it.
        return Ok(denied(
            reviewed,
            "This attempt carries a receipt but is not placed; reconcile it from the core",
        ));
    }
    if reviewed.stage != Stage::Created {
        return Ok(denied(
            reviewed,
            "Only a created attempt can be placed; reconcile it first",
        ));
    }
    // A split is placed either from this invocation's own launch, whose exact
    // anchor identity was reviewed, or from a recovery card's frozen proof.
    // Both are one `LiveProof`; nothing is rebuilt from inventory, no pid is
    // learned after launch, and no other leaf ever substitutes.
    // A new-tab plan never carries a split anchor; a stored placement that
    // does is inconsistent and is reviewed again rather than ignored.
    if pinned.split.is_none() && split_anchor.is_some() {
        return Ok(denied(
            reviewed,
            "A reviewed split anchor was carried for a new tab; review again",
        ));
    }
    // The plan's own persisted anchor is the one reviewed identity a split
    // placement may use; a record written before it existed has only an
    // address, and nothing is placed from that.
    let persisted = match pinned.split.as_ref() {
        Some(split) => match split.anchor.as_ref() {
            Some(anchor) if anchor.address == split.target => Some(anchor),
            Some(_) => {
                return Ok(denied(
                    reviewed,
                    "The stored split anchor names another target; review the placement again",
                ));
            }
            None => return Ok(denied(reviewed, super::session::LEGACY_SPLIT_BLOCKED)),
        },
        None => None,
    };
    let live = match (pinned.split.as_ref(), proof) {
        (None, None) => None,
        (None, Some(_)) => {
            return Ok(denied(
                reviewed,
                "The placement proof names a split anchor for a new tab; review again",
            ));
        }
        (Some(split), None) => {
            // The immediate path uses only the anchor this review observed
            // before the launch: its address, `created_ms` and pid. A pid
            // first learned from the launched terminal is never substituted.
            let Some(reviewed_anchor) = split_anchor else {
                // A stored split has no launch of its own: it is placed from
                // the recovery card's frozen proof, never from this path.
                return Ok(denied(reviewed, &recovered_split_caveat()));
            };
            if reviewed_anchor.address != split.target
                || !PlacementProof::live_anchor(reviewed_anchor)
                || persisted != Some(reviewed_anchor)
            {
                return Ok(denied(
                    reviewed,
                    &format!(
                        "the reviewed split anchor {} is not the one stored with this placement; \
                         review the placement again",
                        split.target
                    ),
                ));
            }
            // A reviewed member incarnation, when the tree carries one, must
            // agree with the anchor's own creation time.
            if fallback
                .and_then(|(_, incarnations)| incarnations.get(&split.target).copied())
                .is_some_and(|created| created != reviewed_anchor.created_ms)
            {
                return Ok(denied(
                    reviewed,
                    &format!(
                        "the reviewed split anchor {} disagrees with the reviewed tree; review \
                         the placement again",
                        split.target
                    ),
                ));
            }
            Some(reviewed_anchor.clone())
        }
        (Some(split), Some(proof)) => {
            // A recovery card's frozen proof must name this attempt exactly:
            // another request, core, route, terminal or anchor refuses and the
            // card must re-observe, never substitute at confirm.
            if proof.request != reviewed.request
                || proof.core != reviewed.core
                || proof.route != reviewed.route
                || reviewed.facts().as_ref() != Some(&proof.facts)
            {
                return Ok(denied(
                    reviewed,
                    "The placement proof names another attempt; review and confirm again",
                ));
            }
            let Some(anchor) = &proof.anchor else {
                return Ok(denied(
                    reviewed,
                    "The placement proof has no split anchor; review again",
                ));
            };
            if anchor.address != split.target
                || !PlacementProof::live_anchor(anchor)
                || persisted != Some(anchor)
            {
                return Ok(denied(
                    reviewed,
                    "The placement proof's anchor is not the stored reviewed split anchor, or \
                     has no live incarnation; review and confirm again",
                ));
            }
            Some(anchor.clone())
        }
    };
    let mut proof = LiveProof {
        terminal: LiveTerminal {
            facts: observed.clone(),
            epoch: String::new(),
        },
        anchor: live,
        fallback,
    };
    let result = placed(
        client,
        snapshot,
        &reviewed.request,
        &pinned,
        observed,
        &mut proof,
    )
    .await;
    // The write stamped the epoch of the last attempt's own live read, so
    // the uncertain read-back must match that one.
    let live_epoch = proof.terminal.epoch.clone();
    let (written, row) = match result {
        Ok(result) => result,
        Err(Refusal::Refused(reason)) => return Ok(denied(reviewed, &reason)),
        Err(Refusal::Unobserved(reason)) => {
            return unsettled(client, reviewed, &pinned, observed, &live_epoch, &reason).await;
        }
    };
    Ok(outcome(
        row,
        SessionStatus::Ready(observed.clone()),
        Some(written),
    ))
}

/// A split attempt without a recovery proof or a reviewed anchor cannot be
/// placed: the pinned Core API has no expected-incarnation call, so a
/// recovered split needs the frozen proof its card observed.
fn recovered_split_caveat() -> String {
    format!("a recovered split needs its exact anchor proof: {ANCHOR_CAVEAT}")
}

/// The live identity a placement attempt proves fresh: the terminal being
/// placed and, for a split, its target anchor. `prove` refreshes both.
struct LiveTerminal {
    facts: SessionFacts,
    epoch: String,
}

/// All proofs one placement attempt carries. `prove` re-reads them at the
/// start and after every conflict, so a CAS is never sent from a proof an
/// earlier attempt saw.
struct LiveProof<'a> {
    terminal: LiveTerminal,
    /// The exact reviewed split anchor, when this attempt is a split. Both
    /// successful arms accept only a stored `SplitAnchor` with a nonzero
    /// `created_ms` and pid, so the proof carries that identity itself.
    anchor: Option<SplitAnchor>,
    /// The immediate path's reviewed tree, when this invocation launched it.
    fallback: Fallback<'a>,
}

/// Prove the live identities a placement stages, re-reading both on every
/// CAS attempt:
/// - the terminal being placed: exact address, `created_ms` and pid;
/// - a split, the target: live at the proven address with `created_ms` and
///   pid equal to what was reviewed (immediate path) or frozen (recovery).
///
/// The target is exactly the reviewed one; no other stored leaf substitutes,
/// and an inventory-only tab stays a refusal in the guarded apply.
async fn prove(client: &Client, proof: &mut LiveProof<'_>) -> Result<(), String> {
    let record = read(client, &proof.terminal.facts.address)
        .await
        .ok_or_else(|| format!("{} is no longer on this core", proof.terminal.facts.address))?;
    if !exact(
        &record,
        &proof.terminal.facts.request,
        Some(&proof.terminal.facts),
    ) {
        return Err(format!(
            "{} is not the accepted incarnation of this request",
            proof.terminal.facts.address
        ));
    }
    proof.terminal.epoch = epoch_of(&record);
    let Some(anchor) = &proof.anchor else {
        return Ok(());
    };
    // The reviewed identity is the one the review recorded, whether it came
    // from the review card's proof or from the request's reviewed split
    // anchor. Nothing is inferred after launch.
    let target = anchor.address.clone();
    let Some(live) = read(client, &target).await else {
        return Err(format!(
            "the split anchor {target} is no longer on this core"
        ));
    };
    if live.address != target || live.state != "live" {
        return Err(format!("the split anchor {target} is not live"));
    }
    if live.created_ms != anchor.created_ms || live.created_ms == 0 {
        return Err(format!(
            "the split anchor {target} was replaced since review ({} ms, not {} ms); \
             review the placement again",
            live.created_ms, anchor.created_ms
        ));
    }
    // A live record's pid is part of its identity: without one the anchor is
    // not a live incarnation, and with another one it is a replacement.
    let Some(pid) = live.pid.filter(|pid| *pid > 0) else {
        return Err(format!("the split anchor {target} has no live pid"));
    };
    if anchor.pid != pid {
        return Err(format!(
            "the split anchor {target} was replaced since review (pid {pid}, not {}); \
             review the placement again",
            anchor.pid
        ));
    }
    Ok(())
}

/// Why one CAS attempt did not apply.
enum Refusal {
    /// Definite: the answer is `Denied`, reviewed unchanged.
    Refused(String),
    /// The one `doc.set` may have landed: read back, never resent.
    Unobserved(String),
}

/// The one fenced CAS placement over `key`.
async fn placed(
    client: &Client,
    mut snapshot: rpc::Snapshot,
    key: &str,
    placement: &Placement,
    observed: &SessionFacts,
    proof: &mut LiveProof<'_>,
) -> Result<(super::Written, Recoverable), Refusal> {
    for attempt in 0..8 {
        // The proofs are re-read on every attempt, including after a conflict:
        // a terminal or anchor replaced between attempts refuses here, and the
        // CAS is never sent from a proof an earlier attempt saw.
        prove(client, proof).await.map_err(Refusal::Refused)?;
        let current = snapshot.version;
        let version = current
            .checked_add(1)
            .ok_or_else(|| Refusal::Refused("The layout document version is exhausted".into()))?;
        let (document, row) = prepare(
            snapshot.document.clone(),
            version,
            key,
            placement,
            observed,
            proof,
        )?;
        let value =
            serde_json::to_value(&document).map_err(|error| Refusal::Refused(error.to_string()))?;
        match client
            .doc_set(DocSetParams {
                name: "hc-tui".into(),
                on: None,
                value,
                version: current,
            })
            .await
        {
            Ok(result) if result.version == version => {
                let written = super::Written {
                    core: client.core().id.clone(),
                    document,
                    version: result.version,
                    created: None,
                };
                return Ok((written, row));
            }
            Ok(result) => {
                // The acknowledgement names a version this write did not
                // predict; `Ready` is withheld for the read-back.
                return Err(Refusal::Unobserved(format!(
                    "the layout answered version {} where this placement wrote {version}",
                    result.version
                )));
            }
            Err(CallError::Rpc(error))
                if error.is_kind(hc_proto::jsonrpc::error_kind::CONFLICT) =>
            {
                // A lease, a focus or a migration advanced the document: the
                // same reviewed edit is staged again on the fresh read.
                if attempt == 7 {
                    break;
                }
                snapshot = rpc::settle(client).await.ok_or_else(|| {
                    Refusal::Unobserved(
                        "Layout changed during placement and its re-read failed".into(),
                    )
                })?;
                continue;
            }
            Err(
                error @ (CallError::Timeout
                | CallError::Closed
                | CallError::Protocol(_)
                | CallError::Shape(_)),
            ) => {
                return Err(Refusal::Unobserved(format!(
                    "Layout write failed: {error}; the write may have landed"
                )));
            }
            Err(error) => {
                // The core answered an error other than a version conflict.
                // Which fault kinds prove the write never landed is not in
                // the pinned contract, so it is read back rather than
                // reported as a definite refusal or a success.
                return Err(Refusal::Unobserved(format!(
                    "Layout write answered {error}; the write may have landed"
                )));
            }
        }
    }
    Err(Refusal::Unobserved(
        "Layout kept changing; the placement was not confirmed".into(),
    ))
}

/// Stage the reviewed placement on the fresh document and return the exact
/// row committed by the checked write.
fn prepare(
    mut document: crate::structure::Document,
    version: u64,
    key: &str,
    placement: &Placement,
    observed: &SessionFacts,
    proof: &LiveProof<'_>,
) -> Result<(crate::structure::Document, Recoverable), Refusal> {
    let refusal = |reason: &str| Refusal::Refused(reason.to_owned());
    let mut records = ledger(&document).map_err(|error| Refusal::Refused(error.to_string()))?;
    let Some(entry) = records.get(key) else {
        return Err(refusal(
            "Session attempt disappeared; reconcile it from the core",
        ));
    };
    // The fence: only this request's own created record, naming exactly the
    // observed terminal, under the same core, route and epoch.
    if entry.stage == Stage::Placed {
        // Placed meanwhile: the caller reports the fresh receipt instead of
        // writing, so this is read back rather than called a refusal.
        return Err(Refusal::Unobserved(
            "Session is already placed; its receipt was not overwritten".into(),
        ));
    }
    if entry.stage != Stage::Created
        || entry.address.as_deref() != Some(observed.address.as_str())
        || entry.created_ms != Some(observed.created_ms)
        || entry.pid.is_some_and(|known| observed.pid != Some(known))
    {
        return Err(refusal(
            "Session names another terminal than the reviewed one; the placement was not applied",
        ));
    }
    if entry.core != observed.core || entry.route != observed.route {
        return Err(refusal(
            "The session's reviewed identity changed; the stored attempt stands",
        ));
    }
    // A stored origin epoch must still be the live record's. A core that
    // attaches no epoch stores none, so placement cannot prove the origin
    // then; that limitation is stated rather than replaced by a false stamp.
    if !entry.epoch.is_empty() && entry.epoch != proof.terminal.epoch {
        return Err(refusal(
            "The core restarted since the attempt, so the terminal it names may have been \
             replaced; the placement was not applied",
        ));
    }
    // A proven split needs the stored target to be exactly the proved
    // anchor; a stored tree that disagrees refuses rather than splitting
    // somewhere else, and an inventory-only tab is never rebuilt.
    let split_target = entry.placement.as_ref().and_then(|p| p.split.as_ref());
    match (split_target, &proof.anchor) {
        (Some(split), Some(anchor)) if split.target == anchor.address => {}
        (None, None) => {}
        _ => {
            return Err(refusal(
                "The split anchor proof does not match the stored placement; the placement was \
                 not applied",
            ));
        }
    }
    let Some(stored) = entry.placement.clone() else {
        return Err(refusal("This attempt has no reviewed placement to apply"));
    };
    // The caller's reviewed placement is immutable: only the committed
    // receipt (the placement write's own field) may differ. A replacement of
    // the canonical destination under the same key is refused, never written.
    if !super::session_rpc::same_plan(&stored, placement) {
        return Err(refusal(
            "Session placement changed; review the attempt again",
        ));
    }
    // The stored placement is fixed; this attempt may only prove it is still
    // applied at its canonical tab. It never re-derives the tab from a cwd.
    let (tab, space) = super::rebase::canonical(&document, &stored.tab, &stored.space);
    if (tab.as_str(), space.as_str()) != (stored.tab.as_str(), stored.space.as_str()) {
        return Err(refusal(
            "The reviewed tab is no longer canonical; review the placement again",
        ));
    }
    super::guarded_layout::vacant_slot(&document, &stored, key).map_err(Refusal::Refused)?;
    match (&proof.anchor, &stored.split) {
        // This invocation's own reviewed split: an inventory-only tab may use
        // the reviewed tree, and the anchor incarnation and pid are the ones
        // `prove` just verified on this attempt.
        (Some(_), Some(_)) if proof.fallback.is_some() => {
            super::guarded_layout::apply(&mut document, &stored, &observed.address, proof.fallback)
                .map_err(Refusal::Refused)?;
        }
        // A recovered split has no reviewed tree: the stored canonical root
        // plus the frozen anchor, never a tree rebuilt from inventory.
        (Some(anchor), Some(_)) => super::guarded_layout::apply_proven_split(
            &mut document,
            &stored,
            &observed.address,
            &super::guarded_layout::ProvenAnchor {
                address: &anchor.address,
                created_ms: anchor.created_ms,
                pid: anchor.pid,
            },
        )
        .map_err(Refusal::Refused)?,
        (None, None) => {
            super::guarded_layout::apply(&mut document, &stored, &observed.address, None)
                .map_err(Refusal::Refused)?;
        }
        _ => {
            return Err(refusal(
                "The split proof does not match the stored placement",
            ));
        }
    }
    // The receipt repeats the verified reviewed and the version this write is
    // checked against; the acknowledgement must agree with it.
    let Some(entry) = records.get_mut(key) else {
        return Err(refusal(
            "Session attempt disappeared; reconcile it from the core",
        ));
    };
    entry.stage = Stage::Placed;
    entry.note.clear();
    let mut placed = stored;
    placed.receipt = Some(super::session_ledger::PlacementReceipt {
        address: observed.address.clone(),
        created_ms: observed.created_ms,
        pid: observed.pid,
        version,
        epoch: proof.terminal.epoch.clone(),
    });
    entry.placement = Some(placed);
    let placed_row = entry.clone();
    set_ledger(&mut document, &records);
    Ok((document, placed_row))
}

/// One read after an uncertain write. `Ready` needs the shared committed
/// receipt identity; a foreign receipt is reported as what it is; a document
/// that could not be read proves nothing and is never called unplaced.
async fn unsettled(
    client: &Client,
    reviewed: Recoverable,
    pinned: &Placement,
    observed: &SessionFacts,
    epoch: &str,
    reason: &str,
) -> Result<Outcome, String> {
    match landed(client, &reviewed.request, observed, epoch, Some(pinned)).await {
        Landed::Confirmed(written, row) => Ok(outcome(
            row,
            SessionStatus::Ready(observed.clone()),
            Some(written),
        )),
        Landed::Different(record) => Ok(outcome(
            reviewed,
            SessionStatus::Unknown(format!(
                "{reason}; the layout now names {} with another receipt, so this attempt's \
                 placement is not this terminal and is never sent again. Reconcile it from the core",
                record
                    .address()
                    .map_or_else(|| "an unrecorded attempt".to_owned(), str::to_owned)
            )),
            None,
        )),
        Landed::Unreadable(error) => Ok(outcome(
            reviewed,
            SessionStatus::Unknown(format!(
                "{reason}; the placement could not be read back ({error}), so whether it \
                 landed is unknown. Reconcile it from the core, do not retry it"
            )),
            None,
        )),
        // No receipt now does not prove the write did not land: an uncertain
        // `doc.set` may still commit after the read. Fence the question as
        // `Unknown`, never report `Unplaced`, and never replay the write.
        Landed::Absent => Ok(outcome(
            reviewed,
            SessionStatus::Unknown(format!(
                "{reason}; no matching receipt was observed on the read-back, but the placement \
                 write may still land. Track this attempt and reconcile it from the core; do not \
                 replay the placement"
            )),
            None,
        )),
    }
}

/// The caller's immutable reviewed fields against the fresh row: core, route,
/// request, cwd, program and the reviewed plan, with the committed receipt
/// judged separately by the caller (so a receipt on a non-`Placed` row is
/// still visible to it).
fn same_reviewed(fresh: &Recoverable, reviewed: &Recoverable) -> bool {
    fresh.core == reviewed.core
        && fresh.route == reviewed.route
        && fresh.request == reviewed.request
        && fresh.cwd == reviewed.cwd
        && fresh.argv == reviewed.argv
        && fresh
            .placement
            .as_ref()
            .map(|stored| {
                reviewed
                    .placement
                    .as_ref()
                    .is_some_and(|reviewed| super::session_rpc::same_plan(stored, reviewed))
            })
            .unwrap_or_else(|| reviewed.placement.is_none())
}

fn denied(reviewed: Recoverable, reason: &str) -> Outcome {
    outcome(reviewed, SessionStatus::Denied(reason.to_owned()), None)
}
