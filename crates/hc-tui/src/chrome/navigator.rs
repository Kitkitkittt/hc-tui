// Derived from herdr src/client/shell/aggregate_navigation.rs and
// src/client/shell/state.rs (Apache-2.0).
//! The navigator ("Go to") overlay's model: endpoint-qualified rows built
//! from every endpoint snapshot, the query/filter matching, and the
//! selection rules. In the session manager it also composes the durable
//! attempt rows — unresolved reservations, created attempts and the bounded
//! placed history — each carrying only the action its stored stage proves.
//! Rendering lives in `navigator_render.rs`.

use std::collections::HashMap;

use unicode_segmentation::UnicodeSegmentation;

use super::snapshot::{ClientEndpointId, ClientEndpointStatus, ClientShellEndpoint};
use super::status::AgentStatus;
use super::text::display_width;
use super::text_editor::TextEditor;
use crate::operations::session::{Finished, Placement, Recoverable, Route, SplitAnchor, Stage};

/// What the manager may offer for one stored attempt. Each variant names one
/// explicit, press-only action; a receipt offers none and never dispatches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecoveryOffer {
    /// A still-`Reserved`, unclaimed attempt: retire it (`x`), and its stored
    /// identity can be read back in place.
    Retire,
    /// A finished, never-dispatched attempt: read-only.
    Finished,
    /// A `Created` attempt with its reviewed placement: confirm that stored
    /// placement (`p`). It never creates, rewires or retargets.
    Place,
    /// Neither proven nor finished: settle from Core's own records (`s`).
    Settle,
    /// A `Placed` receipt: read-only, always.
    Receipt,
}

impl RecoveryOffer {
    /// The offer a stored record proves, without new information.
    pub(crate) fn of(attempt: &Recoverable) -> Self {
        match attempt.stage {
            Stage::Reserved if attempt.address.is_none() => Self::Retire,
            Stage::NotDispatched => Self::Finished,
            Stage::Placed => Self::Receipt,
            Stage::Created
                if attempt.address.is_some()
                    && attempt
                        .placement()
                        .is_some_and(|placement| placement.receipt.is_none()) =>
            {
                Self::Place
            }
            _ => Self::Settle,
        }
    }

    /// The single key that performs the action, press-only. A read-only row
    /// has none.
    pub(crate) fn key(self) -> Option<char> {
        match self {
            Self::Retire => Some('x'),
            Self::Place => Some('p'),
            Self::Settle => Some('s'),
            Self::Finished | Self::Receipt => None,
        }
    }

    /// The action's name, in words, for the row detail and its notice.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Retire => "retire without launching",
            Self::Finished => "not dispatched",
            Self::Place => "confirm stored placement",
            Self::Settle => "reconcile from Core records",
            Self::Receipt => "read-only receipt",
        }
    }
}

/// One read-only card over the manager: a placed receipt, or the disclosed
/// review of a `Created` attempt whose stored placement a confirm would apply.
/// Both are display data: no field here can build an edit, a target or a
/// launch, and a confirm only re-reads the same stored record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReceiptView {
    /// The exact connected Core the stored record belongs to.
    pub(crate) core: String,
    pub(crate) request: String,
    pub(crate) address: String,
    pub(crate) created_ms: u64,
    pub(crate) pid: Option<u32>,
    /// The reviewed placement shape and its exact canonical destination.
    placement: String,
    pub(crate) space: Option<String>,
    pub(crate) tab: Option<String>,
    pub(crate) version: Option<u64>,
    /// Only a split review carries the exact watched anchor it disclosed.
    pub(crate) anchor: Option<SplitAnchor>,
    /// `Some` for a placement confirm: the card states that `y` applies
    /// exactly this stored placement and `Esc` sends nothing.
    pub(crate) confirm_place: bool,
    /// The finished disposition the stored record proves, when it is
    /// finished. A retirement is displayed from this, never inferred.
    pub(crate) disposition: Option<Finished>,
}

impl ReceiptView {
    /// From a stored `Placed` row. Its version is shown only when the
    /// receipt agrees with the row's terminal identity. A `NotDispatched`
    /// record is shown as exactly that: it names no terminal, so it can never
    /// read as a placed, live or attachable one.
    pub(crate) fn of(record: &Recoverable) -> Self {
        Self::from_record(record, None, false)
    }

    /// The confirm card for a `Created` attempt: the same exact stored
    /// identity and placement, disclosed before any placement CAS is taken.
    ///
    /// The card's terminal facts are the record's own created terminal, never
    /// the anchor's: `y` applies exactly that stored attempt, and the split
    /// anchor it would be placed against is disclosed separately.
    pub(crate) fn confirm_placement(record: &Recoverable, anchor: Option<SplitAnchor>) -> Self {
        Self::from_record(record, anchor, true)
    }

    fn from_record(record: &Recoverable, anchor: Option<SplitAnchor>, confirm_place: bool) -> Self {
        let disposition = Finished::of(record);
        // A retirement is the one record whose terminal must never be shown:
        // it names none, and stale facts on it would read as a placed one.
        let facts = record
            .facts()
            .filter(|_| disposition != Some(Finished::NotDispatched));
        // Only a placed row can be confirmed by a stored receipt, so any
        // other row never claims one.
        let version = if disposition == Some(Finished::Placed) {
            facts
                .as_ref()
                .and_then(|facts| record.confirmed_placement_version(facts))
        } else {
            None
        };
        let address = match (disposition, facts.as_ref()) {
            (_, Some(facts)) => facts.address.clone(),
            (Some(Finished::NotDispatched), None) => "no terminal · not dispatched".into(),
            _ => "no recorded address".into(),
        };
        // A retirement has no placement at all; an unresolved attempt keeps
        // its exact reviewed keys for a review, and a placed one its receipt.
        let reviewed = match disposition {
            Some(Finished::NotDispatched) => None,
            _ => record.placement(),
        };
        Self {
            core: record.core().to_owned(),
            request: record.request().to_owned(),
            address,
            created_ms: facts
                .as_ref()
                .map(|facts| facts.created_ms)
                .unwrap_or_default(),
            pid: facts.as_ref().and_then(|facts| facts.pid),
            placement: placement_label(reviewed),
            space: reviewed.map(|placement| placement.space.clone()),
            tab: reviewed.map(|placement| placement.tab.clone()),
            version,
            anchor,
            confirm_place,
            disposition,
        }
    }
}

fn placement_label(placement: Option<&Placement>) -> String {
    let Some(placement) = placement else {
        return "none recorded".into();
    };
    match (&placement.split, &placement.new_tab) {
        (Some(split), _) => format!(
            "{} split {}",
            if split.vertical {
                "vertical"
            } else {
                "horizontal"
            },
            split.target
        ),
        (_, Some(tab)) if tab.name.is_empty() => "new tab".into(),
        (_, Some(tab)) => format!("new tab {:?}", tab.name),
        _ => "no placement shape".into(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NavigatorFilter {
    Blocked,
    Working,
    Idle,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NavigatorTarget {
    Machine {
        endpoint_id: ClientEndpointId,
    },
    Workspace {
        endpoint_id: ClientEndpointId,
        workspace_id: String,
    },
    Pane {
        endpoint_id: ClientEndpointId,
        pane_id: String,
    },
    NewSession,
    RecoverSession {
        core: String,
        request: String,
    },
}

#[derive(Debug)]
pub(crate) struct NavigatorRow {
    pub(crate) depth: u8,
    pub(crate) label: String,
    pub(crate) meta: String,
    pub(crate) detail: String,
    pub(crate) agent: Option<String>,
    pub(crate) status: Option<AgentStatus>,
    pub(crate) stale: bool,
    pub(crate) current: bool,
    pub(crate) target: NavigatorTarget,
}

/// The reference `ClientNavigatorOverlay`.
#[derive(Debug, Default)]
pub(crate) struct NavigatorState {
    pub(crate) query: TextEditor,
    pub(crate) search_focused: bool,
    pub(crate) selected: Option<NavigatorTarget>,
    pub(crate) scroll: usize,
    pub(crate) filter: Option<NavigatorFilter>,
    pub(crate) session_manager: bool,
    /// The exact Core and local route this manager's attempts are scoped to;
    /// `None` when no stable Core identity is known, so nothing is listed.
    pub(crate) route: Option<(String, Route)>,
    /// Absent when the durable attempt ledger could not be read: unknown
    /// coverage, never an empty list.
    pub(crate) recovery: Option<Vec<crate::operations::session::Recoverable>>,
    /// True when the unresolved, placed and retirement reads all succeeded,
    /// so a confirm can prove its record is still listed rather than trusting
    /// a list a fresh read can no longer reproduce.
    pub(crate) recovery_known: bool,
    /// The bounded placed history for this Core and route, newest first.
    pub(crate) receipts: Vec<ReceiptView>,
    /// True when the placed-history read failed, so an empty `receipts` is
    /// unknown coverage rather than a proven absence of receipts.
    pub(crate) receipts_unknown: bool,
    /// The open card, when one is displayed: a read-only placed receipt, or a
    /// placement review.
    pub(crate) receipt: Option<Box<ReceiptView>>,
    /// The *exact typed record the card above was drawn from*, retained so a
    /// confirm can only ever apply the payload that was disclosed. Never
    /// rebuilt from a later read: a same-key change of placement or
    /// incarnation must force a new review.
    pub(crate) reviewed: Option<Box<Recoverable>>,
    /// Retained retirements for this route, including records outside the
    /// default window. Search can locate each exact request; none dispatch.
    pub(crate) retired: Vec<ReceiptView>,
    /// True when the retirement read failed, so an empty `retired` is unknown
    /// coverage and never a proven absence of retirements.
    pub(crate) retired_unknown: bool,
}

/// One drawn card's material content, in the order it is shown. The renderer
/// draws exactly these lines and reports whether they fit; the confirm gate
/// re-derives them, so what is confirmed is what was shown.
pub(crate) struct CardLines {
    pub(crate) lines: Vec<String>,
    /// The press-only key a confirmable card accepts (`y`), or `None` for a
    /// card that can never dispatch.
    pub(crate) confirm_key: Option<char>,
}

impl NavigatorState {
    /// The card laid out for a body `width` cells wide: every exact field is
    /// appended through [`push_line`] and wrapped to that width, so a key
    /// wider than the card is shown whole over several lines instead of
    /// being cut. A card's confirm applies only the payload the review
    /// retained, so widening the window never changes what `y` would send.
    pub(crate) fn card_lines_within(&self, width: u16) -> Option<CardLines> {
        let receipt = self.receipt.as_deref()?;
        if receipt.confirm_place {
            // Only a retained reviewed record can produce a confirm card.
            self.reviewed.as_deref()?;
            // The created terminal this confirm applies, named field by field:
            // its address, creation time and pid, the record's own and never
            // the anchor's. A field the record lacks is shown as absent rather
            // than inherited from the live watch.
            let created_pid = match receipt.pid {
                Some(pid) => pid.to_string(),
                None => "none".into(),
            };
            let created_ms = match receipt.created_ms {
                0 => "none".to_owned(),
                ms => format!("{ms} ms"),
            };
            let mut lines = vec![" Confirm stored placement?".to_owned()];
            push_line(&mut lines, " Core ", &receipt.core, width);
            push_line(&mut lines, " Request ", &receipt.request, width);
            push_line(&mut lines, " Created address ", &receipt.address, width);
            push_line(
                &mut lines,
                " Created at ",
                &format!("{created_ms} · pid {created_pid}"),
                width,
            );
            push_placement(&mut lines, receipt, width);
            if let Some(anchor) = &receipt.anchor {
                // The anchor is what the split is placed against: disclosure
                // only, never confused with the terminal being placed.
                push_line(
                    &mut lines,
                    " Split anchor ",
                    &format!(
                        "{} · {} ms · pid {}",
                        anchor.address, anchor.created_ms, anchor.pid,
                    ),
                    width,
                );
                push_line(
                    &mut lines,
                    " ",
                    "Core cannot atomically guard the anchor against replacement",
                    width,
                );
            }
            push_line(
                &mut lines,
                " ",
                "`y` applies the reviewed placement; Esc sends nothing",
                width,
            );
            return Some(CardLines {
                lines,
                confirm_key: Some('y'),
            });
        }
        let mut lines = vec![" Esc back".to_owned()];
        if receipt.disposition == Some(Finished::NotDispatched) {
            // A proven retirement names no terminal: the card says exactly
            // that, and never borrows a placement or live fact it lacks.
            push_line(&mut lines, " Request ", &receipt.request, width);
            push_line(
                &mut lines,
                " Disposition ",
                Finished::NotDispatched.label(),
                width,
            );
            push_line(
                &mut lines,
                " ",
                "It was retired before dispatch; no terminal exists",
                width,
            );
            push_line(&mut lines, " Core ", &receipt.core, width);
        } else {
            // A placed receipt: its exact terminal and the placement it
            // records, read-only. It names an existing terminal already
            // accepted, so it can never dispatch.
            push_line(&mut lines, " Request ", &receipt.request, width);
            push_line(
                &mut lines,
                " Terminal ",
                &format!(
                    "{} · {} ms · pid {}",
                    receipt.address,
                    receipt.created_ms,
                    match receipt.pid {
                        Some(pid) => pid.to_string(),
                        None => "none".into(),
                    }
                ),
                width,
            );
            push_placement(&mut lines, receipt, width);
            push_line(
                &mut lines,
                " ",
                &match receipt.version {
                    Some(version) => format!("Confirmed at document version {version}"),
                    None => "Placement unconfirmed: no matching receipt".to_owned(),
                },
                width,
            );
        }
        push_line(
            &mut lines,
            " ",
            "Read-only: not a live or attach fact",
            width,
        );
        Some(CardLines {
            lines,
            confirm_key: None,
        })
    }
}

fn push_placement(lines: &mut Vec<String>, receipt: &ReceiptView, width: u16) {
    push_line(lines, " Placement ", &receipt.placement, width);
    if let Some(space) = &receipt.space {
        push_line(lines, " Space ", space, width);
    }
    if let Some(tab) = &receipt.tab {
        push_line(lines, " Tab ", tab, width);
    }
}

/// Append one label-plus-value field to `lines`, wrapped to `width` so a value
/// wider than the card is shown whole instead of being cut.
fn push_line(lines: &mut Vec<String>, label: &str, value: &str, width: u16) {
    lines.extend(wrap_field(
        label,
        &crate::sidebar::text::clean(value),
        width,
    ));
}

/// Wrap on grapheme boundaries, keeping each continuation aligned to the
/// value. A label or grapheme that cannot fit leaves an oversized line so
/// the completeness gate rejects the review.
fn wrap_field(label: &str, value: &str, width: u16) -> Vec<String> {
    let width = usize::from(width);
    let margin = display_width(label);
    if margin >= width {
        return vec![format!("{label}{value}")];
    }
    let mut lines = Vec::new();
    let mut line = label.to_owned();
    let mut used = margin;
    for grapheme in value.graphemes(true) {
        let cells = display_width(grapheme);
        if used + cells > width && used > margin {
            lines.push(line);
            line = " ".repeat(margin);
            used = margin;
        }
        line.push_str(grapheme);
        used += cells;
    }
    lines.push(line);
    lines
}

/// Whether every material line of a card fits `width × height` untruncated.
/// Conservative by construction: a line either fully fits or the card is
/// [`CardFit::Truncated`], and a card taller than the rectangle is truncated.
pub(crate) fn card_fit(lines: &[String], width: u16, height: u16) -> CardFit {
    if usize::from(height) < lines.len()
        || lines
            .iter()
            .any(|line| display_width(line) > usize::from(width))
    {
        return CardFit::Truncated;
    }
    CardFit::Complete
}

/// Whether a drawn card actually showed every material field, or was cut by
/// the popup's own size. Local to the navigator: a reusable gate over the
/// card the renderer drew, never a claim about unknown geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CardFit {
    /// No confirmable card has been drawn yet, so nothing may be confirmed.
    #[default]
    Unmeasured,
    /// Every material line fit the card rectangle untruncated.
    Complete,
    /// A material line was wider than the card or the card taller than the
    /// popup body allowed, so a field is hidden: confirm is refused.
    Truncated,
}

impl NavigatorState {
    /// The offer a listed attempt's own stored record proves, or `None` when
    /// this manager does not list that exact request id. Both histories are
    /// consulted first and neither has a key: an id a finished history lists
    /// stays non-dispatching even when the same id is also unresolved.
    pub(crate) fn recovery_offer(&self, request: &str) -> Option<RecoveryOffer> {
        if self.receipts.iter().any(|card| card.request == request) {
            return Some(RecoveryOffer::Receipt);
        }
        if self.retired.iter().any(|card| card.request == request) {
            return Some(RecoveryOffer::Finished);
        }
        self.recovery
            .as_deref()?
            .iter()
            .find(|entry| entry.request() == request)
            .map(RecoveryOffer::of)
    }

    /// The proven-retirement history as read-only receipts.
    pub(crate) fn retirement_views(records: &[Recoverable]) -> Vec<ReceiptView> {
        records.iter().map(ReceiptView::of).collect()
    }
}

pub(crate) fn navigator_rows(
    endpoints: &[ClientShellEndpoint],
    active_endpoint_id: &ClientEndpointId,
    navigator: &NavigatorState,
) -> Vec<NavigatorRow> {
    let query = navigator.query.trim().to_lowercase();
    let filter = |status| match navigator.filter {
        Some(NavigatorFilter::Blocked) => status == AgentStatus::Blocked,
        Some(NavigatorFilter::Working) => status == AgentStatus::Working,
        Some(NavigatorFilter::Idle) => status == AgentStatus::Idle,
        Some(NavigatorFilter::Done) => status == AgentStatus::Done,
        None => true,
    };
    let words = query.split_whitespace().collect::<Vec<_>>();
    let text = |value: &str| {
        if words.is_empty() {
            return true;
        }
        let value = value.to_lowercase();
        words.iter().all(|word| value.contains(word))
    };
    let filtering = navigator.filter.is_some() || !query.is_empty();
    let federated = endpoints.len() > 1;
    let depth_offset = u8::from(federated);
    let mut rows = Vec::new();
    if navigator.session_manager && !filtering {
        rows.push(NavigatorRow {
            depth: 0,
            label: "+ New session".into(),
            meta: String::new(),
            detail: "Review a new shell on a connected Core target".into(),
            agent: None,
            status: None,
            stale: false,
            current: false,
            target: NavigatorTarget::NewSession,
        });
    }
    if navigator.session_manager && navigator.filter.is_none() {
        for entry in navigator.recovery.as_deref().unwrap_or_default() {
            let address = entry.address.as_deref().unwrap_or("");
            if !text(entry.request()) && !text(address) {
                continue;
            }
            let offer = RecoveryOffer::of(entry);
            rows.push(NavigatorRow {
                depth: 0,
                label: attempt_label(offer).into(),
                meta: crate::sidebar::text::clean(address),
                detail: format!(
                    "Request {} · {}",
                    crate::sidebar::text::clean(entry.request()),
                    offer.label()
                ),
                agent: None,
                status: None,
                stale: false,
                current: false,
                target: NavigatorTarget::RecoverSession {
                    core: navigator
                        .route
                        .as_ref()
                        .map(|(core, _)| core.clone())
                        .unwrap_or_default(),
                    request: entry.request().to_owned(),
                },
            });
        }
        // The bounded placed history follows the unresolved attempts: each is
        // a read-only receipt and can never dispatch.
        for receipt in &navigator.receipts {
            if !text(&receipt.request) && !text(&receipt.address) {
                continue;
            }
            rows.push(NavigatorRow {
                depth: 0,
                label: format!(
                    "{} · {}",
                    if receipt.version.is_some() {
                        "Placed"
                    } else {
                        "Placement unconfirmed"
                    },
                    crate::sidebar::text::clean(&receipt.address),
                ),
                meta: String::new(),
                detail: format!(
                    "Request {} · {}",
                    crate::sidebar::text::clean(&receipt.request),
                    RecoveryOffer::Receipt.label()
                ),
                agent: None,
                status: None,
                stale: false,
                current: false,
                target: NavigatorTarget::RecoverSession {
                    core: navigator
                        .route
                        .as_ref()
                        .map(|(core, _)| core.clone())
                        .unwrap_or_default(),
                    request: receipt.request.clone(),
                },
            });
        }
        // Default history is short; searching uses the complete stored set.
        let retirement_limit = if words.is_empty() { 5 } else { usize::MAX };
        for card in navigator
            .retired
            .iter()
            .filter(|card| text(&card.request))
            .take(retirement_limit)
        {
            rows.push(NavigatorRow {
                depth: 0,
                label: "Finished attempt · not dispatched".into(),
                meta: String::new(),
                detail: format!(
                    "Request {} · {} · retired before dispatch",
                    crate::sidebar::text::clean(&card.request),
                    RecoveryOffer::Finished.label()
                ),
                agent: None,
                status: None,
                stale: false,
                current: false,
                target: NavigatorTarget::RecoverSession {
                    core: navigator
                        .route
                        .as_ref()
                        .map(|(core, _)| core.clone())
                        .unwrap_or_default(),
                    request: card.request.clone(),
                },
            });
        }
    }

    for endpoint in endpoints {
        let stale = endpoint.status != ClientEndpointStatus::Online;
        let endpoint_query_matches = !query.is_empty() && text(&endpoint.label);
        let mut endpoint_rows = Vec::new();
        if let Some(snapshot) = endpoint.snapshot.as_deref() {
            let agents = snapshot
                .agents
                .iter()
                .map(|agent| (agent.pane_id.as_str(), agent))
                .collect::<HashMap<_, _>>();
            // Build endpoint-local indexes once. Walk each bucket in snapshot
            // order so interleaved input and overlapping IDs on other endpoints
            // retain their existing navigation order and targets.
            let mut tabs_by_workspace = HashMap::new();
            for tab in &snapshot.tabs {
                tabs_by_workspace
                    .entry(tab.workspace_id.as_str())
                    .or_insert_with(Vec::new)
                    .push(tab);
            }
            let mut panes_by_tab = HashMap::new();
            for pane in &snapshot.panes {
                panes_by_tab
                    .entry(pane.tab_id.as_str())
                    .or_insert_with(Vec::new)
                    .push(pane);
            }
            for workspace in &snapshot.workspaces {
                let workspace_matches = endpoint_query_matches
                    || text(&workspace.label)
                    || workspace.branch.as_deref().is_some_and(text);
                let mut children = Vec::new();
                let workspace_tabs = tabs_by_workspace
                    .get(workspace.workspace_id.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let multiple_tabs = workspace_tabs.len() > 1;
                for tab in workspace_tabs {
                    let tab_matches = workspace_matches || text(&tab.label);
                    let tab_panes = panes_by_tab
                        .get(tab.tab_id.as_str())
                        .map(Vec::as_slice)
                        .unwrap_or_default();
                    for (index, pane) in tab_panes.iter().enumerate() {
                        let agent = agents.get(pane.pane_id.as_str()).copied();
                        let status = agent.map_or(AgentStatus::Unknown, |agent| agent.agent_status);
                        let agent_kind = agent.and_then(|agent| {
                            agent.agent.as_deref().or(agent.display_agent.as_deref())
                        });
                        let name = pane
                            .label
                            .as_deref()
                            .or_else(|| agent.and_then(|agent| agent.name.as_deref()));
                        let title = agent.and_then(|agent| {
                            agent
                                .title
                                .as_deref()
                                .or(agent.terminal_title_stripped.as_deref())
                        });
                        let tab_name = (tab.custom_label || tab.label.parse::<usize>().is_err())
                            .then_some(tab.label.as_str());
                        let label = if tab_panes.len() == 1 {
                            match name.or(tab_name).or(title) {
                                Some(label) => label.to_owned(),
                                None if multiple_tabs => {
                                    format!("{} · {}", agent_kind.unwrap_or("terminal"), tab.label)
                                }
                                None => workspace.label.clone(),
                            }
                        } else {
                            let pane_name = name.or(title).or(agent_kind).unwrap_or("terminal");
                            match tab_name {
                                Some(tab_name) if tab_name != pane_name => {
                                    format!("{tab_name} · {pane_name} · {}", index + 1)
                                }
                                _ => format!("{pane_name} · {}", index + 1),
                            }
                        };
                        let meta = pane
                            .foreground_cwd
                            .as_deref()
                            .or(pane.cwd.as_deref())
                            .unwrap_or_default();
                        if filter(status)
                            && (tab_matches
                                || text(&label)
                                || text(meta)
                                || pane.cwd.as_deref().is_some_and(text)
                                || agent_kind.is_some_and(text)
                                || title.is_some_and(text)
                                || agent
                                    .and_then(|agent| agent.display_agent.as_deref())
                                    .is_some_and(text)
                                || text(&pane.pane_id))
                        {
                            children.push(NavigatorRow {
                                depth: 1 + depth_offset,
                                label,
                                meta: meta.to_owned(),
                                detail: format!(
                                    "{} / {} / {}",
                                    workspace.label, tab.label, pane.pane_id
                                ),
                                agent: agent_kind.map(str::to_owned),
                                status: Some(status),
                                stale,
                                current: endpoint.endpoint_id == *active_endpoint_id
                                    && snapshot.focused_pane_id.as_deref() == Some(&pane.pane_id),
                                target: NavigatorTarget::Pane {
                                    endpoint_id: endpoint.endpoint_id.clone(),
                                    pane_id: pane.pane_id.clone(),
                                },
                            });
                        }
                    }
                }
                if !filtering
                    || !children.is_empty()
                    || (navigator.filter.is_none() && !query.is_empty() && workspace_matches)
                {
                    endpoint_rows.push(NavigatorRow {
                        depth: depth_offset,
                        label: workspace.label.clone(),
                        meta: workspace.branch.clone().unwrap_or_default(),
                        detail: workspace.new_workspace_cwd.clone(),
                        agent: None,
                        status: None,
                        stale,
                        current: false,
                        target: NavigatorTarget::Workspace {
                            endpoint_id: endpoint.endpoint_id.clone(),
                            workspace_id: workspace.workspace_id.clone(),
                        },
                    });
                    endpoint_rows.extend(children);
                }
            }
        }
        if !filtering || endpoint_query_matches || !endpoint_rows.is_empty() {
            if federated {
                rows.push(NavigatorRow {
                    depth: 0,
                    label: endpoint.label.to_owned(),
                    meta: String::new(),
                    detail: String::new(),
                    agent: None,
                    status: None,
                    stale,
                    current: false,
                    target: NavigatorTarget::Machine {
                        endpoint_id: endpoint.endpoint_id.clone(),
                    },
                });
            }
            rows.extend(endpoint_rows);
        }
    }
    rows
}

pub(crate) fn navigator_selected_index(
    rows: &[NavigatorRow],
    navigator: &NavigatorState,
) -> Option<usize> {
    match navigator.selected.as_ref() {
        Some(target) => rows.iter().position(|row| row.target == *target),
        None if navigator.session_manager => None,
        None => rows
            .iter()
            .position(|row| matches!(row.target, NavigatorTarget::Pane { .. }))
            .or_else(|| (!rows.is_empty()).then_some(0)),
    }
}

pub(crate) fn selected_navigator_target(
    rows: &[NavigatorRow],
    navigator: &NavigatorState,
) -> Option<NavigatorTarget> {
    navigator_selected_index(rows, navigator).map(|index| rows[index].target.clone())
}

/// The row heading for a stored attempt: exactly what the record's stage
/// proves, so no row claims more than it can do.
pub(crate) fn attempt_label(offer: RecoveryOffer) -> &'static str {
    match offer {
        RecoveryOffer::Retire => "Unsent attempt · retirable",
        RecoveryOffer::Finished => "Finished attempt · not dispatched",
        RecoveryOffer::Place => "Created terminal · placement unconfirmed",
        RecoveryOffer::Settle => "Unknown disposition · reconcile",
        RecoveryOffer::Receipt => "Placed receipt",
    }
}
