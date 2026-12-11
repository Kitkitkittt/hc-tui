//! Read-only view of the managed launch's durable identity, for the app's
//! managed-attach fence. It reads the already-watched owned `hc-tui` document
//! and nothing else: no RPC, no write, no launch. Every failure is a typed
//! refusal, never an empty list.
use super::session::{Recoverable, Route, SessionFacts};
use super::session_rpc;
use hc_proto::watch::View;

/// Whether a returned attempt is a confirmed placement or only a created,
/// unplaced terminal. Both are returned so the fence can refuse the second
/// rather than treat it as unmanaged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedPlacement {
    /// The structural placement and its exact receipt are confirmed.
    Placed,
    /// The terminal exists, but its placement is not confirmed.
    Unplaced,
}

/// Why the managed receipt set could not be derived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedRefused {
    /// The connection to the core is not online.
    Offline(String),
    /// The owned document has not been read, or its last read failed.
    Unread(String),
    /// The document or its session ledger could not be decoded.
    Incompatible(String),
}

impl std::fmt::Display for ManagedRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offline(reason) | Self::Unread(reason) | Self::Incompatible(reason) => {
                f.write_str(reason)
            }
        }
    }
}

/// One managed session the fence may consider: a local terminal this core is
/// known to have launched under a reviewed request.
#[derive(Debug, Clone, PartialEq)]
pub struct ManagedSession {
    /// The opaque request id, equal to `recovered.request()`.
    pub request: String,
    /// The stored record: identity, stage, reviewed placement and receipt.
    pub recovered: Recoverable,
    /// The exact recorded identity (`address`, `created_ms`, `pid`), whose
    /// own `request` is the same opaque id.
    pub facts: SessionFacts,
    pub placement: ManagedPlacement,
}

impl ManagedSession {
    /// The address the fence must find live on the active attach.
    pub fn address(&self) -> &str {
        &self.facts.address
    }
}

/// Every managed local session this core's ledger records, fresh from the
/// watched owned document. `Err` means the receipt set is unknown: the app
/// must fail closed rather than treat the active attach as unmanaged.
pub fn managed_local(view: &View) -> Result<Vec<ManagedSession>, ManagedRefused> {
    let core = view
        .core
        .as_ref()
        .map(|core| core.id.clone())
        .ok_or_else(|| ManagedRefused::Offline("No core identity yet".into()))?;
    let document = session_rpc::owned(view).map_err(refused)?;
    let records = super::session_ledger::ledger(&document).map_err(ManagedRefused::Incompatible)?;
    let mut sessions = records
        .into_values()
        // Only this core's local attempts: another core's or a remote
        // route's identity is never a managed address on this attach.
        .filter(|record| record.core() == core && *record.route() == Route::Local)
        .filter_map(|record| {
            let facts = record.facts()?;
            let placement = match record.stage {
                super::session_ledger::Stage::Placed
                    if record.confirmed_placement_version(&facts).is_some() =>
                {
                    ManagedPlacement::Placed
                }
                super::session_ledger::Stage::Placed | super::session_ledger::Stage::Created => {
                    ManagedPlacement::Unplaced
                }
                // A reservation, claim or intent has no proven terminal.
                _ => return None,
            };
            Some(ManagedSession {
                request: record.request().to_owned(),
                facts,
                recovered: record,
                placement,
            })
        })
        .collect::<Vec<_>>();
    sessions.sort_by(|a, b| {
        a.facts
            .address
            .cmp(&b.facts.address)
            .then_with(|| a.facts.created_ms.cmp(&b.facts.created_ms))
            .then_with(|| a.request.cmp(&b.request))
    });
    Ok(sessions)
}

/// The managed session whose recorded address is `address`. Two records for
/// one address are ambiguous and an `Err`, never a guess; `Ok(None)` means
/// this address was not launched by the ledger.
pub fn managed_at(view: &View, address: &str) -> Result<Option<ManagedSession>, ManagedRefused> {
    let mut found = managed_local(view)?
        .into_iter()
        .filter(|session| session.facts.address == address);
    let Some(first) = found.next() else {
        return Ok(None);
    };
    if found.next().is_some() {
        return Err(ManagedRefused::Incompatible(format!(
            "Two session records claim {address}; it is not a managed identity"
        )));
    }
    Ok(Some(first))
}

/// Why the document reader refused, mapped onto the same closed set.
fn refused(reason: String) -> ManagedRefused {
    if reason.contains("offline") {
        ManagedRefused::Offline(reason)
    } else if reason.contains("not been read")
        || reason.contains("still being read")
        || reason.contains("last read failed")
    {
        ManagedRefused::Unread(reason)
    } else {
        ManagedRefused::Incompatible(reason)
    }
}
