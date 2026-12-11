//! Session-manager selection and the local consent boundary for shell creation.
//!
//! The backend [`review`](crate::operations::session::review) is taken once, when the form becomes the
//! review card (`review_session`). The card stores that exact typed review,
//! its target, anchor and placement, its request id and every unresolved id
//! it must show. `submit_session` revalidates those facts, then submits the
//! stored review unchanged: it never regenerates one and never widens the
//! consent it recorded. A watch/Core change reopens the form.
use crate::chrome::{navigator::NavigatorTarget, snapshot::ClientEndpointId};
use crate::operations::session::{SessionResult, SessionStatus};

use super::{
    App,
    dialogs::{Body, Target},
    session_draft::{CoreTarget, SessionDraft, SessionReview},
};

pub(super) struct SessionInspect {
    pub target: CoreTarget,
    pub address: String,
    pub created_ms: u64,
    pub pid: u32,
    pub cwd: String,
    active_route: Option<u64>,
}

impl App {
    pub(super) fn select_managed_session(&mut self, target: NavigatorTarget) {
        match target {
            // One owner for attempt actions: the manager's offer/card
            // contract, never a direct settle from this old arm.
            NavigatorTarget::RecoverSession { .. } => self.select_managed_attempt(target),
            NavigatorTarget::NewSession => self.open_session_creation(),
            NavigatorTarget::Pane {
                endpoint_id,
                pane_id,
            } => {
                let Some(inspect) = self.session_identity(&endpoint_id, &pane_id) else {
                    self.show_notice(
                        "Session unavailable",
                        "No current terminal identity on that target",
                    );
                    return;
                };
                self.navigator = None;
                self.open_dialog(Target::WorkspaceTools, Body::SessionInspect(inspect));
            }
            NavigatorTarget::Machine { .. } | NavigatorTarget::Workspace { .. } => {
                self.show_notice(
                    "Select a session",
                    "Select a terminal row to inspect its identity",
                );
            }
        }
    }

    fn session_identity(
        &self,
        endpoint: &ClientEndpointId,
        address: &str,
    ) -> Option<SessionInspect> {
        let target = self.connected_core_target(endpoint)?;
        let machine = address.split_once('/').map(|(machine, _)| machine);
        if target.machine() != machine {
            return None;
        }
        let terminal = self.view.inventory.get(address)?;
        let pid = terminal.pid.filter(|pid| *pid != 0)?;
        (terminal.state == "live" && terminal.created_ms != 0).then(|| SessionInspect {
            target,
            address: terminal.address.clone(),
            created_ms: terminal.created_ms,
            pid,
            cwd: terminal.cwd.clone(),
            active_route: self.active_session_route(address, terminal.created_ms, pid),
        })
    }

    fn active_session_route(&self, address: &str, created_ms: u64, pid: u32) -> Option<u64> {
        let attach = self.pane.painted_active_attach()?;
        let terminal = attach.terminal();
        (self.focused.as_deref() == Some(address)
            && self.pane.target() == Some(address)
            && self
                .view
                .core
                .as_ref()
                .is_some_and(|core| core.id == attach.hello().core.id)
            && terminal.address == address
            && terminal.created_ms == created_ms
            && terminal.pid == Some(pid))
        .then(|| self.pane.generation())
    }

    // A typing attach can claim size before Core's reply arrives. Only return
    // to an existing active wire here; a GET followed by a new typing attach
    // cannot predicate that attach on the reviewed program incarnation.
    pub(super) fn managed_session_is_attached(&self, inspect: &SessionInspect) -> bool {
        if inspect.active_route.is_none()
            || self.active_session_route(&inspect.address, inspect.created_ms, inspect.pid)
                != inspect.active_route
            || self
                .connected_core_target(&inspect.target.endpoint)
                .as_ref()
                != Some(&inspect.target)
        {
            return false;
        }
        self.view
            .inventory
            .get(&inspect.address)
            .is_some_and(|terminal| {
                terminal.state == "live"
                    && terminal.created_ms == inspect.created_ms
                    && terminal.pid == Some(inspect.pid)
            })
    }

    pub(super) fn resume_managed_session(&mut self, inspect: SessionInspect) {
        if !self.managed_session_is_attached(&inspect) {
            self.open_session_manager();
            self.show_notice(
                "Session unavailable",
                "The reviewed terminal is not on the active attach",
            );
        }
    }

    pub(super) fn on_session_result(&mut self, result: SessionResult) {
        if self
            .view
            .core
            .as_ref()
            .is_none_or(|core| core.id != result.identity.core())
        {
            return;
        }
        if let Some(written) = result.written {
            self.accept_layout_write(*written);
        }
        let clean = crate::sidebar::text::clean;
        match result.status {
            SessionStatus::Ready(facts) => {
                self.show_notice("Session ready", &clean(&facts.address));
            }
            SessionStatus::Unplaced(facts) => self.show_notice(
                "Session exists; placement unconfirmed",
                &format!(
                    "{} · Inspect the stored attempt in Sessions",
                    clean(&facts.address)
                ),
            ),
            SessionStatus::Pending => self.show_notice(
                "Session disposition pending",
                "Inspect the stored attempt in Sessions; do not create a replacement",
            ),
            SessionStatus::Unknown(reason) => self.show_notice(
                "Session disposition unknown",
                &format!(
                    "{} · Inspect the stored attempt in Sessions",
                    clean(&reason)
                ),
            ),
            SessionStatus::Denied(reason) => self.show_notice("Session denied", &clean(&reason)),
            SessionStatus::Failed(reason) => self.show_notice("Session failed", &clean(&reason)),
        }
    }

    pub(super) fn open_session_creation(&mut self) {
        match SessionDraft::new(self) {
            Ok(draft) => {
                self.navigator = None;
                self.open_dialog(Target::WorkspaceTools, Body::SessionDraft(Box::new(draft)));
            }
            Err(reason) => self.show_notice("Session creation unavailable", reason),
        }
    }

    pub(super) fn review_session(&mut self, mut draft: Box<SessionDraft>) {
        let body = match draft.review(self) {
            Ok(review) => Body::SessionReview(Box::new(review)),
            Err(reason) => {
                draft.error = Some(reason);
                Body::SessionDraft(draft)
            }
        };
        self.open_dialog(Target::WorkspaceTools, body);
    }

    /// Final `y` on the review card submits the stored review unchanged. A
    /// changed target, anchor, watch generation or unresolved set reopens
    /// the form instead of regenerating the review, and the reservation CAS
    /// still compares the exact id set this card showed.
    pub(super) fn submit_session(&mut self, review: SessionReview) {
        if !review.still_reviewed(self) {
            self.open_session_manager();
            self.show_notice(
                "Session creation unavailable",
                "Target, placement or attempts changed; review again",
            );
            return;
        }
        self.submit_action(review.into_submit());
    }
}
