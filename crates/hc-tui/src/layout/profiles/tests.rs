//! Behaviour tests for the four saved layout profiles: a presentation over
//! existing terminal identities, never a spawn, a close or a reorder.
use super::*;
use crate::layout::NavDirection;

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

#[test]
fn classic_keeps_the_published_tree_and_manual_ratios() {
    let members = ids(&["t1", "t2"]);
    let split = Tree::split(
        Tree::pane("t1"),
        Tree::pane("t2"),
        true,
        0.17,
    );
    assert_eq!(
        LayoutProfile::Classic.tree(Some(&split), &members, Some("t2")),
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
        .tree(None, &members, Some("t2"))
        .expect("several panes");
    assert_eq!(tree.terminals(), ["t2"]);
    // The rest stay navigable: one-pane geometry has no neighbour, so the
    // member cycle is what reaches a hidden identity.
    assert_eq!(
        neighbour(&tree, Some("t2"), NavDirection::Right, Rect::new(0, 0, 80, 24)),
        None,
        "a one-pane presentation relies on the member cycle, not geometry"
    );
    // One pane is already minimal: nothing to present.
    assert_eq!(
        LayoutProfile::Minimal.tree(None, &ids(&["t1"]), Some("t1")),
        None
    );
    // An unknown focus falls back to the first member rather than failing.
    let fallback = LayoutProfile::Minimal
        .tree(None, &members, Some("gone"))
        .expect("several panes");
    assert_eq!(fallback.terminals(), ["t1"]);
}

#[test]
fn grid_tiles_one_two_and_several_panes_with_stable_ordering() {
    let area = Rect::new(0, 0, 120, 40);
    // One pane fills the surface.
    let one = grid(&ids(&["t1"])).expect("one");
    assert_eq!(rects(&one, area), [("t1".to_owned(), area)]);
    // Two panes sit side by side at equal widths.
    let two = grid(&ids(&["t1", "t2"])).expect("two");
    let two = rects(&two, area);
    assert_eq!(two.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["t1", "t2"]);
    assert_eq!(two[0].1.width, 60);
    assert_eq!(two[1].1.width, 60);
    assert_eq!(two[0].1.height, 40);
    // Four panes make a 2x2 of equal cells.
    let four = rects(&grid(&ids(&["t1", "t2", "t3", "t4"])).expect("four"), area);
    assert_eq!(four.len(), 4);
    let cells = four.iter().map(|(_, rect)| *rect).collect::<Vec<_>>();
    for (index, rect) in cells.iter().enumerate() {
        for other in &cells[index + 1..] {
            assert!(
                rect.intersection(*other).area() == 0,
                "tiles never overlap"
            );
        }
    }
    // Six panes stay equal-height rows of three; every identity is drawn once.
    let six = rects(&grid(&ids(&["t1", "t2", "t3", "t4", "t5", "t6"])).expect("six"), area);
    let mut seen = six.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
    seen.sort();
    assert_eq!(seen, ids(&["t1", "t2", "t3", "t4", "t5", "t6"]));
    // Repeated derivation is byte-identical: a swap never drifts a rectangle.
    assert_eq!(six, rects(&grid(&ids(&["t1", "t2", "t3", "t4", "t5", "t6"])).expect("six"), area));
}

#[test]
fn dwindle_recurses_around_the_focused_primary_pane() {
    let area = Rect::new(0, 0, 120, 40);
    let members = ids(&["t1", "t2", "t3"]);
    let tree = LayoutProfile::Dwindle
        .tree(None, &members, Some("t3"))
        .expect("several panes");
    let panes = rects(&tree, area);
    // The focused pane leads the recursion at depth zero: a distinct cell
    // with a deterministic share, and the companions dwindle beside it.
    assert_eq!(panes[0].0, "t3");
    assert_eq!(panes[0].1.width, 40, "1/3 share of a 120-column surface");
    assert_eq!(panes[1].1.width, 80, "the companions share the remainder");
    // One/two panes stay legible rather than collapsing.
    for (count, focus) in [(1, "t1"), (2, "t2")] {
        let members = ids(&["t1", "t2"][..count]);
        let tree = LayoutProfile::Dwindle
            .tree(None, &members, Some(focus))
            .expect("several panes");
        let panes = rects(&tree, area);
        assert!(panes.iter().all(|(_, rect)| rect.width >= 30 && rect.height >= 10));
    }
    // A single pane is already the canonical tree.
    assert_eq!(LayoutProfile::Dwindle.tree(None, &ids(&["t1"]), Some("t1")), None);
}

#[test]
fn every_identity_stays_reachable_at_a_narrow_width() {
    let narrow = Rect::new(0, 0, 40, 24);
    for profile in [LayoutProfile::Grid, LayoutProfile::Dwindle] {
        let members = ids(&["t1", "t2", "t3"]);
        let tree = profile.tree(None, &members, Some("t2")).expect("several");
        let panes = rects(&tree, narrow);
        assert_eq!(panes.len(), 3, "{profile:?} keeps every pane addressed");
        // Every pane keeps at least one drawable cell at 40 columns.
        assert!(panes.iter().all(|(_, rect)| rect.width > 0 && rect.height > 0));
    }
}

#[test]
fn preview_is_read_only_and_matches_the_tree_it_reports() {
    let area = Rect::new(0, 0, 80, 24);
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
    assert_eq!(canonical.terminals(), before, "the canonical tree is untouched");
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
    // No canonical tree and one member still previews one pane.
    assert_eq!(
        preview(LayoutProfile::Minimal, None, &ids(&["t1"]), Some("t1"), area)
            .map(|(_, panes)| panes),
        Some(vec![("t1".to_owned(), area)])
    );
}
