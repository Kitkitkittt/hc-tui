// Derived from herdr src/client/shell/composition.rs and src/layout.rs (Apache-2.0).
use super::*;
use crate::chrome::panes::{PaneInfo, SplitBorder};
use ratatui::layout::Rect;

fn focused_tab_count(app: &App) -> usize {
    app.projection
        .snapshot
        .focused_workspace_id
        .as_ref()
        .map(|id| {
            app.projection
                .snapshot
                .tabs
                .iter()
                .filter(|t| &t.workspace_id == id)
                .count()
        })
        .unwrap_or(0)
}

pub(super) fn pane_infos(app: &App, surface: Rect) -> Vec<PaneInfo> {
    let tab = app
        .projection
        .snapshot
        .focused_tab_id
        .as_ref()
        .and_then(|id| app.projection.layouts.get(id));
    if let Some(zoomed) = app.effective_zoom() {
        let multiple = tab
            .and_then(|t| t.root.as_ref())
            .is_some_and(|r| r.terminals().len() > 1);
        return vec![PaneInfo {
            id: zoomed.to_owned(),
            rect: surface,
            borders: if app.shell.pane_borders.shows_borders(multiple)
                && app.shell.pane_outer_borders
            {
                ratatui::widgets::Borders::ALL
            } else {
                ratatui::widgets::Borders::NONE
            },
            is_focused: true,
        }];
    }
    let infos = if let Some(root) = tab.and_then(|t| t.view_root()) {
        let (layout, ids) = root.layout(app.focused.as_deref());
        layout
            .panes(surface)
            .into_iter()
            .map(|info| PaneInfo {
                id: ids[&info.id].clone(),
                rect: info.rect,
                borders: info.borders,
                is_focused: info.is_focused,
            })
            .collect()
    } else {
        vec![PaneInfo {
            id: app.focused.clone().unwrap_or_default(),
            rect: surface,
            borders: Default::default(),
            is_focused: true,
        }]
    };
    let mut infos = crate::chrome::panes::apply_pane_chrome(
        infos,
        app.shell.pane_borders,
        app.shell.pane_gaps,
        app.shell.pane_outer_borders,
    );
    if tab.is_some_and(|tab| tab.presentation.is_some())
        && infos.len() > 1
        && infos.iter().any(|info| {
            let content = crate::chrome::panes::pane_inner_rect(info.rect, info.borders);
            content.width < crate::layout::LayoutProfile::MIN_TILE_WIDTH || content.height < 2
        })
        && let Some(index) = infos.iter().position(|info| info.is_focused)
    {
        let info = infos.swap_remove(index);
        return crate::chrome::panes::apply_pane_chrome(
            vec![PaneInfo {
                rect: surface,
                borders: Default::default(),
                ..info
            }],
            app.shell.pane_borders,
            app.shell.pane_gaps,
            app.shell.pane_outer_borders,
        );
    }
    infos
}

fn minimal(app: &App) -> bool {
    app.current_layout_profile() == crate::layout::LayoutProfile::Minimal
}

pub(super) fn effective_sidebar_collapsed(app: &App) -> bool {
    (minimal(app) && !app.sidebar_collapsed_manual) || app.shell_state.sidebar_collapsed
}

pub(super) fn mobile_frame(app: &App, cols: u16) -> bool {
    !minimal(app) && cols <= app.shell.mobile_width_threshold
}

pub(super) fn shell_layout(
    app: &App,
    cols: u16,
    rows: u16,
) -> crate::chrome::snapshot::ClientShellLayout {
    let config = app.shell.layout_config();
    let config = if minimal(app) {
        config.minimal()
    } else {
        config
    };
    config.layout(
        cols,
        rows,
        effective_sidebar_collapsed(app),
        focused_tab_count(app),
        app.sidebar_width,
    )
}

pub(super) fn split_borders(app: &App, surface: Rect) -> Vec<SplitBorder> {
    let Some(tab) = app
        .projection
        .snapshot
        .focused_tab_id
        .as_ref()
        .and_then(|id| app.projection.layouts.get(id))
    else {
        return vec![];
    };
    if app.effective_zoom().is_some() {
        return vec![];
    }
    let Some(root) = tab.view_root() else {
        return vec![];
    };
    root.layout(app.focused.as_deref())
        .0
        .splits(surface)
        .into_iter()
        .map(|s| SplitBorder {
            direction: s.direction,
            pos: s.pos,
            area: s.area,
        })
        .collect()
}

pub(super) fn inner_for(
    pane: &pane::Pane,
    info: &PaneInfo,
    scrollbars: bool,
) -> (
    Rect,
    Option<Rect>,
    Option<crate::chrome::scroll::ScrollMetrics>,
) {
    let inner = crate::chrome::panes::pane_inner_rect(info.rect, info.borders);
    let scroll = pane.vt_ref().and_then(|vt| vt.scrollbar()).map(|state| {
        let maximum = state.total.saturating_sub(state.len) as usize;
        crate::chrome::scroll::ScrollMetrics {
            offset_from_bottom: maximum.saturating_sub(state.offset as usize),
            max_offset_from_bottom: maximum,
            viewport_rows: state.len as usize,
        }
    });
    let alternate = pane
        .vt_ref()
        .and_then(|vt| vt.alt_screen().ok())
        .unwrap_or(false);
    let (inner, track) =
        crate::chrome::panes::stable_scrollbar_gutter(inner, scrollbars, alternate, scroll);
    (inner, track, scroll)
}

pub(crate) fn pane_inner(app: &mut App, cols: u16, rows: u16) -> Rect {
    let layout = shell_layout(app, cols, rows);
    let infos = pane_infos(app, layout.pane_surface);
    let info = infos.iter().find(|p| p.is_focused).unwrap_or(&infos[0]);
    let pane = app.displayed_pane(&info.id).unwrap_or(&app.pane);
    inner_for(pane, info, app.shell.pane_scrollbars).0
}

// Derived from herdr src/terminal/state.rs::border_label (Apache-2.0).
pub(super) fn border_label(app: &App, id: &str) -> Option<String> {
    let agent = app
        .projection
        .snapshot
        .agents
        .iter()
        .find(|a| a.pane_id == id);
    let reported_title = match agent {
        Some(agent) => agent.title.clone(),
        None => app
            .view
            .inventory
            .get(id)
            .and_then(crate::project::effective_status)
            .map(|s| crate::sidebar::clean(&s.title))
            .filter(|s| !s.is_empty()),
    };
    reported_title
        .or_else(|| {
            app.projection
                .snapshot
                .panes
                .iter()
                .find(|p| p.pane_id == id)
                .and_then(|p| p.label.clone())
        })
        .or_else(|| {
            app.shell
                .show_agent_labels_on_pane_borders
                .then(|| agent.and_then(|a| a.display_agent.clone().or_else(|| a.agent.clone())))
                .flatten()
        })
}

#[cfg(test)]
#[path = "pane_geometry_selection_tests.rs"]
mod selection_tests;
