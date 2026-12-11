//! Read-only structure mapping and hc-tui's separate versioned layout.
// Derived from herdr-app src/mirror.rs and src/layout.rs (Apache-2.0).

mod reader;
mod tree;
pub(crate) mod workers;

pub use reader::read;
pub use reader::read_with;
pub use tree::Tree;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub struct Space {
    pub from_app: bool,
    pub id: String,
    pub name: String,
    pub custom_name: bool,
    pub folder: String,
    pub tabs: Vec<Tab>,
    /// Workers with no tab of their own (see [`ReadOptions::nest_workers`]),
    /// in creation order.
    pub workers: Vec<HiddenWorker>,
}

/// A live worker that has no tab: it appears only as an agent row nested
/// under its parent's, and opens in a popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenWorker {
    pub address: String,
    /// The address of the terminal it was started from, which is placed in
    /// the same space (or is itself a hidden worker of it).
    pub parent: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tab {
    pub id: String,
    pub name: String,
    pub custom_name: bool,
    pub root: Tree,
}

/// Inputs to `read` beyond the terminals and documents. `Default` is the
/// flat herdr TUI behaviour; every flag is opt-in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadOptions {
    /// Keep a terminal started from another terminal (a worker), with no
    /// placement of its own, out of every tab: its agent row nests under its
    /// parent's, it opens in a popup, and it is hidden once finished.
    pub nest_workers: bool,
}

/// Only overrides belong here: inventory and herdr-app remain authoritative
/// for membership. Unknown fields survive a read/modify/write round trip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Document {
    pub schema: u32,
    /// The terminal last published as focused, or `None` before anyone
    /// focused one. Kept for clients that predate `focus_revision`: a change
    /// of this value is still followed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    /// Counts explicit focus publications, so a follower can tell "the same
    /// pane was focused again" from "an unrelated write left focus alone".
    /// Zero is a legacy document: absent here means no persistent same-target
    /// signal exists, and none is invented for it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub focus_revision: u64,
    #[serde(default)]
    pub tabs: BTreeMap<String, TabLayout>,
    #[serde(default)]
    pub order: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub active: BTreeMap<String, String>,
    /// Saved layout profile per workspace, keyed by the exact machine-scoped
    /// `project::layout_key` of the workspace id. Absent (or `Classic`) keeps
    /// the published tree and its manual ratios; a named profile is derived at
    /// read time and never replaces the canonical tree.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, crate::layout::LayoutProfile>,
    #[serde(default)]
    pub closed: BTreeMap<String, u64>,
    #[serde(default)]
    pub adoptions: BTreeMap<String, Adoption>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            schema: 1,
            focus: None,
            tabs: BTreeMap::new(),
            order: BTreeMap::new(),
            active: BTreeMap::new(),
            closed: BTreeMap::new(),
            adoptions: BTreeMap::new(),
            profiles: BTreeMap::new(),
            extra: BTreeMap::new(),
            focus_revision: 0,
        }
    }
}

impl Document {
    /// Never replace a document using an unknown schema, including malformed
    /// current values. The caller can still render the independent structure.
    pub fn decode(value: Value) -> Result<Self, String> {
        Self::decode_ref(&value)
    }

    /// `decode` borrowing the stored JSON in place — no `Value` tree clone.
    pub fn decode_ref(value: &Value) -> Result<Self, String> {
        if value.is_null() {
            return Ok(Self::default());
        }
        let document: Self = Self::deserialize(value).map_err(|e| e.to_string())?;
        if document.schema != 1 {
            return Err("Unsupported hc-tui layout schema".into());
        }
        if document
            .tabs
            .values()
            .any(|tab| tab.root.as_ref().is_some_and(|r| !r.valid()))
        {
            return Err("Invalid hc-tui layout tree".into());
        }
        if document
            .adoptions
            .values()
            .any(|a| a.space.is_empty() || a.tabs.values().any(|id| id.is_empty()))
        {
            return Err("Invalid adoption identity".into());
        }
        Ok(document)
    }

    /// Publish an explicit focus of `terminal`: the address and a revision
    /// that moves even when it names the address already stored. A second
    /// deliberate focus of the same pane therefore looks different to every
    /// follower, while a write that never touches focus leaves both alone.
    pub fn publish_focus(&mut self, terminal: impl Into<String>) {
        self.focus = Some(terminal.into());
        self.focus_revision = next_revision(self.focus_revision);
    }

    /// The close/fallback half of the same rule: the surviving pane (or
    /// nothing, when the tab is empty) becomes the published focus and the
    /// revision moves, so another client stops following the closed pane.
    pub fn publish_focus_after_close(&mut self, replacement: Option<String>) {
        self.focus = replacement;
        self.focus_revision = next_revision(self.focus_revision);
    }
}

/// A revision never reads back as the legacy zero after advancing. Zero is
/// what a document written before `focus_revision` decodes to, so wrapping
/// past `u64::MAX` skips it rather than pretending the field was never there.
fn next_revision(current: u64) -> u64 {
    current.wrapping_add(1).max(1)
}

/// `skip_serializing_if` for the revision: a document that never focused
/// anything keeps the exact shape older clients wrote.
fn is_zero(revision: &u64) -> bool {
    *revision == 0
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TabLayout {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<Tree>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoomed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The saved workspace profile this tab draws under (Classic when unset).
    /// Derived on projection; never stored per tab.
    #[serde(skip)]
    pub profile: crate::layout::LayoutProfile,
    /// The tree the profile draws for this tab's members: the profile applied
    /// over `root`'s live membership. `root` stays canonical so every layout
    /// edit rebases on the saved manual geometry.
    #[serde(skip)]
    pub presentation: Option<Tree>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl TabLayout {
    /// The tree a frame, a focus key or a split hit resolves against: the
    /// profile's presentation when one is drawn, else the canonical root.
    pub fn view_root(&self) -> Option<&Tree> {
        self.presentation.as_ref().or(self.root.as_ref())
    }
}

/// Stable labels allocated by a CAS before promoting a cwd-only group.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Adoption {
    pub machine: Option<String>,
    pub space: String,
    pub tabs: BTreeMap<String, String>,
    pub name: String,
    pub custom_label: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[cfg(test)]
mod tests;
