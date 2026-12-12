//! Edit and review a shell request without sending any Core RPCs.
//!
//! The backend review is taken once, when the form becomes the review card,
//! and the card stores that exact typed [`session::Review`] beside the
//! target, anchor, placement and request id it was reviewed against. Its
//! unresolved ids are therefore exactly the ones the operator must confirm;
//! final `y` submits that same review and never regenerates it or widens the
//! consent it recorded.
//!
//! A long distinct list is paged, never truncated. The card records the ids
//! it actually drew, so confirmation appears only after every id was shown
//! in full, and a meaningful change (Core generation, target, anchor or live
//! id set) or a resize that changes a page's ids clears what was shown and
//! refuses a stale `y`.
use crossterm::event::KeyCode;

use crate::{
    chrome::{snapshot::ClientEndpointId, text_editor::TextEditor},
    operations::{
        Change, Creation,
        session::{self, Application, Review, ReviewDenied, Route, SessionRequest, SessionTarget},
    },
};

use super::{
    App,
    dialogs::{Body, Target},
    input::TerminalKey,
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct CoreTarget {
    pub endpoint: ClientEndpointId,
    pub core_id: String,
    pub broker_id: String,
    generation: u64,
}

impl CoreTarget {
    pub fn machine(&self) -> Option<&str> {
        match &self.endpoint {
            ClientEndpointId::Local => None,
            ClientEndpointId::Remote(machine) => Some(machine),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct PlacementAnchor {
    endpoint: ClientEndpointId,
    workspace: String,
    tab: String,
    terminal: String,
    created_ms: u64,
    pid: Option<u32>,
}

impl PlacementAnchor {
    pub(super) fn current(app: &App) -> Option<Self> {
        let terminal = app.view.inventory.get(app.focused.as_deref()?)?;
        if terminal.state != "live"
            || terminal.created_ms == 0
            || !terminal.pid.is_some_and(|pid| pid != 0)
        {
            return None;
        }
        let snap = &app.projection.snapshot;
        let workspace = snap.focused_workspace_id.as_ref()?;
        let tab = snap.focused_tab_id.as_ref()?;
        if !snap.panes.iter().any(|pane| {
            pane.pane_id == terminal.address
                && &pane.workspace_id == workspace
                && &pane.tab_id == tab
        }) {
            return None;
        }
        Some(Self {
            endpoint: app.projection.active_endpoint_id.clone(),
            workspace: workspace.clone(),
            tab: tab.clone(),
            terminal: terminal.address.clone(),
            created_ms: terminal.created_ms,
            pid: terminal.pid,
        })
    }
    /// The anchor for an externally built [`Creation`](crate::operations::Creation):
    /// the focused terminal's address is the split target a shortcut's
    /// creation names.
    fn for_terminal(app: &App, terminal: &str) -> Option<Self> {
        Self::current(app).filter(|anchor| anchor.terminal == terminal)
    }

    pub fn matches(&self, app: &App) -> bool {
        Self::current(app).as_ref() == Some(self)
    }

    pub fn address(&self) -> &str {
        &self.terminal
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Placement {
    Workspace,
    Tab,
    Right,
    Down,
}

impl Placement {
    const ALL: [Self; 4] = [Self::Workspace, Self::Tab, Self::Right, Self::Down];

    pub fn label(self) -> &'static str {
        match self {
            Self::Workspace => "New workspace",
            Self::Tab => "New tab",
            Self::Right => "Split right",
            Self::Down => "Split down",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Field {
    Program,
    Target,
    Placement,
    Cwd,
    Name,
}

impl Field {
    pub const ALL: [Self; 5] = [
        Self::Program,
        Self::Target,
        Self::Placement,
        Self::Cwd,
        Self::Name,
    ];
    pub const LABEL_WIDTH: u16 = 11;

    pub fn label(self) -> &'static str {
        match self {
            Self::Program => "Program",
            Self::Target => "Target",
            Self::Placement => "Placement",
            Self::Cwd => "Directory",
            Self::Name => "Name",
        }
    }
}

pub(super) struct SessionDraft {
    targets: Vec<CoreTarget>,
    target: usize,
    anchor: Option<PlacementAnchor>,
    placement: usize,
    agent: bool,
    pub cwd: TextEditor,
    pub name: TextEditor,
    pub field: usize,
    pub error: Option<String>,
}

/// The reviewed launch card. It stores the exact typed backend [`Review`],
/// taken once when the card opened, beside the direct-Core target, anchor and
/// placement it was reviewed against. Its unresolved ids are the review's
/// own, so the card shows exactly the set final `y` submits; a moved target,
/// anchor or live id set reopens with nothing sent, and no second review is
/// ever generated.
///
/// A long distinct list is paged rather than truncated. Consent is held only
/// when the page on screen is the one just drawn in full and every page of
/// ids this review carries was drawn under the reviewed facts; a meaningful
/// change (target, anchor, live set, a new watch generation) or a resize
/// that changes a page's ids drops what was shown.
pub(super) struct SessionReview {
    pub target: CoreTarget,
    pub anchor: Option<PlacementAnchor>,
    placement: Placement,
    reviewed: Review,
    /// What the card has actually put in front of the operator. A draw holds
    /// `&self`, so this drawing state lives behind a `RefCell`; only this
    /// card's own confirmation reads it.
    card: std::cell::RefCell<CardDrawing>,
}

/// The paged distinct list's drawing and consent state.
#[derive(Default)]
struct CardDrawing {
    page: usize,
    /// The card's text-body geometry (`width`, `height`) the page size was
    /// measured for; any other geometry starts over.
    geometry: (u16, u16),
    /// How many ids each page shows under `geometry`.
    capacity: usize,
    /// The id range the card drew last: it confirms only while that is still
    /// the page on screen.
    drawn: Option<(usize, usize)>,
    /// Every page drawn in full under `facts`, one flag per page: no id list
    /// is copied per paint.
    seen: Vec<bool>,
    /// The reviewed facts the drawn pages hold for.
    facts: Option<ReviewFacts>,
}

impl SessionReview {
    /// Wrap an already-taken backend [`Review`] with the direct-Core target
    /// and anchor it was taken against. The `Review` is carried verbatim:
    /// nothing here re-reads the view into a new one. `None` when the review
    /// is not a local, ordinary placement this manager can place.
    fn from_backend(
        target: CoreTarget,
        anchor: Option<PlacementAnchor>,
        reviewed: Review,
    ) -> Option<Self> {
        let request = reviewed.request();
        if !matches!(request.target.route, Route::Local) || request.target.core != target.broker_id
        {
            return None;
        }
        let placement = manager_placement(&request.creation)?;
        Some(Self {
            target,
            anchor,
            placement,
            reviewed,
            card: Default::default(),
        })
    }

    pub fn name(&self) -> &str {
        let creation = &self.reviewed.request().creation;
        if let Some(adoption) = &creation.space_adoption {
            &adoption.name
        } else if let Change::NewTab { name, .. } = &creation.edit.change {
            name
        } else {
            creation.params.name.as_deref().unwrap_or_default()
        }
    }

    pub fn core_id(&self) -> &str {
        &self.target.core_id
    }

    pub fn cwd(&self) -> Option<&str> {
        self.reviewed.request().creation.params.cwd.as_deref()
    }

    pub fn placement(&self) -> Placement {
        self.placement
    }

    /// Every unresolved id this review acknowledged, sorted: the ones the
    /// operator must see before an intentionally separate launch. The set
    /// is the reviewed one; `y` can never add to it.
    pub fn ids(&self) -> &[String] {
        self.reviewed.acknowledged()
    }

    /// The distinct-launch card only when it must be shown: a review with no
    /// unresolved id is the ordinary empty-set confirmation.
    pub fn distinct(&self) -> bool {
        !self.ids().is_empty()
    }

    /// `(this page, page count)`, both 1-based.
    pub fn page_summary(&self) -> (usize, usize) {
        let card = self.card.borrow();
        (card.page + 1, self.pages(&card, self.ids().len()))
    }

    /// The id range this page shows, and whether there is more than one page.
    pub fn page_bounds(&self) -> (usize, usize, bool) {
        let card = self.card.borrow();
        let (start, end) = self.bounds(&card, self.ids().len());
        (start, end, self.pages(&card, self.ids().len()) > 1)
    }

    /// Turn one page. Seen pages survive: paging to read the rest of a long
    /// list never revokes a page already drawn, and confirmation still waits
    /// for every one of them. Turning drops the drawn range, so a `y` before
    /// this page is drawn again can never use the previous page's control.
    pub fn turn_page(&self, forward: bool) -> bool {
        let mut card = self.card.borrow_mut();
        let pages = self.pages(&card, self.ids().len());
        if pages <= 1 {
            return false;
        }
        card.page = if forward {
            (card.page + 1) % pages
        } else {
            (card.page + pages - 1) % pages
        };
        card.drawn = None;
        true
    }

    /// Prepare a draw for the card's `geometry`. A different size, or any
    /// change of the reviewed facts (unreadable ones included), starts over
    /// at the first page with nothing drawn and measures the page size anew;
    /// the same size keeps the pages already shown.
    pub fn prepare(&self, app: &App, geometry: (u16, u16), fit: usize) {
        let mut card = self.card.borrow_mut();
        // Never believe facts this draw cannot read: that is a change too.
        let facts = ReviewFacts::of(self, app);
        let moved = facts.is_none() || card.facts != facts;
        card.facts = facts;
        let ids = self.ids().len();
        let capacity = fit.max(1).min(ids.max(1));
        if moved || card.geometry != geometry || card.capacity != capacity {
            card.geometry = geometry;
            card.capacity = capacity;
            card.page = 0;
            card.drawn = None;
            card.seen = vec![false; self.pages(&card, ids)];
        } else if card.page >= self.pages(&card, ids) {
            card.page = 0;
            card.drawn = None;
        }
    }

    /// Record what the draw put in front of the operator. `full` means the
    /// page's whole id range was drawn in full; a page drawn partly, or not
    /// at all, earns nothing and drops the drawn range.
    pub fn mark_drawn(&self, full: bool) {
        let mut card = self.card.borrow_mut();
        if !full || card.facts.is_none() {
            card.drawn = None;
            card.seen.fill(false);
            return;
        }
        let ids = self.ids().len();
        let page = card.page;
        if page >= card.seen.len() {
            card.seen.resize(page + 1, false);
        }
        card.seen[page] = true;
        card.drawn = Some(self.bounds(&card, ids));
    }

    /// The confirmation this drawn card actually offers, or `None` when it
    /// must refuse: the page on screen must be the one drawn, and a distinct
    /// launch confirms only once every id of this review was drawn under the
    /// reviewed facts.
    pub fn primary(&self) -> Option<&'static str> {
        if self.ids().is_empty() {
            return Some("y create");
        }
        let card = self.card.borrow();
        let (start, end) = self.bounds(&card, self.ids().len());
        let current = card.drawn == Some((start, end));
        (current && self.all_seen(&card)).then_some("y create distinct")
    }

    /// Whether final `y` may submit: the drawn consent still holds for the
    /// live facts, the page on screen is the one drawn, and every id was
    /// actually shown. It never re-borrows the card while checking.
    pub fn confirm_allowed(&self, app: &App) -> bool {
        let facts = ReviewFacts::of(self, app);
        {
            let card = self.card.borrow();
            if facts.is_none() || card.facts != facts {
                return false;
            }
            let range = self.bounds(&card, self.ids().len());
            if card.drawn != Some(range) || !self.all_seen(&card) {
                return false;
            }
        }
        true
    }

    fn all_seen(&self, card: &CardDrawing) -> bool {
        let pages = self.pages(card, self.ids().len());
        card.seen.len() >= pages && card.seen[..pages].iter().all(|drawn| *drawn)
    }

    fn pages(&self, card: &CardDrawing, ids: usize) -> usize {
        ids.div_ceil(card.capacity.max(1)).max(1)
    }

    fn bounds(&self, card: &CardDrawing, ids: usize) -> (usize, usize) {
        let capacity = card.capacity.max(1);
        let start = (card.page * capacity).min(ids);
        (start, (start + capacity).min(ids))
    }

    /// Revalidate the reviewed facts against this watch/Core, and fail closed
    /// when the live unresolved set is no longer exactly the one the card
    /// showed. It never regenerates the review or widens consent.
    pub fn still_reviewed(&self, app: &App) -> bool {
        app.connected_core_target(&self.target.endpoint).as_ref() == Some(&self.target)
            && self
                .anchor
                .as_ref()
                .is_none_or(|anchor| anchor.matches(app))
            && self.live_ids(app).is_some_and(|live| live == self.ids())
    }

    /// The unresolved ids on this review's core and route in the live view,
    /// or `None` when the ledger cannot be read at all: unknown coverage is
    /// never treated as an empty set.
    fn live_ids(&self, app: &App) -> Option<Vec<String>> {
        let request = self.reviewed.request();
        let entries = session::recoverable(&app.view).ok()?;
        let mut live: Vec<String> = entries
            .into_iter()
            .filter(|entry| {
                entry.core() == request.target.core && entry.route() == &request.target.route
            })
            .map(|entry| entry.request().to_owned())
            .collect();
        live.sort();
        Some(live)
    }

    /// Consume the stored review exactly once: the launch carries the
    /// unresolved ids this card showed, and nothing else.
    pub fn into_submit(self) -> crate::operations::Action {
        self.reviewed.submit()
    }

    /// Decline: nothing is written, sent or launched.
    pub fn reviewed_cancel(self) {
        self.reviewed.cancel();
    }
}

/// The reviewed facts a card's drawn pages hold for: a new watch generation
/// is a new Core, and a different connected target, anchor or live id set is
/// no longer what the operator was shown.
#[derive(Clone, PartialEq, Eq)]
struct ReviewFacts {
    generation: u64,
    target: Option<CoreTarget>,
    anchor: Option<PlacementAnchor>,
    live: Vec<String>,
}

impl ReviewFacts {
    fn of(review: &SessionReview, app: &App) -> Option<Self> {
        let anchor = match &review.anchor {
            Some(_) => Some(PlacementAnchor::current(app)?),
            None => None,
        };
        Some(Self {
            generation: app.view.generation,
            target: app.connected_core_target(&review.target.endpoint),
            anchor,
            live: review.live_ids(app)?,
        })
    }
}

fn step(index: usize, count: usize, forward: bool) -> usize {
    let next = if forward {
        index + 1
    } else {
        index + count - 1
    };
    next % count
}

impl SessionDraft {
    pub fn new(app: &App) -> Result<Self, &'static str> {
        let targets = app
            .projection
            .endpoints
            .iter()
            .filter_map(|e| app.connected_core_target(&e.endpoint_id))
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return Err("No connected Core target");
        }
        let target = targets
            .iter()
            .position(|target| target.endpoint == app.projection.active_endpoint_id)
            .unwrap_or_default();
        let anchor = PlacementAnchor::current(app);
        let in_workspace = anchor
            .as_ref()
            .is_some_and(|a| a.endpoint == targets[target].endpoint);
        let cwd = anchor
            .as_ref()
            .filter(|_| in_workspace)
            .and_then(|a| app.view.inventory.get(&a.terminal))
            .map(|t| {
                t.foreground
                    .as_ref()
                    .map(|f| f.cwd.as_str())
                    .filter(|cwd| !cwd.is_empty())
                    .unwrap_or(t.cwd.as_str())
            })
            .unwrap_or("");
        // The editor normalizes controls; don't silently prefill a different directory.
        let cwd = if cwd.chars().any(char::is_control) {
            ""
        } else {
            cwd
        };
        Ok(Self {
            targets,
            target,
            anchor,
            placement: usize::from(in_workspace),
            agent: false,
            cwd: TextEditor::new(cwd, true),
            name: TextEditor::default(),
            field: 0,
            error: None,
        })
    }

    pub fn target(&self) -> &CoreTarget {
        &self.targets[self.target]
    }

    pub fn placement(&self) -> Placement {
        Placement::ALL[self.placement]
    }

    pub fn program(&self) -> &'static str {
        if self.agent {
            "Agent (no approved route)"
        } else {
            "Shell"
        }
    }

    fn can_place_here(&self) -> bool {
        self.anchor
            .as_ref()
            .is_some_and(|a| a.endpoint == self.target().endpoint)
    }

    pub fn editor(&mut self) -> Option<&mut TextEditor> {
        match Field::ALL[self.field] {
            Field::Cwd => Some(&mut self.cwd),
            Field::Name => Some(&mut self.name),
            _ => None,
        }
    }

    pub fn key(&mut self, key: &TerminalKey) {
        let combo = crate::input::terminal_key_of(key);
        let (code, modifiers) = crate::config::normalize_key_combo((combo.code, combo.modifiers));
        self.error = None;
        if modifiers.is_empty() && matches!(code, KeyCode::Tab | KeyCode::BackTab) {
            self.field = step(self.field, Field::ALL.len(), code == KeyCode::Tab);
            return;
        }
        if let Some(editor) = self.editor() {
            editor.handle_key(key);
            return;
        }
        if !modifiers.is_empty() {
            return;
        }
        let forward = match code {
            KeyCode::Left | KeyCode::Up | KeyCode::Char('h' | 'k') => false,
            KeyCode::Right | KeyCode::Down | KeyCode::Char('j' | 'l') => true,
            _ => return,
        };
        match Field::ALL[self.field] {
            Field::Program => self.agent = !self.agent,
            Field::Target => {
                let next = step(self.target, self.targets.len(), forward);
                if next != self.target {
                    self.target = next;
                    self.cwd.clear();
                    self.placement = 0;
                }
            }
            Field::Placement if self.can_place_here() => {
                self.placement = step(self.placement, Placement::ALL.len(), forward);
            }
            _ => {}
        }
    }

    /// Build the reviewed launch and take the backend [`session::review`]
    /// now, so the card shows exactly the unresolved ids it carries. A
    /// refusal keeps the form open; no review is stored and nothing is sent.
    pub fn review(&self, app: &App) -> Result<SessionReview, String> {
        if self.agent {
            return Err("Agent creation blocked: no approved execution route".into());
        }
        let target = self.target();
        if app.connected_core_target(&target.endpoint).as_ref() != Some(target) {
            return Err("Core target changed; reopen the form".into());
        }
        if target.machine().is_some() {
            return Err("Remote shell creation blocked: Core cannot fence the destination".into());
        }
        let cwd = self.cwd.as_str();
        if !cwd.is_empty() && !std::path::Path::new(cwd).is_absolute() {
            return Err("Enter an absolute directory or leave it blank for Core's default".into());
        }
        let anchor = (self.placement() != Placement::Workspace)
            .then(|| self.anchor.as_ref().filter(|a| a.matches(app)))
            .flatten();
        if self.placement() != Placement::Workspace && anchor.is_none() {
            return Err("Placement changed; reopen the form or choose a new workspace".into());
        }
        let placement = self.placement();
        let mut creation = match placement {
            Placement::Workspace => app.workspace_creation_on_machine(target.machine())?.0,
            Placement::Tab => app.creation(None, false)?,
            Placement::Right => app.creation(Some(false), false)?,
            Placement::Down => app.creation(Some(true), false)?,
        };
        if creation.params.on.as_deref() != target.machine() {
            return Err("Creation target changed; reopen the form".into());
        }
        creation.params.cwd = (!cwd.is_empty()).then(|| cwd.to_owned());
        let name = self.name.trim();
        if let Some(adoption) = &mut creation.space_adoption {
            adoption.name = name.to_owned();
            adoption.custom_label = !name.is_empty();
        } else if let Change::NewTab { name: label, .. } = &mut creation.edit.change {
            *label = name.to_owned();
        } else if !name.is_empty() {
            creation.params.name = Some(name.to_owned());
        }
        let request = super::creation::opaque_id()?;
        let session = session_request(request, target, creation);
        let reviewed = session::review(&app.view, session).map_err(denied_reason)?;
        // The card keeps exactly the review it just took, against the target
        // the form itself resolved; its placement labels that same creation.
        SessionReview::from_backend(target.clone(), anchor.cloned(), reviewed)
            .ok_or_else(|| "This review cannot be placed; reopen the form".to_owned())
    }
}

/// The backend request a reviewed target, request id and creation form.
fn session_request(request: String, target: &CoreTarget, creation: Creation) -> SessionRequest {
    SessionRequest {
        request,
        target: SessionTarget {
            core: target.broker_id.clone(),
            route: route_of(target),
        },
        application: Application::Shell,
        cwd: creation.params.cwd.clone().unwrap_or_default(),
        creation,
        split_anchor: None,
    }
}

/// The route this app's target names, exactly as the backend spells it.
fn route_of(target: &CoreTarget) -> Route {
    match target.endpoint {
        ClientEndpointId::Local => Route::Local,
        ClientEndpointId::Remote(_) => Route::Machine(target.core_id.clone()),
    }
}

/// The operator-facing text for a refused review.
fn denied_reason(denied: ReviewDenied) -> String {
    match denied {
        ReviewDenied::Fix(fields) => fields
            .into_iter()
            .map(|(field, reason)| format!("{field}: {reason}"))
            .collect::<Vec<_>>()
            .join("; "),
        ReviewDenied::Blocked(reason) => reason,
        ReviewDenied::Existing(facts) => format!(
            "Session already exists at {}; inspect it in Sessions instead",
            facts.address
        ),
    }
}

impl App {
    /// The distinct-consent seam for a plain workspace/tab/split shortcut
    /// that already holds its own typed backend [`Review`] and the
    /// direct-Core target and anchor it was taken against. Call it only for
    /// a nonempty [`Review::acknowledged`]: an empty set is the shortcut's
    /// own explicit confirmation and is submitted directly, never here.
    ///
    /// The `Review` is stored verbatim, so the card shows the exact ids its
    /// own `y` submits after revalidating the target, anchor and live id set.
    /// Escape consumes the review without dispatching it.
    pub(super) fn confirm_distinct_session(
        &mut self,
        review: Review,
        target: CoreTarget,
        anchor: Option<PlacementAnchor>,
    ) -> Result<(), String> {
        if review.acknowledged().is_empty() {
            return Err("This review has no unresolved attempts; submit it directly".into());
        }
        if target.machine().is_some() {
            return Err("Remote shell creation blocked: Core cannot fence the destination".into());
        }
        if self.connected_core_target(&target.endpoint).as_ref() != Some(&target) {
            return Err("Core target changed; review again".into());
        }
        if anchor.as_ref().is_some_and(|anchor| !anchor.matches(self)) {
            return Err("Placement changed; review again".into());
        }
        let card = SessionReview::from_backend(target, anchor, review)
            .ok_or("This review is not a local workspace, tab or split; review again")?;
        self.open_dialog(Target::WorkspaceTools, Body::SessionReview(Box::new(card)));
        Ok(())
    }

    /// Existing shell shortcuts supply the same review as the manager. The
    /// shortcut or name confirmation consents only to the empty attempt set.
    pub(super) fn review_shortcut_creation(&mut self, creation: Creation) {
        let result = (|| {
            if creation.params.on.is_some() {
                return Err(session::REMOTE_BLOCKED.to_owned());
            }
            let target = self
                .connected_core_target(&ClientEndpointId::Local)
                .ok_or("Core target unavailable")?;
            let placement = manager_placement(&creation).ok_or(
                "This layout requires changing existing terminal ownership; choose a new workspace",
            )?;
            let anchor = match (&creation.edit.change, placement) {
                (_, Placement::Workspace) => None,
                (Change::Split { target, .. }, _) => Some(
                    PlacementAnchor::for_terminal(self, target).ok_or("Split target changed")?,
                ),
                _ => Some(PlacementAnchor::current(self).ok_or("Tab target changed")?),
            };
            let request = session_request(session::fresh_request_id()?, &target, creation);
            let review = session::review(&self.view, request).map_err(denied_reason)?;
            if review.acknowledged().is_empty() {
                self.submit_action(review.submit_shell());
                Ok(())
            } else {
                self.confirm_distinct_session(review, target, anchor)
            }
        })();
        if let Err(reason) = result {
            self.show_notice("Session creation unavailable", &reason);
        }
    }
}

/// The manager placement a shortcut's ordinary creation names, or `None`
/// when it is not a reviewed workspace, tab or split shape.
fn manager_placement(creation: &Creation) -> Option<Placement> {
    if creation.promotion.is_some() || !creation.params.keep {
        return None;
    }
    match &creation.edit.change {
        Change::NewTab { .. } => Some(if creation.space_adoption.is_some() {
            Placement::Workspace
        } else {
            Placement::Tab
        }),
        Change::Split { vertical, .. } => Some(if *vertical {
            Placement::Down
        } else {
            Placement::Right
        }),
        _ => None,
    }
}

impl App {
    pub(super) fn connected_core_target(&self, endpoint: &ClientEndpointId) -> Option<CoreTarget> {
        use hc_proto::watch::Link;
        if !matches!(self.view.link, Link::Online) || !matches!(self.view.rpc, Link::Online) {
            return None;
        }
        let broker_id = &self.view.core.as_ref()?.id;
        if broker_id.is_empty()
            || self.view.inventory.is_offline()
            || self.view.inventory.is_stale()
        {
            return None;
        }
        let core_id =
            match endpoint {
                ClientEndpointId::Local => broker_id,
                ClientEndpointId::Remote(name) => {
                    let machine =
                        self.view.machines.as_deref()?.iter().find(|machine| {
                            &machine.name == name && machine.state == "connected"
                        })?;
                    &machine.id
                }
            };
        (!core_id.is_empty()).then(|| CoreTarget {
            endpoint: endpoint.clone(),
            core_id: core_id.clone(),
            broker_id: broker_id.clone(),
            generation: self.view.generation,
        })
    }
}
