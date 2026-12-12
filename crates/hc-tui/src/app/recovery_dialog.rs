//! The session manager's recovery glue: opening the manager, keeping its
//! model fresh from the watched ledger, and performing the one explicit
//! action a selected attempt row proves. Nothing here can launch, claim or
//! adopt an attempt, and a `Placed` receipt never dispatches.
//!
//! The row model itself lives in `chrome::navigator`; this module only reads
//! it and calls the frozen operations seams (`recoverable`, `retract`,
//! `place_stored`, `settle`, `recent_receipts`).
use crate::chrome::navigator::{
    CardFit, NavigatorState, NavigatorTarget, ReceiptView, RecoveryOffer,
};
use crate::operations::session::{self, Finished, Recoverable, Route};

use super::App;

/// How many placed receipts the manager lists under the unresolved rows.
const RECEIPT_WINDOW: usize = 5;

/// Read past the displayed window to find placed receipts for this route.
/// The stored document may contain receipts from previous connections.
const RECEIPT_SCAN: usize = 64;

/// The exact Core and route the connected view is on. The manager's attempts
/// are local: a remote route can never start under the current protocol.
pub(crate) fn current_route(view: &hc_proto::watch::View) -> Result<(String, Route), String> {
    view.core
        .as_ref()
        .filter(|core| !core.id.is_empty())
        .map(|core| (core.id.clone(), Route::Local))
        .ok_or_else(|| "No core identity yet; stored attempts cannot be scoped".to_owned())
}

/// The unresolved attempts for this view's Core and route, or `None` when the
/// ledger cannot be read at all: unknown coverage, never an empty set.
pub(crate) fn scoped_unresolved(
    view: &hc_proto::watch::View,
    (core, route): &(String, Route),
) -> Option<Vec<Recoverable>> {
    let mut entries: Vec<Recoverable> = session::recoverable(view)
        .ok()?
        .into_iter()
        .filter(|entry| entry.core() == core && entry.route() == route)
        .collect();
    entries.sort_by(|a, b| a.request().cmp(b.request()));
    Some(entries)
}

/// The bounded placed receipts for this view's Core and route, newest first.
/// `None` means the receipt read failed; the caller must say the history is
/// unreadable rather than show it as absent.
pub(crate) fn scoped_receipts(
    view: &hc_proto::watch::View,
    (core, route): &(String, Route),
) -> Option<Vec<Recoverable>> {
    let receipts = session::recent_receipts(view, RECEIPT_SCAN)
        .ok()?
        .into_iter()
        .filter(|entry| entry.core() == core && entry.route() == route)
        .take(RECEIPT_WINDOW)
        .collect();
    Some(receipts)
}

/// All retained retirements for exact request search. The Core document size
/// bounds this set; the default view only displays a short history.
pub(crate) fn scoped_retired(
    view: &hc_proto::watch::View,
    (core, route): &(String, Route),
) -> Option<Vec<Recoverable>> {
    session::recent_retirements(view, core, route, usize::MAX).ok()
}

/// The manager's model over one view: this Core and route's unresolved
/// attempts, bounded placed receipts and bounded proven retirements. Every
/// failed read is remembered as unknown coverage, never as an empty list.
pub(crate) fn manager_state(view: &hc_proto::watch::View) -> NavigatorState {
    let route = current_route(view).ok();
    let scoped = route.as_ref().map(|route| scoped_unresolved(view, route));
    let receipts = route
        .as_ref()
        .and_then(|route| scoped_receipts(view, route));
    // A retirement whose acknowledgement was lost is only visible from the
    // stored record; a failed read is unknown coverage, never empty.
    let retired = route.as_ref().and_then(|route| scoped_retired(view, route));
    NavigatorState {
        session_manager: true,
        route,
        recovery_known: scoped.is_some() && receipts.is_some() && retired.is_some(),
        recovery: scoped.flatten(),
        receipts_unknown: receipts.is_none(),
        receipts: receipts
            .unwrap_or_default()
            .iter()
            .map(ReceiptView::of)
            .collect(),
        retired_unknown: retired.is_none(),
        retired: NavigatorState::retirement_views(&retired.unwrap_or_default()),
        ..Default::default()
    }
}

impl App {
    /// Open the session manager with this Core and route's unresolved attempts
    /// beside its bounded placed history. A failed read is remembered as
    /// unknown coverage, never as an empty list.
    pub(super) fn open_attempt_manager(&mut self) {
        self.release_pane_mouse();
        self.chrome_drag = None;
        self.navigator_hits = Default::default();
        // Reopening is a fresh manager: no earlier card, review or selection
        // survives, so nothing from a previous view can be pressed for.
        self.navigator = Some(self.session_manager_state());
    }
    fn session_manager_state(&self) -> NavigatorState {
        manager_state(&self.view)
    }

    /// Re-read the ledger for any open session manager. A selection survives
    /// only while its exact request id is still listed; otherwise it clears so
    /// Enter never acts on a stale row.
    pub(super) fn refresh_session_manager(&mut self) {
        let Some(navigator) = self.navigator.as_ref().filter(|nav| nav.session_manager) else {
            return;
        };
        let selected = navigator.selected.clone();
        let fresh = self.session_manager_state();
        let navigator = self.navigator.as_mut().expect("checked above");
        navigator.route = fresh.route;
        navigator.recovery_known = fresh.recovery_known;
        navigator.recovery = fresh.recovery;
        navigator.receipts = fresh.receipts;
        navigator.receipts_unknown = fresh.receipts_unknown;
        navigator.retired = fresh.retired;
        navigator.retired_unknown = fresh.retired_unknown;
        let still_listed = matches!(
            selected.as_ref(),
            Some(NavigatorTarget::RecoverSession { request, .. })
                if navigator.recovery_offer(request).is_some()
        );
        if !still_listed && matches!(selected, Some(NavigatorTarget::RecoverSession { .. })) {
            navigator.selected = None;
        }
        // An open review card survives only while its exactly reviewed record
        // is still listed unchanged; a moved or vanished record closes the
        // card so no press can apply a payload the operator never saw.
        let stale = navigator
            .receipt
            .as_deref()
            .is_some_and(|card| card.confirm_place)
            && navigator.reviewed.as_deref().is_none_or(|reviewed| {
                !navigator
                    .recovery
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|entry| entry == reviewed)
            });
        // An unreadable ledger is also a change: coverage is unknown, so the
        // reviewed record can no longer be proven to be the one shown.
        let stale = stale
            || (navigator
                .receipt
                .as_deref()
                .is_some_and(|card| card.confirm_place)
                && !navigator.recovery_known);
        if stale {
            navigator.receipt = None;
            navigator.reviewed = None;
            self.navigator_hits.card = None;
        }
        if stale {
            self.show_notice(
                "Placement needs review",
                "The stored attempt changed; open Sessions and review again",
            );
        }
    }

    /// Enter can inspect or reconcile a row, but does not consent to
    /// retirement or disclose a placement review.
    pub(super) fn select_managed_attempt(&mut self, target: NavigatorTarget) {
        self.managed_attempt(target, false);
    }

    /// A press-only action key on the selected row. `p` here is the *only*
    /// path that discloses a placement review; `x` and `s` behave the same
    /// way across presses, so their contract is unchanged.
    pub(super) fn act_managed_attempt(&mut self, target: NavigatorTarget) {
        self.managed_attempt(target, true);
    }

    fn managed_attempt(&mut self, target: NavigatorTarget, explicit_row_key: bool) {
        let NavigatorTarget::RecoverSession { core, request } = target else {
            return;
        };
        let route = match current_route(&self.view) {
            Ok(route) => route,
            Err(reason) => {
                self.show_notice("Attempts unavailable", &reason);
                return;
            }
        };
        let offer = self
            .navigator
            .as_ref()
            .filter(|navigator| navigator.route.as_ref() == Some(&route) && route.0 == core)
            .and_then(|navigator| navigator.recovery_offer(&request));
        let Some(offer) = offer else {
            self.show_notice(
                "Attempt unavailable",
                "That attempt is no longer listed here",
            );
            return;
        };
        match offer {
            RecoveryOffer::Receipt => self.open_receipt(&request),
            RecoveryOffer::Retire if explicit_row_key => self.retire_attempt(&route, &request),
            RecoveryOffer::Retire => self.show_notice(
                "Retirement needs confirmation",
                "Press x on the selected reservation to retire it before dispatch",
            ),
            RecoveryOffer::Place if explicit_row_key => self.place_attempt(&route, &request),
            RecoveryOffer::Place => self.show_notice(
                "Placement needs review",
                "The row's p key reviews the stored placement before it is applied",
            ),
            RecoveryOffer::Settle => self.settle_attempt(&route, &request),
            // A proven retirement is read-only, but its exact record can be
            // inspected: that is how a lost acknowledgement is verified.
            RecoveryOffer::Finished => self.open_finished(&route, &request),
        }
    }

    /// Retire a still-unclaimed reservation: `session::retract`'s exact CAS, or
    /// nothing. The record is re-read first, so a moved record sends nothing.
    /// A lost acknowledgement stays unknown with the original id and is never
    /// resent, so it is never reported as a completed retirement.
    fn retire_attempt(&mut self, route: &(String, Route), request: &str) {
        let attempt = match self.listed_unresolved(route, request) {
            Ok(attempt) => attempt,
            Err(reason) => {
                self.show_notice("Attempt unavailable", &reason);
                return;
            }
        };
        match session::retract(&self.view, &attempt) {
            Ok(action) => {
                self.navigator = None;
                self.submit_action(action);
            }
            Err(denied) => self.show_notice("Attempt not retired", &refusal(denied)),
        }
    }

    /// `Place`'s first step: disclose the exact stored attempt — Core,
    /// request, terminal incarnation and the placement `y` would apply — in
    /// a read-only card. No CAS is taken here; the confirm is a distinct
    /// press and `Esc` sends nothing.
    fn place_attempt(&mut self, route: &(String, Route), request: &str) {
        let attempt = match self.listed_unresolved(route, request) {
            Ok(attempt) => attempt,
            Err(reason) => {
                self.show_notice("Attempt unavailable", &reason);
                return;
            }
        };
        let anchor = match session::review_stored_placement(&self.view, &attempt) {
            Ok(anchor) => anchor,
            Err(denied) => {
                self.show_notice("Placement not confirmable", &refusal(denied));
                return;
            }
        };
        if let Some(navigator) = self.navigator.as_mut() {
            navigator.receipt = Some(Box::new(ReceiptView::confirm_placement(&attempt, anchor)));
            navigator.reviewed = Some(Box::new(attempt));
        }
        // A newly disclosed card has not been drawn yet: the previous frame's
        // card must not authorize this review.
        self.navigator_hits.card = None;
    }

    /// `Place`'s second step: the explicit confirm on the card above. It
    /// applies **only the exact typed record that card was drawn from** — no
    /// record is rebuilt here — after proving the current watched review and
    /// route still agree with it and the card really fit. A same-key change
    /// of placement or incarnation, a changed route, or a card that hid a
    /// field refuses and requires a fresh review; nothing is sent.
    pub(super) fn confirm_stored_placement(&mut self) {
        let checked = self.navigator.as_ref().and_then(|navigator| {
            let reviewed = navigator.reviewed.as_deref()?;
            let card = navigator
                .receipt
                .as_deref()
                .filter(|card| card.confirm_place)?;
            Some((
                reviewed.clone(),
                card.core.clone(),
                navigator.route.clone(),
                card.anchor.clone(),
            ))
        });
        let Some((reviewed, card_core, route, anchor)) = checked else {
            return;
        };
        // The review was taken on this Core and route; both must be unchanged.
        if card_core != reviewed.core()
            || route.as_ref() != Some(&(reviewed.core().to_owned(), reviewed.route().clone()))
        {
            self.refuse_placement("The connected core changed; review the placement again");
            return;
        }
        // The card must still be the one that was drawn for this review: a
        // disclosure, dismissal or redraw clears it, and a fresh disclosure
        // (`p`) is the only thing that draws a new one.
        let drawn = self
            .navigator_hits
            .card
            .as_ref()
            .map(|drawn| (drawn.confirm_key, drawn.fit));
        match drawn {
            Some((Some('y'), CardFit::Complete)) => {}
            Some(_) => {
                self.refuse_placement(
                    "The review card could not show every field; enlarge it and review again",
                );
                return;
            }
            None => {
                self.refuse_placement(
                    "The review card was drawn for an earlier view; press p to review again",
                );
                return;
            }
        }
        // The unresolved list the card belongs to must still be readable.
        let recovery_known = self
            .navigator
            .as_ref()
            .is_some_and(|navigator| navigator.recovery_known);
        if !recovery_known {
            self.refuse_placement("The stored ledger cannot be read; review the placement again");
            return;
        }
        // The watched record must still be exactly the one reviewed, byte for
        // byte: a same-key change of placement or incarnation refuses.
        let current = match self.listed_unresolved(
            &(reviewed.core().to_owned(), reviewed.route().clone()),
            reviewed.request(),
        ) {
            Ok(current) => current,
            Err(reason) => {
                self.refuse_placement(&reason);
                return;
            }
        };
        if current != reviewed {
            self.refuse_placement(
                "The stored attempt changed since it was reviewed; review it again",
            );
            return;
        }
        // Carry the frozen anchor that was shown, not the current address's
        // incarnation. A changed anchor needs an entirely new disclosure.
        match session::place_stored(&self.view, &reviewed, anchor) {
            Ok(action) => {
                self.navigator = None;
                self.submit_action(action);
            }
            Err(denied) => self.refuse_placement(&refusal(denied)),
        }
    }

    /// Refuse a confirm and reopen the review on the current record: the card
    /// is closed and the selection kept, so the operator sees the change.
    fn refuse_placement(&mut self, reason: &str) {
        if let Some(navigator) = self.navigator.as_mut() {
            navigator.receipt = None;
            navigator.reviewed = None;
        }
        self.navigator_hits.card = None;
        self.show_notice("Placement needs review", reason);
    }

    /// Settle a listed attempt from Core's own records. It never launches.
    fn settle_attempt(&mut self, route: &(String, Route), request: &str) {
        let attempt = self.listed_unresolved(route, request).or_else(|reason| {
            // A finished-but-unproven record leaves `recoverable`; its exact
            // stored identity still reconciles from Core's own records.
            self.navigator
                .as_ref()
                .and_then(|navigator| {
                    navigator
                        .recovery
                        .as_deref()?
                        .iter()
                        .find(|entry| entry.request() == request)
                })
                .cloned()
                .ok_or(reason)
        });
        let attempt = match attempt {
            Ok(attempt) => attempt,
            Err(reason) => {
                self.show_notice("Attempt unavailable", &reason);
                return;
            }
        };
        self.navigator = None;
        self.submit_action(session::settle(attempt));
    }

    /// The exact attempt still unresolved on this Core and route, re-read now.
    /// A vanished, finished or moved record is a refusal, never a guess.
    fn listed_unresolved(
        &self,
        (core, route): &(String, Route),
        request: &str,
    ) -> Result<Recoverable, String> {
        session::recoverable(&self.view)?
            .into_iter()
            .find(|entry| {
                entry.core() == core && entry.route() == route && entry.request() == request
            })
            .ok_or_else(|| "That attempt is no longer unresolved here".to_owned())
    }

    /// Inspect a proven retirement: its exact stored record, read back now,
    /// shown as a read-only card. It sends nothing, so it can neither retire
    /// again nor launch, and a record that has since moved is refused.
    fn open_finished(&mut self, (core, route): &(String, Route), request: &str) {
        let stored = session::receipt(&self.view, request);
        let card = match stored {
            Ok(Some(record))
                if record.core() == core
                    && record.route() == route
                    && Finished::of(&record) == Some(Finished::NotDispatched) =>
            {
                ReceiptView::of(&record)
            }
            Ok(Some(_)) => {
                self.show_notice(
                    "Finished attempt changed",
                    "That attempt is no longer a proven retirement; reopen Sessions",
                );
                return;
            }
            Ok(None) => {
                self.show_notice(
                    "Finished attempt unavailable",
                    "That attempt is no longer stored on this core",
                );
                return;
            }
            Err(reason) => {
                self.show_notice("Attempt unavailable", &reason);
                return;
            }
        };
        if let Some(navigator) = self.navigator.as_mut() {
            navigator.receipt = Some(Box::new(card));
            navigator.reviewed = None;
        }
        self.navigator_hits.card = None;
    }

    fn open_receipt(&mut self, request: &str) {
        let receipt = self.navigator.as_ref().and_then(|navigator| {
            navigator
                .receipts
                .iter()
                .find(|receipt| receipt.request == request)
                .cloned()
        });
        match (receipt, self.navigator.as_mut()) {
            (Some(receipt), Some(navigator)) => {
                navigator.receipt = Some(Box::new(receipt));
                // A read-only card carries no placement review.
                navigator.reviewed = None;
                self.navigator_hits.card = None;
            }
            _ => self.show_notice(
                "Receipt unavailable",
                "That placed receipt is no longer listed",
            ),
        }
    }
}

/// The operator-facing text for a refused action.
fn refusal(denied: session::ReviewDenied) -> String {
    match denied {
        session::ReviewDenied::Fix(fields) => fields
            .into_iter()
            .map(|(field, reason)| format!("{field}: {reason}"))
            .collect::<Vec<_>>()
            .join("; "),
        session::ReviewDenied::Blocked(reason) => reason,
        session::ReviewDenied::Existing(facts) => format!(
            "Session already exists at {}; inspect it in Sessions instead",
            facts.address
        ),
    }
}
