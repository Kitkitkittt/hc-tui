//! Agree on adoption labels through CAS before changing fallback identities.
use super::*;
use hc_proto::{client::Client, terminal::TerminalParams};
use serde_json::json;

pub(super) fn space_id(raw: &str) -> String {
    format!("space:{}:{raw}", raw.len())
}
pub(super) fn tab_id(space: &str, raw: &str) -> String {
    format!("{space}/tab:{}:{raw}", raw.len())
}

pub(super) async fn prepare(client: &Client, creation: &mut Creation) -> Result<(), String> {
    let Some(promotion) = &creation.promotion else {
        return Ok(());
    };
    agree(
        client,
        promotion,
        &mut creation.edit,
        &mut creation.params.labels,
        &mut creation.order,
    )
    .await
}

/// Merge a proposal into the adoption currently stored by one CAS attempt.
/// A construction-time stale mapping may be replaced only while the stored
/// mapping is still the exact stale raw value seen then; if another client
/// has already written a different mapping, that concurrent mapping wins.
fn merge_tabs(chosen: &mut crate::structure::Adoption, promotion: &Promotion) {
    for (key, raw) in &promotion.proposal.tabs {
        let still_stale = promotion
            .stale_tabs
            .get(key)
            .is_some_and(|stale| chosen.tabs.get(key) == Some(stale));
        if still_stale {
            chosen.tabs.insert(key.clone(), raw.clone());
        } else {
            chosen
                .tabs
                .entry(key.clone())
                .or_insert_with(|| raw.clone());
        }
    }
}

/// The agreement step of a promotion, shared by a creation and a keep: write
/// the proposed adoption through CAS (the stored one wins), then move the
/// placement `edit`, the new terminal's `labels` and the tab `order` to the
/// agreed identity, and label and keep the space's members with it. Fails
/// before the new terminal is labelled, so an error leaves it unplaced.
pub(super) async fn agree(
    client: &Client,
    promotion: &Promotion,
    edit: &mut Edit,
    labels: &mut BTreeMap<String, String>,
    order: &mut Vec<String>,
) -> Result<(), String> {
    let written = super::rpc::update(client, |document| {
        let chosen = document
            .adoptions
            .entry(promotion.key.clone())
            .or_insert_with(|| promotion.proposal.clone());
        merge_tabs(chosen, promotion);
        if chosen.machine != promotion.proposal.machine {
            return Err("Adoption machine changed".into());
        }
        let chosen = chosen.clone();
        let workspace = space_id(&chosen.space);
        let mut aliases = vec![(
            promotion.key.clone(),
            tab_key(chosen.machine.as_deref(), &workspace),
        )];
        aliases.extend(chosen.tabs.iter().map(|(old, raw)| {
            (
                old.clone(),
                tab_key(chosen.machine.as_deref(), &tab_id(&workspace, raw)),
            )
        }));
        super::edit::migrate(document, &aliases);
        Ok(())
    })
    .await?;
    let chosen = written
        .document
        .adoptions
        .get(&promotion.key)
        .ok_or("Missing agreed adoption labels")?;
    let workspace = space_id(&chosen.space);
    let machine = chosen.machine.as_deref();
    let tab = match &edit.change {
        Change::Split { .. } => chosen
            .tabs
            .get(&edit.tab)
            .cloned()
            .ok_or("Split tab no longer exists")?,
        Change::NewTab { .. } => labels
            .get("herdr.tab")
            .cloned()
            .ok_or("Missing new tab identity")?,
        _ => return Err("Invalid creation placement".into()),
    };
    edit.space = tab_key(machine, &workspace);
    edit.tab = tab_key(machine, &tab_id(&workspace, &tab));
    labels.insert("herdr.space".into(), chosen.space.clone());
    labels.insert("herdr.tab".into(), tab);
    *order = order
        .iter()
        .map(|old| {
            let key = tab_key(machine, old);
            chosen
                .tabs
                .get(&key)
                .map(|raw| tab_id(&workspace, raw))
                .unwrap_or_else(|| old.clone())
        })
        .collect();
    for member in &promotion.members {
        let raw_tab = chosen
            .tabs
            .get(&member.tab)
            .ok_or("Adopted tab no longer exists")?;
        let labels = BTreeMap::from([
            ("herdr.space".to_owned(), chosen.space.clone()),
            ("herdr.tab".to_owned(), raw_tab.clone()),
        ]);
        let current = client
            .terminal_get(TerminalParams {
                terminal: member.terminal.clone(),
                caller: None,
            })
            .await
            .map_err(|e| e.to_string())?;
        let matches = |expected: &BTreeMap<String, String>| {
            ["herdr.space", "herdr.tab"]
                .iter()
                .all(|key| current.labels.get(*key) == expected.get(*key))
        };
        if !matches(&labels) {
            if !matches(&member.labels) {
                return Err("Space labels changed; refresh before retrying the action".into());
            }
            client
                .call(
                    "terminal.label",
                    Some(json!({"terminal":member.terminal,"labels":labels})),
                )
                .await
                .map_err(|e| e.to_string())?;
        }
        // Adopted members belong to a workspace: keep them after loss so the
        // layout never silently loses a slot (reference adoption semantics).
        client
            .call(
                "terminal.keep",
                Some(json!({"terminal":member.terminal,"keep":true})),
            )
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn promotion(stale_tabs: BTreeMap<String, String>) -> Promotion {
        Promotion {
            key: "space-key".into(),
            proposal: crate::structure::Adoption {
                tabs: BTreeMap::from([("tab-key".into(), "proposal-tab".into())]),
                ..Default::default()
            },
            members: vec![],
            stale_tabs,
        }
    }

    #[test]
    fn a_still_stale_mapping_is_replaced() {
        let mut chosen = crate::structure::Adoption {
            tabs: BTreeMap::from([("tab-key".into(), "stored-tab".into())]),
            ..Default::default()
        };
        let promotion = promotion(BTreeMap::from([("tab-key".into(), "stored-tab".into())]));
        merge_tabs(&mut chosen, &promotion);
        assert_eq!(chosen.tabs["tab-key"], "proposal-tab");
    }

    #[test]
    fn a_concurrent_fresh_mapping_wins_on_a_stale_key() {
        let mut chosen = crate::structure::Adoption {
            tabs: BTreeMap::from([("tab-key".into(), "concurrent-tab".into())]),
            ..Default::default()
        };
        let promotion = promotion(BTreeMap::from([("tab-key".into(), "stored-tab".into())]));
        merge_tabs(&mut chosen, &promotion);
        assert_eq!(chosen.tabs["tab-key"], "concurrent-tab");
    }
}
