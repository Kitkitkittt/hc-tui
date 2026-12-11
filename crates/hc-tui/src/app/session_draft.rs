//! Edit and review a shell request without sending any Core RPCs.
use crossterm::event::KeyCode;

use crate::{
    chrome::{snapshot::ClientEndpointId, text_editor::TextEditor},
    operations::{Change, Creation},
};

use super::{App, input::TerminalKey};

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
    fn current(app: &App) -> Option<Self> {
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
            pane.pane_id == terminal.address && &pane.workspace_id == workspace && &pane.tab_id == tab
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
    pub const ALL: [Self; 5] = [Self::Program, Self::Target, Self::Placement, Self::Cwd, Self::Name];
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

pub(super) struct SessionReview {
    pub request: String,
    pub target: CoreTarget,
    pub anchor: Option<PlacementAnchor>,
    pub placement: Placement,
    pub creation: Creation,
}

impl SessionReview {
    pub fn name(&self) -> &str {
        if let Some(adoption) = &self.creation.space_adoption {
            &adoption.name
        } else if let Change::NewTab { name, .. } = &self.creation.edit.change {
            name
        } else {
            self.creation.params.name.as_deref().unwrap_or_default()
        }
    }
}

fn step(index: usize, count: usize, forward: bool) -> usize {
    let next = if forward { index + 1 } else { index + count - 1 };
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
        Ok(SessionReview {
            request: super::creation::opaque_id()?,
            target: target.clone(),
            anchor: anchor.cloned(),
            placement,
            creation,
        })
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
        let core_id = match endpoint {
            ClientEndpointId::Local => broker_id,
            ClientEndpointId::Remote(name) => {
                let machine = self.view.machines.as_deref()?.iter().find(|machine| {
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
