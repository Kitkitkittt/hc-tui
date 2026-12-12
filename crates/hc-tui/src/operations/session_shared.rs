//! Shared helpers for the launch path: the Core refusal map and ledger notes.
use super::rpc;
use super::session::SessionFacts;
use super::session_ledger::{Stage, ledger, set_ledger};
use hc_proto::client::{CallError, Client};

/// A refusal the core answered before spawning anything.
///
/// `spawn_failed` is deliberately absent: the pinned core sends SPAWN and
/// maps a holder timeout or holder loss to it with a kept `spawn_pending`
/// record, so it proves neither a start nor an absence and must stay
/// `Unknown`. Only a kind that provably rejects before any spawn counts here.
pub(super) fn refusal(error: &CallError) -> Option<String> {
    let reason = match error {
        CallError::Rpc(error) if error.is_kind("name_taken") => "a live terminal uses that name",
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

/// What a claimed attempt may record about its own one launch.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Observation {
    /// The core returned this exact terminal: `Claimed` → `Created` only.
    Created,
    /// The core refused before spawning anything: `Claimed` → the older
    /// `NotDispatched` retirement, only for a documented no-spawn refusal.
    NotDispatched,
}
/// What a retirement marking proved. Only a confirmed row write may be
/// reported as `NotDispatched`; an unconfirmed one keeps the claim standing.
pub(super) enum Settlement {
    /// The `Claimed` → `NotDispatched` write was read back.
    Recorded,
    /// The marking was not confirmed (fenced refusal, failed or uncertain
    /// write): the row may still read `Claimed`, so the attempt is not
    /// reported retired and nothing is sent or rewritten.
    Unconfirmed(String),
}

/// Retire this invocation's own claimed attempt after a documented pre-spawn
/// refusal, reporting only what the marking write proved.
pub(super) async fn settled(
    client: &Client,
    request: &super::session::SessionRequest,
    reservation: &super::session_launch::Reservation,
    reason: &str,
) -> Settlement {
    match mark(
        client,
        request,
        reservation,
        Observation::NotDispatched,
        None,
        None,
        reason,
    )
    .await
    {
        None => Settlement::Recorded,
        Some(problem) => Settlement::Unconfirmed(problem),
    }
}

/// Record one observation on this invocation's own claimed attempt.
///
/// The CAS fences the exact reservation token and the immutable review, so a
/// foreign client's row, another invocation's claim on the same request id, a
/// row already finalized (`Created`, `Placed`, `NotDispatched`) and a
/// still-`Reserved` row are all left untouched. Those cases are returned as a
/// refusal and no `doc.set` is issued at all: a finalized row is a verdict,
/// not something an observation may rewrite. Only the same `Claimed` row
/// advances, and only to `Created` or to `NotDispatched` for a documented
/// no-spawn refusal.
pub(super) async fn mark(
    client: &Client,
    request: &super::session::SessionRequest,
    reservation: &super::session_launch::Reservation,
    observation: Observation,
    facts: Option<&SessionFacts>,
    epoch: Option<&str>,
    note: &str,
) -> Option<String> {
    let key = request.request.clone();
    let core = request.target.core.clone();
    let route = request.target.route.clone();
    let cwd = request.cwd.clone();
    let argv = request.application.argv();
    let claimant = reservation.claimant().to_owned();
    let note = note.to_owned();
    let epoch = epoch.unwrap_or_default().to_owned();
    let facts = facts.cloned();
    rpc::update(client, move |document| {
        let mut records = ledger(document)?;
        let Some(entry) = records.get(&key) else {
            return Err("Session attempt disappeared; reconcile it from the core".into());
        };
        // Read-only fence first: a row that names another core, route,
        // request, cwd or program, or a claim this invocation does not hold,
        // is never rewritten.
        let same_review = entry.core() == core.as_str()
            && *entry.route() == route
            && entry.request() == key.as_str()
            && entry.cwd() == cwd.as_str()
            && entry.argv() == argv.as_slice();
        if !same_review || entry.claimant() != Some(claimant.as_str()) {
            return Err(
                "The stored attempt is not this invocation's reviewed reservation; \
                 it was not observed"
                    .into(),
            );
        }
        // Only this invocation's own claimed row advances, and only to the
        // verdict the observation proves. Any other stage is left untouched
        // and reported, so no write is issued for it.
        if entry.stage != Stage::Claimed {
            return Err(
                "Another invocation or an earlier result owns this attempt; \
                 this observation was not recorded"
                    .into(),
            );
        }
        let Some(entry) = records.get_mut(&key) else {
            return Err("Session attempt disappeared; reconcile it from the core".into());
        };
        match observation {
            Observation::Created => {
                let Some(facts) = &facts else {
                    return Err("An accepted terminal needs its exact facts".into());
                };
                entry
                    .accept(facts, &epoch)
                    .map_err(|reason| format!("{reason}; the launch was not recorded"))?;
            }
            Observation::NotDispatched => entry.retire(&note, &epoch),
        }
        set_ledger(document, &records);
        Ok(())
    })
    .await
    .err()
}
