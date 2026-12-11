//! Bounded, owned RPC work. Only CAS conflicts rebase and retry; ambiguous
//! writes and terminal creation are never automatically replayed.
mod adoption;
mod edit;
mod guarded_layout;
mod keep;
mod rebase;
mod rpc;
mod rpc_actions;
pub mod session;
mod session_cancel;
mod session_dispatch;
mod session_fence;
mod session_launch;
mod session_ledger;
mod session_place;
mod session_rpc;
mod session_settle;
mod session_shared;

#[cfg(test)]
mod session_tests;
use crate::structure::Document;
pub use edit::{Change, Edit, tab_key};
use hc_proto::{terminal::RunParams, watch::OpenRpc};
use std::collections::{BTreeMap, BTreeSet};
use tokio::{sync::mpsc, task::JoinHandle};

#[derive(Clone)]
pub struct Creation {
    pub params: RunParams,
    pub edit: Edit,
    pub promotion: Option<Promotion>,
    /// Adoption written for a brand-new workspace: records its stable
    /// identity and chosen label. `None` for creates inside existing spaces.
    pub space_adoption: Option<crate::structure::Adoption>,
    pub order: Vec<String>,
    /// A pane-command request. Zero retains the legacy persisted zoom;
    /// nonzero identifies the initiating client's transient overlay.
    pub command_pane: Option<u64>,
}

#[derive(Clone)]
pub struct Promotion {
    pub key: String,
    pub proposal: crate::structure::Adoption,
    pub members: Vec<Member>,
    /// Proposed tab-layout keys whose stored raw mapping belonged to a live
    /// terminal outside this batch at construction time. Agreement overwrites
    /// only while the stored mapping is still that exact raw value; every
    /// other concurrent or stored mapping keeps winning.
    pub stale_tabs: BTreeMap<String, String>,
}

impl Promotion {
    /// The proposed tab keys and stored raw values that were stale under the
    /// stored adoption at construction time: each raw tab is carried by a
    /// live terminal of the same machine outside `members`. Finished
    /// terminals, other machines and members of the current batch never make
    /// a key stale.
    pub(crate) fn stale_tabs(
        document: &Document,
        inventory: &hc_proto::inventory::Inventory,
        machine: Option<&str>,
        key: &str,
        proposal: &crate::structure::Adoption,
        members: &[Member],
    ) -> BTreeMap<String, String> {
        let Some(stored) = document.adoptions.get(key) else {
            return BTreeMap::new();
        };
        let members = members
            .iter()
            .map(|member| member.terminal.as_str())
            .collect::<BTreeSet<_>>();
        proposal
            .tabs
            .keys()
            .filter_map(|key| {
                let raw = stored.tabs.get(key)?;
                let stale = inventory.terminals().values().any(|terminal| {
                    terminal.state == "live"
                        && terminal.address.split_once('/').map(|(machine, _)| machine) == machine
                        && !members.contains(terminal.address.as_str())
                        && terminal.labels.get("herdr.tab") == Some(raw)
                });
                stale.then(|| (key.clone(), raw.clone()))
            })
            .collect()
    }
}

#[derive(Clone)]
pub struct Member {
    pub terminal: String,
    pub tab: String,
    pub labels: BTreeMap<String, String>,
}

pub enum Action {
    Edit(Edit),
    Create(Box<Creation>),
    /// Retire the exact stored `Reserved` attempt a caller read, comparing
    /// its identity and claimant inside the CAS. The original request id is
    /// kept, so a lost reply leaves one attempt to reconcile, never a retry.
    CancelSession(Box<session::SessionCancel>),
    /// Dispatch a reviewed placement at most once for this request.
    CreateSession {
        request: Box<session::SessionRequest>,
        placement: Option<Box<session::Placement>>,
        acknowledged: Vec<String>,
    },
    /// The same reviewed dispatch, entered through a shell shortcut.
    CreateShell {
        request: Box<session::SessionRequest>,
        placement: Option<Box<session::Placement>>,
        acknowledged: Vec<String>,
    },
    /// Settle a stored intent from the core's records. Never launches.
    ReconcileSession {
        identity: Box<session::Recoverable>,
    },
    /// Place an exact stored attempt without launching or changing labels.
    PlaceSession(Box<session::Recoverable>),
    /// Place a stored split with the exact anchor disclosed by recovery review.
    PlaceProvenSession {
        identity: Box<session::Recoverable>,
        proof: Box<session::PlacementProof>,
    },
    Close {
        terminals: Vec<(String, u64)>,
        memberships: BTreeMap<String, (String, String)>,
        fallback: BTreeMap<String, crate::structure::TabLayout>,
        next: Option<String>,
    },
    RenamePane {
        terminal: String,
        created_ms: u64,
        name: String,
    },
    /// Persist a workspace label in the owned document's adoptions. `key` is
    /// the workspace's pre-canonical layout key; the proposal preserves the
    /// space's stable identity and only the name fields are overwritten.
    RenameSpace {
        key: String,
        proposal: crate::structure::Adoption,
    },
    /// Machine management RPCs — no foreign document is touched. The
    /// reference TUI has no machine dialogs (parity.md).
    Machine(MachineOp),
    /// Agent-menu operations — hc-tui extensions (parity.md). Each
    /// verifies the terminal's incarnation (`created_ms`) before acting,
    /// like `Close`.
    SendLine {
        terminal: String,
        created_ms: u64,
        text: String,
    },
    Interrupt {
        terminal: String,
        created_ms: u64,
    },
    Keep {
        terminal: String,
        created_ms: u64,
    },
    /// herdr-app's park: drop the `herdr.space`/`herdr.tab` placement
    /// labels, then `terminal.keep keep=false`.
    Park {
        terminal: String,
        created_ms: u64,
    },
    Kill {
        terminal: String,
        created_ms: u64,
        /// Popup teardown can lose the race to the core's `rm` cleanup.
        allow_gone: bool,
    },
    /// `machine.exec` — the `type = "shell"` custom command. Fire and
    /// report; the line runs in that machine's shell.
    Exec {
        line: String,
        machine: Option<String>,
    },
    /// `terminal.run` for the floating popup — the terminal is labeled
    /// `hc-tui.popup` so the projection keeps it out of the sidebar.
    RunPopup {
        params: RunParams,
    },
    /// Peek keep-as-tab: label the terminal into a fresh tab of the space,
    /// CAS the layout, then `terminal.keep keep=true` — herdr-app's
    /// `terminal.keep` from the peek bar (Apache-2.0 semantics). With a
    /// `promotion` (a hidden worker kept into a folder space) the space's
    /// adoption is agreed first and the terminal is labelled with the agreed
    /// identity; see `keep::run`.
    PeekKeep {
        edit: Edit,
        terminal: String,
        created_ms: u64,
        labels: BTreeMap<String, String>,
        order: Vec<String>,
        promotion: Option<Box<Promotion>>,
    },
    /// Drop a dead terminal out of the layout: the `pane` command's
    /// overlay restore (reference `restore_overlay_after_exit`).
    Forget {
        terminal: String,
        created_ms: u64,
    },
    /// `terminal.put` — the R9 image-paste upload: write the image next
    /// to the terminal so the returned path can be pasted into it.
    /// `bytes` is the raw image; the incarnation check matches
    /// `Kill`/`SendLine`. `pieces` asks for the acknowledged
    /// `put_begin`/`put_chunk`/`put_finish` path, used when the core
    /// advertises `put_chunks` and the image crosses an SSH link.
    PutImage {
        terminal: String,
        created_ms: u64,
        name: String,
        bytes: Vec<u8>,
        pieces: bool,
    },
}

/// What a store request produced. `Written` carries the confirmed layout
/// version like before; `Ran` reports a created terminal's address and
/// its `created_ms` — the incarnation the owner-gone kill matches.
pub enum Outcome {
    Written(Box<Written>),
    Ran(String, u64),
    Done,
    /// A `terminal.put` landed: the terminal it wrote beside plus the
    /// path the core returned.
    Put {
        terminal: String,
        path: String,
    },
    /// A session launch, reconciliation or placement result.
    Session(Box<session::SessionResult>),
}

#[cfg(test)]
impl Outcome {
    /// Test shortcut for the common `Written` expectation.
    pub(crate) fn unwrap_written(self) -> Written {
        match self {
            Self::Written(written) => *written,
            _ => panic!("expected a Written outcome"),
        }
    }
}

pub enum MachineOp {
    Add { target: String },
    Connect { machine: String },
    Rename { machine: String, new_name: String },
    Remove { machine: String },
}

pub struct Request {
    pub core: String,
    pub action: Action,
}

pub struct Written {
    pub core: String,
    pub document: Document,
    pub version: u64,
    pub created: Option<CommandPaneReceipt>,
}

pub struct CommandPaneReceipt {
    pub seq: u64,
    pub terminal: String,
    pub created_ms: u64,
}

pub struct Store {
    send: mpsc::Sender<Request>,
    pub results: mpsc::Receiver<Result<Outcome, String>>,
    task: JoinHandle<()>,
}

/// The per-action deadline: `PutImage` pushes up to ~11 MB of base64
/// through the link, so it borrows the protocol call-timeout scale
/// (hc-proto's `CALL_TIMEOUT` = 120 s) instead of the interactive
/// default.
fn action_deadline(action: &Action) -> std::time::Duration {
    match action {
        Action::PutImage { .. } => std::time::Duration::from_secs(120),
        _ => std::time::Duration::from_secs(15),
    }
}

fn session_identity(action: &Action) -> Option<session::Recoverable> {
    match action {
        Action::CreateSession {
            request, placement, ..
        }
        | Action::CreateShell {
            request, placement, ..
        } => placement
            .as_deref()
            .map(|placement| session_ledger::record_for(request, placement.clone())),
        Action::ReconcileSession { identity }
        | Action::PlaceSession(identity)
        | Action::PlaceProvenSession { identity, .. } => Some((**identity).clone()),
        _ => None,
    }
}

impl Store {
    pub fn new(open: OpenRpc) -> Self {
        let (send, mut receive) = mpsc::channel::<Request>(16);
        let (result, results) = mpsc::channel(16);
        let task = tokio::spawn(async move {
            let mut client = None;
            while let Some(request) = receive.recv().await {
                let identity = session_identity(&request.action);
                let work = tokio::time::timeout(
                    action_deadline(&request.action),
                    rpc::run(&open, &mut client, request),
                )
                .await;
                let work = match work {
                    Ok(work) => work,
                    Err(_) => {
                        client = None;
                        let note =
                            "Action timed out; its outcome may be unknown. It was not replayed.";
                        match identity {
                            Some(identity) => Ok(session_rpc::outcome(
                                identity,
                                session::SessionStatus::Unknown(note.into()),
                                None,
                            )),
                            None => Err(note.into()),
                        }
                    }
                };
                if work.is_err() {
                    client = None;
                }
                if result.send(work).await.is_err() {
                    break;
                }
            }
        });
        Self {
            send,
            results,
            task,
        }
    }

    pub fn submit(&self, request: Request) -> Result<(), String> {
        self.send
            .try_send(request)
            .map_err(|_| "Actions are busy; try again after the pending action finishes".into())
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod action_tests;

#[cfg(test)]
mod machine_tests;

#[cfg(test)]
mod creation_tests;

#[cfg(test)]
mod rebase_tests;

#[cfg(test)]
mod keep_tests;
