//! The one structural placement seam: apply a reviewed [`Placement`] to the
//! published layout without activating, renaming, keeping or launching
//! anything. Both the immediate and the recovery path call this on the
//! latest document; a refusal happens before any field is written, so an
//! error leaves the caller's document exactly as it was read.
//!
//! Nothing here invents a runtime guarantee. An absent terminal's live cwd is
//! never consulted, a stored tab is never resurrected from a fallback, and a
//! new tab is created only at a vacant canonical identity.
use crate::structure::{Document, Tree};
use std::collections::BTreeMap;

/// Apply the reviewed placement at its canonical `address`.
///
/// - `split`: a 50/50 split of the reviewed target leaf. A current canonical
///   root is used exactly as stored, so its manual ratios, `focused`,
///   `previous` and `zoomed` survive. Only an inventory-only split with no
///   canonical root uses `fallback` — the already-reviewed tab tree and the
///   member `created_ms` values — filtered through the current tombstones.
/// - `new_tab`: exactly one root at a vacant canonical identity, the reviewed
///   adoption and tab order merged without overwriting current data.
///
/// Whatever the write, `document.focus`, `document.active` and
/// `document.focus_revision` are left exactly as they were.
pub(super) fn apply(
    document: &mut Document,
    placement: &super::session::Placement,
    address: &str,
    fallback: Option<(&Tree, &BTreeMap<String, u64>)>,
) -> Result<(), String> {
    if address.is_empty() || address.contains('/') {
        return Err("The placement needs one local terminal address".into());
    }
    if present_anywhere(document, address) {
        return Err(format!(
            "The placed terminal {address} is already in a stored tab"
        ));
    }
    match (&placement.split, &placement.new_tab) {
        (Some(split), None) => apply_split(document, placement, split, address, fallback),
        (None, Some(new_tab)) => apply_new_tab(document, placement, new_tab, address),
        _ => Err("The placement names exactly one of a split or a new tab".into()),
    }
}

/// The exact live incarnation a recovery proved for a split anchor.
///
/// A recovered split has no reviewed tree, so only the stored canonical root
/// may describe the tab; the target must still be that live leaf. Recovery
/// therefore never needs a fallback tree: a tab with no stored root is a
/// refusal, not something rebuilt from inventory.
pub(super) struct ProvenAnchor<'a> {
    pub address: &'a str,
    pub created_ms: u64,
    pub pid: u32,
}

/// Apply a recovered split at its stored canonical tab, fencing the anchor by
/// the exact incarnation the caller proved from the watched inventory.
///
/// Only the stored root is used (no fallback, no membership from inventory),
/// and the resulting tree is the stored tree plus this one sibling, so manual
/// ratios, `focused`, `previous` and `zoomed` survive. The document CAS
/// fences only the layout: a Core replacement that reused the anchor address
/// between the proof and this write cannot be told apart, and that window is
/// stated rather than hidden.
pub(super) fn apply_proven_split(
    document: &mut Document,
    placement: &super::session::Placement,
    address: &str,
    anchor: &ProvenAnchor<'_>,
) -> Result<(), String> {
    let Some(split) = &placement.split else {
        return Err("A proven placement needs a reviewed split".into());
    };
    if anchor.created_ms == 0 || anchor.pid == 0 {
        return Err("The proved split anchor has no live incarnation".into());
    }
    if split.target != anchor.address {
        return Err("The proved anchor is not the reviewed split target".into());
    }
    if address.is_empty() || address.contains('/') {
        return Err("The placement needs one local terminal address".into());
    }
    if present_anywhere(document, address) {
        return Err(format!(
            "The placed terminal {address} is already in a stored tab"
        ));
    }
    let (tab, _) = super::rebase::canonical(document, &placement.tab, &placement.space);
    // Cloned in one statement so the immutable borrow ends before the write.
    let mut root =
        recovered_split_root(document, &placement.tab, &placement.space, &split.target)?.clone();
    if has_leaf(&root, address) {
        return Err(format!(
            "The placed terminal {address} is already in this tab"
        ));
    }
    if !split_leaf(&mut root, &split.target, address, split.vertical) {
        return Err("Split target no longer exists".into());
    }
    if !root.valid() {
        return Err("Invalid resulting layout".into());
    }
    document.tabs.entry(tab).or_default().root = Some(root);
    Ok(())
}

/// The stored canonical root of `tab` when it holds `target` as a live,
/// untombstoned leaf: exactly what a recovered split may split. A tab with no
/// durable root is never rebuilt from inventory, so both the recovery card
/// and [`apply_proven_split`] refuse with this one reason instead of
/// inventing a tree.
pub(super) fn recovered_split_root<'a>(
    document: &'a Document,
    tab: &str,
    space: &str,
    target: &str,
) -> Result<&'a Tree, String> {
    let (tab, space) = super::rebase::canonical(document, tab, space);
    if tab.is_empty() || space.is_empty() {
        return Err("The reviewed tab has no canonical identity".into());
    }
    if document.closed.contains_key(target) {
        return Err(format!(
            "The split target {target} was closed; review the placement again"
        ));
    }
    let Some(root) = document
        .tabs
        .get(&tab)
        .and_then(|layout| layout.root.as_ref())
    else {
        return Err(
            "The reviewed tab has no stored layout; a recovered split is not placed from \
             inventory"
                .into(),
        );
    };
    if !has_leaf(root, target) {
        return Err(format!(
            "The split target {target} is not a leaf of the stored tab; review the placement again"
        ));
    }
    Ok(root)
}

/// The reservation guard a placement needs: another unresolved attempt may
/// not already reserve the same vacant new-tab slot. Distinct consent
/// authorizes a separate launch, never overwriting a slot another attempt
/// could still fill. Splits never create a slot, so two splits of the same
/// tab are never the same reservation. `records` is the ledger a caller has
/// already parsed; this reads the document for canonical identities only.
pub(super) fn reserved_slot<'a>(
    document: &Document,
    records: &'a BTreeMap<String, super::session::Recoverable>,
    placement: &super::session::Placement,
    request: &str,
) -> Option<&'a str> {
    if placement.new_tab.is_none() {
        return None;
    }
    let (tab, space) = super::rebase::canonical(document, &placement.tab, &placement.space);
    records
        .iter()
        .find(|(id, record)| {
            if id.as_str() == request || !super::session_ledger::unresolved(record.stage) {
                return false;
            }
            let Some(other) = &record.placement else {
                return false;
            };
            if other.split.is_some() || other.new_tab.is_none() {
                return false;
            }
            let (other_tab, other_space) =
                super::rebase::canonical(document, &other.tab, &other.space);
            other_tab == tab && other_space == space
        })
        .map(|(id, _)| id.as_str())
}

/// [`reserved_slot`] over the document's own ledger, refusing with the exact
/// record that already holds the reviewed slot.
pub(super) fn vacant_slot(
    document: &Document,
    placement: &super::session::Placement,
    request: &str,
) -> Result<(), String> {
    let records = super::session_ledger::ledger(document)?;
    match reserved_slot(document, &records, placement, request) {
        Some(other) => Err(format!(
            "Attempt {other} already reserved this vacant tab; the placement was not applied"
        )),
        None => Ok(()),
    }
}

/// A split at the reviewed target leaf of the canonical tab. The target is
/// addressed by identity, never by position, and must be a unique live leaf
/// of the current canonical root (or of the reviewed inventory-only
/// fallback) that is neither tombstoned nor the terminal being placed.
fn apply_split(
    document: &mut Document,
    placement: &super::session::Placement,
    split: &super::session::SplitPlacement,
    address: &str,
    fallback: Option<(&Tree, &BTreeMap<String, u64>)>,
) -> Result<(), String> {
    let (tab, space) = super::rebase::canonical(document, &placement.tab, &placement.space);
    if (tab.as_str(), space.as_str()) != (placement.tab.as_str(), placement.space.as_str()) {
        return Err("The reviewed tab is no longer canonical; review the placement again".into());
    }
    if split.target == address {
        return Err("A split target cannot be the terminal being placed".into());
    }
    if document.closed.contains_key(&split.target) {
        return Err("The split target was closed; review the placement again".into());
    }
    let stored = document
        .tabs
        .get(&tab)
        .and_then(|layout| layout.root.clone());
    let mut root = match stored {
        Some(root) => root,
        None => {
            // Inventory-only: the tab has no durable canonical root yet, so
            // the already-reviewed tree may describe it — after the current
            // tombstones remove anything closed since. A terminal that was
            // present is never added back from here.
            let Some((tree, members)) = fallback else {
                return Err(
                    "The reviewed tab has no stored layout; review the placement again".into(),
                );
            };
            tree.retain(&|id| live(document.closed.get(id).copied(), members.get(id)))
                .ok_or("The reviewed tab has no live layout to split")?
        }
    };
    if has_leaf(&root, address) {
        return Err(format!(
            "The placed terminal {address} is already in this tab"
        ));
    }
    if !split_leaf(&mut root, &split.target, address, split.vertical) {
        return Err("Split target no longer exists".into());
    }
    if !root.valid() {
        return Err("Invalid resulting layout".into());
    }
    document.tabs.entry(tab).or_default().root = Some(root);
    Ok(())
}

/// A new tab at its reviewed canonical identity: exactly one root at a vacant
/// slot, the reviewed adoption and order merged without overwriting what is
/// already stored, and no document focus, active tab or revision change.
fn apply_new_tab(
    document: &mut Document,
    placement: &super::session::Placement,
    new_tab: &super::session::NewTab,
    address: &str,
) -> Result<(), String> {
    let (tab, space) = super::rebase::canonical(document, &placement.tab, &placement.space);
    if (tab.as_str(), space.as_str()) != (placement.tab.as_str(), placement.space.as_str()) {
        return Err("The reviewed tab is no longer canonical; review the placement again".into());
    }
    let Some(local) = super::edit::local_key(&tab) else {
        return Err("Invalid tab identity".into());
    };
    if local.is_empty() {
        return Err("Invalid tab identity".into());
    }
    // Absent is vacant; a stored root means another writer's tab stands.
    // A rootless slot is a reservation's placeholder, so its opaque metadata
    // is kept and only the root is filled in.
    if document
        .tabs
        .get(&tab)
        .is_some_and(|layout| layout.root.is_some())
    {
        return Err("New tab identity already exists".into());
    }
    if let Some(adoption) = &new_tab.adoption {
        // A stored adoption wins; the reviewed one only fills an empty slot.
        document
            .adoptions
            .entry(space.clone())
            .or_insert_with(|| adoption.clone());
    }
    // Current entries stay where they are; reviewed and own ids are appended
    // exactly once each.
    let list = document
        .order
        .entry(space.clone())
        .or_insert_with(|| new_tab.order.clone());
    for id in &new_tab.order {
        if !list.contains(id) {
            list.push(id.clone());
        }
    }
    if !list.iter().any(|id| id == local) {
        list.push(local.to_owned());
    }
    // A rootless slot keeps its opaque metadata and any name already there;
    // the reviewed name wins only when the form actually named the tab.
    let layout = document.tabs.entry(tab).or_default();
    layout.root = Some(Tree::pane(address));
    if !new_tab.name.is_empty() {
        layout.name = Some(new_tab.name.clone());
    }
    Ok(())
}

/// Whether `address` already appears in any stored tab of the document.
fn present_anywhere(document: &Document, address: &str) -> bool {
    document
        .tabs
        .values()
        .filter_map(|layout| layout.root.as_ref())
        .any(|root| has_leaf(root, address))
}

/// A reviewed fallback member survives only when it carries no tombstone
/// newer than the reviewed creation. Without a reviewed incarnation it is
/// kept only while it was never closed.
fn live(closed: Option<u64>, created: Option<&u64>) -> bool {
    closed.is_none_or(|closed| created.is_some_and(|created| *created > closed))
}

/// Whether `terminal` is one leaf of `tree`, without copying the addresses.
pub(super) fn has_leaf(tree: &Tree, terminal: &str) -> bool {
    match tree {
        Tree::Pane { terminal: id } => id == terminal,
        Tree::Split { first, second, .. } => {
            has_leaf(first, terminal) || has_leaf(second, terminal)
        }
    }
}

/// Split the reviewed leaf 50/50, preserving all other branches and ratios.
fn split_leaf(root: &mut Tree, target: &str, address: &str, vertical: bool) -> bool {
    match root {
        Tree::Pane { terminal } if terminal == target => {
            *root = Tree::split(
                Tree::pane(std::mem::take(terminal)),
                Tree::pane(address),
                vertical,
                0.5,
            );
            true
        }
        Tree::Pane { .. } => false,
        Tree::Split { first, second, .. } => {
            split_leaf(first, target, address, vertical)
                || split_leaf(second, target, address, vertical)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::session::{
        NewTab, Placement, Recoverable, Route, SplitPlacement, Stage,
    };
    use crate::operations::session_ledger::set_ledger;
    use crate::structure::TabLayout;

    fn placement(tab: &str, space: &str) -> Placement {
        Placement {
            tab: tab.into(),
            space: space.into(),
            split: None,
            new_tab: None,
            receipt: None,
        }
    }

    fn new_tab_placement(name: &str) -> Placement {
        Placement {
            new_tab: Some(NewTab {
                name: name.into(),
                adoption: Some(crate::structure::Adoption {
                    space: "work".into(),
                    name: "work".into(),
                    ..Default::default()
                }),
                order: vec!["first".into()],
            }),
            ..placement(TAB, SPACE)
        }
    }

    const TAB: &str = "0:/space:4:work/tab:3:new";
    const EXISTING: &str = "0:/space:4:work/tab:3:tab";
    const SPACE: &str = "0:/space:4:work";

    fn document_with(root: Tree) -> Document {
        let mut document = Document::default();
        document.focus = Some("t1".into());
        document.focus_revision = 7;
        document.active.insert(SPACE.into(), EXISTING.into());
        document.tabs.insert(
            EXISTING.into(),
            TabLayout {
                root: Some(root),
                focused: Some("t4".into()),
                previous: Some("t3".into()),
                zoomed: Some("t4".into()),
                ..Default::default()
            },
        );
        document
    }

    #[test]
    fn new_tab_creates_exactly_one_root_and_leaves_focus_alone() {
        let mut document = Document::default();
        let before = document.clone();
        apply(&mut document, &new_tab_placement("reviewed"), "t1", None).unwrap();
        assert_eq!(
            document.tabs[TAB].root,
            Some(Tree::pane("t1")),
            "one root at the addressed terminal"
        );
        assert_eq!(document.tabs[TAB].name.as_deref(), Some("reviewed"));
        let adoption = &document.adoptions[SPACE];
        assert_eq!(
            (adoption.space.as_str(), adoption.name.as_str()),
            ("work", "work")
        );
        assert_eq!(document.order[SPACE], ["first", "space:4:work/tab:3:new"]);
        assert_eq!(document.focus, before.focus);
        assert_eq!(document.active, before.active);
        assert_eq!(document.focus_revision, before.focus_revision);
    }

    #[test]
    fn an_unrelated_document_value_is_not_a_new_tab_slot() {
        let mut document = Document::default();
        document
            .extra
            .insert(SPACE.into(), serde_json::json!({"not": "a tab"}));
        apply(&mut document, &new_tab_placement(""), "t1", None).unwrap();
        assert_eq!(document.tabs[TAB].root, Some(Tree::pane("t1")));
    }

    #[test]
    fn new_tab_keeps_a_rootless_slot_metadata_and_merges_current_order() {
        let mut document = Document::default();
        let TabLayout { extra, .. } = serde_json::from_value(serde_json::json!({
            "opaque": {"keep": true}
        }))
        .unwrap();
        document.tabs.insert(
            TAB.into(),
            TabLayout {
                extra,
                ..Default::default()
            },
        );
        document
            .order
            .insert(SPACE.into(), vec!["stored".into(), "first".into()]);
        apply(&mut document, &new_tab_placement(""), "t1", None).unwrap();
        assert_eq!(document.tabs[TAB].root, Some(Tree::pane("t1")));
        assert_eq!(
            document.tabs[TAB].extra["opaque"]["keep"],
            serde_json::json!(true)
        );
        assert_eq!(
            document.order[SPACE],
            ["stored", "first", "space:4:work/tab:3:new"]
        );
    }

    #[test]
    fn new_tab_refuses_an_occupied_or_already_placed_slot() {
        let mut document = Document::default();
        document.tabs.insert(
            TAB.into(),
            TabLayout {
                root: Some(Tree::pane("t9")),
                ..Default::default()
            },
        );
        let before = document.clone();
        let error = apply(&mut document, &new_tab_placement(""), "t1", None).unwrap_err();
        assert!(error.contains("already exists"));
        assert_eq!(document, before, "a refusal writes nothing");

        let mut document = document_with(Tree::pane("t1"));
        let before = document.clone();
        let error = apply(&mut document, &new_tab_placement(""), "t1", None).unwrap_err();
        assert!(error.contains("already in a stored tab"));
        assert_eq!(document, before, "the address is never placed twice");
    }

    #[test]
    fn a_known_split_keeps_its_root_and_never_uses_the_fallback() {
        let mut document = document_with(Tree::pane("t1"));
        let fallback = Tree::split(Tree::pane("t1"), Tree::pane("t2"), false, 0.5);
        let members = BTreeMap::from([("t1".to_owned(), 9), ("t2".to_owned(), 9)]);
        let mut placement = placement(EXISTING, SPACE);
        placement.split = Some(SplitPlacement {
            target: "t1".into(),
            vertical: false,
            anchor: None,
        });
        apply(&mut document, &placement, "t4", Some((&fallback, &members))).unwrap();
        // t2 never existed in the stored root: the fallback cannot add or
        // resurrect a stored member.
        assert_eq!(
            document.tabs[EXISTING].root,
            Some(Tree::split(Tree::pane("t1"), Tree::pane("t4"), false, 0.5))
        );
    }

    #[test]
    fn vacant_slot_refuses_another_unresolved_attempt() {
        let mut document = Document::default();
        let other = new_tab_placement("");
        let mut records = BTreeMap::new();
        records.insert(
            "other-request".to_owned(),
            Recoverable {
                core: "core".into(),
                route: Route::Local,
                request: "other-request".into(),
                stage: Stage::Created,
                address: None,
                created_ms: None,
                pid: None,
                note: String::new(),
                cwd: String::new(),
                argv: Vec::new(),
                placement: Some(other),
                epoch: String::new(),
                extra: BTreeMap::new(),
            },
        );
        set_ledger(&mut document, &records);
        let mine = new_tab_placement("");
        let error = vacant_slot(&document, &mine, "mine").unwrap_err();
        assert!(error.contains("other-request"), "{error}");
        // The same attempt checking itself, or a split, never conflicts.
        assert!(reserved_slot(&document, &records, &mine, "mine").is_some());
        assert_eq!(
            reserved_slot(&document, &records, &mine, "mine"),
            Some("other-request")
        );
        assert!(vacant_slot(&document, &mine, "other-request").is_ok());
        let mut split = placement(TAB, SPACE);
        split.split = Some(SplitPlacement {
            target: "t1".into(),
            vertical: false,
            anchor: None,
        });
        assert!(vacant_slot(&document, &split, "mine").is_ok());
        // A finished attempt no longer holds the slot.
        records.get_mut("other-request").unwrap().stage = Stage::Placed;
        set_ledger(&mut document, &records);
        assert!(vacant_slot(&document, &mine, "mine").is_ok());
    }

    #[test]
    fn split_preserves_manual_ratios_and_the_tab_active_fields() {
        let root = Tree::split(
            Tree::pane("t1"),
            Tree::split(Tree::pane("t2"), Tree::pane("t3"), true, 0.75),
            false,
            0.25,
        );
        let mut document = document_with(root);
        let mut first = placement(EXISTING, SPACE);
        first.split = Some(SplitPlacement {
            target: "t2".into(),
            vertical: true,
            anchor: None,
        });
        apply(&mut document, &first, "t4", None).unwrap();
        let layout = &document.tabs[EXISTING];
        let expected = Tree::split(
            Tree::pane("t1"),
            Tree::split(
                Tree::split(Tree::pane("t2"), Tree::pane("t4"), true, 0.5),
                Tree::pane("t3"),
                true,
                0.75,
            ),
            false,
            0.25,
        );
        assert_eq!(layout.root.as_ref(), Some(&expected));
        assert_eq!(layout.focused.as_deref(), Some("t4"));
        assert_eq!(layout.previous.as_deref(), Some("t3"));
        assert_eq!(layout.zoomed.as_deref(), Some("t4"));
        assert_eq!(document.focus.as_deref(), Some("t1"));
        assert_eq!(document.focus_revision, 7);

        // A target in the second branch of every enclosing split still finds
        // its own leaf, and the untouched first branch keeps its ratio.
        let mut again = placement(EXISTING, SPACE);
        again.split = Some(SplitPlacement {
            target: "t3".into(),
            vertical: false,
            anchor: None,
        });
        apply(&mut document, &again, "t5", None).unwrap();
        let expected = Tree::split(
            Tree::pane("t1"),
            Tree::split(
                Tree::split(Tree::pane("t2"), Tree::pane("t4"), true, 0.5),
                Tree::split(Tree::pane("t3"), Tree::pane("t5"), false, 0.5),
                true,
                0.75,
            ),
            false,
            0.25,
        );
        assert_eq!(document.tabs[EXISTING].root.as_ref(), Some(&expected));
    }

    #[test]
    fn split_refuses_a_missing_tombstoned_or_already_present_anchor() {
        let mut document =
            document_with(Tree::split(Tree::pane("t1"), Tree::pane("t2"), false, 0.5));
        let mut placement = placement(EXISTING, SPACE);
        placement.split = Some(SplitPlacement {
            target: "gone".into(),
            vertical: false,
            anchor: None,
        });
        assert!(apply(&mut document, &placement, "t4", None).is_err());

        document.closed.insert("t2".into(), 3);
        placement.split = Some(SplitPlacement {
            target: "t2".into(),
            vertical: false,
            anchor: None,
        });
        let before = document.clone();
        assert!(apply(&mut document, &placement, "t4", None).is_err());
        assert_eq!(document, before);

        // The terminal itself is already a stored leaf of this tab.
        placement.split = Some(SplitPlacement {
            target: "t1".into(),
            vertical: false,
            anchor: None,
        });
        assert!(apply(&mut document, &placement, "t2", None).is_err());
    }

    #[test]
    fn inventory_only_split_filters_the_reviewed_fallback_through_tombstones() {
        let mut document = Document::default();
        document.closed.insert("t2".into(), 5);
        let tree = Tree::split(Tree::pane("t1"), Tree::pane("t2"), false, 0.5);
        let members = BTreeMap::from([("t1".to_owned(), 9), ("t2".to_owned(), 3)]);
        let mut placement = placement(TAB, SPACE);
        placement.split = Some(SplitPlacement {
            target: "t1".into(),
            vertical: true,
            anchor: None,
        });
        apply(&mut document, &placement, "t4", Some((&tree, &members))).unwrap();
        // t2's tombstone is newer than its reviewed creation, so only t1 is
        // stored, split 50/50 against the new terminal.
        assert_eq!(
            document.tabs[TAB].root,
            Some(Tree::split(Tree::pane("t1"), Tree::pane("t4"), true, 0.5))
        );
    }

    #[test]
    fn inventory_only_split_without_a_reviewed_fallback_is_refused() {
        let mut document = Document::default();
        let mut placement = placement(TAB, SPACE);
        placement.split = Some(SplitPlacement {
            target: "t1".into(),
            vertical: false,
            anchor: None,
        });
        assert!(apply(&mut document, &placement, "t4", None).is_err());
        assert!(document.tabs.is_empty(), "nothing is created");
    }

    #[test]
    fn a_retargeted_placement_is_refused_before_any_write() {
        let mut document = document_with(Tree::pane("t1"));
        document.adoptions.insert(
            SPACE.into(),
            crate::structure::Adoption {
                space: "chosen".into(),
                ..Default::default()
            },
        );
        let before = document.clone();
        let mut placement = placement(EXISTING, SPACE);
        placement.split = Some(SplitPlacement {
            target: "t1".into(),
            vertical: false,
            anchor: None,
        });
        assert!(apply(&mut document, &placement, "t4", None).is_err());
        assert_eq!(document, before);
    }
}
