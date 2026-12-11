//! The chrome state `ShellRenderState` borrows each frame — scroll
//! offsets, collapse sets, reveal flags and the sidebar split. Split
//! out of `mod.rs` to keep it under the file-size cap.

use crate::chrome::snapshot::ClientEndpointId;

/// Per-frame mutable chrome state.
#[derive(Default)]
pub(crate) struct ShellState {
    pub collapsed_endpoints: std::collections::HashSet<ClientEndpointId>,
    pub collapsed_groups: std::collections::HashSet<String>,
    pub remote_collapsed_groups:
        std::collections::HashMap<ClientEndpointId, std::collections::HashSet<String>>,
    /// Folded space groups of the agents panel, by workspace id — local
    /// endpoint and per remote machine, like the sidebar's group folds.
    pub collapsed_agent_spaces: std::collections::HashSet<String>,
    pub remote_collapsed_agent_spaces:
        std::collections::HashMap<ClientEndpointId, std::collections::HashSet<String>>,
    pub workspace_scroll: usize,
    pub agent_scroll: usize,
    pub tab_scroll: usize,
    pub reveal_focused_workspace: bool,
    pub reveal_focused_tab: bool,
    /// A frame should scroll the agents list to the focused agent row —
    /// armed by a focus change, consumed by whichever agents list draws.
    pub reveal_focused_agent: bool,
    pub sidebar_collapsed: bool,
    /// Expanded sidebar's spaces:agents split, `0.0..=1.0`.
    pub sidebar_section_split: f32,
    pub reveal_navigation_workspace: bool,
    /// Mobile switcher viewport scroll (Navigate mode under
    /// `mobile_width_threshold` — the switcher is the mobile picker).
    pub mobile_switcher_scroll: usize,
    /// Scrolls the switcher to the pending workspace highlight on move.
    pub reveal_mobile_workspace: bool,
    pub machine_diagnostics: crate::chrome::render::MachineDiagnostics,
    /// Split/pane border cells keyed by the last frame's layout.
    pub border_cache: crate::chrome::panes_draw::PaneBorderCache,
    /// The one client-only zoom authority. `policy` is fixed from the loaded
    /// config at start: off selects the legacy persisted `TabLayout.zoomed`,
    /// on selects this overlay and ignores that field entirely.
    pub zoom: ZoomState,
}

/// Which zoom authority the client reads. `Legacy` is the stock herdr
/// behaviour (the persisted `TabLayout.zoomed`); `Transient` is the hc-tui
/// opt-in where zoom is client geometry that never reaches the document.
/// Exactly one is in force, so nothing has to merge two answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ZoomPolicy {
    /// The stock persistence-backed zoom.
    #[default]
    Legacy,
    /// The opt-in client-only overlay.
    Transient,
}

/// A client-only zoom overlay, bound to exactly what it was armed against.
/// A different Core, endpoint or tab never shows it: the identity is checked
/// on every read rather than trusted after the first frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TransientZoom {
    /// The Core the overlay was armed on; a reconnect to another Core is a
    /// different session and must not inherit a half-armed overlay.
    pub core: String,
    /// The endpoint whose snapshot validated `tab`.
    pub endpoint: ClientEndpointId,
    /// The canonical tab id in that endpoint's snapshot.
    pub tab: String,
    /// The pane drawn full-tab, always a member of `tab`.
    pub terminal: String,
    /// The pane marked focused when the overlay was armed. Restoring (unzoom)
    /// returns here when it still exists, so a zoom taken from a menu does not
    /// silently move the operator's focus for good.
    pub return_focus: Option<String>,
}

/// The single zoom state and its authority. The overlay is held whether or
/// not `policy` reads it, so a config reload that flips the policy never has
/// to replay an arming the operator did not repeat.
#[derive(Debug, Clone, Default)]
pub(crate) struct ZoomState {
    pub policy: ZoomPolicy,
    /// `Some` only in `Transient` policy; every read also checks `policy`.
    pub overlay: Option<TransientZoom>,
    /// A command's created pane that has not been published yet: armed on
    /// its exact tab once it appears, dropped on departure, expiry or a
    /// rejected creation.
    pub pending: Option<PendingZoom>,
    /// Monotonic arming counter; a pending waits for an acknowledgement that
    /// carries the same count, so a stale ack cannot arm a newer request.
    pub armed_seq: u64,
    pub local_focus_changed: bool,
}

/// A created terminal that a zooming command asked for. It arms only when
/// the published terminal's Core, endpoint and tab are all exactly these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingZoom {
    pub core: String,
    pub endpoint: ClientEndpointId,
    /// The tab the command ran in, captured before the spawn was submitted.
    pub tab: String,
    pub created: Option<(String, u64)>,
    pub seq: u64,
    /// The instant the request expires. A spawn that never publishes (a slow
    /// or dropped creation) must not arm a zoom minutes later.
    pub expires_at: std::time::Instant,
}

impl ZoomState {
    /// Whether the client-only overlay is the active authority.
    pub fn is_transient(&self) -> bool {
        self.policy == ZoomPolicy::Transient
    }

    /// The armed overlay, only when it still matches `core`, `endpoint` and
    /// the focused `tab`.
    pub fn overlay_for(
        &self,
        core: Option<&str>,
        endpoint: &ClientEndpointId,
        tab: Option<&str>,
    ) -> Option<&TransientZoom> {
        let zoom = self.overlay.as_ref().filter(|_| self.is_transient())?;
        (Some(zoom.core.as_str()) == core
            && &zoom.endpoint == endpoint
            && Some(zoom.tab.as_str()) == tab)
            .then_some(zoom)
    }
}
