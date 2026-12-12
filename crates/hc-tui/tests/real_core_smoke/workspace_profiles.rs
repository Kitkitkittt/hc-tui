//! Workspace layout profiles on a real core: the documented opt-in keys, the
//! picker and the cycle action each saving one per-workspace preference
//! through the versioned document, the canonical manual tree kept underneath,
//! the drawn projection across one-, two- and three-pane tabs in two
//! workspaces, workspace isolation, and the preference plus focus surviving an
//! ordinary detach and relaunch.
//!
//! Opted in through the scratch XDG config (`herdr/config.toml`), exactly as
//! `docs/keys.md` documents it: `layout_profile_picker = "prefix+f6"`,
//! `previous_layout_profile = "alt+["`, `next_layout_profile = "alt+]"`, and
//! `next_workspace = "prefix+f8"`. The first three are unbound by default, and
//! the hop's own default is overridden here.
//!
//! **Seeded, not created in the TUI.** Every pane is a real `terminal.run`
//! shell, labelled with its own `herdr.space`/`herdr.tab` pair. Each shell
//! prints one short marker of its own and then stays for typed input. The
//! owned document is written once through a versioned `doc.set`: two
//! workspaces in a deliberate order, each with a one-, a two- and a
//! three-pane tab in that order, and a manual split inside every multi-pane
//! tab whose ratios are not the balanced ones. The initial focus is seeded.
//!
//! **What is evidence here.** A shell's own marker (`WP-…`) is the only
//! visibility oracle: each shell prints one distinct short marker and the
//! drawn set is compared exactly with the seeded addresses from the
//! `terminal.run` replies. The sidebar width is pinned in config (26, folded
//! to 4 by `prefix+b`), so the one-, two- and three-pane claims are made at a
//! deterministic surface. The fixture draws one-, two- and three-pane tabs
//! in every profile, with a narrow Grid collapse before folding the sidebar.
//! It also checks transient Zoom and workspace isolation. A profile change
//! preserves the rest of the document. Navigation preserves canonical roots,
//! tab order, and profiles, and settles each focus key by a fresh revision
//! and exact address. The workspace return leg restores its tab and focus.
//! After detach, the document and terminal incarnations stay unchanged.
//! The restored tab must draw the saved Dwindle, not the stored Classic tree:
//! its marker cells must put the companions about half a surface right of
//! the focused primary and stacked in member order, which the seeded 35%
//! Classic tree cannot do at either candidate sidebar width.
//!
//! **One off-screen row survives the swap, and `q` restores a real offset.**
//! The pre-detach probe prints a marker, enough filler rows to push it above
//! the 34-row pane, a completion word, then a few pad rows and the pane's
//! own label. The live viewport shows the completion and not the marker, and
//! that completion is sampled by a `terminal.read` the core reports complete.
//! Before detach the client's own copy-mode search finds that one marker at
//! the pane's content column, and `q` gives the live entry row back. The
//! relaunch keeps the shell; the restored pane is then scrolled exactly one
//! wheel notch (three rows, pinned in the fixture's config) so copy mode
//! enters on an exact non-bottom row, with the marker still off-screen. Its
//! search finds the same one marker, and `q` must give that non-bottom row and
//! column back before any further key - an unconditional reset to the bottom
//! would draw the word three rows higher. Only then is a further probe typed
//! at the same address; it completes once in a reading the core reports
//! complete at that one address. These claims are about the sampled marker
//! and the restored pane's own retained text - not a whole scrollback, and
//! not a global absence or duplicate check. The probe reprints the pane's own
//! seeded marker below its output so the restored tab's marker set stays
//! exact after filler scrolled the original banner away.

use super::*;

use std::collections::BTreeMap;

use hc_proto::doc::{DocGetParams, DocSetParams};
use hc_proto::method;
use hc_tui::layout::LayoutProfile;
use hc_tui::structure::{Document, TabLayout, Tree};

/// The documented opt-in bindings, written under the fixture's own XDG root.
const CONFIG: &str = "[ui]\n\
transient_zoom = true\n\
sidebar_width = 26\n\
mouse_scroll_lines = 3\n\
[keys]\n\
layout_profile_picker = \"prefix+f6\"\n\
previous_layout_profile = \"alt+[\"\n\
next_layout_profile = \"alt+]\"\n\
next_workspace = \"prefix+f8\"\n";
/// The picker's title and its four drawn rows.
const PICKER: &str = "Workspace layout";
const PROFILE_ROWS: [(&str, LayoutProfile); 4] = [
    ("Classic  ·  manual splits", LayoutProfile::Classic),
    ("Minimal  ·  focused terminal", LayoutProfile::Minimal),
    ("Grid     ·  equal tiles", LayoutProfile::Grid),
    ("Dwindle  ·  primary and companions", LayoutProfile::Dwindle),
];
/// The documented Alt chords as kitty CSI-u (the encoding the committed
/// fixture already used): ESC+[ and ESC+] introduce control sequences, so
/// `alt+[` starts a sequence and needs CSI 91;3u.
const NEXT: &[u8] = b"\x1b[93;3u";
const PREVIOUS: &[u8] = b"\x1b[91;3u";
/// `prefix+f6` opens the picker (`\x1b[17~` is F6 in the legacy encoding).
const OPEN_PICKER: &[u8] = b"\x02\x1b[17~";
/// `prefix+f8` (`\x1b[19~`) hops to the next workspace.
const NEXT_WORKSPACE: &[u8] = b"\x02\x1b[19~";
/// `prefix+b` folds the stock 26-column sidebar to its 4-column strip.
const SIDEBAR: &[u8] = b"\x02b";
/// The stock 26-column sidebar and its 4-column `Compact` fold. Both are
/// candidate widths for a relaunch: `prefix+b` persists the fold.
const STOCK_SIDEBAR: u16 = 26;
const SIDEBAR_COLLAPSED: u16 = 4;
/// `prefix+[` opens copy mode, which can scroll and search the pane's own
/// scrollback; `q` leaves it and restores the live offset.
const COPY_MODE: &[u8] = b"\x02[";
/// Output rows between the marker and the completion word: more than the
/// 34-row surface's pane shows, so the marker stays above the live viewport
/// even after one wheel notch, and few enough that both sampled rows stay
/// inside the core's 50-line read window with the command's own echo.
const FILLER_ROWS: usize = 33;
/// Rows printed after the completion word, before the reprinted banner and
/// the prompt. They hold the completion word six rows above the pane's last
/// row, so one notch up leaves it three rows above the bottom - still drawn,
/// and never on the bottom row itself.
const PAD_ROWS: usize = 4;
/// The probe sets this prompt without spelling it contiguously in its echo.
const PROBE_PROMPT: &str = "wp-ready>";
/// Rows one wheel notch moves the view: the client's own route, pinned to
/// three rows by `mouse_scroll_lines` in the fixture's config, so the settled
/// entry row is an exact expectation and not any intermediate paint.
const WHEEL_ROWS: u16 = 3;
/// `prefix+tab` cycles to the next pane in stored member order.
const CYCLE_NEXT: &[u8] = b"\x02\x09";
/// `prefix+z` toggles the transient zoom overlay.
const ZOOM: &[u8] = b"\x02z";
/// The doc name the app's owned layout lives under.
const LAYOUT_DOC: &str = "hc-tui";
/// Two seeded workspaces; each holds a one-, a two- and a three-pane tab in
/// this explicit order, each member with its own short marker.
const SPACES: [(&str, [&str; 6]); 2] = [
    ("wp-alpha", ["A1", "A2", "A3", "A4", "A5", "A6"]),
    ("wp-beta", ["B1", "B2", "B3", "B4", "B5", "B6"]),
];
const TABS: [(&str, usize); 3] = [("one", 1), ("two", 2), ("three", 3)];

/// A seeded workspace in its position in the document's order; the stock
/// `prefix+1..9` numbers its tabs.
struct Space {
    /// The document key the app stores the preference under.
    key: String,
    /// Per-tab `(tab key, members, canonical tree, markers)`: one-, two- and
    /// three-pane in this order.
    layouts: Vec<(String, Vec<String>, Tree, Vec<String>)>,
}

impl Space {
    fn members(&self, tab: usize) -> &[String] {
        &self.layouts[tab - 1].1
    }

    fn markers(&self, tab: usize) -> &[String] {
        &self.layouts[tab - 1].3
    }

    fn tabs(&self) -> Vec<String> {
        self.layouts.iter().map(|(tab, ..)| tab.clone()).collect()
    }
}

/// `0:/{raw}`, the machine-scoped key `project::layout_key` writes.
fn key(raw: &str) -> String {
    format!("0:/{raw}")
}

/// Seed one workspace: six shells in its three tabs, each labelled into that
/// exact workspace tab, each printing one distinct short marker of its own
/// (tab one-pane, tab two-pane, tab three-pane) and then staying for input.
async fn seed_space(
    scratch: &ScratchCore,
    client: &Client,
    space: &str,
    markers: [&str; 6],
) -> Space {
    let space_id = format!("space:{}:{space}", space.len());
    let short = space.replace("wp-", "");
    let mut layouts = Vec::new();
    let mut slot = 0;
    for (base, count) in TABS {
        let name = format!("{short}-{base}");
        let tab = format!("{space_id}/tab:{}:{name}", name.len());
        let mut members = Vec::new();
        let mut own = Vec::new();
        for pane in 0..count {
            let marker = markers[slot];
            slot += 1;
            let argv = vec![
                "sh".into(),
                "-c".into(),
                format!("printf '\nWP-%s\n' '{marker}'; exec sh"),
            ];
            let address = client
                .terminal_run(RunParams {
                    argv,
                    name: Some(format!("{space}-{base}-{pane}")),
                    cwd: Some(scratch.work.to_string_lossy().into_owned()),
                    labels: BTreeMap::from([
                        ("herdr.space".into(), space.into()),
                        ("herdr.tab".into(), name.clone()),
                    ]),
                    ..RunParams::default()
                })
                .await
                .unwrap_or_else(|e| panic!("terminal.run {space} {name}: {e}"))
                .terminal
                .address;
            members.push(address);
            own.push(marker.to_owned());
        }
        // Keep the manual widths distinct from Dwindle: 55% with two panes,
        // 35% with three, where the remaining two panes stack equally.
        let tree = match members.as_slice() {
            [only] => Tree::pane(only.clone()),
            [first, second] => Tree::split(
                Tree::pane(first.clone()),
                Tree::pane(second.clone()),
                false,
                0.55,
            ),
            [first, rest @ ..] => Tree::split(
                Tree::pane(first.clone()),
                rest.iter()
                    .cloned()
                    .map(Tree::pane)
                    .reduce(|a, b| Tree::split(a, b, true, 0.5))
                    .expect("a remaining member"),
                false,
                0.35,
            ),
            [] => unreachable!("every seeded tab has a member"),
        };
        layouts.push((tab, members, tree, own));
    }
    Space {
        key: key(&space_id),
        layouts,
    }
}

/// The explicit document: every seeded tab, in the seeded tab order.
fn document(spaces: &[Space]) -> Document {
    let mut document = Document::default();
    for space in spaces {
        for (tab, members, tree, _) in &space.layouts {
            document.tabs.insert(
                key(tab),
                TabLayout {
                    root: Some(tree.clone()),
                    focused: members.first().cloned(),
                    ..TabLayout::default()
                },
            );
        }
        document.order.insert(space.key.clone(), space.tabs());
    }
    document
}

/// The seeded shells' markers currently drawn, as a set (`WP-` included).
fn drawn(vt: &Vt, all: &[String]) -> Vec<String> {
    let text = screen(vt);
    all.iter()
        .filter(|marker| text.contains(&format!("WP-{marker}")))
        .cloned()
        .collect()
}

/// Pump until exactly `wanted` is on screen and nothing else of the seeded
/// set is; each wanted marker is drawn once.
async fn tokens(tui: &Tui, vt: &mut Vt, all: &[String], wanted: &[String], what: &str) {
    let mut want = wanted.to_vec();
    want.sort();
    until_screen(
        tui,
        vt,
        |v| {
            let mut shown = drawn(v, all);
            shown.sort();
            shown == want
                && want
                    .iter()
                    .all(|marker| screen(v).matches(&format!("WP-{marker}")).count() == 1)
        },
        what,
    )
    .await;
}

/// A fresh focus publication for a navigation step: the document's
/// `focus_revision` must advance past `base` and land on one of `allowed`,
/// the members the step may legitimately pick. Returns the settled document.
async fn focus_barrier(
    tui: &Tui,
    vt: &mut Vt,
    client: &Client,
    base: u64,
    allowed: &[String],
) -> Document {
    let deadline = Instant::now() + DEADLINE;
    loop {
        tui.pump(vt);
        let now = layout_document(client).await;
        if now.focus_revision > base && now.focus.as_ref().is_some_and(|id| allowed.contains(id)) {
            return now;
        }
        assert!(
            Instant::now() < deadline,
            "no fresh focus on a member of the arriving tab: {now:?}"
        );
        idle().await;
    }
}

/// Select `space`'s tab `tab` through the stock numbered key. A tab whose
/// stored focus already names one of its members is drawn without a key; the
/// active entry must then already be that tab, so the shortcut cannot hide a
/// stale document. Otherwise the key is sent and its fresh focus publication
/// is settled before the exact drawn markers are read: the whole tab, except
/// under Minimal, where only the focused pane is drawn.
async fn tab(
    tui: &Tui,
    vt: &mut Vt,
    client: &Client,
    all: &[String],
    space: &Space,
    tab: usize,
) -> Document {
    let before = layout_document(client).await;
    let after = if before
        .focus
        .as_ref()
        .is_some_and(|id| space.members(tab).contains(id))
    {
        before
    } else {
        tui.type_keys(format!("\x02{tab}").as_bytes());
        focus_barrier(tui, vt, client, before.focus_revision, space.members(tab)).await
    };
    assert_eq!(
        after.active.get(&space.key),
        Some(&key(&space.tabs()[tab - 1]))
    );
    let focus = after
        .focus
        .as_deref()
        .expect("the tab has published its focus");
    let single = [marker_of(space, tab, focus)];
    let wanted = if after.profiles.get(&space.key) == Some(&LayoutProfile::Minimal) {
        single.as_slice()
    } else {
        space.markers(tab)
    };
    tokens(tui, vt, all, wanted, "the tab switch").await;
    after
}

/// Open the picker and read its saved mark: `*` on exactly one row, the one
/// the client believes is saved.
async fn marked(tui: &Tui, vt: &mut Vt, saved: LayoutProfile) {
    tui.type_keys(OPEN_PICKER);
    until_screen(
        tui,
        vt,
        |v| {
            let text = screen(v);
            text.contains(PICKER)
                && PROFILE_ROWS.iter().all(|(label, _)| text.contains(label))
                && text.contains(&format!("* {}", row(saved)))
        },
        "the picker marked on the saved profile",
    )
    .await;
}

/// The picker's drawn label for `profile`.
fn row(profile: LayoutProfile) -> &'static str {
    PROFILE_ROWS
        .iter()
        .find(|(_, candidate)| *candidate == profile)
        .map(|(label, _)| *label)
        .expect("every profile has a drawn row")
}

/// How many rows separate `from` and `to` in the drawn list order.
fn steps(from: LayoutProfile, to: LayoutProfile) -> usize {
    let at = |profile: LayoutProfile| {
        LayoutProfile::ALL
            .iter()
            .position(|candidate| *candidate == profile)
            .expect("a listed profile")
    };
    (at(from) + LayoutProfile::ALL.len() - at(to)) % LayoutProfile::ALL.len()
}

/// Choose `to` in an already open picker that was opened on `from`, one key
/// per row, and confirm with Enter.
async fn choose(tui: &Tui, vt: &mut Vt, from: LayoutProfile, to: LayoutProfile) {
    for _ in 0..steps(from, to) {
        tui.type_keys(b"k");
    }
    tui.type_keys(b"\r");
    until_screen(
        tui,
        vt,
        |v| !screen(v).contains(PICKER),
        "the picker closing",
    )
    .await;
}

/// Light sleep between bounded document reads or screen pumps.
async fn idle() {
    tokio::time::sleep(POLL).await;
}

/// Wait until `space`'s preference is `wanted`; then assert, on the same
/// read, that no other part of the document or profile map changed.
async fn saved(client: &Client, space: &Space, wanted: Option<LayoutProfile>, before: &Document) {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let now = layout_document(client).await;
        if now.profiles.get(&space.key).copied() == wanted {
            let mut expected = before.clone();
            if let Some(profile) = wanted {
                expected.profiles.insert(space.key.clone(), profile);
            } else {
                expected.profiles.remove(&space.key);
            }
            assert_eq!(now, expected, "saving {wanted:?} changed unrelated state");
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the preference never became {wanted:?}: {:?}",
            now.profiles.get(&space.key)
        );
        idle().await;
    }
}

/// Wait, bounded, for a fresh focus revision whose `focus` is `wanted`.
async fn focus_published(tui: &Tui, vt: &mut Vt, client: &Client, base: u64, wanted: &str) {
    let deadline = Instant::now() + DEADLINE;
    loop {
        tui.pump(vt);
        let now = layout_document(client).await;
        if now.focus_revision > base && now.focus.as_deref() == Some(wanted) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "focus never moved to {wanted}; document: {now:?}"
        );
        idle().await;
    }
}

/// Addresses, `created_ms` and pids of every live seeded shell.
async fn shells(client: &Client) -> BTreeMap<String, (u64, u32)> {
    let mut all = BTreeMap::new();
    for terminal in client
        .terminal_list(ListParams {
            all: true,
            ..ListParams::default()
        })
        .await
        .expect("terminal.list")
        .terminals
    {
        all.insert(
            terminal.address,
            (
                terminal.created_ms,
                terminal.pid.expect("a live seeded shell has a pid"),
            ),
        );
    }
    all
}

/// The `(column, row)` where `marker`'s `WP-` label starts on the frame.
fn marker_cell(vt: &Vt, marker: &str) -> Option<(u16, u16)> {
    let needle = format!("WP-{marker}");
    let (_, rows) = vt.size().ok()?;
    (0..rows).find_map(|row| {
        let text = vt.screen_row_text(u32::from(row), COLS).ok()?;
        text.find(&needle).map(|at| {
            (
                unicode_width::UnicodeWidthStr::width(&text[..at]) as u16,
                row,
            )
        })
    })
}

/// Dwindle places the focused marker at left and the two remaining markers
/// in canonical order down the right half. The seeded 35% Classic split
/// cannot produce that spacing at either sidebar width.
fn draws_dwindle(vt: &Vt, space: &Space, primary: &str) -> bool {
    let Some((left, _)) = marker_cell(vt, &marker_of(space, 3, primary)) else {
        return false;
    };
    let mut companions = space
        .members(3)
        .iter()
        .filter(|address| address.as_str() != primary)
        .map(|address| marker_cell(vt, &marker_of(space, 3, address)));
    let (Some(Some((right, top))), Some(Some((bottom_x, bottom)))) =
        (companions.next(), companions.next())
    else {
        return false;
    };
    right > left
        && right == bottom_x
        && top < bottom
        && [STOCK_SIDEBAR, SIDEBAR_COLLAPSED]
            .iter()
            .any(|sidebar| (right - left).abs_diff((COLS - sidebar) / 2) <= 4)
}

/// One pane viewport, as the cell its completion word starts in. Two views
/// that differ only by `col` are the same row: the probe's own content
/// column is fixed, so a scrolled view must keep it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Viewport {
    row: u16,
    col: u16,
}

impl Viewport {
    /// The settled live viewport: prompt and completion word drawn, the
    /// off-screen marker not. The prompt prevents taking the measurement
    /// while the trailing rows are still being painted.
    async fn live(tui: &Tui, vt: &mut Vt, needle: &str, what: &str) -> Viewport {
        until_screen(
            tui,
            vt,
            |v| {
                let text = screen(v);
                text.contains(PROBE_PROMPT) && text.contains("tailMark") && !text.contains(needle)
            },
            what,
        )
        .await;
        Viewport {
            row: drawn_row(vt, "tailMark").expect("the completion word is drawn"),
            col: drawn_column(vt, "tailMark").expect("the completion word is drawn"),
        }
    }

    /// Exactly one wheel notch up over the focused pane's text: the client's
    /// own mouse route, `WHEEL_ROWS` rows. The completion word must then be
    /// drawn exactly that far lower (scrolling back pushes content down) in
    /// the same column, with the marker still off-screen - one settled
    /// non-bottom entry viewport, no intermediate paint.
    async fn wheeled(tui: &Tui, vt: &mut Vt, needle: &str, live: Viewport, what: &str) -> Viewport {
        // One cell inside the pane's first content column, at the row the
        // word was drawn at live, is text (not a border, scrollbar or the
        // mode bar) in the focused pane.
        let cell = format!("\x1b[<64;{};{}M", live.col + 1, live.row + 1);
        tui.type_keys(cell.as_bytes());
        let settled = Viewport {
            row: live.row + WHEEL_ROWS,
            col: live.col,
        };
        until_screen(
            tui,
            vt,
            |v| {
                !screen(v).contains(needle)
                    && drawn_row(v, "tailMark") == Some(settled.row)
                    && drawn_column(v, "tailMark") == Some(settled.col)
            },
            what,
        )
        .await;
        settled
    }

    /// `q` must give back `view` immediately: copy mode's own entry offset.
    /// At a non-bottom view an unconditional reset to the bottom would draw
    /// the word at another row (or show the marker), so this is what tells
    /// the restore apart. Nothing is typed at the pane between `q` and the
    /// check.
    async fn restored(self, tui: &Tui, vt: &mut Vt, needle: &str, what: &str) {
        until_screen(
            tui,
            vt,
            |v| {
                let text = screen(v);
                !text.contains(" COPY ")
                    && text.contains("tailMark")
                    && !text.contains(needle)
                    && drawn_row(v, "tailMark") == Some(self.row)
                    && drawn_column(v, "tailMark") == Some(self.col)
            },
            what,
        )
        .await;
    }
}

/// The display column where `needle` starts on the first drawn row that
/// holds it, or `None` when no row does.
fn drawn_column(vt: &Vt, needle: &str) -> Option<u16> {
    let (_, rows) = vt.size().ok()?;
    (0..rows).find_map(|row| {
        let text = vt.screen_row_text(u32::from(row), COLS).ok()?;
        text.find(needle)
            .map(|at| unicode_width::UnicodeWidthStr::width(&text[..at]) as u16)
    })
}

/// The screen row holding `needle`, if it is drawn.
fn drawn_row(vt: &Vt, needle: &str) -> Option<u16> {
    let (_, rows) = vt.size().ok()?;
    (0..rows).find(|row| {
        vt.screen_row_text(u32::from(*row), COLS)
            .is_ok_and(|text| text.contains(needle))
    })
}

/// Find `needle` through the client's own copy-mode search (the pane's
/// retained text, not the live viewport) and prove that one match is drawn at
/// `column`. The mode bar's `1/1` is the client's own count for the pane it
/// searched; it is not a document-wide absence claim. `q` leaves copy mode.
async fn searched_scrollback(tui: &Tui, vt: &mut Vt, needle: &str, column: u16, what: &str) {
    tui.type_keys(COPY_MODE);
    until_screen(
        tui,
        vt,
        |v| screen(v).contains(" COPY "),
        "copy mode over the focused pane",
    )
    .await;
    tui.type_keys(b"/");
    tui.type_keys(needle.as_bytes());
    tui.type_keys(b"\r");
    until_screen(
        tui,
        vt,
        |v| {
            let text = screen(v);
            text.contains(" 1/1")
                && text.matches(needle).count() == 1
                && drawn_column(v, needle) == Some(column)
        },
        what,
    )
    .await;
    tui.type_keys(b"q");
    until_screen(
        tui,
        vt,
        |v| !screen(v).contains(" COPY "),
        "copy mode left again",
    )
    .await;
}

/// Every tab's canonical root, keyed by tab, for navigation comparisons that
/// must ignore deliberate focus-field writes.
fn layout_roots(document: &Document) -> BTreeMap<String, Option<Tree>> {
    document
        .tabs
        .iter()
        .map(|(tab, layout)| (tab.clone(), layout.root.clone()))
        .collect()
}

/// `address`'s own marker in `space`'s tab `tab`.
fn marker_of(space: &Space, tab: usize, address: &str) -> String {
    let at = space
        .members(tab)
        .iter()
        .position(|member| member == address)
        .expect("the address is a member of the tab");
    space.markers(tab)[at].clone()
}

/// The next member in the canonical cycle: `current`'s successor in the
/// tab's stored member order, the exact `prefix+tab` target.
fn cycle_next(tree: &Tree, current: &str) -> String {
    let members = tree.terminals();
    let at = members
        .iter()
        .position(|member| member == current)
        .expect("the focus is a member of the tab");
    members[(at + 1) % members.len()].clone()
}

#[tokio::test]
#[ignore = "needs HC_TUI_TEST_CORE: a real pinned herdr-core binary"]
async fn saved_profiles_project_and_restore() {
    let scratch = ScratchCore::spawn().await;
    write_config(&scratch);
    let client = connect(&scratch).await;
    for required in [method::TERMINAL_RUN, method::DOC_GET, method::DOC_SET] {
        assert!(
            client.capabilities().has_method(required),
            "the pinned core must offer {required}"
        );
    }

    // Seed tab 1 of alpha as the initial active tab and published focus.
    let mut spaces = Vec::new();
    let mut all = Vec::new();
    for (space, markers) in SPACES {
        let seeded = seed_space(&scratch, &client, space, markers).await;
        for (.., own) in &seeded.layouts {
            all.extend(own.iter().cloned());
        }
        spaces.push(seeded);
    }
    let (alpha, beta) = (&spaces[0], &spaces[1]);
    let mut seed = document(&spaces);
    let opener = alpha.members(1)[0].clone();
    seed.active.insert(alpha.key.clone(), key(&alpha.tabs()[0]));
    seed.publish_focus(opener.as_str());
    set_document(&client, &seed).await;
    let original = shells(&client).await;
    assert_eq!(
        original.len(),
        SPACES.len() * (1 + 2 + 3),
        "two workspaces of six distinct shells"
    );

    // The window opens on tab 1 of the explicit order with the stock
    // 26-column sidebar, so the pane surface is 94 columns: Classic draws the
    // manual tree at one, two and three panes.
    let mut tui = spawn_tui(&scratch);
    let mut vt = Vt::new(COLS, ROWS, 4096);
    // Nothing is sent before the seeded opener is both drawn and the
    // published focus.
    until_screen(
        &tui,
        &mut vt,
        |v| !drawn(v, &all).is_empty(),
        "the first drawn shell",
    )
    .await;
    let opened = focus_barrier(&tui, &mut vt, &client, 0, std::slice::from_ref(&opener)).await;
    assert_eq!(
        (opened.focus.as_deref(), opened.active.get(&alpha.key)),
        (Some(opener.as_str()), Some(&key(&alpha.tabs()[0]))),
        "the seeded opener is not the active tab and focus"
    );
    tokens(&tui, &mut vt, &all, alpha.markers(1), "the seeded opener").await;
    tab(&tui, &mut vt, &client, &all, alpha, 2).await;
    let classic = tab(&tui, &mut vt, &client, &all, alpha, 3).await;
    assert!(
        !draws_dwindle(&vt, alpha, classic.focus.as_deref().expect("Classic focus")),
        "the paint oracle must reject the drawn Classic control"
    );

    // Classic → Grid on that three-pane tab: three 31-column lanes are below
    // `MIN_TILE_WIDTH`, so the frame collapses to the focused pane alone.
    let before = layout_document(&client).await;
    marked(&tui, &mut vt, LayoutProfile::Classic).await;
    choose(&tui, &mut vt, LayoutProfile::Classic, LayoutProfile::Grid).await;
    saved(&client, alpha, Some(LayoutProfile::Grid), &before).await;
    let focused = layout_document(&client).await.tabs[&key(&alpha.tabs()[2])]
        .focused
        .clone()
        .expect("the seeded tab focus");
    tokens(
        &tui,
        &mut vt,
        &all,
        &[marker_of(alpha, 3, &focused)],
        "the collapsed Grid",
    )
    .await;

    // The stock sidebar is persisted geometry: folding it to the 4-column
    // strip widens the surface to 116 columns, and the same Grid recovers its
    // three lanes at 38 columns.
    tui.type_keys(SIDEBAR);
    tokens(&tui, &mut vt, &all, alpha.markers(3), "the recovered Grid").await;
    for tab_number in [1, 2, 3] {
        tab(&tui, &mut vt, &client, &all, alpha, tab_number).await;
    }

    // Grid → Classic: the entry is removed, not stored, and the drawn frame
    // is synced to that CAS before the next picker reads its mark.
    let before = layout_document(&client).await;
    marked(&tui, &mut vt, LayoutProfile::Grid).await;
    choose(&tui, &mut vt, LayoutProfile::Grid, LayoutProfile::Classic).await;
    saved(&client, alpha, None, &before).await;
    tokens(
        &tui,
        &mut vt,
        &all,
        alpha.markers(3),
        "Classic's three lanes",
    )
    .await;

    // Classic → Minimal: the focused member alone, then a focus move.
    let before = layout_document(&client).await;
    marked(&tui, &mut vt, LayoutProfile::Classic).await;
    choose(
        &tui,
        &mut vt,
        LayoutProfile::Classic,
        LayoutProfile::Minimal,
    )
    .await;
    saved(&client, alpha, Some(LayoutProfile::Minimal), &before).await;
    let focused = layout_document(&client).await.tabs[&key(&alpha.tabs()[2])]
        .focused
        .clone()
        .expect("the seeded tab focus");
    tokens(
        &tui,
        &mut vt,
        &all,
        &[marker_of(alpha, 3, &focused)],
        "Minimal's single pane",
    )
    .await;
    for tab_number in [1, 2, 3] {
        tab(&tui, &mut vt, &client, &all, alpha, tab_number).await;
    }
    let current = layout_document(&client).await;
    let base = current.focus_revision;
    let here = current.tabs[&key(&alpha.tabs()[2])]
        .root
        .clone()
        .expect("three-pane root");
    let next = cycle_next(&here, &focused);
    tui.type_keys(CYCLE_NEXT);
    focus_published(&tui, &mut vt, &client, base, &next).await;

    // The documented Alt chords cycle the preference one step each way.
    let before = layout_document(&client).await;
    tui.type_keys(NEXT);
    saved(&client, alpha, Some(LayoutProfile::Grid), &before).await;
    // Sync the drawn frame before the next cycle key: the chord reads the
    // client's own projection, which must have caught up with the CAS above.
    tokens(&tui, &mut vt, &all, alpha.markers(3), "Grid after alt-]").await;
    let before = layout_document(&client).await;
    tui.type_keys(PREVIOUS);
    saved(&client, alpha, Some(LayoutProfile::Minimal), &before).await;
    let focused = layout_document(&client).await.tabs[&key(&alpha.tabs()[2])]
        .focused
        .clone()
        .expect("the tab focus");
    tokens(
        &tui,
        &mut vt,
        &all,
        &[marker_of(alpha, 3, &focused)],
        "Minimal after alt-[",
    )
    .await;

    // Minimal → Dwindle through the picker: three regions again.
    let before = layout_document(&client).await;
    marked(&tui, &mut vt, LayoutProfile::Minimal).await;
    choose(
        &tui,
        &mut vt,
        LayoutProfile::Minimal,
        LayoutProfile::Dwindle,
    )
    .await;
    saved(&client, alpha, Some(LayoutProfile::Dwindle), &before).await;
    tokens(
        &tui,
        &mut vt,
        &all,
        alpha.markers(3),
        "Dwindle's companions",
    )
    .await;
    // ... and the drawn bands are Dwindle's, not the stored 35% tree's.
    let focused = layout_document(&client).await.tabs[&key(&alpha.tabs()[2])]
        .focused
        .clone()
        .expect("the Dwindle tab focus");
    until_screen(
        &tui,
        &mut vt,
        |v| draws_dwindle(v, alpha, &focused),
        "Dwindle's drawn bands for the saved focus",
    )
    .await;
    for tab_number in [1, 2, 3] {
        tab(&tui, &mut vt, &client, &all, alpha, tab_number).await;
    }

    // Transient zoom on the now-three-pane Dwindle: `[ui] transient_zoom =
    // true` makes `prefix+z` a client overlay, so the zoomed frame shows only
    // the focused pane, unzooming shows all three again, and the document is
    // identical on both sides.
    let settled = layout_document(&client).await;
    let focused = settled.tabs[&key(&alpha.tabs()[2])]
        .focused
        .clone()
        .expect("the Dwindle tab focus");
    tui.type_keys(ZOOM);
    tokens(
        &tui,
        &mut vt,
        &all,
        &[marker_of(alpha, 3, &focused)],
        "the zoom overlay",
    )
    .await;
    assert_eq!(
        layout_document(&client).await,
        settled,
        "a transient zoom wrote the layout document"
    );
    tui.type_keys(ZOOM);
    tokens(&tui, &mut vt, &all, alpha.markers(3), "unzoomed Dwindle").await;
    assert_eq!(
        layout_document(&client).await,
        settled,
        "unzooming wrote the layout document"
    );

    // A second exact cycle move (Dwindle's presented tree follows the same
    // canonical order), proven by the fresh revision; only `tab.focused`,
    // `tab.previous`, `focus` and `focus_revision` may move, so roots,
    // orders and profiles are compared.
    let hop_from = layout_document(&client).await;
    let base = hop_from.focus_revision;
    let current = hop_from
        .focus
        .clone()
        .expect("the previous cycle published a focus");
    let here = hop_from.tabs[&key(&alpha.tabs()[2])]
        .root
        .clone()
        .expect("three-pane root");
    let next = cycle_next(&here, &current);
    tui.type_keys(CYCLE_NEXT);
    focus_published(&tui, &mut vt, &client, base, &next).await;
    assert_eq!(
        layout_roots(&layout_document(&client).await),
        layout_roots(&hop_from),
        "a focus move rewrote a canonical tree"
    );

    // Isolation: beta opens from `workspace_terminal`, whose preferred pane
    // is the saved `focused` of beta's own active tab; alpha's stored state
    // is untouched. Only its own active tab and focus move on the hop.
    let at_hop = layout_document(&client).await;
    tui.type_keys(NEXT_WORKSPACE);
    let every_beta: Vec<String> = (1..=beta.tabs().len())
        .flat_map(|tab| beta.members(tab).to_vec())
        .collect();
    let hop = focus_barrier(&tui, &mut vt, &client, at_hop.focus_revision, &every_beta).await;
    // The arriving tab is whichever holds the fresh focus; the drawn frame
    // must be that tab and nothing else of beta.
    let at = (1..=beta.tabs().len())
        .find(|tab| {
            beta.members(*tab)
                .contains(hop.focus.as_ref().expect("the hop's focus"))
        })
        .expect("the hop focused a beta member");
    tokens(&tui, &mut vt, &all, beta.markers(at), "beta's arriving tab").await;
    assert_eq!(
        (&hop.profiles, &layout_roots(&hop)),
        (&at_hop.profiles, &layout_roots(&at_hop)),
        "the hop rewrote the stored layout"
    );
    assert_eq!(hop.order, at_hop.order);
    let beta_three = tab(&tui, &mut vt, &client, &all, beta, 3).await;
    assert_eq!(
        beta_three.active.get(&beta.key),
        Some(&key(&beta.tabs()[2])),
        "beta's active tab is not the one it was left on"
    );

    // The return leg restores alpha's own active tab: its active entry was
    // stored by the tab-3 switch and `workspace_terminal` reads it, so tab 3
    // is already drawn again and no numbered jump is sent.
    let at_return = layout_document(&client).await;
    tui.type_keys(NEXT_WORKSPACE);
    let returned = focus_barrier(
        &tui,
        &mut vt,
        &client,
        at_return.focus_revision,
        alpha.members(3),
    )
    .await;
    tokens(
        &tui,
        &mut vt,
        &all,
        alpha.markers(3),
        "alpha's active tab again",
    )
    .await;
    assert_eq!(
        at_hop.focus.as_ref(),
        returned.focus.as_ref(),
        "the return leg did not restore alpha's stored focus"
    );
    assert_eq!(
        at_hop.active.get(&alpha.key),
        returned.active.get(&alpha.key),
        "the return leg did not restore alpha's stored active tab"
    );

    // Detach from the three-pane tab, typed at the settled published focus.
    // The command is spelled in split tokens so the shell's *echo* of it never
    // contains the needle: only the program's own output can.
    let at_detach = layout_document(&client).await;
    let address = at_detach
        .focus
        .clone()
        .expect("a published focus in alpha's three-pane tab");
    assert!(alpha.members(3).contains(&address));
    let addresses: Vec<_> = original.keys().map(String::as_str).collect();
    // The probe prints its marker, then enough filler rows to push that one
    // row out of the 34-row pane, then the completion word. Each claim below
    // is about that single off-screen marker, and its completion is sampled
    // by a `terminal.read` the core reports complete - not about a whole
    // scrollback, and not a global claim that no copy exists anywhere.
    // The pane's own label is reprinted at the bottom so the seeded marker
    // set stays drawable after the filler scrolled the original banner away.
    let lead = marker_of(alpha, 3, &address);
    let probe = format!(
        "printf '%s%s\\n' before_ detach; \
         i=0; while [ $i -lt {FILLER_ROWS} ]; do printf 'fill %02d\\n' $i; i=$((i+1)); done; \
         printf '%s%s\\n' tail Mark; \
         i=0; while [ $i -lt {PAD_ROWS} ]; do printf 'pad %02d\\n' $i; i=$((i+1)); done; \
         printf '%s%s\\n' WP- {lead}; PS1='wp-''ready> '\r"
    );
    let before = type_until_read(
        &tui,
        &mut vt,
        &client,
        &addresses,
        probe.as_bytes(),
        "before_detach",
        "tailMark",
    )
    .await;
    assert_eq!(before, address, "the detach probe reached another shell");
    // Live viewport: the completion word is drawn and the row it scrolled
    // past is not. Copy mode enters here, so `q` must bring this row back.
    let view = Viewport::live(
        &tui,
        &mut vt,
        "before_detach",
        "the marker above the live viewport before detach",
    )
    .await;
    // The client's own scrollback route must still find the marker above it:
    // copy-mode search over the pane's retained text, the single match drawn
    // at the pane's own content column.
    searched_scrollback(
        &tui,
        &mut vt,
        "before_detach",
        view.col,
        "the marker in the scrollback before detach",
    )
    .await;
    view.restored(
        &tui,
        &mut vt,
        "before_detach",
        "the entry viewport restored after copy mode",
    )
    .await;
    detach(&mut tui).await;
    assert_eq!(
        shells(&client).await,
        original,
        "detach ended or replaced a shell"
    );

    // The relaunch must restore the detached tab and its saved Dwindle before
    // anything is typed at it. Three facts, all from the drawn frame:
    // 1. the exact marker set of alpha's three-pane tab is drawn, once each;
    // 2. the saved focus is the left-most member (Dwindle leads with the
    //    focused pane) and the document keeps the canonical Classic tree;
    // 3. the companions' paint starts half a surface away from the primary's,
    //    which the seeded Classic tree (a 35% first pane) cannot produce at
    //    either candidate sidebar width.
    let mut tui = spawn_tui(&scratch);
    let mut vt = Vt::new(COLS, ROWS, 4096);
    let settled = layout_document(&client).await;
    assert_eq!(
        (
            settled.profiles.get(&alpha.key),
            settled.order.get(&alpha.key),
            settled.active.get(&alpha.key),
            layout_roots(&settled),
        ),
        (
            Some(&LayoutProfile::Dwindle),
            at_detach.order.get(&alpha.key),
            at_detach.active.get(&alpha.key),
            layout_roots(&at_detach),
        ),
        "the relaunch lost the saved preference, order, active tab or a tree"
    );
    assert_eq!(settled.focus.as_deref(), Some(address.as_str()));
    tokens(
        &tui,
        &mut vt,
        &all,
        alpha.markers(3),
        "the restored three-pane Dwindle",
    )
    .await;
    until_screen(
        &tui,
        &mut vt,
        |v| draws_dwindle(v, alpha, &address),
        "Dwindle's drawn geometry at the restored focus",
    )
    .await;
    // The pre-detach marker sits above the live viewport; the probe's pad rows
    // hold the completion word six rows above the pane's last row. One wheel
    // notch up - the client's own mouse route - puts copy mode's entry on an
    // exact non-bottom row: three rows lower, same column, marker still
    // off-screen. Its search then finds exactly the one marker, and `q` must
    // give that row back; a reset to the bottom would draw the word three
    // rows higher.
    let live = Viewport::live(
        &tui,
        &mut vt,
        "before_detach",
        "the restored pane's live viewport, marker still above it",
    )
    .await;
    let view = Viewport::wheeled(
        &tui,
        &mut vt,
        "before_detach",
        live,
        "the restored pane scrolled partway back by the wheel",
    )
    .await;
    searched_scrollback(
        &tui,
        &mut vt,
        "before_detach",
        view.col,
        "the pre-detach marker in the restored pane's scrollback",
    )
    .await;
    view.restored(
        &tui,
        &mut vt,
        "before_detach",
        "the restored pane's entry viewport after copy mode",
    )
    .await;
    assert_eq!(
        shells(&client).await,
        original,
        "the relaunch replaced a shell"
    );

    // Only now, after `q` gave the restored viewport back, is a further probe
    // typed at the same address. It completes once and its sampled reading,
    // which the core reports complete, names exactly this one member: the
    // relaunched client still sends input to the same shell.
    let after = type_until_read(
        &tui,
        &mut vt,
        &client,
        &addresses,
        b"printf '%s%s\\n%s%s\\n' after_ relaunch tale Mark\r",
        "after_relaunch",
        "taleMark",
    )
    .await;
    assert_eq!(after, address, "the relaunch reached another shell");
    assert_eq!(
        layout_document(&client).await,
        at_detach,
        "the relaunch's probe changed the layout document"
    );
    detach(&mut tui).await;
    let _ = client.close().await;
    scratch.finish().expect("scratch teardown");
}

/// Write the opt-in keys under the scratch XDG config.
fn write_config(scratch: &ScratchCore) {
    let dir = scratch.root.join("config").join("herdr");
    std::fs::create_dir_all(&dir).expect("scratch config dir");
    std::fs::write(dir.join("config.toml"), CONFIG).expect("scratch config");
}

/// Write the seeded document once, through a versioned CAS `doc.set`.
async fn set_document(client: &Client, document: &Document) {
    let stored = client
        .doc_get(DocGetParams {
            name: LAYOUT_DOC.into(),
            on: None,
        })
        .await
        .expect("doc.get hc-tui");
    client
        .doc_set(DocSetParams {
            name: LAYOUT_DOC.into(),
            on: None,
            value: serde_json::to_value(document).expect("the layout document serializes"),
            version: stored.version,
        })
        .await
        .expect("doc.set hc-tui");
}
