//! Creation-safety gate for client-managed shells. A terminal the owned
//! session ledger records for this Core (by its published placement
//! receipt address) or the inventory labels with `hc-tui.session` is
//! *managed*: this build never opens a fresh size/input attach for it.
//!
//! `terminal.attach` has no expected-incarnation field, so a GET followed
//! by an attach — or a later promotion of an observer — can hand size or
//! input to a replacement process. Rather than pretend that fence exists,
//! `Pane::spawn` (the single place an attach opens: active, popup, floats,
//! size leases, retry/reopen) refuses every non-observe open for a managed
//! address. A managed shell is shown read-only, and only while the
//! publish proves the exact recorded incarnation.
//!
//! Evidence, all from the watched view — no I/O:
//! - `operations::session::managed_local` gives this Core's local
//!   `Created`/`Placed` records with typed refusals (`Offline`, `Unread`,
//!   `Incompatible`) instead of an empty list.
//! - the inventory names which address carries the label and its
//!   incarnation (`created_ms`, `pid`), plus its origin epoch when Core
//!   reports one.
//! - the owned document's `closed` tombstones: a closed managed terminal
//!   is not reopened.
//!
//! A refusal never permits ownership: once an address is known managed,
//! an unreadable ledger keeps it read-only, and an unclassifiable address
//! under an unknown ledger is only ever observed. An address is only ever
//! *ordinary* when no label and no receipt on this Core has ever named it;
//! once learned (even label-first beside an older readable empty ledger, or
//! with the row later missing or unlabelled) it is never released. Core
//! advertises no atomic conditional-ownership attach and no retirement
//! protocol, so nothing here guesses one; only a different Core — a
//! different authority with its own pin set — can present the address as
//! ordinary.
use std::collections::{BTreeMap, BTreeSet};

use hc_proto::watch::View;

use crate::operations::session::{
    self, ManagedPlacement, ManagedRefused, ManagedSession, WORKFLOW_LABEL,
};
use crate::sidebar::{Life, classify};

/// The inventory's facts for one managed address.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Observed {
    request: Option<String>,
    created_ms: u64,
    pid: Option<u32>,
    epoch: Option<String>,
}

/// One publish's managed facts.
///
/// **Pin custody.** One publish may carry a learned managed address and
/// still be incomplete: a watcher publish can land the label before the
/// receipt, the receipt before the label, or an older readable document
/// (empty ledger) next to a fresh row. `retained` is therefore an
/// *address-only* pin — an address learned managed with no facts from this
/// publish — and never a fact source: a pinned address with no row here is
/// still managed, so it can only be refused. Because Core advertises no
/// atomic conditional-ownership attach and no retirement protocol, there is
/// no release path on a Core's own account: a missing label, a missing row
/// or an older readable ledger never proves a learned address unmanaged.
/// Only a different Core's own publish — a different authority with its own
/// empty pin set — can present that address as ordinary. Ordinary terminals
/// are never classified, so they never become pins.
pub(crate) struct Fence {
    /// The session receipt set. `Err` is a typed refusal: unknown coverage,
    /// never "unmanaged".
    records: Result<Vec<ManagedSession>, ManagedRefused>,
    /// Addresses closed in the owned layout, keyed by incarnation.
    closed: BTreeMap<String, u64>,
    /// Managed addresses this publish knows: label holders (`Observed`),
    /// retained pins, and receipt addresses without a live row (`None`).
    /// Once an address is known managed for a Core it stays managed across
    /// that Core's publishes — never silently `Unmanaged`.
    managed: BTreeMap<String, Option<Observed>>,
    /// Every row in this publish — the live/screen facts the verdict needs
    /// once an `Observed` entry exists. The publish's own `Arc`, so
    /// deriving a fence never copies the inventory.
    rows: std::sync::Arc<hc_proto::inventory::Inventory>,
    /// The watched Core's identity (`hello.core.id`). The session receipts
    /// are already filtered to it by `managed_local`; an attach reply is
    /// only equivalent evidence when its own channel negotiated the same
    /// identity, so a same-address reply from another Core is refused.
    core: String,
    /// Both links are online and the inventory is not stale, so a managed
    /// exact row can be shown read-only. Kept apart so the refusal names
    /// the actual gap; neither a missing link nor a stale inventory ever
    /// releases a pin.
    online: bool,
    stale: bool,
}

/// The gate's answer for one address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Not managed: ordinary behavior.
    Unmanaged,
    /// Managed and provably the recorded live incarnation.
    ObserveOnly,
    /// Managed without proof: no attach of any kind.
    Refuse { reason: String },
}

impl Verdict {
    pub(crate) fn managed(&self) -> bool {
        !matches!(self, Verdict::Unmanaged)
    }
}

impl Fence {
    /// Derive the fence for this publish. `retained` carries the addresses
    /// earlier publishes on this Core learned managed; each stays managed
    /// here no matter what this publish omits.
    ///
    /// There is deliberately no release path. A watcher publish can be
    /// *avoidably incomplete* — the label first beside an older readable
    /// empty ledger, a row missing or republished without its label, a
    /// receipt not yet refreshed — and none of those is a negative. Core
    /// advertises no atomic conditional-ownership attach and no
    /// terminal-retirement protocol, so an address this Core once published
    /// as managed is never re-proved ordinary; only a different Core's own
    /// publish (a different authority, with its own pin set) can present
    /// that address as ordinary. An address never named by a label or a
    /// receipt on this Core is never inserted, so ordinary terminals stay
    /// ordinary and are never classified. The caller keys `retained` by Core
    /// identity.
    pub(crate) fn of(view: &View, retained: BTreeSet<String>) -> Fence {
        let records = session::managed_local(view);
        let online = view.core.is_some()
            && matches!(view.link, hc_proto::watch::Link::Online)
            && matches!(view.rpc, hc_proto::watch::Link::Online);
        let stale = view.inventory.is_stale();
        let mut managed: BTreeMap<String, Option<Observed>> = BTreeMap::new();
        // A pin is an address-only fact of a *previous* publish. It never
        // supplies `created_ms`/pid/epoch, so a pinned address with no row
        // this generation stays refuses-only until a row proves it.
        for address in retained {
            managed.insert(address, None);
        }
        for terminal in view.inventory.terminals().values() {
            // The label's presence makes the row managed and its value is
            // exact: never trimmed or normalised, so an empty, whitespace-
            // only or padded request can only fail the receipt match in
            // `exact`, never stand in for another request.
            let labelled = terminal.labels.get(WORKFLOW_LABEL);
            if labelled.is_none() && !managed.contains_key(&terminal.address) {
                continue;
            }
            let epoch = terminal
                .activity
                .as_ref()
                .map(|activity| activity.epoch.clone())
                .filter(|epoch| !epoch.is_empty());
            // An absent label while a receipt or pin names this address is
            // no release; it is only unproven, so `request` stays `None`.
            managed.insert(
                terminal.address.clone(),
                Some(Observed {
                    request: labelled.cloned(),
                    created_ms: terminal.created_ms,
                    pid: terminal.pid,
                    epoch,
                }),
            );
        }
        if let Ok(sessions) = &records {
            // A receipt is durable evidence even without a live row: the
            // address stays managed (refuses-only) until a row proves the
            // exact incarnation.
            for session in sessions {
                managed.entry(session.facts.address.clone()).or_insert(None);
            }
        }
        let closed = crate::project::layout_document(view)
            .map(|document| document.closed)
            .unwrap_or_default();
        Fence {
            records,
            closed,
            managed,
            rows: std::sync::Arc::clone(&view.inventory),
            core: view
                .core
                .as_ref()
                .map(|core| core.id.clone())
                .unwrap_or_default(),
            online,
            stale,
        }
    }

    /// Whether any managed terminal exists (or the ledger's state is
    /// unknown): `false` means the safe lane is unused, so `pins` is empty
    /// and every verdict is `Unmanaged`. Test-only observation of the
    /// ordinary path; production reads `verdict`.
    #[cfg(test)]
    pub(crate) fn active(&self) -> bool {
        !self.managed.is_empty() || self.records.is_err()
    }

    /// Check a landed attach reply before it becomes the pane's wire.
    ///
    /// The reply is the last authority before paint, so every fact it
    /// carries that the receipt binds is compared: the channel's validated
    /// `hello` Core id (required to equal the watched Core exactly, not
    /// merely be present), the reply's own terminal record — address,
    /// `created_ms`, pid, `screen`, lifecycle — its workflow label, and,
    /// where this Core has origin `activity`, its origin facts.
    ///
    /// On the pinned Core an attach replies with the record's *public* form,
    /// which keeps labels and drops only private fields, so the workflow
    /// label is required on the reply: an absent label or one naming another
    /// request is a refusal, not a weaker pass. This pin predates origin
    /// `activity`, so a reply need not report it; where it does, a
    /// contradicting origin Core or a recorded epoch that differs refuses,
    /// but a missing origin (or a lineage with no recorded epoch) is never
    /// itself a refusal — the publish's exact row and receipt still bind the
    /// incarnation. Ordinary terminals are never checked. This remains the
    /// observe-only lane's pre-paint check, not an atomic exact-attach
    /// guarantee.
    pub(crate) fn verify_attach(
        &self,
        expected: &str,
        attach: &hc_proto::client::Attach,
    ) -> Result<(), String> {
        if !self.managed.contains_key(expected) {
            return Ok(());
        }
        let (observed, session) = self.exact(expected)?;
        // The reply's channel negotiated its own `hello`: it must name the
        // same Core this publish watched. The receipts are already filtered
        // to that Core by `managed_local`, so a same-address, same-
        // incarnation record answered by a different Core is not the
        // terminal the receipt placed — refuse before it paints.
        let core = &attach.hello().core.id;
        if self.core.is_empty() || core.is_empty() {
            return Err(
                "the attach reply carries no Core identity; the managed shell stays read-only"
                    .into(),
            );
        }
        if *core != self.core {
            return Err(format!(
                "the attach reply comes from Core {core}, not the watched {}; the managed shell stays read-only",
                self.core
            ));
        }
        let term = attach.terminal();
        if term.address != expected {
            return Err(format!(
                "The attach answered for {} instead of {expected}; the shell stays read-only",
                term.address
            ));
        }
        // The label is the launch's own request id: exact on the reply, not
        // trimmed or normalised, and equal to the receipt's request.
        match term.labels.get(WORKFLOW_LABEL) {
            Some(label) if label == &session.request => {}
            Some(label) => {
                return Err(format!(
                    "the attach reply labels {expected} {label:?} but the receipt names {}; the shell stays read-only",
                    session.request
                ));
            }
            None => {
                return Err(format!(
                    "the attach reply for {expected} carries no session label; the shell stays read-only"
                ));
            }
        }
        // Origin facts are optional on this lineage, but when reported they
        // must not contradict the watched Core or a recorded epoch. A reply
        // that reports no origin at all is unproven on the reply alone; the
        // publish's exact row and receipt still bind it — no weaker.
        if let Some(activity) = &term.activity {
            if activity.core_id != self.core {
                return Err(format!(
                    "the attach reply places {expected} on Core {}, not the watched {}; the shell stays read-only",
                    activity.core_id, self.core
                ));
            }
            let receipt_epoch = &session.recovered.epoch;
            if !activity.epoch.is_empty()
                && !receipt_epoch.is_empty()
                && activity.epoch != *receipt_epoch
            {
                return Err(
                    "the attach reply's origin epoch no longer matches the receipt; the managed shell stays read-only"
                        .into(),
                );
            }
        }
        let live = classify(term) == Life::Live;
        if term.created_ms == 0
            || term.created_ms != observed.created_ms
            || term
                .pid
                .is_none_or(|pid| pid == 0 || Some(pid) != observed.pid)
            || !live
            || term.screen != "exact"
        {
            return Err(format!(
                "{expected} attached a different incarnation than the receipt records; the shell stays read-only"
            ));
        }
        Ok(())
    }

    /// Every address this publish knows managed, pinned for the next
    /// generation on the same Core. Nothing is released on this Core's
    /// account: an address learned managed stays managed across every later
    /// publish that names the same Core, so no gap — an older readable
    /// ledger, a missing row, a label not yet refreshed — can downgrade it.
    /// Pins are one-way inward until the Core itself leaves the authority.
    pub(crate) fn pins(&self) -> BTreeSet<String> {
        self.managed.keys().cloned().collect()
    }

    /// The gate for one address.
    pub(crate) fn verdict(&self, address: &str) -> Verdict {
        if !self.managed.contains_key(address) {
            return Verdict::Unmanaged;
        }
        match self.exact(address) {
            Ok(_) => Verdict::ObserveOnly,
            Err(reason) => Verdict::Refuse { reason },
        }
    }

    /// The recorded incarnation this publish proves for a managed address,
    /// paired with the exact receipt matching it — one derivation shared by
    /// the attach gate and the reply check, so the two can never disagree.
    /// A pinned address carries no facts here and refuses.
    fn exact(&self, address: &str) -> Result<(&Observed, &ManagedSession), String> {
        let Some(Some(observed)) = self.managed.get(address) else {
            return Err(format!(
                "{address} is managed but not an exact record on this Core; the shell stays read-only"
            ));
        };
        if !self.online {
            return Err("the Core links are not online; the managed shell stays read-only".into());
        }
        if self.stale {
            return Err("the inventory is stale; the managed shell stays read-only".into());
        }
        if self.closed.contains_key(address) {
            return Err("the managed terminal was closed in the layout; it is not reopened".into());
        }
        // Proof needs the recorded live incarnation, not merely a row: a
        // finished/lost/unknown lifecycle, an inexact screen, or a missing
        // or zero pid can never be the process a receipt placed.
        let row = self.rows.get(address);
        if observed.created_ms == 0
            || observed.pid.is_none_or(|pid| pid == 0)
            || !row.is_some_and(|row| classify(row) == Life::Live && row.screen == "exact")
        {
            return Err(format!(
                "{address} is not an exact live record on this Core; the shell stays read-only"
            ));
        }
        let records = match &self.records {
            Ok(records) => records,
            Err(reason) => {
                return Err(format!(
                    "The session receipts are unknown ({reason}); the managed shell stays read-only"
                ));
            }
        };
        let mut matches = records
            .iter()
            .filter(|session| session.facts.address == address);
        let Some(session) = matches.next() else {
            return Err(format!(
                "{address} has no session receipt on this Core; the shell stays read-only"
            ));
        };
        if matches.next().is_some() {
            return Err(format!(
                "Two session records claim {address}; the shell stays read-only"
            ));
        }
        if session.placement != ManagedPlacement::Placed {
            return Err(format!(
                "session {} has no placement receipt yet; the managed shell is not attached",
                session.request
            ));
        }
        let facts = &session.facts;
        if facts.address != *address
            || facts.created_ms != observed.created_ms
            || facts.pid != observed.pid
        {
            return Err(format!(
                "{address} is not the recorded incarnation of session {}; the shell stays read-only",
                session.request
            ));
        }
        // The label is the launch's own request id, compared exactly as
        // published: no trim, no case fold. An absent, empty, padded or
        // differing value is no proof — never a wildcard for the receipt.
        match observed.request.as_deref() {
            Some(label) if label == session.request => {}
            Some(label) => {
                return Err(format!(
                    "{address} carries session {label:?} but the receipt names {}; the shell stays read-only",
                    session.request
                ));
            }
            None => {
                return Err(format!(
                    "{address} carries no session label; the shell stays read-only"
                ));
            }
        }
        if row
            .and_then(|row| row.activity.as_ref())
            .is_some_and(|activity| activity.core_id != self.core)
        {
            return Err("the terminal's origin no longer matches the watched Core".into());
        }
        let receipt_epoch = &session.recovered.epoch;
        if observed.epoch.as_deref().unwrap_or_default() != receipt_epoch {
            return Err(
                "the Core epoch no longer matches the receipt; the managed shell stays read-only"
                    .into(),
            );
        }
        Ok((observed, session))
    }
}
