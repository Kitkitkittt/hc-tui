//! `PeekKeep` failure atomicity on the wire. Successful promotion/layout
//! sequences are covered end-to-end by the app-level keep tests.
use super::tests::*;
use super::*;
use crate::testcore;
use serde_json::{Value, json};

#[rustfmt::skip]
const METHODS: &[&str] = &["terminal.get", "terminal.label", "doc.get", "doc.set", "terminal.keep",];
const CREATED_MS: u64 = 1_700_000_000_000;

fn keep() -> Action {
    let old = edit(Change::Name(String::new()));
    Action::PeekKeep {
        edit: edit(Change::NewTab {
            terminal: String::new(),
            name: String::new(),
        }),
        terminal: "t2".into(),
        created_ms: CREATED_MS,
        labels: BTreeMap::from([
            ("herdr.space".to_owned(), "proposed".to_owned()),
            ("herdr.tab".to_owned(), "new-tab".to_owned()),
        ]),
        order: vec![],
        promotion: Some(Box::new(Promotion {
            key: old.space,
            proposal: crate::structure::Adoption {
                space: "proposed".into(),
                tabs: BTreeMap::from([(old.tab.clone(), "proposed-tab".into())]),
                name: "work".into(),
                ..Default::default()
            },
            members: vec![Member {
                terminal: "t1".into(),
                tab: old.tab,
                labels: BTreeMap::new(),
            }],
            stale_tabs: Default::default(),
        })),
    }
}

#[rustfmt::skip]
async fn answer_get(core: &mut testcore::FakeCore, terminal: &str, created_ms: u64, labels: Value) {
    let get = next(core, "terminal.get").await;
    assert_eq!(get["params"]["terminal"], terminal);
    let mut term = testcore::minimal_terminal();
    term["created_ms"] = json!(created_ms);
    term["labels"] = labels;
    core.reply(&get["id"], term).await;
}

#[rustfmt::skip]
async fn result_of(store: &mut Store) -> Result<Outcome, String> {
    tokio::time::timeout(testcore::DEADLINE, store.results.recv()).await.unwrap().unwrap()
}

#[rustfmt::skip]
async fn failing_keep(member_labels: Value, created_ms: u64, want_error: &str) {
    let (mut store, mut core) = store();
    let server = tokio::spawn(async move { hello(&mut core, METHODS).await;
        answer_get(&mut core, "t2", created_ms, json!({})).await;
        if created_ms == CREATED_MS {
            let read = next(&mut core, "doc.get").await;
            core.reply(&read["id"], json!({"value":null,"version":0})).await;
            let write = next(&mut core, "doc.set").await;
            core.reply(&write["id"], json!({"version":1})).await;
            answer_get(&mut core, "t1", CREATED_MS, member_labels).await;
        }
        assert!(core.try_read_frame().await.is_none(), "no later write");
    });
    store.submit(request(keep())).unwrap();
    let error = result_of(&mut store).await.err().unwrap();
    assert!(error.contains(want_error), "{error}");
    server.await.unwrap();
}

#[rustfmt::skip]
#[tokio::test]
async fn a_promotion_that_fails_leaves_the_worker_unlabelled() {
    failing_keep(json!({"herdr.space":"someone-else"}), CREATED_MS, "Space labels changed").await;
}

#[rustfmt::skip]
#[tokio::test]
async fn a_replaced_worker_is_refused_before_any_write() {
    failing_keep(json!({}), CREATED_MS + 1, "replaced").await;
}
