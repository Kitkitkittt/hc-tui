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
    /// Transient zoom overlay: the pane shown over the whole tab. Client
    /// geometry only — never written to the shared document, so a relaunch
    /// never reapplies it. Keyed by tab id so a tab switch drops it.
    pub zoom: Option<TransientZoom>,
    /// A created terminal awaiting its published tab: armed as a transient
    /// zoom once it appears, and only when that tab is the focused one, so an
    /// async creation never zooms an unrelated workspace.
    pub pending_zoom: Option<String>,
}

/// A transient zoom: which tab and terminal are shown full-tab. Size leases
/// for the covered panes stay at their last allocation (see `runtime`).
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TransientZoom {
    pub tab: String,
    pub terminal: String,
}

impl ShellState {
    /// The terminal this frame shows over the whole tab, when a transient
    /// zoom is armed for the focused tab and its terminal still exists.
    pub fn zoomed_terminal(
        &self,
        tab: Option<&str>,
        members: impl Fn(&str) -> bool,
    ) -> Option<&str> {
        let zoom = self.zoom.as_ref()?;
        (Some(zoom.tab.as_str()) == tab && members(&zoom.terminal))
            .then_some(zoom.terminal.as_str())
    }
}
