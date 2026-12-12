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
        Self::ALL
            .into_iter()
            .find(|profile| profile.name() == wanted)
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

    /// The narrowest post-chrome lane a named profile still draws tiled.
    /// Below it a frame collapses to the focused pane: a 40-column phone
    /// cannot hold two 20-column terminals, and herdr's own mobile layout
    /// shows one. Classic never collapses, because the operator sized those
    /// splits by hand. The measurement itself lives in
    /// `app::pane_geometry::pane_infos`, which owns the real pane surface and
    /// applies pane chrome before comparing.
    pub const MIN_TILE_WIDTH: u16 = 32;

    /// The tree this profile draws with `focused` as the primary pane.
    /// `None` is not a failure: it means "draw the tab's canonical tree".
    /// Classic always answers that, and so does a tab that holds a single
    /// identity or none — there is exactly one way to draw it, so deriving a
    /// second tree would only invent a geometry the manual layout disagrees
    /// with.
    ///
    /// Only the profiles with a primary — Minimal's one visible pane and
    /// Dwindle's leading master — move `focused` to the front. Grid has no
    /// primary (equal peer tiles in canonical member order), so its geometry
    /// is independent of focus: focusing a peer never reshuffles the tiles,
    /// and repeated navigation keeps walking the same canonical order.
    pub fn tree(self, members: &[String], focused: Option<&str>) -> Option<Tree> {
        if members.len() < 2 {
            return None;
        }
        match self {
            Self::Classic => None,
            // `None` only arrives for an unknown focus; the first member then
            // stands in for it.
            Self::Minimal => Some(Tree::pane(
                primary_member(members, focused).unwrap_or(&members[0]),
            )),
            Self::Grid => grid(members),
            Self::Dwindle => Some(dwindle(&primary_first(
                members,
                primary_member(members, focused),
            ))),
        }
    }
}

/// `focused` when it is a member: the pane a primary-led profile leads with.
fn primary_member<'a>(members: &'a [String], focused: Option<&str>) -> Option<&'a String> {
    let focused = focused?;
    members.iter().find(|member| member.as_str() == focused)
}

/// `primary` first, then the other members in membership order.
fn primary_first<'a>(members: &'a [String], primary: Option<&'a String>) -> Vec<&'a String> {
    primary
        .into_iter()
        .chain(members.iter().filter(|member| Some(*member) != primary))
        .collect()
}

/// A read-only preview of `profile` over a tab's canonical `root` and
/// `members`: the tree it would draw and each pane's rectangle in `area`.
/// It allocates no terminal, session or lease — it only clones the tree it
/// reports — so the picker can render it freely.
///
/// A profile that draws the canonical tree (Classic, and a singleton or empty
/// tab) answers `None` from [`LayoutProfile::tree`]; the preview then falls
/// back to the caller's canonical `root`, so a real saved tab always has a
/// tree to show. Only the impossible pairing — a derived profile with no
/// canonical root — previews nothing.
///
/// The preview depicts the profile's arrangement at whatever `area` the
/// picker gives it; it never applies the narrow-surface collapse.
/// Collapse is a decision about the real pane surface, which belongs to the
/// frame that owns that surface (`app::pane_geometry::pane_infos`), not to a
/// sketch whose width is unrelated to the host. Applying it here would
/// collapse every choice inside a narrow picker column and hide the very
/// arrangement being chosen.
pub fn preview(
    profile: LayoutProfile,
    canonical: Option<&Tree>,
    members: &[String],
    focused: Option<&str>,
    area: Rect,
) -> Option<(Tree, Vec<(String, Rect)>)> {
    let tree = profile
        .tree(members, focused)
        .or_else(|| canonical.cloned())?;
    let (layout, ids) = tree.layout(focused);
    let panes = layout
        .panes(area)
        .into_iter()
        .filter_map(|pane| Some((ids.get(&pane.id)?.clone(), pane.rect)))
        .collect();
    Some((tree, panes))
}

/// Columns a Grid of `count` panes draws: the widest short side, i.e. the
/// largest divisor of `count` at or below its square root. Columns are then
/// never fewer than rows, every row is full, and the cells are as square as
/// the count allows (4 → 2x2, 6 → 2x3, 9 → 3x3). A prime count has no divisor
/// above one, so it falls back to a single equal row rather than a ragged
/// last row with wider cells.
fn grid_columns(count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let mut rows = 1;
    let mut divisor = 1;
    while divisor <= count / divisor {
        if count.is_multiple_of(divisor) {
            rows = divisor;
        }
        divisor += 1;
    }
    count / rows
}

/// Equal tiles for the pane count. The count is factored into a rectangle
/// with columns no fewer than rows and as close to square as the count allows
/// (2 → 1x2, 3 → 1x3, 4 → 2x2, 5 → 1x5, 6 → 2x3), and every row is full —
/// there is no ragged last row whose cells would be wider than the rest. A
/// prime count has no such factor, so it falls back to one equal row.
/// Rows share the height and cells of a row share the width, both up to
/// rounding, and every arrangement depends only on the count, so a terminal's
/// rectangle never drifts between swaps. No blank or synthetic pane is ever
/// created, and every member keeps a cell.
pub fn grid(ordered: &[String]) -> Option<Tree> {
    let count = ordered.len();
    if count == 0 {
        return None;
    }
    let columns = grid_columns(count);
    let rows = ordered.chunks(columns).map(equal_row).collect::<Vec<_>>();
    Some(stack(rows))
}

/// Lay `row` out as equally wide columns: each pane takes `1 / row.len()` of
/// what remains, so the splits are exact shares of the whole row rather than
/// a halving that would leave the last columns uneven.
fn equal_row(row: &[String]) -> Tree {
    match row {
        [] => unreachable!("grid never chunks an empty row"),
        [only] => Tree::pane(only),
        [first, rest @ ..] => Tree::split(
            Tree::pane(first),
            equal_row(rest),
            false,
            1.0 / row.len() as f32,
        ),
    }
}

/// Stack `rows` one below another at equal heights. `vertical: true` splits
/// the height axis, and an equal row inside splits the width, so `columns`
/// really are columns and `rows` really are rows.
fn stack(mut rows: Vec<Tree>) -> Tree {
    if rows.len() == 1 {
        return rows.pop().expect("a row has a terminal");
    }
    let ratio = 1.0 / rows.len() as f32;
    let rest = rows.split_off(1);
    Tree::split(
        rows.pop().expect("a row has a terminal"),
        stack(rest),
        true,
        ratio,
    )
}

/// The master/companion arrangement: `ordered[0]` is the primary and leads
/// with a share that is strictly larger than any single companion, while
/// each companion is a recursive dwindle of the remainder. The axis starts
/// with the width and alternates height/width by depth, so a wide terminal
/// places the primary beside its companions and the next level stacks.
///
/// The primary's own split is 60/40 when it has exactly one companion, so a
/// simple two-pane view still has a meaningful leading pane; deeper splits
/// halve, and every companion stays smaller than the primary because they
/// keep subdividing the remainder.
fn dwindle(ordered: &[&String]) -> Tree {
    fn build(rest: &[&String], depth: usize) -> Tree {
        if rest.len() == 1 {
            return Tree::pane(rest[0]);
        }
        let ratio = if depth == 0 && rest.len() == 2 {
            0.6
        } else {
            0.5
        };
        Tree::split(
            Tree::pane(rest[0]),
            build(&rest[1..], depth + 1),
            depth % 2 == 1,
            ratio,
        )
    }
    build(ordered, 0)
}

#[cfg(test)]
#[path = "profiles/tests.rs"]
mod tests;
