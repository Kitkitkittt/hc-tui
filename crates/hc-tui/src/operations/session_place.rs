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

/// An anchor recorded by address cannot be fenced by an incarnation: the
/// pinned Core API has no expected-incarnation or atomic-promote call, so an
/// address Core reused for a replacement after review is the same string. The
/// guarded apply refuses a tombstoned anchor and, for a tab with no durable
/// root, keeps only fallback members whose reviewed incarnation survives that
/// tombstone — but a replacement after review cannot be told apart from the
/// reviewed terminal, and nothing here claims otherwise.
const ANCHOR_CAVEAT: &str = "a split anchor is recorded by address only, and Core's pinned API \
     has no expected-incarnation or atomic-promote call, so a replacement that reused the anchor's \
     address after review is indistinguishable from the reviewed terminal";

/// Every method a stored placement needs. A missing one is a refusal.
const REQUIRED: &[&str] = &["doc.get", "doc.set", "terminal.get"];

/// The reviewed tree and member incarnations an immediate placement may use
/// for a tab with no durable root. A recovered placement never has one.
pub(super) type Fallback<'a> = Option<(
    &'a crate::structure::Tree,
    &'a std::collections::BTreeMap<String, u64>,
)>;

/// Place a just-created attempt at its reviewed placement.
pub(super) async fn place(
    client: &Client,
    identity: Recoverable,
    observed: &SessionFacts,
    fallback: Fallback<'_>,
) -> Result<SessionResult, String> {
    let Outcome::Session(result) = place_from(client, identity, observed, fallback).await? else {
        return Err("Placement answered another kind of outcome".into());
    };
    Ok(*result)
}

/// Place a stored `Created` attempt from a fresh start: the same transaction,
/// no reviewed tree and no launch.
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
    place_from(client, identity, &observed, None).await
}

/// The one placement: gates, exact live proof, then the fenced CAS.
async fn place_from(
    client: &Client,
    identity: Recoverable,
    observed: &SessionFacts,
    fallback: Fallback<'_>,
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
    if pinned.split.is_some() && fallback.is_none() {
        return Ok(denied(reviewed, &recovered_split_caveat()));
    }
    // The live record must still be the exact accepted incarnation.
    let Some(record) = read(client, &observed.address).await else {
        return Ok(denied(
            reviewed,
            &format!("{} is no longer on this core", observed.address),
        ));
    };
    if !exact(&record, &observed.request, Some(observed)) {
        return Ok(denied(
            reviewed,
            &format!(
                "{} is not the accepted incarnation of this request",
                observed.address
            ),
        ));
    }
    // The live record's origin epoch must still be the row's retained one.
    let live_epoch = epoch_of(&record);
    if !epoch.is_empty() && live_epoch != epoch {
        return Ok(denied(
            reviewed,
            "The core restarted since the attempt; its terminal may have been replaced, \
             so the placement was not applied",
        ));
    }
    if let Some(split) = &pinned.split {
        // The reviewed anchor must still be exactly the incarnation this
        // caller reviewed. `terminal.get` proves the address is live and its
        // `created_ms` equal to the reviewed one before the CAS re-checks it
        // against the tree; no live cwd or alias is consulted.
        let Some(incarnation) =
            fallback.and_then(|(_, incarnations)| incarnations.get(&split.target))
        else {
            // No reviewed incarnation: the anchor is not this review's.
            return Ok(denied(
                reviewed,
                &format!(
                    "the split anchor {} was never observed at review; review the placement again",
                    split.target
                ),
            ));
        };
        let Some(anchor) = read(client, &split.target).await else {
            return Ok(denied(
                reviewed,
                &format!(
                    "the split anchor {} is no longer on this core",
                    split.target
                ),
            ));
        };
        if anchor.created_ms != *incarnation || anchor.state != "live" {
            return Ok(denied(
                reviewed,
                &format!(
                    "the split anchor {} was replaced since review ({} ms, not {} ms); \
                     review the placement again",
                    split.target, anchor.created_ms, incarnation
                ),
            ));
        }
    }
    let (written, row) = match placed(
        client,
        snapshot,
        &reviewed.request,
        &pinned,
        observed,
        &live_epoch,
        fallback,
    )
    .await
    {
        Ok(result) => result,
        Err(Refusal::Refused(reason)) => return Ok(denied(reviewed, &reason)),
        Err(Refusal::Unobserved(reason)) => {
            // An uncertain write is read back, never resent.
            // The write stamped `live_epoch`, so the read-back must match it.
            return unsettled(client, reviewed, &pinned, observed, &live_epoch, &reason).await;
        }
    };
    Ok(outcome(
        row,
        SessionStatus::Ready(observed.clone()),
        Some(written),
    ))
}

/// A recovered split has no reviewed tree to rebuild an inventory-only tab
/// from, and its stored anchor is not fenced by an incarnation: it fails
/// closed until a fresh review re-observes the anchor.
fn recovered_split_caveat() -> String {
    format!(
        "a recovered split is not placed: {ANCHOR_CAVEAT}; submit a fresh review, which \
         re-observes the anchor, instead"
    )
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
    epoch: &str,
    fallback: Fallback<'_>,
) -> Result<(super::Written, Recoverable), Refusal> {
    for attempt in 0..8 {
        let current = snapshot.version;
        let version = current
            .checked_add(1)
            .ok_or_else(|| Refusal::Refused("The layout document version is exhausted".into()))?;
        let (document, row) = prepare(
            snapshot.document,
            version,
            key,
            placement,
            observed,
            epoch,
            fallback,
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
    epoch: &str,
    fallback: Fallback<'_>,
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
    // A stored origin epoch must still match the live record's. A core that
    // attaches no epoch stores none, so placement cannot prove the origin
    // then; that limitation is stated rather than replaced by a false stamp.
    if !entry.epoch.is_empty() && entry.epoch != epoch {
        return Err(refusal(
            "The core restarted since the attempt, so the terminal it names may have been \
             replaced; the placement was not applied",
        ));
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
    if stored.split.is_some() && fallback.is_none() {
        return Err(Refusal::Refused(
            "A recovered placement has no reviewed split tree; it is not placed from the ledger \
             alone"
                .into(),
        ));
    }
    super::guarded_layout::apply(&mut document, &stored, &observed.address, fallback)
        .map_err(Refusal::Refused)?;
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
        epoch: epoch.to_owned(),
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
        Landed::Absent => {
            let note = format!(
                "created, not placed: {reason}; the placement write did not land. Reconcile this \
                 attempt, do not retry it"
            );
            let mut answer = outcome(reviewed, SessionStatus::Unplaced(observed.clone()), None);
            if let Outcome::Session(result) = &mut answer {
                result.identity.note = note;
            }
            Ok(answer)
        }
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
