//! Read-only preview and explicit application of a workspace layout profile.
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

use super::{App, dialogs};

pub(super) struct ProfilePicker {
    endpoint: ClientEndpointId,
    workspace: String,
    tab: String,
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
        self.projection
            .snapshot
            .focused_tab_id
            .as_ref()
            .and_then(|tab| self.projection.layouts.get(tab))
            .map(|tab| tab.profile)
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
        let snapshot = &self.projection.snapshot;
        if let (Some(workspace), Some(tab)) = (
            snapshot.focused_workspace_id.clone(),
            snapshot.focused_tab_id.clone(),
        ) {
            self.open_layout_profiles_for(&workspace, &tab);
        } else {
            self.show_notice("Workspace layout", "No active workspace");
        }
    }

    pub(super) fn open_layout_profiles_for(&mut self, workspace: &str, tab_id: &str) {
        let Some(tab) = self.projection.layouts.get(tab_id) else {
            self.show_notice("Workspace layout", "Tab changed; reopen the chooser");
            return;
        };
        let saved = tab.profile;
        let selected = LayoutProfile::ALL
            .iter()
            .position(|profile| *profile == saved)
            .unwrap_or_default();
        let canonical = tab.root.clone();
        let members = canonical.as_ref().map(Tree::terminals).unwrap_or_default();
        let focused = tab.focused.clone();
        self.open_dialog(
            dialogs::Target::WorkspaceTools,
            dialogs::Body::Profiles(ProfilePicker {
                endpoint: self.projection.active_endpoint_id.clone(),
                workspace: workspace.to_owned(),
                tab: tab_id.to_owned(),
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
            || !self
                .projection
                .snapshot
                .tabs
                .iter()
                .any(|tab| tab.workspace_id == picker.workspace && tab.tab_id == picker.tab)
        {
            self.show_notice("Workspace layout", "Workspace changed; reopen the chooser");
            return;
        }
        let profile = picker.profile();
        if self
            .projection
            .layouts
            .get(&picker.tab)
            .is_some_and(|tab| tab.profile != profile)
        {
            self.edit_layout_on(
                &picker.workspace,
                &picker.tab,
                crate::operations::Change::Profile(profile),
            );
        }
    }

    pub(super) fn cycle_layout_profile(&mut self, forward: bool) {
        let current = self.current_layout_profile();
        self.set_layout_profile(if forward {
            current.next()
        } else {
            current.previous()
        });
    }

    pub(super) fn render_layout_picker(
        &self,
        buf: &mut Buffer,
        picker: &ProfilePicker,
    ) -> Option<DialogRender> {
        let palette = &self.shell.palette;
        let host = buf.area;
        // Fit the full Dwindle description and its three-cell row marker.
        const LABEL_WIDTH: u16 = 37;
        const PREVIEW_WIDTH: u16 = 18;
        let geom = popup_frame::open_centered(
            buf,
            host,
            LABEL_WIDTH + PREVIEW_WIDTH,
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
        let preview_width = if inner.width >= LABEL_WIDTH + PREVIEW_WIDTH {
            PREVIEW_WIDTH
        } else {
            0
        };
        let label_width = inner.width - preview_width;
        put_text(
            buf,
            inner.x,
            inner.y,
            inner.width,
            "Workspace layout",
            highlighted,
        );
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
                label_width,
                &format!("{cursor}{mark} {}", label(profile)),
                style,
            );
        }
        // Read-only geometry preview of the chosen profile beside the list.
        if preview_width != 0 {
            let preview_area = Rect::new(inner.x + label_width, inner.y + 1, preview_width, 4);
            for (id, rect) in picker.preview(picker.profile(), preview_area) {
                crate::chrome::dialogs::button(
                    buf,
                    rect,
                    &id,
                    normal.fg(palette.text).bg(popup_frame::overlay_bg(palette)),
                );
            }
        }
        let buttons = crate::chrome::dialogs::row(inner, &[8, 8], 1, inner.height - 1);
        crate::chrome::dialogs::button(
            buf,
            buttons[0],
            "↵ Apply",
            normal
                .fg(crate::chrome::dialogs::contrast(palette))
                .bg(palette.accent),
        );
        crate::chrome::dialogs::button(buf, buttons[1], "Esc Back", normal);
        Some(DialogRender {
            area: geom.outer,
            primary: buttons[0],
            cancel: buttons[1],
            ..Default::default()
        })
    }
}
