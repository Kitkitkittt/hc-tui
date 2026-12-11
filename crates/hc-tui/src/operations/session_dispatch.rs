//! Submit an ordinary local shell through the reserved/claimed authority.
//! Every gate runs before anything is claimed: core identity, local route,
//! the application/argv agreement, the methods the launch and settlement
//! need, an authoritative label scan that observed absence, the reservation,
//! the claim, and only then the one `terminal.run`. Every reply that does not
//! prove a terminal is `Unknown` or `Denied`; nothing is resent, and a scan
//! that could not prove absence blocks the launch instead of reading as an
//! empty store.
use super::Outcome;
use super::rpc::CasError;
use super::session::{Placement, Route, SessionRequest, SessionStatus};
use super::session_launch::{Claimed, Consent, LaunchStatus, claim, launch_outcome, reserve};
use super::session_ledger::{Stage, WORKFLOW_LABEL, record_for};
use super::session_rpc::{Observed, epoch_of, exact, facts, read, scan};
use super::session_shared::{Observation, Settlement, mark, refusal, settled};
use hc_proto::client::Client;

/// Every shell launch needs these before it claims anything: the owned
/// document, the exact record read-back and the label scan.
const LAUNCH: &[&str] = &[
    "doc.get",
    "doc.set",
    "terminal.run",
    "terminal.get",
    "terminal.list",
];

/// Submit an ordinary local shell through the reserved/claimed authority.
/// Every gate runs before anything is claimed: core identity, local route,
/// the application/argv agreement, the methods the launch and settlement
/// need, the exact label scan, reservation, the claim, and only then the one
/// `terminal.run`. Every reply that does not prove a terminal is `Unknown`
/// or `Denied`; nothing is resent.
pub(super) async fn run(
    client: &Client,
    request: SessionRequest,
    placement: Placement,
    consent: Consent,
) -> Result<Outcome, String> {
    if client.core().id != request.target.core {
        return Err("Core identity changed; review the session again".into());
    }
    if request.target.route != Route::Local {
        return Err(super::session::REMOTE_BLOCKED.into());
    }
    // An ordinary shell has neither argv nor a shell line, and no
    // promotion that would label or re-keep another terminal.
    if request.creation.params.on.is_some()
        || !matches!(request.application, super::session::Application::Shell)
        || !request.creation.params.argv.is_empty()
        || request.creation.params.line.is_some()
        || request.creation.promotion.is_some()
    {
        return Err("Only an ordinary shell is launched by this path".into());
    }
    if let Some(reason) = LAUNCH
        .iter()
        .find_map(|method| client.explain_unavailable(method))
    {
        return Err(reason);
    }
    // The reviewed placement is carried from review, never re-derived from a
    // later live read. The reservation is what proves it against the document.
    match (&placement.split, &placement.new_tab, &request.split_anchor) {
        (None, Some(_), None) => {}
        (Some(split), None, Some(anchor))
            if split.target == anchor.address
                && request.creation.edit.incarnations.get(&split.target)
                    == Some(&anchor.created_ms)
                && super::session::PlacementProof::live_anchor(anchor) => {}
        _ => return Err("The reviewed placement has no matching target identity".into()),
    }
    // The label scan must observe absence before anything is reserved: an
    // exact live record is reported, and any failed or ambiguous scan (a
    // duplicate label, a finished or inexact match, a dead list) blocks the
    // launch instead of becoming permission to launch beside it.
    match scan(client, &request.request, None).await {
        Observed::Absent => {}
        Observed::Exact(existing) => {
            let facts = facts(&existing, &request);
            return Ok(launch_outcome(
                record_for(&request, placement.clone()),
                LaunchStatus::Existing(facts.clone()),
                None,
            ));
        }
        Observed::Unresolved(reason) => {
            return Ok(launch_outcome(
                record_for(&request, placement.clone()),
                LaunchStatus::Unknown(format!(
                    "{reason}; an attempt with this request may exist, so nothing was sent"
                )),
                None,
            ));
        }
    }
    // The reservation is the first durable write. Its `doc.set` reply is the
    // only step whose loss leaves this invocation unable to say whether the
    // attempt exists, so that one case reports the original request back as
    // `Unknown` and sends nothing.
    // The result identity starts as the unconfirmed reservation just written;
    // only a stage this invocation's own reply proves replaces it.
    let mut identity = record_for(&request, placement.clone());
    let reservation = match reserve(client, &request, placement.clone(), &consent).await {
        Ok(reservation) => reservation,
        Err(CasError::NotWritten(reason)) => {
            return Ok(launch_outcome(identity, LaunchStatus::Denied(reason), None));
        }
        Err(CasError::Unobserved(reason)) => {
            return Ok(launch_outcome(
                identity,
                LaunchStatus::Unknown(format!(
                    "{reason}; reconcile this attempt from the core before retrying"
                )),
                None,
            ));
        }
    };
    match claim(client, &request, &reservation).await {
        // Only this invocation's own claim, read back, may send.
        Ok(Claimed::Ours) => {}
        Ok(Claimed::Retired) => {
            return Ok(launch_outcome(
                identity,
                LaunchStatus::Denied(
                    "This attempt was retired before it could claim; nothing was sent".into(),
                ),
                None,
            ));
        }
        Ok(Claimed::NotClaimed(reason)) => {
            return Ok(launch_outcome(
                identity,
                LaunchStatus::Unknown(format!(
                    "{reason}; this attempt may still be another invocation's"
                )),
                None,
            ));
        }
        Err(CasError::NotWritten(reason)) => {
            return Ok(launch_outcome(
                identity,
                LaunchStatus::Unknown(format!(
                    "{reason}; the reservation stands unclaimed and nothing was sent"
                )),
                None,
            ));
        }
        Err(CasError::Unobserved(reason)) => {
            return Ok(launch_outcome(
                identity,
                LaunchStatus::Unknown(format!(
                    "{reason}; the claim may have landed, so nothing was sent"
                )),
                None,
            ));
        }
    }
    // This invocation's own claim was read back, so the reported identity is
    // that `Claimed` row: not the reservation, and not an inferred `Created`.
    identity.stage = Stage::Claimed;
    let mut params = request.creation.params.clone();
    params
        .labels
        .insert(WORKFLOW_LABEL.to_owned(), request.request.clone());
    params
        .labels
        .entry("herdr.seen".to_owned())
        .or_insert_with(|| "0".to_owned());
    let created = match client.terminal_run(params).await {
        Ok(result) => result.terminal,
        Err(error) => {
            if let Some(reason) = refusal(&error) {
                // A documented pre-spawn refusal retires the attempt. Its
                // identity is `NotDispatched` only when that marking write was
                // confirmed; a failed or uncertain mark keeps `Claimed` and
                // says the retirement is unconfirmed, so nothing reads as a
                // dispatch or replay right.
                return Ok(
                    match settled(client, &request, &reservation, &reason).await {
                        Settlement::Recorded => {
                            let mut retired = identity;
                            retired.stage = Stage::NotDispatched;
                            launch_outcome(retired, LaunchStatus::Denied(reason), None)
                        }
                        Settlement::Unconfirmed(problem) => launch_outcome(
                            identity,
                            LaunchStatus::Unknown(format!(
                                "{reason}; the not-dispatched marking was not confirmed ({problem}), \
                             so whether the attempt is retired is unknown"
                            )),
                            None,
                        ),
                    },
                );
            }
            let reason = format!("{error}; the launch outcome is unobservable");
            return Ok(launch_outcome(
                identity,
                LaunchStatus::Unknown(reason),
                None,
            ));
        }
    };
    let created_facts = facts(&created, &request);
    // Without exact read-back, the address in the launch reply is only a
    // diagnostic hint. Do not record it as the attempt's incarnation.
    let confirmed = read(client, &created_facts.address)
        .await
        .filter(|record| exact(record, &request.request, Some(&created_facts)));
    let Some(confirmed) = confirmed else {
        let reason = format!(
            "terminal.run answered {} ({} ms) but its exact record did not read back; \
             reconcile it, do not launch again",
            created_facts.address, created_facts.created_ms
        );
        return Ok(launch_outcome(
            identity,
            LaunchStatus::Unknown(reason),
            None,
        ));
    };
    let facts = facts(&confirmed, &request);
    let epoch = epoch_of(&confirmed);
    let marked = mark(
        client,
        &request,
        &reservation,
        Observation::Created,
        Some(&facts),
        Some(&epoch),
        "",
    )
    .await;
    if let Some(problem) = marked {
        return Ok(launch_outcome(
            identity,
            LaunchStatus::Unknown(format!(
                "The exact terminal {} was observed, but marking it created was not confirmed \
                 ({problem}); reconcile this request before placement",
                facts.address
            )),
            None,
        ));
    }
    identity.stage = Stage::Created;
    identity.address = Some(facts.address.clone());
    identity.created_ms = Some(facts.created_ms);
    identity.pid = facts.pid;
    identity.epoch = epoch;
    // One transaction: the fenced CAS applies the reviewed placement through
    // the guarded operation, or answers with the unplaced/unknown state its
    // own read-back proves. Nothing is resent and the terminal is never
    // launched again.
    let fallback = Some((
        &request.creation.edit.fallback,
        &request.creation.edit.incarnations,
    ));
    let result = super::session_place::place(
        client,
        identity,
        &facts,
        fallback,
        request.split_anchor.as_ref(),
    )
    .await?;
    // A placement answer that is not ready/unplaced is its own final verdict
    // (a refusal, a foreign receipt, a lost write) with its own identity.
    let status = match &result.status {
        SessionStatus::Ready(found) => Some(LaunchStatus::Ready(found.clone())),
        SessionStatus::Unplaced(found) => Some(LaunchStatus::Unplaced(found.clone())),
        _ => None,
    };
    let Some(status) = status else {
        return Ok(Outcome::Session(Box::new(result)));
    };
    Ok(launch_outcome(result.identity, status, result.written))
}
