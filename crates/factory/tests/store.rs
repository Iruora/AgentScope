use agentscope_factory::item::{ItemKind, NewItem, SourceKind};
use agentscope_factory::{FactoryStore, ItemEvent, ItemState, StoreError};

fn new(source: SourceKind, r: &str, title: &str) -> NewItem {
    NewItem {
        source,
        source_ref: r.into(),
        title: title.into(),
        kind: ItemKind::Bug,
        body: "body".into(),
        acceptance: vec!["it works".into()],
        labels: vec!["factory".into()],
        link: None,
    }
}

const REPO: &str = "/work/app";

#[test]
fn queue_order_is_priority_then_age() {
    let mut s = FactoryStore::open_in_memory().unwrap();
    let low = s.add(REPO, new(SourceKind::App, "", "low"), 4).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let urgent = s
        .add(REPO, new(SourceKind::Jira, "APP-1", "urgent"), 0)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let urgent2 = s
        .add(REPO, new(SourceKind::Github, "o/r#2", "urgent too"), 0)
        .unwrap();
    s.add("/other/repo", new(SourceKind::App, "", "elsewhere"), 0)
        .unwrap();

    let order: Vec<_> = s
        .list(REPO, &[])
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(
        order,
        vec![urgent.id.clone(), urgent2.id.clone(), low.id.clone()]
    );

    let got = s.claim_next(REPO, "loop-1", 3).unwrap().unwrap();
    assert_eq!(got.id, urgent.id);
    assert_eq!(got.state, ItemState::Claimed);
    assert_eq!(got.claimed_by.as_deref(), Some("loop-1"));
    assert_eq!(
        s.claim_next(REPO, "loop-2", 3).unwrap().unwrap().id,
        urgent2.id
    );
    assert_eq!(s.running_count(REPO).unwrap(), 2);
    assert_eq!(s.claim_next(REPO, "loop-3", 3).unwrap().unwrap().id, low.id);
    assert!(s.claim_next(REPO, "loop-4", 3).unwrap().is_none());
}

#[test]
fn polling_the_same_source_item_keeps_one() {
    let mut s = FactoryStore::open_in_memory().unwrap();
    let a = s
        .add(REPO, new(SourceKind::Jira, "APP-7", "first"), 2)
        .unwrap();
    let b = s
        .add(REPO, new(SourceKind::Jira, "APP-7", "renamed"), 2)
        .unwrap();
    assert_eq!(a.id, b.id);
    assert_eq!(s.list(REPO, &[]).unwrap().len(), 1);
    // App items have no source ref and are always new.
    s.add(REPO, new(SourceKind::App, "", "x"), 2).unwrap();
    s.add(REPO, new(SourceKind::App, "", "x"), 2).unwrap();
    assert_eq!(s.list(REPO, &[]).unwrap().len(), 3);
}

#[test]
fn a_full_run_is_recorded() {
    let mut s = FactoryStore::open_in_memory().unwrap();
    let item = s.add(REPO, new(SourceKind::App, "", "fix it"), 0).unwrap();
    let id = item.id.clone();
    s.claim_next(REPO, "loop-1", 3).unwrap();
    for e in [
        ItemEvent::BuildContext,
        ItemEvent::StartAct,
        ItemEvent::ActDone,
        ItemEvent::VerifyFailed {
            reason: "1 check".into(),
        },
        ItemEvent::ActDone,
        ItemEvent::VerifyPassed {
            review_url: Some("https://example/pr/1".into()),
        },
    ] {
        s.apply(&id, &e, 3).unwrap();
    }
    let now = s.get(&id).unwrap();
    assert_eq!((now.state, now.tries), (ItemState::InReview, 2));
    assert_eq!(now.claimed_by.as_deref(), Some("loop-1"));

    let after = s
        .apply(
            &id,
            &ItemEvent::RequestChanges {
                note: "shared message".into(),
                by: "you".into(),
            },
            3,
        )
        .unwrap();
    assert_eq!(
        (after.state, after.tries, after.claimed_by),
        (ItemState::Queued, 0, None)
    );

    let ev = s.events(&id).unwrap();
    let names: Vec<_> = ev.iter().map(|e| e.event.name()).collect();
    assert_eq!(
        names,
        [
            "claim",
            "build_context",
            "start_act",
            "act_done",
            "verify_failed",
            "act_done",
            "verify_passed",
            "request_changes"
        ]
    );
    assert_eq!(ev[4].to, ItemState::Acting);
    assert_eq!(ev[4].tries, 2);
    assert!(
        matches!(&ev[7].event, ItemEvent::RequestChanges { note, .. } if note == "shared message")
    );
}

#[test]
fn a_bad_event_changes_nothing() {
    let mut s = FactoryStore::open_in_memory().unwrap();
    let item = s.add(REPO, new(SourceKind::App, "", "x"), 0).unwrap();
    let err = s
        .apply(
            &item.id,
            &ItemEvent::Approve {
                note: None,
                by: "you".into(),
            },
            3,
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::Transition(_)), "{err}");
    assert_eq!(s.get(&item.id).unwrap().state, ItemState::Queued);
    assert!(s.events(&item.id).unwrap().is_empty());
    assert!(matches!(
        s.get(&agentscope_factory::ItemId("nope".into())),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn reopening_keeps_items_and_two_connections_share_the_queue() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("factory.sqlite");
    let id = {
        let mut s = FactoryStore::open(&path).unwrap();
        s.add(REPO, new(SourceKind::App, "", "kept"), 1).unwrap().id
    };
    let mut a = FactoryStore::open(&path).unwrap();
    let mut b = FactoryStore::open(&path).unwrap();
    assert_eq!(a.get(&id).unwrap().title, "kept");
    assert!(a.claim_next(REPO, "a", 3).unwrap().is_some());
    assert!(b.claim_next(REPO, "b", 3).unwrap().is_none());
}

#[test]
fn example_factory_files_parse() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/factory");
    for f in ["default.yml", "jira-gitlab.yml"] {
        let text = std::fs::read_to_string(root.join(f)).unwrap();
        agentscope_factory::FactoryConfig::parse(&text).unwrap_or_else(|e| panic!("{f}: {e}"));
    }
}
