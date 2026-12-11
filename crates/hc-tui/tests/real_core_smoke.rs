//! Opt-in real-core PTY smoke: the actual `hc-tui` binary hosted in a
//! PTY against the core at `HC_TUI_TEST_CORE`, in a `ScratchCore`-style
//! isolated session. Assertions read the emulated screen (`hc-vt`), so
//! they hold on any generation-1 core — fork and official alike.
//!
//! Ignored by default: `cargo test` never touches a real core. Run
//! explicitly with
//!
//! ```sh
//! HC_TUI_TEST_CORE=$(command -v hc) \
//!     cargo test -p hc-tui --test real_core_smoke -- --ignored --test-threads=1
//! ```
//!
//! Covers idle start, attach and input, pane switching, OSC 7501 status, and
//! detach. Separate scratch tests cover stock tab and split placement,
//! managed shell creation, and saved layout profiles.

#![cfg(unix)]

#[path = "../../hc-proto/tests/common/scratch.rs"]
mod scratch;

use scratch::ScratchCore;

use hc_proto::client::Client;
use hc_proto::endpoint::Endpoint;
use hc_proto::terminal::{ListParams, ReadParams, RunParams};
use hc_vt::Vt;

use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The session manager and the layout profiles each share this fixture's
/// scratch core, PTY host and helpers; each writes its own opt-in key file
/// and never touches the default key stream.
#[path = "real_core_smoke/session_manager.rs"]
mod session_manager;
#[path = "real_core_smoke/workspace_profiles.rs"]
mod workspace_profiles;

/// Geometry big enough for sidebar plus a usable pane.
const COLS: u16 = 120;
const ROWS: u16 = 34;
/// Finite bound on any single real-core step.
const DEADLINE: Duration = Duration::from_secs(20);
/// Read pump cadence while waiting on a screen predicate.
const POLL: Duration = Duration::from_millis(40);

/// The `hc-tui` binary under test — cargo exports it for this target.
fn tui_bin() -> &'static str {
    env!("CARGO_BIN_EXE_hc-tui")
}

/// The environment `hc-tui` sees: the scratch fixture's own, nothing
/// inherited — a real user session can never leak in.
fn tui_env(scratch: &ScratchCore) -> Vec<(String, String)> {
    let root = |dir: &str| scratch.root.join(dir).to_string_lossy().into_owned();
    let Endpoint::Local(local) = &scratch.endpoint else {
        panic!("scratch endpoint is always local");
    };
    vec![
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("LANG".into(), "C.UTF-8".into()),
        ("TERM".into(), "xterm-256color".into()),
        ("HOME".into(), root("home")),
        ("XDG_STATE_HOME".into(), root("state")),
        ("XDG_CONFIG_HOME".into(), root("config")),
        ("XDG_RUNTIME_DIR".into(), root("run")),
        ("HC_SESSION".into(), scratch.session.clone()),
        (
            "HC_SOCKET".into(),
            local.socket.to_string_lossy().into_owned(),
        ),
    ]
}

/// A pty pair at `cols`x`rows`: nonblocking master for the pump, slave
/// kept open so the final termios check still has a handle after the
/// child exits. `openpty` applies the size atomically on every Unix.
// Apple's openpty takes *mut winsize; the &mut is needed there and
// harmless on Linux where it coerces to *const.
#[allow(clippy::unnecessary_mut_passed)]
fn openpty(cols: u16, rows: u16) -> (OwnedFd, OwnedFd) {
    unsafe {
        let mut ws = libc::winsize {
            ws_col: cols,
            ws_row: rows,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let (mut master, mut slave) = (-1, -1);
        assert_eq!(
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            ),
            0,
            "openpty: {:?}",
            std::io::Error::last_os_error()
        );
        let flags = libc::fcntl(master, libc::F_GETFL);
        assert_eq!(
            libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK),
            0
        );
        (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
    }
}

/// `hc-tui` hosted in a PTY: own session, controlling terminal, the
/// slave's initial modes captured for the restore check.
struct Tui {
    master: OwnedFd,
    slave: OwnedFd,
    initial_modes: libc::termios,
    child: Child,
}

fn spawn_tui(scratch: &ScratchCore) -> Tui {
    let (master, slave) = openpty(COLS, ROWS);
    let mut initial_modes: libc::termios = unsafe { std::mem::zeroed() };
    unsafe {
        assert_eq!(libc::tcgetattr(slave.as_raw_fd(), &mut initial_modes), 0);
    }
    let sfd = slave.as_raw_fd();
    let dup = || unsafe { Stdio::from_raw_fd(libc::dup(sfd)) };
    let mut command = Command::new(tui_bin());
    command
        .env_clear()
        .envs(tui_env(scratch))
        .current_dir(&scratch.work)
        .stdin(dup())
        .stdout(dup())
        .stderr(dup());
    unsafe {
        command.pre_exec(move || {
            // New session + controlling tty, matching a terminal
            // launcher: login_tty is setsid + TIOCSCTTY + stdio dup on
            // every Unix (libc has no TIOCSCTTY name on Apple targets).
            if libc::login_tty(sfd) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command
        .spawn()
        .unwrap_or_else(|e| panic!("cannot spawn {}: {e}", tui_bin()));
    Tui {
        master,
        slave,
        initial_modes,
        child,
    }
}

impl Tui {
    /// Everything the child wrote since the last pump, fed to `vt`;
    /// replies the emulated terminal owes (queries, reports) go back.
    fn pump(&self, vt: &mut Vt) {
        let mut buf = [0u8; 65536];
        loop {
            let n =
                unsafe { libc::read(self.master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            vt.feed(&buf[..n as usize]);
        }
        let replies = vt.take_replies().unwrap_or_default();
        if !replies.is_empty() {
            unsafe {
                libc::write(
                    self.master.as_raw_fd(),
                    replies.as_ptr().cast(),
                    replies.len(),
                );
            }
        }
    }

    /// Keystrokes for the TUI: plain text types through; chords are the
    /// prefix (Ctrl+B = `\x02`) plus the bound key.
    fn type_keys(&self, keys: &[u8]) {
        let mut written = 0;
        while written < keys.len() {
            let n = unsafe {
                libc::write(
                    self.master.as_raw_fd(),
                    keys[written..].as_ptr().cast(),
                    keys.len() - written,
                )
            };
            assert!(n > 0, "pty write failed");
            written += n as usize;
        }
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// The whole emulated screen as text rows.
fn screen(vt: &Vt) -> String {
    let (cols, rows) = vt.size().expect("vt size");
    (0..rows)
        .map(|row| vt.screen_row_text(row.into(), cols).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Pump until `pred` holds on the screen — bounded, always.
async fn until_screen(tui: &Tui, vt: &mut Vt, pred: impl Fn(&Vt) -> bool, what: &str) {
    let deadline = Instant::now() + DEADLINE;
    loop {
        tui.pump(vt);
        if pred(vt) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}; screen was:\n{}",
            screen(vt)
        );
        tokio::time::sleep(POLL).await;
    }
}

async fn connect(scratch: &ScratchCore) -> Client {
    Client::connect(&scratch.endpoint, None::<&std::ffi::OsStr>)
        .await
        .expect("connect to scratch core")
}

/// `terminal.run` a named program under the scratch work directory —
/// one shared cwd keeps every agent in the same workspace and tab.
async fn run(scratch: &ScratchCore, client: &Client, name: &str, argv: Vec<String>) -> String {
    client
        .terminal_run(RunParams {
            argv,
            name: Some(name.into()),
            cwd: Some(scratch.work.to_string_lossy().into_owned()),
            labels: BTreeMap::from([("herdr.seen".into(), "0".into())]),
            ..RunParams::default()
        })
        .await
        .unwrap_or_else(|e| panic!("terminal.run {name}: {e}"))
        .terminal
        .address
}

/// A shell that reports `state` once over OSC 7501, draws its own readiness
/// marker, then stays and answers typed input.
fn reporter(state: &str, ready: &str) -> Vec<String> {
    vec![
        "sh".into(),
        "-c".into(),
        format!("printf '\\033]7501;state={state}\\033\\\\{ready}\\n'; exec sh"),
    ]
}

/// A raw identity without `/` — the shape a stored workspace, tab or order
/// key is spelled from (`project::layout_key`, `raw_id`).
fn raw_identity(scratch: &ScratchCore, kind: &str) -> String {
    let name = scratch
        .work
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    format!("{kind}:{}:{name}", name.len())
}

/// An owned-document key under the local machine's empty prefix, as
/// `project::layout_key(None, raw)` spells it: `0:/{raw}`.
fn doc_key(raw: &str) -> String {
    format!("0:/{raw}")
}

/// The anchor every stock tab/split creation starts from: one ordinary
/// `terminal.run` program, labelled with its own `herdr.space`/`herdr.tab`
/// pair and drawn in the tab the owned document stores for exactly that pair.
///
/// Stock creation reads the focused member's own labels and the tab's raw
/// identity out of the owned document (`app::creation`). A member that is
/// unlabelled, or whose `herdr.space`/`herdr.tab` disagree with the tab it is
/// drawn in, is a *promotion* — and a promotion agrees adoption labels first,
/// so keeping all three equal is what keeps the stock tab/split path eligible.
async fn labelled_anchor(scratch: &ScratchCore, client: &Client, name: &str) -> String {
    let space = raw_identity(scratch, "space");
    let tab = raw_identity(scratch, "tab");
    let run = client
        .terminal_run(RunParams {
            argv: reporter("idle", "stock_anchor_ready"),
            name: Some(name.to_owned()),
            cwd: Some(scratch.work.to_string_lossy().into_owned()),
            labels: BTreeMap::from([
                ("herdr.space".into(), space.clone()),
                ("herdr.tab".into(), tab.clone()),
                ("herdr.seen".into(), "0".into()),
            ]),
            ..RunParams::default()
        })
        .await
        .unwrap_or_else(|e| panic!("terminal.run {name}: {e}"))
        .terminal;
    // The reader folds `herdr.space`/`herdr.tab` into the same keys this
    // writes: `space:{len}:{raw}` then `{space}/tab:{len}:{raw}`.
    let space_id = format!("space:{}:{space}", space.len());
    let tab_id = format!("{space_id}/tab:{}:{tab}", tab.len());
    let workspace = doc_key(&space_id);
    let tab_key = doc_key(&tab_id);
    let stored = client
        .doc_get(hc_proto::doc::DocGetParams {
            name: "hc-tui".into(),
            on: None,
        })
        .await
        .expect("doc.get hc-tui");
    let mut document = hc_tui::structure::Document::decode(stored.value)
        .expect("the owned layout document decodes");
    document.tabs.insert(
        tab_key.clone(),
        hc_tui::structure::TabLayout {
            root: Some(hc_tui::structure::Tree::pane(run.address.clone())),
            focused: Some(run.address.clone()),
            ..hc_tui::structure::TabLayout::default()
        },
    );
    // `order` holds projected tab IDs before the machine prefix is added.
    document.order.insert(workspace, vec![tab_id]);
    client
        .doc_set(hc_proto::doc::DocSetParams {
            name: "hc-tui".into(),
            on: None,
            value: serde_json::to_value(&document).expect("the layout document serializes"),
            version: stored.version,
        })
        .await
        .expect("doc.set hc-tui");
    let anchor = client
        .terminal_get(hc_proto::terminal::TerminalParams {
            terminal: run.address.clone(),
            caller: None,
        })
        .await
        .expect("terminal.get anchor");
    assert_eq!(
        (
            anchor.labels.get("herdr.space").map(String::as_str),
            anchor.labels.get("herdr.tab").map(String::as_str),
        ),
        (Some(space.as_str()), Some(tab.as_str())),
        "the anchor is not explicitly labelled into its own space and tab: {anchor:?}"
    );
    run.address
}

/// `prefix+c` opens the name prompt, which Enter confirms; `prefix+v` splits.
/// Both shortcuts then use the guarded shell creation path.
const STOCK_ACTIONS: [(&str, &[u8]); 2] = [("new tab", b"\x02c\r"), ("split", b"\x02v")];

/// Stock shortcuts place exactly one managed shell in the reviewed workspace.
/// The pinned Core cannot fence interactive input or resize, so this smoke
/// checks placement and detach, not input into the created shell.
///
/// The capability barrier comes first: this fixture is only evidence while
/// the pinned core offers the stock path's own methods.
async fn stock_create_places_shell(keys: &[u8], action: &str) {
    let scratch = ScratchCore::spawn().await;
    let client = connect(&scratch).await;
    for required in [
        hc_proto::method::DOC_GET,
        hc_proto::method::DOC_SET,
        hc_proto::method::TERMINAL_RUN,
        hc_proto::method::TERMINAL_GET,
        hc_proto::method::TERMINAL_LIST,
    ] {
        assert!(
            client.capabilities().has_method(required),
            "{action}: the stock create needs {required}, so this fixture cannot prove the path"
        );
    }
    let anchor = labelled_anchor(&scratch, &client, "stock-anchor").await;
    let space = raw_identity(&scratch, "space");
    let tab = raw_identity(&scratch, "tab");
    let space_id = format!("space:{}:{space}", space.len());
    let tab_id = format!("{space_id}/tab:{}:{tab}", tab.len());
    let workspace = doc_key(&space_id);
    let anchor_tab = doc_key(&tab_id);

    let mut tui = spawn_tui(&scratch);
    let mut vt = Vt::new(COLS, ROWS, 4096);
    // Readiness is shell output, not just the anchor's label in the chrome.
    until_screen(
        &tui,
        &mut vt,
        |v| screen(v).contains("stock_anchor_ready"),
        "the labelled anchor",
    )
    .await;
    let before = records(&client).await;
    tui.type_keys(keys);
    until_screen(
        &tui,
        &mut vt,
        |v| screen(v).contains("Session ready"),
        "confirmed keyboard shell placement",
    )
    .await;
    let after = records(&client).await;
    assert_eq!(
        after.len(),
        before.len() + 1,
        "{action}: exactly one new record"
    );
    let created = after
        .iter()
        .find(|terminal| !before.iter().any(|old| old.address == terminal.address))
        .expect("the new terminal is present");
    assert_ne!(
        created.address, anchor,
        "{action} reused its own anchor as the created shell"
    );
    assert_eq!(
        (created.state.as_str(), created.created_ms > 0),
        ("live", true),
        "{action}'s created record is not a live program: {created:?}"
    );

    // The ready notice follows the acknowledged placement, not terminal.run.
    // Inspect the actual saved tree and order after the notice, never before.
    let document = layout_document(&client).await;
    let holders: Vec<_> = document
        .tabs
        .iter()
        .filter(|(_, layout)| {
            layout
                .root
                .as_ref()
                .is_some_and(|root| root.terminals().contains(&created.address))
        })
        .map(|(key, _)| key.clone())
        .collect();
    assert_eq!(
        holders.len(),
        1,
        "{action}: the created shell must be in exactly one tab; document: {document:?}"
    );
    let placed_tab = &holders[0];
    assert!(
        placed_tab.starts_with(&doc_key(&format!("space:{}:{space}", space.len()))),
        "{action}: the stock placement left the anchor's workspace ({placed_tab}); document: {document:?}"
    );
    let root = document.tabs[placed_tab]
        .root
        .as_ref()
        .expect("the placed root");
    let order = &document.order[&workspace];
    if action == "split" {
        assert_eq!(
            placed_tab, &anchor_tab,
            "the split must stay in the anchor tab"
        );
        assert_eq!(
            root.terminals(),
            [anchor.as_str(), created.address.as_str()]
        );
        assert_eq!(order, &[tab_id], "a split leaves the saved order alone");
    } else {
        assert_ne!(placed_tab, &anchor_tab);
        assert_eq!(root.terminals(), [created.address.as_str()]);
        assert_eq!(order.len(), 2, "a new tab adds exactly one order entry");
        assert_eq!(order[0], tab_id);
        assert_eq!(
            placed_tab,
            &doc_key(&order[1]),
            "the new order entry must identify the tab holding the new shell"
        );
    }
    assert!(
        document.focus.is_none() && document.active.is_empty(),
        "{action}: the stock placement published focus or an active tab; document: {document:?}"
    );

    // Shut the host down cleanly without sending anything to the created
    // shell: no typed marker, no attach claim.
    detach(&mut tui).await;
    let surviving = client
        .terminal_get(hc_proto::terminal::TerminalParams {
            terminal: created.address.clone(),
            caller: None,
        })
        .await
        .expect("terminal.get after detach");
    assert_eq!(
        (
            surviving.state.as_str(),
            surviving.created_ms,
            surviving.pid
        ),
        ("live", created.created_ms, created.pid),
        "{action}: detach did not leave the stock shell live on its own incarnation: {surviving:?}"
    );

    drop(client);
    drop(tui);
    scratch.finish().expect("scratch teardown");
}

/// A cwd-grouped anchor without explicit membership needs promotion. The
/// guarded shortcut refuses that before dispatch; the original pane remains.
async fn unlabelled_anchor_blocks_stock_create(keys: &[u8], action: &str) {
    let scratch = ScratchCore::spawn().await;
    let client = connect(&scratch).await;
    let anchor = client
        .terminal_run(RunParams {
            argv: reporter("idle", "unlabelled_anchor_ready"),
            name: Some("unlabelled-anchor".into()),
            cwd: Some(scratch.work.to_string_lossy().into_owned()),
            labels: BTreeMap::from([("herdr.seen".into(), "0".into())]),
            ..RunParams::default()
        })
        .await
        .unwrap_or_else(|e| panic!("terminal.run unlabelled-anchor: {e}"))
        .terminal;
    assert!(
        !anchor.labels.contains_key("herdr.space") && !anchor.labels.contains_key("herdr.tab"),
        "the unlabelled anchor must not carry a space or tab label: {anchor:?}"
    );
    let mut tui = spawn_tui(&scratch);
    let mut vt = Vt::new(COLS, ROWS, 4096);
    until_screen(
        &tui,
        &mut vt,
        |v| screen(v).contains("unlabelled_anchor_ready"),
        "the unlabelled anchor",
    )
    .await;
    let before = records(&client).await;
    tui.type_keys(keys);
    until_screen(
        &tui,
        &mut vt,
        |v| screen(v).contains("requires changing existing terminal ownership"),
        "the unlabelled anchor creation refusal",
    )
    .await;
    let after = records(&client).await;
    let identities = |terminals: &[hc_proto::terminal::Terminal]| {
        terminals
            .iter()
            .map(|t| (t.address.clone(), t.created_ms, t.pid))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        identities(&after),
        identities(&before),
        "{action} dispatched a shell"
    );
    let shown = screen(&vt);
    assert!(
        shown.contains("unlabelled-anchor"),
        "{action}: the refused anchor left the pane;\n{shown}"
    );
    detach(&mut tui).await;
    drop(client);
    drop(tui);
    scratch.finish().expect("scratch teardown");
}

#[tokio::test]
#[ignore = "needs HC_TUI_TEST_CORE: a real pinned herdr-core binary"]
async fn unlabelled_anchor_never_promotes_a_stock_create() {
    // The unlabelled anchor is the cwd-grouped promotion case: the stock
    // create must refuse it, and no second test may reuse it as a launch
    // point.
    for (action, keys) in STOCK_ACTIONS {
        unlabelled_anchor_blocks_stock_create(keys, action).await;
    }
}

#[tokio::test]
#[ignore = "needs HC_TUI_TEST_CORE: a real pinned herdr-core binary"]
async fn default_new_tab_places_a_shell() {
    stock_create_places_shell(b"\x02c\r", "new tab").await;
}

#[tokio::test]
#[ignore = "needs HC_TUI_TEST_CORE: a real pinned herdr-core binary"]
async fn default_split_places_a_shell() {
    stock_create_places_shell(b"\x02v", "split").await;
}

/// The owned layout document as Core holds it now — read through the core,
/// never the TUI's cached copy.
async fn layout_document(client: &Client) -> hc_tui::structure::Document {
    let stored = client
        .doc_get(hc_proto::doc::DocGetParams {
            name: "hc-tui".into(),
            on: None,
        })
        .await
        .expect("doc.get hc-tui");
    hc_tui::structure::Document::decode(stored.value).expect("the owned layout document decodes")
}

/// Every terminal record, finished ones included: a shell that existed even
/// briefly is not missed by the live-only default.
async fn records(client: &Client) -> Vec<hc_proto::terminal::Terminal> {
    let mut terminals = client
        .terminal_list(ListParams {
            all: true,
            ..ListParams::default()
        })
        .await
        .expect("terminal.list")
        .terminals;
    // The fixture's list order is not part of the contract; sort so an
    // equality below means "the same set", never the same order.
    terminals.sort_by(|a, b| a.address.cmp(&b.address));
    terminals
}

/// Live terminals carrying `label = value`.
async fn labelled(client: &Client, label: &str, value: &str) -> Vec<hc_proto::terminal::Terminal> {
    let mut terminals = client
        .terminal_list(ListParams {
            labels: BTreeMap::from([(label.to_owned(), value.to_owned())]),
            ..ListParams::default()
        })
        .await
        .expect("terminal.list")
        .terminals;
    terminals.sort_by(|a, b| a.address.cmp(&b.address));
    terminals
}

/// `prefix+q`, then wait for the child to exit and assert its modes came
/// back. Every detach in this suite goes through this one definition.
async fn detach(tui: &mut Tui) {
    tui.type_keys(b"\x02q"); // prefix+q
    let deadline = Instant::now() + DEADLINE;
    let status = loop {
        match tui.child.try_wait().expect("try_wait") {
            Some(status) => break status,
            None => {
                assert!(
                    Instant::now() < deadline,
                    "hc-tui did not exit after detach"
                );
                tokio::time::sleep(POLL).await;
            }
        }
    };
    assert!(status.success(), "hc-tui exited with {status}");
    let mut modes: libc::termios = unsafe { std::mem::zeroed() };
    unsafe {
        assert_eq!(libc::tcgetattr(tui.slave.as_raw_fd(), &mut modes), 0);
    }
    assert_eq!(
        (modes.c_lflag, modes.c_iflag, modes.c_oflag),
        (
            tui.initial_modes.c_lflag,
            tui.initial_modes.c_iflag,
            tui.initial_modes.c_oflag
        ),
        "terminal modes were not restored on detach"
    );
}

/// One read of `name`: its text and the core's own completeness flag.
async fn read_complete(client: &Client, name: &str) -> (String, bool) {
    let read = client
        .terminal_read(ReadParams {
            terminal: name.into(),
            lines: 50,
            caller: None,
        })
        .await
        .expect("terminal.read");
    (read.text, read.complete)
}

/// Send `keys` once after the caller has observed pane readiness and wait
/// for the shell's own completion: `needle`, then `trail` on the next line,
/// in program order, in exactly one of `names`, once each, in a read the core
/// reports complete. The command the caller builds must print both words from
/// separate arguments, so neither appears in the shell's echo of it.
///
/// The pump runs inside the wait, since the pane's output is the TUI's own
/// PTY traffic and stalls when it is not drained. Afterwards every name is
/// re-read once: still one occurrence in the holder and none in the others.
/// That second read is the extent of the absence claim - `terminal.read`
/// answers each terminal's current screen on demand, with no cross-terminal
/// ordering, so a write that reaches another terminal after it is not
/// excluded.
async fn type_until_read(
    tui: &Tui,
    vt: &mut Vt,
    client: &Client,
    names: &[&str],
    keys: &[u8],
    needle: &str,
    trail: &str,
) -> String {
    tui.type_keys(keys);
    let deadline = Instant::now() + DEADLINE;
    let only = loop {
        tui.pump(vt);
        let mut texts = Vec::with_capacity(names.len());
        for name in names {
            texts.push(read_complete(client, name).await);
        }
        let needles = texts
            .iter()
            .map(|(text, _)| text.matches(needle).count())
            .collect::<Vec<_>>();
        let trails = texts
            .iter()
            .map(|(text, _)| text.matches(trail).count())
            .collect::<Vec<_>>();
        let holders = (0..needles.len())
            .filter(|at| needles[*at] > 0)
            .collect::<Vec<_>>();
        let trail_holders = (0..trails.len())
            .filter(|at| trails[*at] > 0)
            .collect::<Vec<_>>();
        if let ([only], [trail_only]) = (holders.as_slice(), trail_holders.as_slice()) {
            assert_eq!(only, trail_only, "{needle:?} and {trail:?} disagree");
            assert!(
                texts[*only].1,
                "the reading of {} was not complete",
                names[*only]
            );
            assert_eq!(
                needles[*only], 1,
                "{needle:?} reached {} twice",
                names[*only]
            );
            assert_eq!(trails[*only], 1, "{trail:?} was written twice");
            let text = &texts[*only].0;
            assert!(
                text.find(needle)
                    .zip(text.find(trail))
                    .is_some_and(|(line, done)| line < done),
                "the completion word {trail:?} was not written after {needle:?}"
            );
            break *only;
        }
        assert!(
            Instant::now() < deadline,
            "typed marker {needle:?} never completed in exactly one of {names:?}; counts: {needles:?}"
        );
        tokio::time::sleep(POLL).await;
    };
    for (at, name) in names.iter().enumerate() {
        let (text, complete) = read_complete(client, name).await;
        assert!(complete, "the re-read of {name} was not complete");
        let expected = usize::from(at == only);
        assert_eq!(
            (text.matches(needle).count(), text.matches(trail).count()),
            (expected, expected),
            "{name} changed between the completion read and its re-read"
        );
    }
    names[only].to_owned()
}

#[tokio::test]
#[ignore = "needs HC_TUI_TEST_CORE: a real pinned herdr-core binary"]
async fn real_core_smoke() {
    let scratch = ScratchCore::spawn().await;
    let client = connect(&scratch).await;
    let mut tui = spawn_tui(&scratch);
    let mut vt = Vt::new(COLS, ROWS, 4096);

    // 1. No terminals: the UI still renders — chrome, not an error.
    until_screen(
        &tui,
        &mut vt,
        |v| screen(v).contains("agents"),
        "initial UI render",
    )
    .await;

    // 2. Both terminals have painted their own output, not just sidebar rows.
    let a = run(
        &scratch,
        &client,
        "smoke-a",
        reporter("idle", "smoke_a_ready"),
    )
    .await;
    let b = run(
        &scratch,
        &client,
        "smoke-b",
        reporter("idle", "smoke_b_ready"),
    )
    .await;
    let addresses = [a.as_str(), b.as_str()];
    until_screen(
        &tui,
        &mut vt,
        |v| {
            let s = screen(v);
            s.contains("smoke_a_ready") && s.contains("smoke_b_ready")
        },
        "both shells painted in the workspace",
    )
    .await;

    // 3. Type at the focused pane: the marker lands in one of the two
    // shells; `terminal.read` on each name tells which.
    let first = type_until_read(
        &tui,
        &mut vt,
        &client,
        &addresses,
        b"printf '%s%s\\n%s%s\\n' AAA 1 tail One\r",
        "AAA1",
        "tailOne",
    )
    .await;
    let second = if first == a { &b } else { &a };
    until_screen(
        &tui,
        &mut vt,
        |v| screen(v).contains("AAA1"),
        "echo in pane",
    )
    .await;

    // 4. Cycle panes: the next marker must land in the other shell.
    tui.type_keys(b"\x02\x09"); // prefix+tab
    let deadline = Instant::now() + DEADLINE;
    loop {
        tui.pump(&mut vt);
        if layout_document(&client).await.focus.as_deref() == Some(second.as_str()) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pane cycle did not publish focus"
        );
        tokio::time::sleep(POLL).await;
    }
    let landed = type_until_read(
        &tui,
        &mut vt,
        &client,
        &addresses,
        b"printf '%s%s\\n%s%s\\n' BBB 2 tail Two\r",
        "BBB2",
        "tailTwo",
    )
    .await;
    assert_eq!(
        &landed, second,
        "cycle did not move focus to the other pane"
    );

    // 5. OSC 7501: the report's `app` field surfaces as the sidebar
    // label — `display_agent` replaces `name` on either core.
    run(
        &scratch,
        &client,
        "smoke-osc",
        reporter("working:app=smokeapp", "smoke_osc_ready"),
    )
    .await;
    until_screen(
        &tui,
        &mut vt,
        |v| screen(v).contains("smokeapp"),
        "OSC 7501 status in the sidebar",
    )
    .await;

    // 6. Detach: clean exit, restored modes.
    detach(&mut tui).await;

    drop(client);
    drop(tui);
    scratch.finish().expect("scratch teardown");
}
