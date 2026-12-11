//! Reconcile a stored attempt from Core's own records. It never launches,
//! never promotes another incarnation, never revives a retired reservation or
//! an unclaimed one, never overwrites a placed receipt, and leaves an unproven
//! absence `Unknown`.
use super::session::{Recoverable, SessionFacts, SessionStatus};
use super::session_ledger::{Placement, Stage, ledger, set_ledger, unresolved};
use super::session_rpc::{Observed, epoch_of, outcome, refresh, scan};
use super::{Outcome, rpc};
use hc_proto::{client::Client, terminal::Terminal};

/// Whether two records are the same reviewed attempt. It compares the
/// immutable reviewed fields directly — never a serialized form — and the
/// placement field by field, excluding only the receipt the placement write
/// owns. Address, incarnation, pid, epoch, note and stage are observations the
/// live read supplies or advances, never the stale reviewed copy.
fn same_reviewed(fresh: &Recoverable, reviewed: &Recoverable) -> bool {
    fresh.core == reviewed.core
        && fresh.route == reviewed.route
        && fresh.request == reviewed.request
        && fresh.cwd == reviewed.cwd
        && fresh.argv == reviewed.argv
        && same_placement(fresh.placement.as_ref(), reviewed.placement.as_ref())
}

/// The reviewed placement without the receipt: a placement write legitimately
/// stamps that one field, and nothing else may differ.
fn same_placement(fresh: Option<&Placement>, reviewed: Option<&Placement>) -> bool {
    match (fresh, reviewed) {
        (None, None) => true,
        (Some(fresh), Some(reviewed)) => {
            fresh.tab == reviewed.tab
                && fresh.space == reviewed.space
                && fresh.split == reviewed.split
                && fresh.new_tab == reviewed.new_tab
        }
        _ => false,
    }
}

/// The exact live identity of the record the scan proved.
fn observed_facts(record: &Terminal, identity: &Recoverable) -> SessionFacts {
    SessionFacts {
        core: identity.core.clone(),
        route: identity.route.clone(),
        request: identity.request.clone(),
        address: record.address.clone(),
        created_ms: record.created_ms,
        pid: record.pid,
    }
}

/// The verdict a stored record supports on its own, with no new observation.
fn settled(identity: Recoverable) -> Outcome {
    let status = identity.status();
    outcome(identity, status, None)
}

/// Reconcile a stored attempt without launching. It is `Unknown` until a
/// matching exact record proves creation. A legacy `Intended` and a `Claimed`
/// invocation stay unresolved; a `Reserved` reservation belongs to the
/// retiring path and is never settled or adopted here; a `Placed` receipt or
/// `NotDispatched` retirement read authoritatively is final.
///
/// The freshly read ledger record — not the reviewed copy — is what every
/// comparison proves and what the adoption write starts from. A foreign core
/// or route, or a changed immutable recorded identity, is refused before the
/// scan.
pub(super) async fn reconcile(client: &Client, reviewed: Recoverable) -> Result<Outcome, String> {
    if client.core().id != reviewed.core {
        return Err("Core identity changed; reconcile on the originating core".into());
    }
    let document = refresh(client).await?;
    let Some(identity) = ledger(&document)?.remove(&reviewed.request) else {
        return Err(
            "No session attempt for this request on this core; nothing was launched again".into(),
        );
    };
    // A foreign core/route or a changed immutable identity is refused before
    // any scan: a later record never redefines which attempt this is.
    if identity.core != reviewed.core || identity.route != reviewed.route {
        return Err("Session identity changed; reconcile on the originating core and route".into());
    }
    if !same_reviewed(&identity, &reviewed) {
        return Err("The stored attempt's reviewed identity changed; reconcile again".into());
    }
    // Only the authoritative read advances the stage: a receipt or a
    // retirement is final, and a legacy `Intended` stays unresolved.
    if identity.stage == Stage::Placed {
        return Ok(settled(identity));
    }
    if identity.stage == Stage::NotDispatched {
        return Ok(outcome(
            identity,
            SessionStatus::Denied("not dispatched".into()),
            None,
        ));
    }
    // A reservation has granted no run and is not this reader's to settle: it
    // belongs to the retiring path. Nothing is scanned or adopted for it.
    if identity.stage == Stage::Reserved {
        return Ok(outcome(identity, SessionStatus::Pending, None));
    }
    // Only an exact live record may be adopted. An answered absence or any
    // ambiguous/failed scan leaves the attempt unproven: it is `Unknown`, and
    // a reconciler never launches a replacement for it.
    let record = match scan(client, &identity.request, None).await {
        Observed::Exact(record) => *record,
        Observed::Absent => {
            return Ok(outcome(
                identity,
                SessionStatus::Unknown(
                    "no matching record at this observation; it may have been sent".into(),
                ),
                None,
            ));
        }
        Observed::Unresolved(reason) => {
            return Ok(outcome(identity, SessionStatus::Unknown(reason), None));
        }
    };
    // A stored discriminator never becomes a wildcard: an address, incarnation,
    // pid or epoch a later reply omits or changes is not this attempt.
    let epoch = epoch_of(&record);
    if identity
        .address
        .as_deref()
        .is_some_and(|stored| stored != record.address)
    {
        let note = "the matching record names another address than the stored attempt";
        return Ok(outcome(identity, SessionStatus::Unknown(note.into()), None));
    }
    if identity
        .created_ms
        .is_some_and(|stored| stored != record.created_ms)
    {
        let note = "the matching record names another incarnation than the stored attempt";
        return Ok(outcome(identity, SessionStatus::Unknown(note.into()), None));
    }
    if identity
        .pid
        .is_some_and(|stored| record.pid != Some(stored))
    {
        let note = "the matching record names another pid than the stored attempt";
        return Ok(outcome(identity, SessionStatus::Unknown(note.into()), None));
    }
    if !identity.epoch.is_empty() && identity.epoch != epoch {
        // A record reporting no epoch cannot prove this attempt survived the
        // core it was reserved on, so a missing value fails closed too.
        let note = if epoch.is_empty() {
            "the matching record reports no core epoch; it cannot prove this attempt, \
             so nothing was adopted"
        } else {
            "The core restarted since this attempt; its stored address may name \
             another terminal, so nothing was adopted"
        };
        return Ok(outcome(identity, SessionStatus::Unknown(note.into()), None));
    }
    if identity
        .placement
        .as_ref()
        .is_none_or(|placement| placement.split.is_none() && placement.new_tab.is_none())
    {
        let note = if identity.placement.is_some() {
            "the stored attempt has no reviewed placement"
        } else {
            "a matching terminal exists without a reviewed placement; review a placement"
        };
        return Ok(outcome(identity, SessionStatus::Unknown(note.into()), None));
    }
    let observed = observed_facts(&record, &identity);
    adopt(client, &identity, &record, epoch, observed).await
}

/// Record the exact observation, guarded inside the CAS write: the record must
/// still be this attempt, still unresolved, and neither reserved nor placed.
/// An intervening retirement, reservation, accepted receipt, changed identity
/// or restarted core deletes the write instead of being overwritten, and the
/// authoritative verdict is reported.
async fn adopt(
    client: &Client,
    identity: &Recoverable,
    record: &Terminal,
    epoch: String,
    observed: SessionFacts,
) -> Result<Outcome, String> {
    let key = identity.request.clone();
    let reviewed = identity.clone();
    let found = record.clone();
    let observed_epoch = epoch.clone();
    let write = rpc::update(client, move |document| {
        let mut records = ledger(document)?;
        let Some(entry) = records.get_mut(&key) else {
            return Err("Session attempt disappeared; reconcile it from the core".into());
        };
        if entry.stage == Stage::Placed {
            return Err("Session is already placed; its receipt was not overwritten".into());
        }
        if entry.stage == Stage::Reserved {
            return Err("Session attempt is reserved; reconcile does not claim it".into());
        }
        if !unresolved(entry.stage) {
            return Err("Session attempt was retired; reconcile does not revive it".into());
        }
        if !same_reviewed(entry, &reviewed) {
            return Err("Session identity changed after the scan; nothing was adopted".into());
        }
        // Compare the record read inside the CAS, not the one the scan saw:
        // an intervening retirement, replacement or restart never adopts.
        if entry
            .address
            .as_deref()
            .is_some_and(|address| address != found.address)
            || entry
                .created_ms
                .is_some_and(|created_ms| created_ms != found.created_ms)
            || entry.pid.is_some_and(|pid| found.pid != Some(pid))
        {
            return Err(
                "Session names another terminal than the scan proved; nothing was adopted".into(),
            );
        }
        // The stored epoch must still name the epoch the scan observed, and a
        // missing observed epoch proves nothing either.
        if !entry.epoch.is_empty() && (epoch.is_empty() || entry.epoch != epoch) {
            return Err("The core restarted since the scan; nothing was adopted".into());
        }
        entry.stage = Stage::Created;
        entry.address = Some(found.address.clone());
        entry.created_ms = Some(found.created_ms);
        entry.pid = found.pid;
        if !epoch.is_empty() {
            entry.epoch = epoch.clone();
        }
        entry.note = "found after a lost acknowledgement; not placed".to_owned();
        set_ledger(document, &records);
        Ok(())
    })
    .await;
    match write {
        Ok(_) => {
            let mut adopted = identity.clone();
            adopted.stage = Stage::Created;
            adopted.address = Some(observed.address.clone());
            adopted.created_ms = Some(observed.created_ms);
            adopted.pid = observed.pid;
            if !observed_epoch.is_empty() {
                adopted.epoch = observed_epoch;
            }
            Ok(outcome(adopted, SessionStatus::Unplaced(observed), None))
        }
        Err(_) => {
            // The guarded write was refused or lost. Report what the core
            // holds now, but never present another record's verdict as this
            // attempt's own: a changed immutable identity is `Err` even when
            // that other record is finalized.
            let current = refresh(client).await?;
            let Some(now) = ledger(&current)?.remove(&identity.request) else {
                return Err(
                    "No session attempt for this request on this core; nothing was launched again"
                        .into(),
                );
            };
            if !same_reviewed(&now, identity) {
                return Err("Session identity changed after the scan; nothing was adopted".into());
            }
            if now.stage == Stage::Placed {
                return Ok(settled(now));
            }
            if now.stage == Stage::NotDispatched {
                return Ok(outcome(
                    now,
                    SessionStatus::Denied("not dispatched".into()),
                    None,
                ));
            }
            if now.stage == Stage::Reserved {
                return Ok(outcome(now, SessionStatus::Pending, None));
            }
            // A write whose acknowledgement was lost may still have landed:
            // only the exact terminal this scan proved counts, across address,
            // incarnation, pid and the observed epoch.
            if now.stage == Stage::Created
                && now.address.as_deref() == Some(observed.address.as_str())
                && now.created_ms == Some(observed.created_ms)
                && now.pid == observed.pid
                && (observed_epoch.is_empty() || now.epoch == observed_epoch)
            {
                return Ok(outcome(now, SessionStatus::Unplaced(observed), None));
            }
            Ok(outcome(
                now,
                SessionStatus::Unknown(
                    "the observation was not recorded; reconcile again from the core".into(),
                ),
                None,
            ))
        }
    }
}
