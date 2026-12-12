//! Behaviour tests for the four saved layout profiles: a presentation over
//! existing terminal identities, never a spawn, a close or a reorder.
//!
//! Every rectangle below is hand-computed from `structure/tree.rs`
//! (`split_rect` rounds `width * ratio` and gives the remainder to the second
//! child; an equal row takes `1 / len` of what remains) on the fixed 120x40
//! surface, so a failure names the exact arithmetic that moved.
use super::*;
use crate::layout::{NavDirection, find_in_direction};

fn ids(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn canonical(names: &[&str]) -> Tree {
    Tree::balanced(&ids(names), true).expect("members")
}

fn rects(tree: &Tree, area: Rect) -> Vec<(String, Rect)> {
    let (layout, ids) = tree.layout(None);
    layout
        .panes(area)
        .into_iter()
        .map(|pane| (ids[&pane.id].clone(), pane.rect))
        .collect()
}

fn at(x: u16, y: u16, width: u16, height: u16) -> Rect {
    Rect::new(x, y, width, height)
}

/// The pane `direction` from `focused` on the surface `profile` draws over
/// `members`: the projection's neutral geometry fed to production
/// [`find_in_direction`], as `app::layout_action` does after a focus move.
fn neighbour(
    profile: LayoutProfile,
    members: &[String],
    focused: &str,
    direction: NavDirection,
    area: Rect,
) -> Option<String> {
    let tree = profile.tree(members, Some(focused))?;
    let (layout, ids) = tree.layout(Some(focused));
    let panes = layout.panes(area);
    let from = panes.iter().find(|pane| ids[&pane.id] == focused)?;
    let at = find_in_direction(from, direction, &panes)?;
    Some(ids[&at].clone())
}

/// Two successive right focus steps on a three-pane Grid: the first reaches
/// the middle tile and the second reaches the third, so focus keeps walking
/// one way instead of alternating between the first two panes. Every step
/// runs on the projection's geometry through production `find_in_direction`,
/// as `app::layout_action` does, and the projected rectangles never move.
#[test]
fn grid_right_focus_walks_all_three_panes_without_moving_a_rectangle() {
    let area = at(0, 0, 120, 40);
    let members = ids(&["t1", "t2", "t3"]);
    let parked = [
        ("t1".to_owned(), at(0, 0, 40, 40)),
        ("t2".to_owned(), at(40, 0, 40, 40)),
        ("t3".to_owned(), at(80, 0, 40, 40)),
    ];
    let projected = |focus: Option<&str>| {
        preview(LayoutProfile::Grid, None, &members, focus, area)
            .expect("a projection")
            .1
    };
    let mut focused = "t1".to_owned();
    for (expected, parked_at_arrival) in [("t2", 1), ("t3", 2)] {
        let next = neighbour(
            LayoutProfile::Grid,
            &members,
            &focused,
            NavDirection::Right,
            area,
        )
        .expect("a pane to the right");
        assert_eq!(next, expected, "right from {focused} reaches {expected}");
        // A focus move never reshuffles the grid: the arrived pane sits on
        // its parked rectangle, and so does every other pane.
        let arrived = projected(Some(&next));
        assert_eq!(arrived, parked);
        assert_eq!(arrived[parked_at_arrival].0, next);
        // The tiles still meet edge to edge: no lane gained or lost a
        // gutter, so the surface is split exactly as before the move.
        let mut edge = 0;
        for (_, rect) in &arrived {
            assert_eq!(rect.x, edge, "tiles stay contiguous");
            assert_eq!((rect.y, rect.height), (area.y, area.height));
            edge += rect.width;
        }
        assert_eq!(edge, area.width, "the row still fills the surface");
        // Left retraces the same lane, so the walk is reversible.
        assert_eq!(
            neighbour(
                LayoutProfile::Grid,
                &members,
                &next,
                NavDirection::Left,
                area
            )
            .as_deref(),
            Some(focused.as_str())
        );
        focused = next;
    }
    // Focus is not an input to Grid geometry at all.
    for focus in [Some("t1"), Some("t2"), Some("t3"), Some("gone"), None] {
        assert_eq!(LayoutProfile::Grid.tree(&members, focus), grid(&members));
        assert_eq!(projected(focus), parked);
    }
}

#[test]
fn classic_keeps_the_published_tree_and_manual_ratios() {
    let members = ids(&["t1", "t2"]);
    let split = Tree::split(Tree::pane("t1"), Tree::pane("t2"), true, 0.17);
    assert_eq!(
        LayoutProfile::Classic.tree(&members, Some("t2")),
        None,
        "Classic draws the canonical tree, untouched"
    );
    // The canonical tree keeps its manual ratio — no profile reflowed it.
    let (layout, _) = split.layout(Some("t2"));
    assert_eq!(
        layout
            .panes(Rect::new(0, 0, 100, 40))
            .iter()
            .map(|pane| pane.rect.height)
            .collect::<Vec<_>>(),
        [7, 33]
    );
    // A workspace with no saved preference is Classic with no stored value.
    assert_eq!(LayoutProfile::parse_opt(None), LayoutProfile::Classic);
}

#[test]
fn minimal_shows_the_focused_pane_and_leaves_a_single_pane_alone() {
    let members = ids(&["t1", "t2", "t3"]);
    let tree = LayoutProfile::Minimal
        .tree(&members, Some("t2"))
        .expect("several panes");
    assert_eq!(tree.terminals(), ["t2"]);
    // One pane is already minimal: nothing to present.
    assert_eq!(LayoutProfile::Minimal.tree(&ids(&["t1"]), Some("t1")), None);
    // An unknown focus falls back to the first member rather than failing.
    let fallback = LayoutProfile::Minimal
        .tree(&members, Some("gone"))
        .expect("several panes");
    assert_eq!(fallback.terminals(), ["t1"]);
}

#[test]
fn grid_two_panes_split_into_two_equal_columns() {
    let area = at(0, 0, 120, 40);
    let two = rects(&grid(&ids(&["t1", "t2"])).expect("two"), area);
    assert_eq!(
        two,
        [
            ("t1".into(), at(0, 0, 60, 40)),
            ("t2".into(), at(60, 0, 60, 40)),
        ]
    );
}

#[test]
fn grid_three_panes_share_one_equal_row_of_three_columns() {
    let area = at(0, 0, 120, 40);
    let three = rects(&grid(&ids(&["t1", "t2", "t3"])).expect("three"), area);
    // 120 splits 120 * 1/3 = 40, then the 80 remainder splits in half: 40/40.
    assert_eq!(
        three,
        [
            ("t1".into(), at(0, 0, 40, 40)),
            ("t2".into(), at(40, 0, 40, 40)),
            ("t3".into(), at(80, 0, 40, 40)),
        ]
    );
}

#[test]
fn grid_four_panes_make_an_equal_two_by_two() {
    let area = at(0, 0, 120, 40);
    let four = rects(&grid(&ids(&["t1", "t2", "t3", "t4"])).expect("four"), area);
    // Each row splits width 120 * 1/2 = 60/60; height splits 40 * 1/2 = 20/20.
    assert_eq!(
        four,
        [
            ("t1".into(), at(0, 0, 60, 20)),
            ("t2".into(), at(60, 0, 60, 20)),
            ("t3".into(), at(0, 20, 60, 20)),
            ("t4".into(), at(60, 20, 60, 20)),
        ]
    );
}

#[test]
fn grid_six_panes_make_two_rows_of_three_equal_cells() {
    let area = at(0, 0, 120, 40);
    let six = rects(
        &grid(&ids(&["t1", "t2", "t3", "t4", "t5", "t6"])).expect("six"),
        area,
    );
    // Width 120 * 1/3 = 40 (then 40/40); height 40 * 1/2 = 20, second row at 20.
    assert_eq!(
        six,
        [
            ("t1".into(), at(0, 0, 40, 20)),
            ("t2".into(), at(40, 0, 40, 20)),
            ("t3".into(), at(80, 0, 40, 20)),
            ("t4".into(), at(0, 20, 40, 20)),
            ("t5".into(), at(40, 20, 40, 20)),
            ("t6".into(), at(80, 20, 40, 20)),
        ]
    );
}

#[test]
fn grid_seven_panes_fall_back_to_one_equal_row() {
    let area = at(0, 0, 120, 40);
    let seven = rects(
        &grid(&ids(&["t1", "t2", "t3", "t4", "t5", "t6", "t7"])).expect("seven"),
        area,
    );
    // Seven is prime, so there is no rectangle: one row, each cell
    // 120 * 1/7 = 17 (round 17.14), the last three sharing the remainder.
    assert_eq!(
        seven,
        [
            ("t1".into(), at(0, 0, 17, 40)),
            ("t2".into(), at(17, 0, 17, 40)),
            ("t3".into(), at(34, 0, 17, 40)),
            ("t4".into(), at(51, 0, 17, 40)),
            ("t5".into(), at(68, 0, 17, 40)),
            ("t6".into(), at(85, 0, 18, 40)),
            ("t7".into(), at(103, 0, 17, 40)),
        ]
    );
}

#[test]
fn grid_eight_panes_make_two_full_rows_of_four() {
    let area = at(0, 0, 120, 40);
    let eight = rects(
        &grid(&ids(&["t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8"])).expect("eight"),
        area,
    );
    // 8 = 2x4: height 40 * 1/2 = 20, width 120 * 1/4 = 30 (then 30/30/30).
    assert_eq!(
        eight,
        [
            ("t1".into(), at(0, 0, 30, 20)),
            ("t2".into(), at(30, 0, 30, 20)),
            ("t3".into(), at(60, 0, 30, 20)),
            ("t4".into(), at(90, 0, 30, 20)),
            ("t5".into(), at(0, 20, 30, 20)),
            ("t6".into(), at(30, 20, 30, 20)),
            ("t7".into(), at(60, 20, 30, 20)),
            ("t8".into(), at(90, 20, 30, 20)),
        ]
    );
}

#[test]
fn grid_nine_panes_make_three_rows_of_three() {
    let area = at(0, 0, 120, 40);
    let nine = rects(
        &grid(&ids(&[
            "t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8", "t9",
        ]))
        .expect("nine"),
        area,
    );
    // 9 = 3x3: width 120 * 1/3 = 40; height 40 * 1/3 = 13, then 27 * 1/2 = 14
    // for the second row, leaving 13 for the third.
    assert_eq!(
        nine,
        [
            ("t1".into(), at(0, 0, 40, 13)),
            ("t2".into(), at(40, 0, 40, 13)),
            ("t3".into(), at(80, 0, 40, 13)),
            ("t4".into(), at(0, 13, 40, 14)),
            ("t5".into(), at(40, 13, 40, 14)),
            ("t6".into(), at(80, 13, 40, 14)),
            ("t7".into(), at(0, 27, 40, 13)),
            ("t8".into(), at(40, 27, 40, 13)),
            ("t9".into(), at(80, 27, 40, 13)),
        ]
    );
}

#[test]
fn grid_is_count_deterministic_and_spans_single_pane_tabs() {
    let area = at(0, 0, 120, 40);
    // One pane fills the surface.
    assert_eq!(
        rects(&grid(&ids(&["t1"])).expect("one"), area),
        [("t1".into(), area)]
    );
    // No members never invents a tree.
    assert_eq!(grid(&[]), None);
    // A singleton or empty tab is the canonical tree for every profile;
    // only a derived profile over several members answers a tree.
    for profile in LayoutProfile::ALL {
        assert_eq!(profile.tree(&ids(&["t1"]), Some("t1")), None);
        assert_eq!(profile.tree(&[], None), None);
    }
    // Repeated derivation is byte-identical: a swap never drifts a rectangle.
    assert_eq!(
        rects(&grid(&ids(&["t1", "t2", "t3"])).expect("three"), area),
        rects(&grid(&ids(&["t1", "t2", "t3"])).expect("three"), area)
    );
}

#[test]
fn dwindle_primary_leads_with_the_width_then_alternates_the_height() {
    let area = at(0, 0, 120, 40);
    let members = ids(&["t1", "t2", "t3"]);
    let tree = LayoutProfile::Dwindle
        .tree(&members, Some("t3"))
        .expect("several panes");
    let panes = rects(&tree, area);
    // Focus first: t3 leads, then the remaining members keep membership
    // order. Depth 0 splits the width at 1/2 (120 * 0.5 = 60), full height;
    // depth 1 splits that 60-wide column by height at 1/2 (40 * 0.5 = 20),
    // so t1 stacks above t2 beside the primary.
    assert_eq!(
        panes,
        [
            ("t3".into(), at(0, 0, 60, 40)),
            ("t1".into(), at(60, 0, 60, 20)),
            ("t2".into(), at(60, 20, 60, 20)),
        ]
    );
    // The primary is strictly larger than every companion.
    let primary = panes[0].1;
    assert!(panes[1..].iter().all(|(_, rect)| {
        u32::from(rect.width) * u32::from(rect.height)
            < u32::from(primary.width) * u32::from(primary.height)
    }));
}

#[test]
fn dwindle_four_panes_split_the_width_twice_and_collapse_at_120() {
    let members = ids(&["t1", "t2", "t3", "t4"]);
    // Focus first: t4 leads, then the remaining members keep membership
    // order. Depth 0 splits the width (120 * 1/2 = 60) with t4 full height;
    // depth 1 splits that column's height (40 * 1/2 = 20) and keeps 60 wide;
    // depth 2 splits the width again (60 * 1/2 = 30), so the two deepest
    // companions are only 30 columns and the frame falls back.
    let tree = LayoutProfile::Dwindle
        .tree(&members, Some("t4"))
        .expect("four panes");
    let panes = rects(&tree, Rect::new(0, 0, 120, 40));
    assert_eq!(
        panes,
        [
            ("t4".into(), at(0, 0, 60, 40)),
            ("t1".into(), at(60, 0, 60, 20)),
            ("t2".into(), at(60, 20, 30, 20)),
            ("t3".into(), at(90, 20, 30, 20)),
        ]
    );
    assert_eq!(panes.iter().map(|(_, r)| r.width).min(), Some(30));
    // 160 gives the depth-2 companions 40 columns instead of 30.
    let wide = rects(&tree, Rect::new(0, 0, 160, 40));
    assert_eq!(wide.iter().map(|(_, r)| r.width).min(), Some(40));
}

#[test]
fn dwindle_two_panes_start_side_by_side_with_a_larger_primary() {
    let area = at(0, 0, 120, 40);
    let two = LayoutProfile::Dwindle
        .tree(&ids(&["t1", "t2"]), Some("t2"))
        .expect("two panes");
    let two = rects(&two, area);
    // Depth 0 splits the width 120 * 0.6 = 72; the focused t2 half is the
    // whole height, so it is clearly the leading pane beside t1.
    assert_eq!(
        two,
        [
            ("t2".into(), at(0, 0, 72, 40)),
            ("t1".into(), at(72, 0, 48, 40)),
        ]
    );
    assert!(
        u32::from(two[0].1.width) * u32::from(two[0].1.height)
            > u32::from(two[1].1.width) * u32::from(two[1].1.height),
        "the primary takes more area than its one companion"
    );
    // A single pane is already the canonical tree, so there is nothing to
    // present and the caller falls back to the published geometry.
    assert_eq!(LayoutProfile::Dwindle.tree(&ids(&["t1"]), Some("t1")), None);
}

#[test]
fn every_identity_stays_reachable_at_a_narrow_width() {
    let narrow = Rect::new(0, 0, 40, 24);
    for profile in [LayoutProfile::Grid, LayoutProfile::Dwindle] {
        let members = ids(&["t1", "t2", "t3"]);
        let tree = profile.tree(&members, Some("t2")).expect("several");
        let panes = rects(&tree, narrow);
        assert_eq!(panes.len(), 3, "{profile:?} keeps every pane addressed");
        // Every pane keeps at least one drawable cell at 40 columns.
        assert!(
            panes
                .iter()
                .all(|(_, rect)| rect.width > 0 && rect.height > 0)
        );
    }
}

#[test]
fn preview_projects_the_same_rectangles_the_tree_draws() {
    // 120 columns splits into three 40-wide lanes, and the preview reports
    // exactly the rectangles the derived tree draws.
    let area = Rect::new(0, 0, 120, 40);
    let members = ids(&["t1", "t2", "t3"]);
    let canonical = canonical(&["t1", "t2", "t3"]);
    let before = canonical.terminals();
    let (tree, panes) = preview(
        LayoutProfile::Grid,
        Some(&canonical),
        &members,
        Some("t2"),
        area,
    )
    .expect("a preview");
    assert_eq!(
        canonical.terminals(),
        before,
        "the canonical tree is untouched"
    );
    assert_eq!(panes, rects(&tree, area));
    assert_eq!(panes.len(), 3);
    // Classic previews the canonical geometry itself.
    let (classic, _) = preview(
        LayoutProfile::Classic,
        Some(&canonical),
        &members,
        Some("t2"),
        area,
    )
    .expect("classic preview");
    assert_eq!(classic, canonical);
    // The preview depicts the arrangement even where the host frame would
    // collapse: the picker's column width is not the pane surface, so every
    // chosen profile still shows its tiling.
    let sketch = Rect::new(0, 0, 18, 6);
    let (_, sketched) = preview(
        LayoutProfile::Grid,
        Some(&canonical),
        &members,
        Some("t2"),
        sketch,
    )
    .expect("a sketched preview");
    assert_eq!(sketched.len(), 3, "the sketch never collapses to one pane");
    assert!(
        sketched
            .iter()
            .all(|(_, rect)| rect.width > 0 && rect.height > 0)
    );
}

#[test]
fn preview_singleton_uses_the_real_canonical_path() {
    let area = Rect::new(0, 0, 80, 24);
    let canonical = canonical(&["t1"]);
    for profile in LayoutProfile::ALL {
        let (tree, panes) = preview(profile, Some(&canonical), &ids(&["t1"]), Some("t1"), area)
            .expect("a singleton previews its canonical pane");
        assert_eq!(tree, canonical, "{profile:?} previews the canonical tree");
        assert_eq!(panes, [("t1".to_owned(), area)]);
    }
    // Without a canonical tree there is nothing to preview: the impossible
    // pairing returns no panes rather than inventing one.
    assert_eq!(
        preview(
            LayoutProfile::Minimal,
            None,
            &ids(&["t1"]),
            Some("t1"),
            area
        ),
        None
    );
}
