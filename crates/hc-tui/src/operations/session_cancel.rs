//! Cancel a launch before dispatch: an exact CAS of the reviewed still-
//! `Reserved` record. The CAS compares the record's identity, stage and
//! claimant, so a claim, retirement or replacement in between refuses
//! without writing. A lost retirement receipt is reported as an unknown
//! disposition, and the original request id is kept for reconciliation.
use super::rpc::CasError;
use super::session::{SessionCancel, SessionStatus};
use super::session_ledger::{Stage, ledger, set_ledger};
use super::session_rpc::outcome;
use super::{Outcome, rpc};
use hc_proto::client::Client;

/// Retire exactly the reviewed reservation. Only a successful `doc.set`
/// reply proves the retirement, so nothing reports success on a lost one.
pub async fn cancel(client: &Client, cancel: &SessionCancel) -> Result<Outcome, String> {
    let key = cancel.recorded.request.clone();
    // The closure compares the reviewed identity; the answer below still
    // needs it, so the closure gets its own copy.
    let expected = cancel.recorded.clone();
    let renewed = cancel.claimant.clone();
    let written = rpc::update_typed(client, move |document| {
        let mut records = ledger(document)?;
        let Some(entry) = records.get_mut(&key) else {
            return Err("This attempt is no longer stored; reconcile it instead".into());
        };
        if entry.stage != Stage::Reserved {
            return Err("This attempt was already claimed; its outcome must be reconciled".into());
        }
        // The reviewed identity is compared field by field: a replacement
        // behind the same id is not the attempt the operator read.
        if entry.core != expected.core
            || entry.route != expected.route
            || entry.cwd != expected.cwd
            || entry.argv != expected.argv
            || entry.claimant() != expected.claimant()
            || entry.placement != expected.placement
        {
            return Err("This attempt changed since it was reviewed; reconcile it instead".into());
        }
        if renewed.is_empty() {
            return Err("No retirement token was available; nothing was written".into());
        }
        entry.stage = Stage::NotDispatched;
        entry.set_claimant(&renewed);
        entry.note = "cancelled before dispatch".into();
        set_ledger(document, &records);
        Ok(())
    })
    .await;
    Ok(match written {
        Ok(_) => {
            let mut retired = cancel.recorded.clone();
            retired.stage = Stage::NotDispatched;
            retired.set_claimant(&cancel.claimant);
            retired.note = "cancelled before dispatch".into();
            outcome(
                retired,
                SessionStatus::Denied("cancelled before dispatch".into()),
                None,
            )
        }
        // The reply arrived and refused: nothing was written, so the exact
        // reviewed attempt is unchanged and its id still names it.
        Err(CasError::NotWritten(reason)) => {
            outcome(cancel.recorded.clone(), SessionStatus::Denied(reason), None)
        }
        // The retirement may have landed. Report the original attempt as
        // unknown, never as done, and never send another retirement.
        Err(CasError::Unobserved(reason)) => outcome(
            cancel.recorded.clone(),
            SessionStatus::Unknown(format!(
                "{reason}; the retirement may have landed — reconcile this attempt, do not retry it"
            )),
            None,
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::super::session::{self, Recoverable};
    use super::super::session_ledger::Stage;
    use super::super::session_ledger::ledger;
    use super::super::tests::*;
    use super::super::{Action, Request};
    use super::*;
    use crate::testcore;
    use hc_proto::watch::{DocKey, Document as WatchDocument, Link};
    use serde_json::{Value, json};

    const REQUEST: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90";

    fn view() -> hc_proto::watch::View {
        let mut view = hc_proto::watch::View::default();
        view.link = Link::Online;
        view.rpc = Link::Online;
        view.core = Some(hc_proto::hello::CoreInfo {
            id: "core-fake-1".into(),
            name: "fake".into(),
            hostname: None,
        });
        view.documents_mut().insert(
            DocKey {
                machine: None,
                name: "hc-tui".into(),
            },
            std::sync::Arc::new(WatchDocument {
                value: json!({"schema":1}),
                version: 1,
                fetching: false,
                error: None,
            }),
        );
        view
    }

    fn stored(stage: Stage, address: Option<&str>) -> Recoverable {
        let mut document = crate::structure::Document::default();
        document.extra.insert(
            session::LEDGER.into(),
            json!({REQUEST: {"core":"core-fake-1","route":"Local","request":REQUEST,
                "stage":stage, "cwd":"/home/user", "argv":[],
                "claimant":"reviewed-invocation",
                "address":address, "created_ms":address.map(|_| 900)}}),
        );
        ledger(&document).unwrap().remove(REQUEST).unwrap()
    }

    /// The ledger a fresh reservation leaves: this request, `Reserved`, under
    /// the reviewed claimant and with no terminal.
    fn reviewed_document() -> Value {
        json!({"schema":1,"sessions":{REQUEST:
            {"core":"core-fake-1","route":"Local","request":REQUEST,
             "stage":"reserved","cwd":"/home/user","argv":[],
             "claimant":"reviewed-invocation"}}})
    }

    #[test]
    fn only_an_unclaimed_reservation_is_retirable() {
        let view = view();
        let Action::CancelSession(cancel) =
            session::retract(&view, &stored(Stage::Reserved, None)).expect("retirable")
        else {
            panic!("expected a retirement");
        };
        assert_eq!(cancel.recorded.request, REQUEST);
        assert_eq!(cancel.recorded.stage, Stage::Reserved);
        assert_eq!(cancel.recorded.claimant(), Some("reviewed-invocation"));
        assert_eq!(cancel.claimant.len(), 32, "a fresh 128-bit token");
        // A claim that already committed, or any proven terminal, is never
        // retired hopefully: it must be reconciled instead.
        for stage in [
            Stage::Claimed,
            Stage::Intended,
            Stage::Created,
            Stage::Placed,
            Stage::NotDispatched,
        ] {
            assert!(
                session::retract(&view, &stored(stage, None)).is_err(),
                "{stage:?}"
            );
        }
        // A `Reserved` record already naming a terminal is a launch to
        // reconcile, not a reservation to retire.
        assert!(session::retract(&view, &stored(Stage::Reserved, Some("t9"))).is_err());
    }

    #[test]
    fn retirement_is_refused_offline_or_on_another_core() {
        let mut offline = view();
        offline.rpc = Link::Stopped;
        assert!(session::retract(&offline, &stored(Stage::Reserved, None)).is_err());
        let mut other = view();
        other.core.as_mut().unwrap().id = "core-other".into();
        assert!(session::retract(&other, &stored(Stage::Reserved, None)).is_err());
    }

    #[tokio::test]
    async fn retirement_cas_writes_not_dispatched_and_sends_no_terminal() {
        let (mut store, mut core) = store();
        let server = tokio::spawn(async move {
            hello(&mut core, &["doc.get", "doc.set"]).await;
            let read = next(&mut core, "doc.get").await;
            core.reply(
                &read["id"],
                json!({"value":reviewed_document(),"version":2}),
            )
            .await;
            let write = next(&mut core, "doc.set").await;
            assert_eq!(write["params"]["version"], 2);
            let value = write["params"]["value"].clone();
            assert_eq!(
                value["sessions"][REQUEST]["stage"], "notdispatched",
                "the retirement CAS writes the retired stage"
            );
            assert_ne!(
                value["sessions"][REQUEST]["claimant"], "reviewed-invocation",
                "the retirement is stamped with this invocation's own token"
            );
            core.reply(&write["id"], json!({"version":3})).await;
            assert_eq!(
                core.try_read_frame().await,
                None,
                "a retirement reads and writes the document only"
            );
        });
        let Action::CancelSession(cancel) =
            session::retract(&view(), &stored(Stage::Reserved, None)).unwrap()
        else {
            panic!("expected a retirement");
        };
        store
            .submit(Request {
                core: "core-fake-1".into(),
                action: Action::CancelSession(cancel),
            })
            .unwrap();
        let answer = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap()
            .expect("the confirmed retirement is a typed answer");
        let Outcome::Session(result) = answer else {
            panic!("a retirement answers with its session identity");
        };
        assert_eq!(result.identity.stage, Stage::NotDispatched);
        assert_eq!(result.identity.request, REQUEST);
        assert!(matches!(result.status, SessionStatus::Denied(_)));
        // This store sends nothing more: dropping it ends its connection, so
        // the EOF the script above observes arrives now, not on a timer.
        drop(store);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_lost_retirement_reply_is_unknown_and_never_retried() {
        let (mut store, mut core) = store();
        let server = tokio::spawn(async move {
            hello(&mut core, &["doc.get", "doc.set"]).await;
            let read = next(&mut core, "doc.get").await;
            core.reply(
                &read["id"],
                json!({"value":reviewed_document(),"version":2}),
            )
            .await;
            // The write's reply acknowledges a version this retirement never
            // predicted, so `update_typed` cannot know whether it landed: the
            // answer is unobserved, and the original request id stands.
            let write = next(&mut core, "doc.set").await;
            assert_eq!(write["params"]["version"], 2);
            let value = &write["params"]["value"];
            assert_eq!(
                value["sessions"][REQUEST]["stage"], "notdispatched",
                "the retirement writes the retired stage"
            );
            assert_ne!(
                value["sessions"][REQUEST]["claimant"], "reviewed-invocation",
                "the retirement is stamped with this invocation's own token"
            );
            core.reply(&write["id"], json!({"version": 7})).await;
            // Exactly one CAS attempt: a replay would re-read the document
            // first, and no request of any kind follows this write. The
            // window is a bounded observation, not an open-ended wait.
            let late =
                tokio::time::timeout(std::time::Duration::from_secs(2), core.try_read_frame())
                    .await
                    .unwrap_or(None);
            assert_eq!(late, None, "a retirement is never replayed");
        });
        let Action::CancelSession(cancel) =
            session::retract(&view(), &stored(Stage::Reserved, None)).unwrap()
        else {
            panic!("expected a retirement");
        };
        store
            .submit(Request {
                core: "core-fake-1".into(),
                action: Action::CancelSession(cancel),
            })
            .unwrap();
        let answer = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap()
            .expect("a lost retirement receipt is a typed answer, not a transport error");
        let Outcome::Session(result) = answer else {
            panic!("a retirement answers with its session identity");
        };
        assert_eq!(result.identity.request, REQUEST, "the original id is kept");
        assert_eq!(
            result.identity.stage,
            Stage::Reserved,
            "a lost receipt never reports the retirement as done"
        );
        assert!(
            matches!(&result.status, SessionStatus::Unknown(reason)
                if reason.contains("may have landed")),
            "{:?}",
            result.status
        );
        assert!(
            result.written.is_none(),
            "an unobserved write is not published"
        );
        drop(store);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_claim_that_wins_before_the_retirement_refuses_without_a_write() {
        let (mut store, mut core) = store();
        let claimed = json!({"schema":1,"sessions":{REQUEST:
            {"core":"core-fake-1","route":"Local","request":REQUEST,
             "stage":"claimed","cwd":"/home/user","argv":[],
             "claimant":"another-invocation"}}});
        let server = tokio::spawn(async move {
            hello(&mut core, &["doc.get", "doc.set"]).await;
            let read = next(&mut core, "doc.get").await;
            core.reply(&read["id"], json!({"value":claimed,"version":3}))
                .await;
            assert_eq!(
                core.try_read_frame().await,
                None,
                "a refused retirement writes nothing"
            );
        });
        let Action::CancelSession(cancel) =
            session::retract(&view(), &stored(Stage::Reserved, None)).unwrap()
        else {
            panic!("expected a retirement");
        };
        store
            .submit(Request {
                core: "core-fake-1".into(),
                action: Action::CancelSession(cancel),
            })
            .unwrap();
        let answer = tokio::time::timeout(testcore::DEADLINE, store.results.recv())
            .await
            .unwrap()
            .unwrap()
            .expect("a refused retirement is a typed answer");
        let Outcome::Session(result) = answer else {
            panic!("a retirement answers with its session identity");
        };
        assert_eq!(result.identity.stage, Stage::Reserved);
        assert!(
            matches!(&result.status, SessionStatus::Denied(reason)
                if reason.contains("reconciled")),
            "{:?}",
            result.status
        );
        // The same: the refused retirement's EOF is this store's own end.
        drop(store);
        server.await.unwrap();
    }
}
