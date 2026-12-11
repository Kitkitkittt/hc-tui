//! Workspace layout profiles on a real core: the documented opt-in keys, the
//! picker and the cycle actions writing the saved preference, the canonical
//! tree kept underneath, exact focus, and the saved preference coming back
//! through the relaunched client.
//!
//! Opted in through the scratch XDG config (`herdr/config.toml`), exactly as
//! `docs/keys.md` documents: `layout_profile_picker = "prefix+f6"`,
//! `previous_layout_profile = "alt+["`, `next_layout_profile = "alt+]"`.
//! None is a built-in binding, so the ordinary smoke never opens a picker.
//!
//! **Seeded, not created in the TUI.** Managed shells cannot take an
//! interactive attach, and the manager's reviewed split creation is not this
//! test's subject, so every pane is a real `terminal.run` program under
//! isolated scratch labels, and the owned `hc-tui` document is written once,
//! explicitly, through a versioned `doc.set`: one workspace, two tabs in its
//! order, a saved manual split inside each tab. The document is deliberately
//! not activating (`focus` and `active` stay empty), exactly as integrated
//! placement leaves them; the test depends on no managed creation,
//! retargeting or focus the TUI has to invent.
//!
//! **What is evidence here, and on which surface.**
//! - Saved preference: the owned document's `profiles` entry for the seeded
//!   workspace, under the `project::layout_key` the app writes. Classic is
//!   the *absence* of that entry, so picking Classic is asserted as removal.
//! - Cycle actions: `alt+]` and `alt+[` move the stored preference one step
//!   in `LayoutProfile::ALL` and write it; the picker's `*` mark then reopens
//!   on it.
//! - Preference read-back through the client: after relaunch the picker is
//!   checked for its selected row (`>`), saved mark (`*`) and the spacegram.
//!   Minimal's single-pane preview then identifies the active pane without
//!   changing the saved profile.
//! - Canonical tree: unchanged byte for byte across every swap, with the
//!   seeded tab order intact. A named profile is derived at read time and
//!   never rewrites geometry or membership.
//! - Geometry, on the derived surface: at one, two and all identities, every
//!   named profile draws exactly one rectangle per identity it shows, invents
//!   none, and never overlaps two. Minimal draws only the focused identity.
//! - Focus: `prefix+tab` focuses the stored member's successor — the one
//!   oracle that does not depend on how many lanes the post-chrome surface
//!   can hold (at `COLS = 120` a Grid lane is narrower than
//!   `LayoutProfile::MIN_TILE_WIDTH`, so a directional move is not a valid
//!   oracle). The document then holds exactly that terminal, and the
//!   relaunch starts on it again — not on the first member of every tab.
//! - Publication: a profile write publishes neither `focus` nor `active`;
//!   only the deliberate focus key does, once, and nothing rewrites it after.
//! - Stock reattach: synthetic input before and after relaunch reaches the
//!   same unmanaged shell. This does not prove guarded managed resume:
//!   Core has no expected-incarnation field on `terminal.attach`.
//! - Detach: the parent fixture's one `detach` helper (child modules see its
//!   private items), clean exit and restored modes, shells left live and
//!   unreplaced.

use super::*;

use std::collections::BTreeMap;
use std::fs;

use hc_proto::doc::{DocGetParams, DocSetParams};
use hc_proto::method;
use hc_tui::layout::{LayoutProfile, preview};
use hc_tui::structure::{Document, TabLayout, Tree};
use ratatui::layout::Rect;

/// The documented opt-in bindings, written under the fixture's own XDG root.
const CONFIG: &str = "[keys]\n\
layout_profile_picker = \"prefix+f6\"\n\
previous_layout_profile = \"alt+[\"\n\
next_layout_profile = \"alt+]\"\n";
/// The picker's title and the four rows exactly as the picker draws them.
const PICKER: &str = "Workspace layout";
const PROFILE_ROWS: [(&str, LayoutProfile); 4] = [
    ("Classic  ·  manual splits", LayoutProfile::Classic),
    ("Minimal  ·  focused terminal", LayoutProfile::Minimal),
    ("Grid     ·  equal tiles", LayoutProfile::Grid),
    ("Dwindle  ·  primary and companions", LayoutProfile::Dwindle),
];
/// `prefix+f6` opens the picker (`\x1b[17~` is F6 in the legacy encoding).
const OPEN_PICKER: &[u8] = b"\x02\x1b[17~";
/// The documented Alt chords as CSI-u; ESC+[ and ESC+] introduce control sequences.
const NEXT: &[u8] = b"\x1b[93;3u";
const PREVIOUS: &[u8] = b"\x1b[91;3u";
/// `prefix+tab`: cycle to the next pane in stored member order. The default
/// binding, and the one focus oracle that does not depend on how many lanes
/// the post-chrome surface can hold.
const CYCLE_NEXT: &[u8] = b"\x02\x09";
/// The doc name the app's owned layout lives under.
const LAYOUT_DOC: &str = "hc-tui";
/// `herdr.space` groups every seeded terminal into one workspace; `herdr.tab`
/// splits them into the two tabs the canonical document describes.
const SPACE_LABEL: &str = "workspace-profiles";
const TAB_LABELS: [&str; 2] = ["profile-one", "profile-two"];
/// A fixed canonical area for the derived geometry: a generous pane surface,
/// so `preview`'s own layout is what is measured.
const CANONICAL: Rect = Rect {
    x: 0,
    y: 1,
    width: COLS - 32,
    height: ROWS - 3,
};

/// The machine-scoped document key the app writes `raw` under:
/// `project::layout_key(None, raw)` spells `"{machine.len()}:{machine}/{id}"`,
/// and the local machine's name is empty, so every local key is `0:/{raw}`.
fn key(raw: &str) -> String {
    format!("0:/{raw}")
}
/// Read-pump cadence between bounded document reads in this module.
const POLL: Duration = Duration::from_millis(40);

/// The workspace's raw identity, spelled as `project::space_of` spells a
/// labeled space: `space:{len}:{label}`.
fn space_id() -> String {
    format!("space:{}:{SPACE_LABEL}", SPACE_LABEL.len())
}

/// The raw tab identity of `label` inside `space`: `{space}/tab:{len}:{label}`
/// (`project::tab_key_of`).
fn tab_id(space: &str, label: &str) -> String {
    format!("{space}/tab:{}:{label}", label.len())
}

/// `$XDG_CONFIG_HOME/herdr/config.toml` under the fixture's own root.
fn write_opt_in(scratch: &ScratchCore) {
    let dir = scratch.root.join("config/herdr");
    fs::create_dir_all(&dir).expect("create scratch herdr config dir");
    fs::write(dir.join("config.toml"), CONFIG).expect("write scratch herdr config");
    assert!(
        dir.join("config.toml").is_file(),
        "the opt-in config was not written where hc-tui reads it"
    );
}

/// Start `name` tagged into `tab` of the one seeded workspace: a shell that
/// stays until teardown.
async fn seed(scratch: &ScratchCore, client: &Client, name: &str, tab: usize) {
    client
        .terminal_run(RunParams {
            argv: vec!["sh".into()],
            name: Some(name.to_owned()),
            cwd: Some(scratch.work.to_string_lossy().into_owned()),
            labels: BTreeMap::from([
                ("herdr.space".into(), SPACE_LABEL.into()),
                ("herdr.tab".into(), TAB_LABELS[tab].into()),
            ]),
            ..RunParams::default()
        })
        .await
        .unwrap_or_else(|e| panic!("terminal.run {name}: {e}"));
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SeededPane {
    address: String,
    created_ms: u64,
    pid: u32,
}

/// Include finished records so a launch followed by exit cannot escape detection.
async fn seeded(client: &Client) -> BTreeMap<String, Vec<SeededPane>> {
    let mut by_tab: BTreeMap<String, Vec<SeededPane>> = BTreeMap::new();
    for terminal in client
        .terminal_list(ListParams {
            all: true,
            ..Default::default()
        })
        .await
        .expect("terminal.list")
        .terminals
    {
        assert_eq!(terminal.state, "live");
        assert_eq!(
            terminal.labels.get("herdr.space").map(String::as_str),
            Some(SPACE_LABEL)
        );
        let tab = &terminal.labels["herdr.tab"];
        by_tab.entry(tab.clone()).or_default().push(SeededPane {
            address: terminal.address,
            created_ms: terminal.created_ms,
            pid: terminal.pid.expect("live fixture shell has a pid"),
        });
    }
    for panes in by_tab.values_mut() {
        panes.sort();
    }
    by_tab
}

/// The owned layout document as Core holds it now — read through the core,
/// never from the TUI's cached copy.
async fn layout_document(client: &Client) -> Document {
    let stored = client
        .doc_get(DocGetParams {
            name: LAYOUT_DOC.into(),
            on: None,
        })
        .await
        .expect("doc.get hc-tui");
    Document::decode(stored.value).expect("the owned layout document decodes")
}

/// A versioned `doc.set` of the owned layout.
async fn write_layout(client: &Client, document: &Document) {
    let version = client
        .doc_get(DocGetParams {
            name: LAYOUT_DOC.into(),
            on: None,
        })
        .await
        .expect("doc.get hc-tui")
        .version;
    client
        .doc_set(DocSetParams {
            name: LAYOUT_DOC.into(),
            on: None,
            value: serde_json::to_value(document).expect("the layout document serializes"),
            version,
        })
        .await
        .expect("doc.set hc-tui");
}

/// The saved preference for `space`, keyed exactly as the app keys it.
fn saved_profile(document: &Document, space: &str) -> Option<LayoutProfile> {
    document.profiles.get(space).copied()
}

/// Two rectangles share more than an edge — exact on integers.
fn overlaps(a: Rect, b: Rect) -> bool {
    let (ax2, ay2) = (a.x + a.width, a.y + a.height);
    let (bx2, by2) = (b.x + b.width, b.y + b.height);
    a.x < bx2 && b.x < ax2 && a.y < by2 && b.y < ay2
}

/// The drawn row text of `profile` in the picker's own label list.
fn row(profile: LayoutProfile) -> &'static str {
    PROFILE_ROWS
        .iter()
        .find(|(_, candidate)| *candidate == profile)
        .map(|(label, _)| *label)
        .expect("every profile has a drawn row")
}

/// Open the picker with `prefix+f6` and wait until its title, all four rows
/// and the saved-profile mark `*` have drawn: the mark proves the picker
/// opened on the preference the client's projection now holds.
async fn open_picker(tui: &Tui, vt: &mut Vt, saved: LayoutProfile) {
    tui.type_keys(OPEN_PICKER);
    let marked = format!("* {}", row(saved));
    until_screen(
        tui,
        vt,
        |v| {
            let s = screen(v);
            s.contains(PICKER)
                && PROFILE_ROWS.iter().all(|(label, _)| s.contains(*label))
                && s.contains(&marked)
        },
        "layout picker marked on the saved profile",
    )
    .await;
}

/// The row the picker draws the cursor on: `{cursor}{mark} {label}`, where
/// the cursor is `>` or a space and the mark `*` or a space.
fn cursor_row(screen: &str, profile: LayoutProfile) -> bool {
    screen.contains(&format!(">* {}", row(profile)))
        || screen.contains(&format!(">  {}", row(profile)))
}

/// The signed distance in `LayoutProfile::ALL` between two profiles' rows.
fn steps(from: LayoutProfile, to: LayoutProfile) -> isize {
    let at = |profile: LayoutProfile| {
        PROFILE_ROWS
            .iter()
            .position(|(_, candidate)| *candidate == profile)
            .expect("every profile has a drawn row")
    };
    at(to) as isize - at(from) as isize
}

/// Choose `wanted` in the open picker and apply it with one Enter: the steps
/// are the signed distance in the drawn list order, the cursor is confirmed
/// on the chosen row, and the picker is confirmed closed after the Enter.
async fn choose(tui: &Tui, vt: &mut Vt, from: LayoutProfile, wanted: LayoutProfile) {
    let distance = steps(from, wanted);
    let key: &[u8] = if distance > 0 { b"j" } else { b"k" };
    if distance != 0 {
        for _ in 0..distance.unsigned_abs() {
            tui.type_keys(key);
        }
        until_screen(
            tui,
            vt,
            |v| cursor_row(&screen(v), wanted),
            "the picker cursor on the chosen profile",
        )
        .await;
    }
    tui.type_keys(b"\r");
    until_screen(
        tui,
        vt,
        |v| !screen(v).contains(PICKER),
        "the picker closing on apply",
    )
    .await;
}

/// Escape out of an open picker without applying; the picker closes and the
/// stored preference is the caller's own next assertion.
async fn dismiss_picker(tui: &Tui, vt: &mut Vt) {
    tui.type_keys(b"\x1b");
    until_screen(
        tui,
        vt,
        |v| !screen(v).contains(PICKER),
        "the picker closing on Escape",
    )
    .await;
}

/// The stored preference must become `wanted` (`None` for Classic) while every
/// canonical tree, the seeded tab order and the seeded active map stay exactly
/// as seeded, and only `focus` may move — never backwards, never sideways.
async fn swapped(
    client: &Client,
    space: &str,
    seeded_trees: &BTreeMap<String, Tree>,
    seeded_order: &[String],
    seeded_active: &BTreeMap<String, String>,
    focus: Option<&str>,
    wanted: Option<LayoutProfile>,
) {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let document = layout_document(client).await;
        if saved_profile(&document, space) == wanted {
            for (tab, tree) in seeded_trees {
                let stored = document
                    .tabs
                    .get(tab)
                    .and_then(|layout| layout.root.as_ref())
                    .unwrap_or_else(|| panic!("{wanted:?} removed the canonical tree of {tab}"));
                assert_eq!(
                    stored, tree,
                    "saving {wanted:?} rewrote the canonical tree of {tab}; document: {document:?}"
                );
            }
            assert_eq!(
                document.order.get(space).map(Vec::as_slice),
                Some(seeded_order),
                "saving {wanted:?} changed the seeded tab order; document: {document:?}"
            );
            assert_eq!(
                &document.active, seeded_active,
                "saving {wanted:?} changed the active tab; document: {document:?}"
            );
            assert_eq!(
                document.focus.as_deref(),
                focus,
                "saving {wanted:?} published or changed shared focus; document: {document:?}"
            );
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the owned document never recorded {wanted:?} for {space}; document: {document:?}"
        );
        tokio::time::sleep(POLL).await;
    }
}

/// Wait until the owned document's `focus` is exactly `expected`, bounded.
async fn focused_on(client: &Client, expected: &str) {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let document = layout_document(client).await;
        if document.focus.as_deref() == Some(expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the focus binding never published {expected}; document: {document:?}"
        );
        tokio::time::sleep(POLL).await;
    }
}

#[tokio::test]
#[ignore = "needs HC_TUI_TEST_CORE: a real pinned herdr-core binary"]
async fn workspace_profiles_swap_geometry() {
    let scratch = ScratchCore::spawn().await;
    write_opt_in(&scratch);
    let client = connect(&scratch).await;

    // Runtime preconditions from the real fixture, asserted rather than
    // assumed: the seed is `terminal.run` plus the owned-document CAS, and
    // the app's profile edit needs the same pair.
    for required in [method::TERMINAL_RUN, method::DOC_GET, method::DOC_SET] {
        assert!(
            client.capabilities().has_method(required),
            "the pinned core must offer {required}"
        );
    }

    // Real pane identities, seeded outside the TUI: three shells in each of
    // two tabs, six in all.
    for tab in 0..TAB_LABELS.len() {
        for index in 0..3 {
            seed(&scratch, &client, &format!("wp-{tab}-{index}"), tab).await;
        }
    }
    let by_tab = seeded(&client).await;
    assert_eq!(by_tab.len(), 2, "expected two tabs: {by_tab:?}");
    assert!(
        by_tab.values().all(|panes| panes.len() == 3),
        "expected three exact PTYs per tab: {by_tab:?}"
    );

    // The explicit canonical document: one workspace, its two tabs in the
    // seeded order, a saved manual split inside each tab, and no `focus` and
    // no `active` — non-activating exactly as integrated placement leaves it,
    // so any later `focus`/`active` write is this test's own keys.
    let raw_space = space_id();
    let space = key(&raw_space);
    let mut document = Document::default();
    let mut trees: BTreeMap<String, Tree> = BTreeMap::new();
    let mut ordered_tabs: Vec<String> = Vec::new();
    for (label, panes) in &by_tab {
        let raw_tab = tab_id(&raw_space, label);
        let tab_members: Vec<_> = panes.iter().map(|pane| pane.address.clone()).collect();
        let tree = Tree::balanced(&tab_members, false).expect("each tab holds three members");
        document.tabs.insert(
            key(&raw_tab),
            TabLayout {
                root: Some(tree.clone()),
                focused: tab_members.first().cloned(),
                name: Some(label.clone()),
                ..TabLayout::default()
            },
        );
        trees.insert(key(&raw_tab), tree);
        ordered_tabs.push(raw_tab);
    }
    ordered_tabs.sort();
    document.order.insert(space.clone(), ordered_tabs.clone());
    write_layout(&client, &document).await;
    let seeded_document = layout_document(&client).await;
    assert_eq!(
        seeded_document, document,
        "the seeded canonical document did not land"
    );
    assert!(
        seeded_document.focus.is_none() && seeded_document.active.is_empty(),
        "the seed is non-activating"
    );

    let mut tui = spawn_tui(&scratch);
    let mut vt = Vt::new(COLS, ROWS, 4096);
    // The tab bar shows both named tabs once the isolated workspace projects.
    until_screen(
        &tui,
        &mut vt,
        |v| {
            let s = screen(v);
            TAB_LABELS.iter().all(|name| s.contains(*name))
        },
        "both seeded tabs in the tab bar",
    )
    .await;

    // Geometry on the canonical area, for one, two and all identities: every
    // named profile draws exactly one rectangle per identity it shows
    // (Minimal draws only the focused one), invents none, and never overlaps
    // two.
    for tree in trees.values() {
        let members = tree.terminals();
        for count in [1usize, 2, members.len()] {
            let ids: Vec<String> = members[..count].to_vec();
            let demo = Tree::balanced(&ids, false).expect("nonempty members");
            for profile in [
                LayoutProfile::Minimal,
                LayoutProfile::Grid,
                LayoutProfile::Dwindle,
            ] {
                let (_, panes) = preview(
                    profile,
                    Some(&demo),
                    &ids,
                    ids.first().map(String::as_str),
                    CANONICAL,
                )
                .unwrap_or_else(|| panic!("{profile:?} previewed nothing over {ids:?}"));
                let want = if profile == LayoutProfile::Minimal {
                    1
                } else {
                    count
                };
                assert_eq!(
                    panes.len(),
                    want,
                    "{profile:?} over {count} identities drew {} panes, not {want}: {panes:?}",
                    panes.len()
                );
                assert!(
                    panes.iter().all(|(id, _)| ids.contains(id)),
                    "{profile:?} over {count} identities invented a pane identity: {panes:?}"
                );
                let mut seen: Vec<Rect> = panes.iter().map(|(_, rect)| *rect).collect();
                while let Some(one) = seen.pop() {
                    assert!(
                        seen.iter().all(|other| !overlaps(one, *other)),
                        "{profile:?} over {count} identities overlapped two panes: {panes:?}"
                    );
                }
            }
        }
        // Classic is the canonical tree itself: one rectangle per stored
        // identity, and an explicit focus never moves the manual geometry.
        let (layout, ids) = tree.layout(None);
        let manual = layout
            .panes(CANONICAL)
            .into_iter()
            .map(|pane| (ids[&pane.id].clone(), pane.rect))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            manual.keys().cloned().collect::<Vec<_>>(),
            members,
            "the canonical tree must draw one rectangle per stored identity"
        );
        let (focused_layout, focused_ids) = tree.layout(members.first().map(String::as_str));
        let with_focus = focused_layout
            .panes(CANONICAL)
            .into_iter()
            .map(|pane| (focused_ids[&pane.id].clone(), pane.rect))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            with_focus, manual,
            "focusing one canonical pane must not move the manual geometry"
        );
    }

    // 1. Picker → Grid: stored under the seeded workspace key, canonical
    // kept, and no `focus` or `active` published by a preference write.
    open_picker(&tui, &mut vt, LayoutProfile::Classic).await;
    choose(&tui, &mut vt, LayoutProfile::Classic, LayoutProfile::Grid).await;
    swapped(
        &client,
        &space,
        &trees,
        &ordered_tabs,
        &BTreeMap::new(),
        None,
        Some(LayoutProfile::Grid),
    )
    .await;

    // 2. `alt+]` then `alt+[` cycle Grid → Dwindle → Grid, each written once.
    for (keys, want) in [
        (NEXT, LayoutProfile::Dwindle),
        (PREVIOUS, LayoutProfile::Grid),
    ] {
        tui.type_keys(keys);
        tui.pump(&mut vt);
        swapped(
            &client,
            &space,
            &trees,
            &ordered_tabs,
            &BTreeMap::new(),
            None,
            Some(want),
        )
        .await;
    }

    // 3. Pane cycle: `prefix+tab` walks the stored canonical member order,
    // the one focus oracle independent of how many lanes the post-chrome
    // surface holds. The first cycle publishes exactly one `focus` and
    // exactly one `active` entry; the preference, every tree and the tab
    // order are untouched by it.
    let first_focus = cycle_once(&tui, &mut vt, &client, &trees).await;
    let active_tab = tab_of(&trees, &first_focus)
        .unwrap_or_else(|| panic!("the cycle published {first_focus}, a member of no seeded tab"));
    swapped(
        &client,
        &space,
        &trees,
        &ordered_tabs,
        &BTreeMap::from([(space.clone(), active_tab.clone())]),
        Some(&first_focus),
        Some(LayoutProfile::Grid),
    )
    .await;

    // The very next cycle focuses the successor of `first_focus` in that
    // tab's stored member order — nonzero, so it proves a real move and not
    // a republish of the same target.
    let members = trees[&active_tab].terminals();
    let at = members
        .iter()
        .position(|member| *member == first_focus)
        .expect("the published focus is a member of its own tab");
    let successor = members[(at + 1) % members.len()].clone();
    assert_ne!(successor, first_focus, "cycle must move the focus");
    tui.type_keys(CYCLE_NEXT);
    tui.pump(&mut vt);
    focused_on(&client, &successor).await;
    swapped(
        &client,
        &space,
        &trees,
        &ordered_tabs,
        &BTreeMap::from([(space.clone(), active_tab.clone())]),
        Some(&successor),
        Some(LayoutProfile::Grid),
    )
    .await;

    // 4. Minimal, then Classic: Classic removes the entry instead of storing
    // it, and the canonical trees stay byte-identical to the seeded ones.
    open_picker(&tui, &mut vt, LayoutProfile::Grid).await;
    choose(&tui, &mut vt, LayoutProfile::Grid, LayoutProfile::Minimal).await;
    swapped(
        &client,
        &space,
        &trees,
        &ordered_tabs,
        &BTreeMap::from([(space.clone(), active_tab.clone())]),
        Some(&successor),
        Some(LayoutProfile::Minimal),
    )
    .await;
    open_picker(&tui, &mut vt, LayoutProfile::Minimal).await;
    choose(
        &tui,
        &mut vt,
        LayoutProfile::Minimal,
        LayoutProfile::Classic,
    )
    .await;
    swapped(
        &client,
        &space,
        &trees,
        &ordered_tabs,
        &BTreeMap::from([(space.clone(), active_tab.clone())]),
        Some(&successor),
        None,
    )
    .await;
    assert_eq!(
        saved_profile(&layout_document(&client).await, &space),
        None,
        "picking Classic must remove the stored preference, not store it"
    );

    // 5. Store Grid again through the picker, detach, and read the
    // preference, the order, the focus and the whole seeded pane set back
    // from Core.
    open_picker(&tui, &mut vt, LayoutProfile::Classic).await;
    choose(&tui, &mut vt, LayoutProfile::Classic, LayoutProfile::Grid).await;
    swapped(
        &client,
        &space,
        &trees,
        &ordered_tabs,
        &BTreeMap::from([(space.clone(), active_tab.clone())]),
        Some(&successor),
        Some(LayoutProfile::Grid),
    )
    .await;
    let address = [successor.as_str()];
    type_until_read(
        &tui,
        &mut vt,
        &client,
        &address,
        b"printf '%s%s\\n' before _detach\r",
        "before_detach",
    )
    .await;
    detach(&mut tui).await;
    let after_detach = layout_document(&client).await;
    assert_eq!(
        (
            saved_profile(&after_detach, &space),
            after_detach.order.get(&space).map(Vec::as_slice),
            after_detach.focus.clone(),
            after_detach.active.get(&space).cloned(),
        ),
        (
            Some(LayoutProfile::Grid),
            Some(ordered_tabs.as_slice()),
            Some(successor.clone()),
            Some(active_tab.clone()),
        ),
        "detach changed the preference, the order, the focus or the active tab"
    );
    assert_eq!(
        seeded(&client).await,
        by_tab,
        "detach ended or replaced a seeded shell"
    );

    // 6. Relaunch on the same scratch authority and read the restored
    // preference through the client: the picker opens on Grid (its `>`
    // cursor and `*` mark), the spacegram beside the list draws the focused
    // member and the third identity, and the relaunch resumes the published
    // focus rather than the first member of the tab.
    let mut tui = spawn_tui(&scratch);
    let mut vt = Vt::new(COLS, ROWS, 4096);
    until_screen(
        &tui,
        &mut vt,
        |v| {
            let s = screen(v);
            TAB_LABELS.iter().all(|name| s.contains(*name))
        },
        "both seeded tabs after relaunch",
    )
    .await;
    open_picker(&tui, &mut vt, LayoutProfile::Grid).await;
    until_screen(
        &tui,
        &mut vt,
        |v| cursor_row(&screen(v), LayoutProfile::Grid),
        "the relaunched picker's cursor on the restored Grid",
    )
    .await;
    let picker = screen(&vt);
    assert!(
        picker.contains(&format!("* {}", row(LayoutProfile::Grid))),
        "the relaunched picker does not mark Grid as saved;\n{picker}"
    );
    assert!(
        picker.contains(&successor),
        "the relaunched Grid preview did not draw the focused member {successor};\n{picker}"
    );
    let third = members
        .iter()
        .find(|member| **member != first_focus && **member != successor)
        .expect("three seeded members");
    assert!(
        picker.contains(third),
        "the relaunched Grid preview did not draw the third member {third};\n{picker}"
    );
    // Inspect the active member with Minimal without applying a profile.
    tui.type_keys(b"k");
    until_screen(
        &tui,
        &mut vt,
        |v| cursor_row(&screen(v), LayoutProfile::Minimal),
        "the Minimal preview without applying it",
    )
    .await;
    let picker = screen(&vt);
    assert!(
        picker.contains(&successor),
        "Minimal did not draw {successor};\n{picker}"
    );
    assert!(
        !picker.contains(third),
        "Minimal drew another member;\n{picker}"
    );
    dismiss_picker(&tui, &mut vt).await;
    type_until_read(
        &tui,
        &mut vt,
        &client,
        &address,
        b"printf '%s%s\\n' after _reattach\r",
        "after_reattach",
    )
    .await;
    assert!(
        read_text(&client, &successor)
            .await
            .contains("before_detach")
    );

    let relaunched = layout_document(&client).await;
    assert_eq!(
        saved_profile(&relaunched, &space),
        Some(LayoutProfile::Grid),
        "the relaunched session lost the stored preference"
    );
    assert_eq!(
        relaunched.focus.as_deref(),
        Some(successor.as_str()),
        "the relaunched session lost the published focus"
    );
    assert_eq!(
        relaunched.active.get(&space),
        Some(&active_tab),
        "the relaunched session changed the active tab"
    );
    assert_eq!(
        relaunched.order.get(&space).map(Vec::as_slice),
        Some(ordered_tabs.as_slice()),
        "the relaunch changed the seeded tab order"
    );
    for (tab, tree) in &trees {
        assert_eq!(
            relaunched
                .tabs
                .get(tab)
                .and_then(|layout| layout.root.as_ref()),
            Some(tree),
            "the relaunch rewrote the canonical tree of {tab}"
        );
        // The relaunch never re-points a tab's stored focus: the tab that
        // received the deliberate cycle keeps that member, every other tab
        // keeps the seeded first member.
        let expected = if *tab == active_tab {
            successor.clone()
        } else {
            tree.terminals()
                .first()
                .cloned()
                .expect("each seeded tab holds members")
        };
        assert_eq!(
            relaunched
                .tabs
                .get(tab)
                .and_then(|layout| layout.focused.clone()),
            Some(expected),
            "the relaunch re-pointed the tab focus of {tab}"
        );
    }
    assert_eq!(
        seeded(&client).await,
        by_tab,
        "the relaunched session launched or replaced a seeded shell"
    );

    detach(&mut tui).await;

    drop(client);
    drop(tui);
    scratch.finish().expect("scratch teardown");
}

/// The seeded tab whose canonical member set contains `terminal`.
fn tab_of(trees: &BTreeMap<String, Tree>, terminal: &str) -> Option<String> {
    trees.iter().find_map(|(tab, tree)| {
        tree.terminals()
            .iter()
            .any(|member| member == terminal)
            .then(|| tab.clone())
    })
}

/// One `prefix+tab`, then the newly published focus. The document is
/// non-activating until this exact key, so the first read after the cycle is
/// the member the cycle moved to — bounded, and asserted to be a member.
async fn cycle_once(
    tui: &Tui,
    vt: &mut Vt,
    client: &Client,
    trees: &BTreeMap<String, Tree>,
) -> String {
    tui.type_keys(CYCLE_NEXT);
    tui.pump(vt);
    let deadline = Instant::now() + DEADLINE;
    loop {
        let document = layout_document(client).await;
        if let Some(focus) = document.focus.clone() {
            assert!(
                tab_of(trees, &focus).is_some(),
                "the cycle published {focus}, which is not a seeded member; document: {document:?}"
            );
            return focus;
        }
        assert!(
            Instant::now() < deadline,
            "the cycle never published a focus; screen was:\n{}",
            screen(vt)
        );
        tui.pump(vt);
        tokio::time::sleep(POLL).await;
    }
}
