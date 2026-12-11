//! Session-manager selection and the local consent boundary for shell creation.
use crate::chrome::{navigator::NavigatorTarget, snapshot::ClientEndpointId};
use crate::operations::session::{
    self, Application, ReviewDenied, Route, SessionRequest, SessionResult, SessionStatus,
    SessionTarget,
};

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
            NavigatorTarget::NewSession => self.open_session_creation(),
            NavigatorTarget::RecoverSession { core, request } => {
                self.reconcile_managed_session(&core, &request);
            }
            NavigatorTarget::Pane { endpoint_id, pane_id } => {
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

    fn session_identity(&self, endpoint: &ClientEndpointId, address: &str) -> Option<SessionInspect> {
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
            && self.view.core.as_ref().is_some_and(|core| core.id == attach.hello().core.id)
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
            || self.connected_core_target(&inspect.target.endpoint).as_ref()
                != Some(&inspect.target)
        {
            return false;
        }
        self.view.inventory.get(&inspect.address).is_some_and(|terminal| {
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

    fn reconcile_managed_session(&mut self, core: &str, request: &str) {
        match session::recoverable(&self.view) {
            Ok(entries) => {
                if let Some(identity) = entries
                    .into_iter()
                    .find(|entry| entry.core() == core && entry.request() == request)
                {
                    self.navigator = None;
                    self.submit_action(session::settle(identity));
                } else {
                    self.open_session_manager();
                    self.show_notice("Attempt unavailable", "The original attempt is not in this view");
                }
            }
            Err(_) => {
                self.open_session_manager();
                self.show_notice("Attempts unavailable", "The stored attempt ledger could not be read");
            }
        }
    }

    pub(super) fn on_session_result(&mut self, result: SessionResult) {
        if self.view.core.as_ref().is_none_or(|core| core.id != result.identity.core()) {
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
                &format!("{} · Check existing attempt in Sessions", clean(&facts.address)),
            ),
            SessionStatus::Pending => self.show_notice(
                "Session disposition pending",
                "Use Check existing attempt in Sessions; do not create a replacement",
            ),
            SessionStatus::Unknown(reason) => self.show_notice(
                "Session disposition unknown",
                &format!("{} · Check existing attempt in Sessions", clean(&reason)),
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

    pub(super) fn submit_session(&mut self, review: SessionReview) {
        let unchanged = self.connected_core_target(&review.target.endpoint).as_ref()
            == Some(&review.target)
            && review.anchor.as_ref().is_none_or(|anchor| anchor.matches(self));
        if !unchanged {
            self.open_session_manager();
            self.show_notice(
                "Session creation unavailable",
                "Target or placement changed; review again",
            );
            return;
        }
        let route = match review.target.endpoint {
            ClientEndpointId::Local => Route::Local,
            ClientEndpointId::Remote(_) => Route::Machine(review.target.core_id),
        };
        let request = SessionRequest {
            request: review.request,
            target: SessionTarget {
                core: review.target.broker_id,
                route,
            },
            application: Application::Shell,
            cwd: review.creation.params.cwd.clone().unwrap_or_default(),
            creation: review.creation,
        };
        match session::review(&self.view, request) {
            Ok(review) => self.submit_action(review.submit()),
            Err(ReviewDenied::Fix(fields)) => {
                let reason = fields
                    .into_iter()
                    .map(|(field, reason)| format!("{field}: {reason}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                self.show_notice("Review required", &reason);
            }
            Err(ReviewDenied::Blocked(reason)) => {
                self.show_notice("Session creation denied", &reason);
            }
            Err(ReviewDenied::Existing(facts)) => self.show_notice(
                "Session already exists",
                &format!(
                    "Inspect {} in Sessions; no shell was started",
                    crate::sidebar::text::clean(&facts.address)
                ),
            ),
        }
    }
}
