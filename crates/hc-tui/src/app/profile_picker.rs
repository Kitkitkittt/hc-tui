//! Read-only preview and explicit application of a workspace layout profile,
//! plus transient zoom for the command overlay. Nothing here writes geometry:
//! a profile is a per-workspace preference and zoom is client-only state.
use crossterm::event::KeyCode;
use ratatui::{buffer::Buffer, layout::Rect, style::Style};

use crate::layout::{LayoutProfile, preview};
use crate::{
    chrome::{
        dialogs::DialogRender,
        popup_frame::{self, PopupChrome},
        render::put_text,
        snapshot::ClientEndpointId,
    },
    structure::Tree,
};

use super::{App, dialogs, shell_state::TransientZoom};

pub(super) struct ProfilePicker {
    endpoint: ClientEndpointId,
    workspace: String,
    saved: LayoutProfile,
    selected: usize,
    /// The tab whose canonical tree previews each choice — captured with the
    /// workspace so the preview never follows a later focus change.
    canonical: Option<Tree>,
    members: Vec<String>,
    focused: Option<String>,
}

impl ProfilePicker {
    fn profile(&self) -> LayoutProfile {
        LayoutProfile::ALL[self.selected]
    }

    pub(super) fn move_selection(&mut self, code: KeyCode) {
        let len = LayoutProfile::ALL.len();
        self.selected = match code {
            KeyCode::Up | KeyCode::Char('k') => (self.selected + len - 1) % len,
            KeyCode::Down | KeyCode::Char('j') => (self.selected + 1) % len,
            _ => self.selected,
        };
    }

    /// The rectangles `profile` would draw: read-only, no PTY, no lease.
    fn preview(&self, profile: LayoutProfile, area: Rect) -> Vec<(String, Rect)> {
        preview(
            profile,
            self.canonical.as_ref(),
            &self.members,
            self.focused.as_deref(),
            area,
        )
        .map(|(_, panes)| panes)
        .unwrap_or_default()
    }
}

fn label(profile: LayoutProfile) -> &'static str {
    match profile {
        LayoutProfile::Classic => "Classic  ·  manual splits",
        LayoutProfile::Minimal => "Minimal  ·  focused terminal",
        LayoutProfile::Grid => "Grid     ·  equal tiles",
        LayoutProfile::Dwindle => "Dwindle  ·  primary and companions",
    }
}

impl App {
    /// The profile the focused workspace saves: Classic when unset, so an
    /// untouched workspace keeps its manual splits and sizes.
    pub(crate) fn current_layout_profile(&self) -> LayoutProfile {
        let machine = self
            .focused
            .as_deref()
            .and_then(|id| id.split_once('/').map(|(machine, _)| machine));
        let Some(document) = crate::project::layout_document(&self.view).ok() else {
            return LayoutProfile::Classic;
        };
        let Some(workspace) = self.projection.snapshot.focused_workspace_id.as_deref() else {
            return LayoutProfile::Classic;
        };
        document
            .profiles
            .get(&crate::project::layout_key(machine, workspace))
            .copied()
            .unwrap_or_default()
    }

    /// Save `profile` for the focused workspace through the same CAS edit path
    /// as every other layout change. It writes one preference and never
    /// rewrites geometry, membership, focus, zoom or attach identity.
    pub(crate) fn set_layout_profile(&mut self, profile: LayoutProfile) {
        if profile == self.current_layout_profile() {
            return;
        }
        self.edit_layout(crate::operations::Change::Profile(profile));
    }

    pub(super) fn open_layout_profiles(&mut self) {
        let Some(workspace) = self.projection.snapshot.focused_workspace_id.clone() else {
            self.show_notice("Workspace layout", "No active workspace");
            return;
        };
        let saved = self.current_layout_profile();
        let selected = LayoutProfile::ALL
            .iter()
            .position(|profile| *profile == saved)
            .unwrap_or_default();
        let tab = self
            .projection
            .snapshot
            .focused_tab_id
            .as_ref()
            .and_then(|id| self.projection.layouts.get(id));
        let canonical = tab.and_then(|t| t.root.clone());
        let members = canonical
            .as_ref()
            .map(Tree::terminals)
            .unwrap_or_default();
        let focused = self.focused.clone();
        self.open_dialog(
            dialogs::Target::WorkspaceTools,
            dialogs::Body::Profiles(ProfilePicker {
                endpoint: self.projection.active_endpoint_id.clone(),
                workspace,
                saved,
                selected,
                canonical,
                members,
                focused,
            }),
        );
    }

    pub(super) fn apply_layout_picker(&mut self, picker: ProfilePicker) {
        if self.projection.active_endpoint_id != picker.endpoint
            || self.projection.snapshot.focused_workspace_id.as_deref()
                != Some(picker.workspace.as_str())
        {
            self.show_notice("Workspace layout", "Workspace changed; reopen the chooser");
            return;
        }
        self.set_layout_profile(picker.profile());
    }

    pub(super) fn cycle_layout_profile(&mut self, forward: bool) {
        let current = self.current_layout_profile();
        self.set_layout_profile(if forward {
            current.next()
        } else {
            current.previous()
        });
    }

    /// Transient zoom: arm the focused tab's overlay on `terminal`. Client
    /// geometry only — never persisted, so a relaunch never reapplies it.
    pub(crate) fn set_layout_zoom(&mut self, terminal: impl Into<String>) {
        self.shell_state.pending_zoom = Some(terminal.into());
        self.settle_transient_zoom();
    }

    /// A transient zoom that cannot be scoped yet stays pending until its
    /// terminal appears in the focused tab's published membership. A terminal
    /// that landed in another tab or workspace is dropped, never zoomed.
    pub(super) fn settle_transient_zoom(&mut self) {
        // An overlay whose tab lost focus, or whose terminal left the tab,
        // is dropped: a switch never carries a zoom into another workspace.
        if let Some(zoom) = self.shell_state.zoom.clone() {
            let same_tab = self.projection.snapshot.focused_tab_id.as_deref()
                == Some(zoom.tab.as_str());
            let present = self
                .projection
                .layouts
                .get(&zoom.tab)
                .and_then(|tab| tab.root.as_ref())
                .is_some_and(|root| root.terminals().contains(&zoom.terminal));
            if !same_tab || !present {
                self.shell_state.zoom = None;
            }
        }
        let Some(terminal) = self.shell_state.pending_zoom.clone() else {
            return;
        };
        let Some(tab_id) = self.projection.snapshot.focused_tab_id.clone() else {
            return;
        }
        let Some(tab) = self.projection.layouts.get(&tab_id) else {
            return;
        };
        let Some(root) = tab.root.as_ref() else {
            return;
        };
        if !root.terminals().iter().any(|member| member == &terminal) {
            // Published elsewhere, or not yet published: a foreign tab is
            // dropped; an unwritten one keeps waiting.
            if self.projection.layouts.iter().any(|(id, layout)| {
                id != &tab_id
                    && layout
                        .root
                        .as_ref()
                        .is_some_and(|root| root.terminals().contains(&terminal))
            }) {
                self.shell_state.pending_zoom = None;
            }
            return;
        }
        self.shell_state.pending_zoom = None;
        self.shell_state.zoom = Some(TransientZoom {
            tab: tab_id,
            terminal,
        });
    }

    /// Reflect the effective transient zoom in the tab bar's `Z` marker: only
    /// the tab actually covered shows it, so a switch or unzoom clears it.
    pub(super) fn mark_transient_zoom(&mut self) {
        let zoomed_tab = self.shell_state.zoom.as_ref().map(|zoom| zoom.tab.as_str());
        for tab in &mut self.projection.snapshot.tabs {
            tab.zoomed = Some(tab.tab_id.as_str()) == zoomed_tab;
        }
    }

    /// Toggle a transient zoom on `terminal`: arming shows it full tab,
    /// toggling the same pane again restores the profile exactly.
    pub(super) fn toggle_zoom(&mut self, terminal: String) {
        let tab = self.projection.snapshot.focused_tab_id.clone();
        let active = self
            .shell_state
            .zoom
            .as_ref()
            .is_some_and(|zoom| zoom.terminal == terminal && Some(&zoom.tab) == tab.as_ref());
        self.shell_state.zoom = if active {
            None
        } else {
            Some(TransientZoom {
                tab: tab.unwrap_or_default(),
                terminal,
            })
        };
    }

    pub(super) fn render_layout_picker(
        &self,
        buf: &mut Buffer,
        picker: &ProfilePicker,
    ) -> Option<DialogRender> {
        let palette = &self.shell.palette;
        let host = buf.area;
        let geom = popup_frame::open_centered(
            buf,
            host,
            54,
            8,
            20,
            9,
            palette.accent,
            PopupChrome::Standard,
            palette,
            self.shell.popup_shadow,
        )?;
        let inner = geom.inner;
        let normal = Style::default()
            .fg(palette.text)
            .bg(popup_frame::overlay_bg(palette));
        let highlighted = normal.fg(palette.accent);
        put_text(buf, inner.x, inner.y, inner.width, "Workspace layout", highlighted);
        for (index, profile) in LayoutProfile::ALL.into_iter().enumerate() {
            let y = inner.y + index as u16 + 1;
            let mark = if profile == picker.saved { "*" } else { " " };
            let cursor = if index == picker.selected { ">" } else { " " };
            let style = if index == picker.selected {
                highlighted
            } else {
                normal
            };
            put_text(
                buf,
                inner.x,
                y,
                inner.width,
                &format!("{cursor}{mark} {}", label(profile)),
                style,
            );
        }
        // Read-only geometry preview of the chosen profile beside the list.
        let preview_area = Rect::new(
            (inner.x + inner.width).saturating_sub(18),
            inner.y + 1,
            18,
            inner.height.saturating_sub(3),
        );
        if preview_area.width > 4 && preview_area.height > 2 {
            for (id, rect) in picker.preview(picker.profile(), preview_area) {
                crate::chrome::dialogs::button(
                    buf,
                    rect,
                    &id,
                    normal.fg(palette.text).bg(popup_frame::overlay_bg(palette)),
                );
            }
        }
        let buttons = crate::chrome::dialogs::row(inner, &[13, 12], 1, inner.height - 1);
        crate::chrome::dialogs::button(
            buf,
            buttons[0],
            "Enter apply",
            normal
                .fg(crate::chrome::dialogs::contrast(palette))
                .bg(palette.accent),
        );
        crate::chrome::dialogs::button(buf, buttons[1], "Esc cancel", normal);
        Some(DialogRender {
            area: geom.outer,
            primary: buttons[0],
            cancel: buttons[1],
            ..Default::default()
        })
    }
}
