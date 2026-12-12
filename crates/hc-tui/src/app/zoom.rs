//! One zoom authority: the stock persisted `TabLayout.zoomed` when the
//! opt-in is off, or the single client-only overlay when it is on.
//!
//! Every draw, input route and marker reads [`App::effective_zoom`] (or a
//! query built from it), so the pane drawn full-tab, the pane that takes keys
//! and the tab bar's marker can never disagree. Nothing here writes layout
//! geometry: a profile is a preference and zoom is client state.

use std::time::{Duration, Instant};

use super::shell_state::{PendingZoom, TransientZoom, ZoomPolicy};
use super::{App, Mode};

/// How long a zooming command's created pane may take to publish before the
/// request expires. A creation that lands later simply does not zoom.
const PENDING_ZOOM_TTL: Duration = Duration::from_secs(10);

impl App {
    fn zoom_core(&self) -> Option<&str> {
        self.view.core.as_ref().map(|core| core.id.as_str())
    }

    /// Resolve the pane that drawing, sizing, and input must agree on.
    pub(super) fn effective_zoom(&self) -> Option<&str> {
        let tab = self.projection.snapshot.focused_tab_id.as_deref()?;
        if self.shell_state.zoom.is_transient() {
            return self
                .shell_state
                .zoom
                .overlay_for(
                    self.zoom_core(),
                    &self.projection.active_endpoint_id,
                    Some(tab),
                )
                .map(|overlay| overlay.terminal.as_str());
        }
        self.projection.layouts.get(tab)?.zoomed.as_deref()
    }

    pub(super) fn mark_transient_zoom(&mut self) {
        if !self.shell_state.zoom.is_transient() {
            return;
        }
        let core = self.view.core.as_ref().map(|core| core.id.as_str());
        let endpoint = &self.projection.active_endpoint_id;
        let focused = self.projection.snapshot.focused_tab_id.as_deref();
        let marked = self.shell_state.zoom.overlay_for(core, endpoint, focused);
        for tab in &mut self.projection.snapshot.tabs {
            tab.zoomed = marked.is_some_and(|overlay| overlay.tab == tab.tab_id);
        }
    }

    /// The focused tab's canonical terminal members, when it has a tree.
    fn focused_tab_root(&self, tab_id: &str) -> Option<Vec<String>> {
        self.projection
            .layouts
            .get(tab_id)
            .and_then(|tab| tab.root.as_ref())
            .map(crate::structure::Tree::terminals)
    }

    /// Arm, move or drop the client-only overlay so it always names the pane
    /// that actually takes input. The overlay follows real focus inside its
    /// own tab; a tab switching away drops it, because a frame must never
    /// cover one tab while keys go to another.
    pub(super) fn settle_transient_zoom(&mut self) -> bool {
        if !self.shell_state.zoom.is_transient() {
            return false;
        }
        let Some(tab) = self.projection.snapshot.focused_tab_id.clone() else {
            self.shell_state.zoom.overlay = None;
            self.shell_state.zoom.pending = None;
            return false;
        };
        let core = self.view.core.as_ref().map(|core| core.id.as_str());
        let endpoint = &self.projection.active_endpoint_id;
        if let Some(overlay) = &mut self.shell_state.zoom.overlay {
            let focus = self.focused.as_ref().filter(|id| {
                self.projection
                    .snapshot
                    .panes
                    .iter()
                    .any(|p| &p.pane_id == *id && p.tab_id == tab)
            });
            if core == Some(overlay.core.as_str())
                && *endpoint == overlay.endpoint
                && tab == overlay.tab
                && let Some(focus) = focus
            {
                if overlay.terminal != *focus {
                    overlay.terminal.clone_from(focus);
                }
            } else {
                self.shell_state.zoom.overlay = None;
            }
        }
        self.arm_pending_zoom(&tab)
    }

    /// Only a confirmed command receipt and an exact live inventory record
    /// can arm Zoom. Leaving the tab (even if later revisited) abandons it.
    fn arm_pending_zoom(&mut self, tab: &str) -> bool {
        let Some(pending) = self.shell_state.zoom.pending.as_ref() else {
            return false;
        };
        if self.zoom_core() != Some(pending.core.as_str())
            || self.projection.active_endpoint_id != pending.endpoint
            || tab != pending.tab
            || Instant::now() >= pending.expires_at
        {
            self.shell_state.zoom.pending = None;
            return false;
        }
        let Some((id, created_ms)) = &pending.created else {
            return false;
        };
        let Some(term) = self.view.inventory.get(id) else {
            return false;
        };
        if term.created_ms != *created_ms || term.state != "live" || term.finished_ms.is_some() {
            self.shell_state.zoom.pending = None;
            return false;
        }
        let Some(pane) = self
            .projection
            .snapshot
            .panes
            .iter()
            .find(|p| p.pane_id == *id)
        else {
            return false;
        };
        if pane.tab_id != tab {
            self.shell_state.zoom.pending = None;
            return false;
        }
        let pending = self.shell_state.zoom.pending.take().expect("checked above");
        let (terminal, _) = pending.created.expect("checked above");
        // The overlay names the command's pane and takes the local focus
        // with it; the shared document stays untouched — an owned panel is
        // a client overlay, never a focus publication.
        let previous = self.focused.take();
        let changed = previous.as_deref() != Some(terminal.as_str());
        self.shell_state.zoom.overlay = Some(TransientZoom {
            core: pending.core,
            endpoint: pending.endpoint,
            tab: pending.tab,
            terminal: terminal.clone(),
            return_focus: previous.filter(|id| id != &terminal),
        });
        self.focused = Some(terminal);
        self.shell_state.zoom.local_focus_changed |= changed;
        changed
    }

    /// Arm a client-only zoom on `terminal`, in the focused tab of the
    /// current Core and endpoint. Returns whether it was armed.
    pub(crate) fn set_layout_zoom(&mut self, terminal: impl Into<String>) -> bool {
        if !self.shell_state.zoom.is_transient() {
            return false;
        }
        let terminal = terminal.into();
        let Some(tab) = self.projection.snapshot.focused_tab_id.clone() else {
            return false;
        };
        let Some(members) = self.focused_tab_root(&tab) else {
            return false;
        };
        if !members.contains(&terminal) {
            return false;
        }
        let Some(core) = self.zoom_core().map(str::to_owned) else {
            return false;
        };
        self.shell_state.zoom.pending = None;
        self.shell_state.zoom.overlay = Some(TransientZoom {
            core,
            endpoint: self.projection.active_endpoint_id.clone(),
            tab,
            terminal: terminal.clone(),
            return_focus: self
                .focused
                .clone()
                .filter(|id| id != &terminal && members.contains(id)),
        });
        if self.focused.as_deref() != Some(terminal.as_str()) {
            self.focused = Some(terminal);
            self.shell_state.zoom.local_focus_changed = true;
            self.refresh_projection();
            self.sync_target();
        }
        self.mark_transient_zoom();
        true
    }

    /// Zoom the focused pane, or restore the layout when that pane already
    /// holds the overlay — the keyboard default.
    pub(super) fn toggle_zoom_focused(&mut self) {
        let Some(id) = self.focused.clone() else {
            return;
        };
        self.toggle_zoom(id);
    }

    /// Toggle a client-only zoom on `terminal`. Unzooming restores the pane
    /// that was focused when the zoom was armed, when it still exists.
    pub(super) fn toggle_zoom(&mut self, terminal: String) {
        if !self.shell_state.zoom.is_transient() {
            return;
        }
        let armed = self
            .shell_state
            .zoom
            .overlay
            .as_ref()
            .is_some_and(|zoom| zoom.terminal == terminal);
        if !armed {
            self.set_layout_zoom(terminal);
            return;
        }
        let restore = self
            .shell_state
            .zoom
            .overlay
            .as_ref()
            .and_then(|zoom| zoom.return_focus.clone());
        self.shell_state.zoom.overlay = None;
        if let Some(restore) = restore
            && let Some(tab) = self.projection.snapshot.focused_tab_id.clone()
            && self
                .focused_tab_root(&tab)
                .is_some_and(|members| members.contains(&restore))
            && self.focused.as_deref() != Some(restore.as_str())
        {
            self.focused = Some(restore);
            self.shell_state.zoom.local_focus_changed = true;
            self.refresh_projection();
            self.sync_target();
        }
        self.mark_transient_zoom();
    }

    /// Ask for a zoom on the pane a zooming command is about to create. The
    /// request is bound to this Core, endpoint and tab now, so only that
    /// tab's later publication can arm it.
    pub(super) fn request_created_zoom(&mut self, now: Instant) -> Option<u64> {
        if !self.shell_state.zoom.is_transient() || self.mode != Mode::Normal {
            return None;
        }
        let tab = self.projection.snapshot.focused_tab_id.clone()?;
        let core = self.zoom_core()?.to_owned();
        self.shell_state.zoom.armed_seq = self.shell_state.zoom.armed_seq.wrapping_add(1).max(1);
        let seq = self.shell_state.zoom.armed_seq;
        self.shell_state.zoom.pending = Some(PendingZoom {
            core,
            endpoint: self.projection.active_endpoint_id.clone(),
            tab,
            created: None,
            seq,
            expires_at: now + PENDING_ZOOM_TTL,
        });
        Some(seq)
    }

    /// Expire a pending request whose deadline passed. Called from the frame
    /// path before `settle_transient_zoom`; returns whether it dropped one.
    pub(super) fn expire_pending_zoom(&mut self, now: Instant) -> bool {
        let stale = self
            .shell_state
            .zoom
            .pending
            .as_ref()
            .is_some_and(|pending| pending.expires_at <= now);
        if stale {
            self.shell_state.zoom.pending = None;
        }
        stale
    }

    pub(super) fn zoom_command_receipt(&mut self, receipt: &crate::operations::CommandPaneReceipt) {
        if receipt.created_ms != 0
            && let Some(pending) = &mut self.shell_state.zoom.pending
            && pending.seq == receipt.seq
        {
            pending.created = Some((receipt.terminal.clone(), receipt.created_ms));
        }
    }

    /// A command that still owns the focused overlay returns to its prior
    /// pane before generic lost-focus recovery picks a fallback.
    pub(super) fn restore_ended_command_focus(&mut self) {
        let Some(command) = &self.command_overlay else {
            return;
        };
        let zoom = &self.shell_state.zoom;
        let Some(overlay) = zoom.overlay_for(
            self.zoom_core(),
            &self.projection.active_endpoint_id,
            self.projection.snapshot.focused_tab_id.as_deref(),
        ) else {
            return;
        };
        if overlay.terminal != command.terminal
            || self.focused.as_deref() != Some(command.terminal.as_str())
            || !matches!(self.view.link, hc_proto::watch::Link::Online)
            || self
                .view
                .inventory
                .get(&command.terminal)
                .is_some_and(|term| {
                    term.created_ms == command.created_ms
                        && term.state == "live"
                        && term.finished_ms.is_none()
                })
        {
            return;
        }
        // Restore only a pane that still exists and still belongs to the
        // zoom's tab: a vanished predecessor must fall through to the
        // ordinary lost-pane/worker fallback instead of clearing focus and
        // letting `sync_target` pick the tab's first pane.
        let Some(restore) = overlay.return_focus.clone().filter(|id| {
            self.view
                .inventory
                .get(id)
                .is_some_and(|term| term.state == "live" && term.finished_ms.is_none())
                && self
                    .focused_tab_root(&overlay.tab)
                    .is_some_and(|members| members.contains(id))
        }) else {
            return;
        };
        self.shell_state.zoom.overlay = None;
        self.focused = Some(restore);
    }

    /// Reload can change authority but never replays an old overlay.
    pub(super) fn set_zoom_policy(&mut self, policy: ZoomPolicy) {
        if self.shell_state.zoom.policy == policy {
            return;
        }
        self.shell_state.zoom.policy = policy;
        if policy != ZoomPolicy::Transient {
            self.shell_state.zoom.overlay = None;
            self.shell_state.zoom.pending = None;
        }
    }
}
