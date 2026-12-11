//! Saved workspace layout profiles: Classic, Minimal, Grid and Dwindle.
//!
//! A profile arranges the terminal identities a tab already holds; it never
//! invents, spawns or removes one. Classic keeps the published tree as-is;
//! the others derive a presentation from the same canonical members in a
//! deterministic order, so every terminal identity — and therefore its PTY,
//! scrollback and observers — survives a swap. Zoom stays transient client
//! geometry. Named profiles follow Zellij's count-aware idea (equal grid
//! cells, recursive primary/companion splits) without its runtime.
use crate::structure::Tree;
use ratatui::layout::Rect;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LayoutProfile {
    /// The published tree, untouched.
    #[default]
    Classic,
    /// One focused terminal; the rest stay reachable by navigation.
    Minimal,
    /// Count-aware equal tiles.
    Grid,
    /// Recursive primary/companion split around the focused terminal.
    Dwindle,
}

impl LayoutProfile {
    pub const ALL: [Self; 4] = [Self::Classic, Self::Minimal, Self::Grid, Self::Dwindle];

    pub fn name(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Minimal => "minimal",
            Self::Grid => "grid",
            Self::Dwindle => "dwindle",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let wanted = value.trim().to_lowercase();
        Self::ALL.into_iter().find(|profile| profile.name() == wanted)
    }

    pub fn parse_opt(value: Option<&str>) -> Self {
        value.and_then(Self::parse).unwrap_or_default()
    }

    pub fn next(self) -> Self {
        let at = Self::ALL.iter().position(|p| *p == self).unwrap_or(0);
        Self::ALL[(at + 1) % Self::ALL.len()]
    }

    pub fn previous(self) -> Self {
        let at = Self::ALL.iter().position(|p| *p == self).unwrap_or(0);
        Self::ALL[(at + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    /// The tree this profile draws for `members` — the tab's canonical
    /// identities — with `focused` as the primary pane. Classic keeps the
    /// canonical tree as it is; the others are a deterministic presentation
    /// over the same members: a missing slot is never a reason to spawn and
    /// `None` means "draw the canonical tree". Minimal keeps only the focused
    /// pane; a lone pane is already minimal.
    pub fn tree(
        _canonical: Option<&Tree>,
        members: &[String],
        focused: Option<&str>,
    ) -> Option<Tree> {
        if self == Self::Classic || members.is_empty() {
            return None;
        }
        let mut ordered = members.to_vec();
        focus_first(&mut ordered, focused);
        match self {
            Self::Classic => None,
            Self::Minimal => (ordered.len() > 1).then(|| Tree::pane(&ordered[0])),
            Self::Grid => (ordered.len() > 1).then(|| grid(&ordered)).flatten(),
            Self::Dwindle => (ordered.len() > 1).then(|| dwindle(&ordered)),
        }
    }
}

/// Move `focused` to the front so it is the primary pane; other members keep
/// membership order.
fn focus_first(ordered: &mut Vec<String>, focused: Option<&str>) {
    if let Some(at) = focused.and_then(|id| ordered.iter().position(|member| member == id)) {
        let primary = ordered.remove(at);
        ordered.insert(0, primary);
    }
}

/// A read-only preview of `profile` over a tab's canonical `root` and
/// `members`: the tree it would draw and each pane's rectangle in `area`.
/// Never allocates, opens or closes anything; the picker renders this.
pub fn preview(
    profile: LayoutProfile,
    canonical: Option<&Tree>,
    members: &[String],
    focused: Option<&str>,
    area: Rect,
) -> Option<(Tree, Vec<(String, Rect)>)> {
    let tree = profile
        .tree(canonical, members, focused)
        .or_else(|| canonical.cloned())?;
    let (layout, ids) = tree.layout(focused);
    let panes = layout
        .panes(area)
        .into_iter()
        .filter_map(|pane| Some((ids.get(&pane.id)?.clone(), pane.rect)))
        .collect();
    Some((tree, panes))
}

/// Equal tiles for the pane count: up to two panes side by side, up to four
/// in a 2x2, then rows of equal columns. Ratios depend only on the count, so a
/// terminal's rectangle never drifts between swaps.
pub fn grid(ordered: &[String]) -> Option<Tree> {
    let columns = match ordered.len() {
        0 => return None,
        1 => 1,
        2 => 2,
        3..=4 => 2,
        _ => 3,
    };
    let rows = ordered
        .chunks(columns)
        .map(|row| Tree::balanced(row, true).expect("a row has a terminal"))
        .collect::<Vec<_>>();
    Some(stack(&rows))
}

/// Stack `rows` vertically at equal ratios.
fn stack(rows: &[Tree]) -> Tree {
    if rows.len() == 1 {
        return rows[0].clone();
    }
    Tree::split(
        rows[0].clone(),
        stack(&rows[1..]),
        false,
        1.0 / rows.len() as f32,
    )
}

/// The master/companion arrangement: the primary pane keeps a share that
/// shrinks as companions accumulate, and each companion is a recursive
/// dwindle of the remainder, alternating orientation by depth so one, two and
/// several panes all stay legible.
fn dwindle(ordered: &[String]) -> Tree {
    fn build(rest: &[String], depth: usize) -> Tree {
        if rest.len() == 1 {
            return Tree::pane(&rest[0]);
        }
        let ratio = (1.0 / rest.len() as f32).clamp(0.25, 0.75);
        Tree::split(
            Tree::pane(&rest[0]),
            build(&rest[1..], depth + 1),
            depth % 2 == 0,
            ratio,
        )
    }
    build(ordered, 0)
}

/// The neighbour in `direction` from the focused pane, on the rectangles a
/// profile actually draws, so the focus keys follow what the operator sees.
pub fn neighbour(
    tree: &Tree,
    focused: Option<&str>,
    direction: super::NavDirection,
    area: Rect,
) -> Option<String> {
    let (layout, ids) = tree.layout(focused);
    let panes = layout.panes(area);
    let focused = panes.iter().find(|pane| pane.is_focused)?;
    let id = super::find_in_direction(focused, direction, &panes)?;
    ids.get(&id).cloned()
}

#[cfg(test)]
#[path = "profiles/tests.rs"]
mod tests;
