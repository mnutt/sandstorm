use super::*;

#[tokio::test]
#[ignore = "requires bundled mongod7; owns a temporary replica set"]
async fn background_activity_requires_its_original_generation_after_staging() {
    let (_directory, _mongo, repo) = super::super::test_replica::fixture().await;
    let grains = repo.db.collection::<Document>("grains");
    let notices = repo.db.collection::<Document>("notifications");
    grains
        .insert_one(doc! {
            "_id":"grain","userId":"owner","private":true,
            "cachedViewInfo":{"eventTypes":[{"notifySubscribers":true,"suppressUnread":true}]}
        })
        .await
        .unwrap();
    let mut message = capnp::message::Builder::new_default();
    let reader = message.init_root::<activity_event::Builder>().into_reader();
    let old = GrainActivity::read(reader, 0).unwrap();
    let new = GrainActivity::read(reader, 1).unwrap();
    assert_eq!(
        repo.activity_type_is_current("grain", 0, 0).await.unwrap(),
        Some(true)
    );
    grains
        .update_one(
            doc! {"_id":"grain"},
            doc! {"$set":{
                "rustPendingUpgrade":true, "rustUpgradeGeneration":1i64
            }},
        )
        .await
        .unwrap();
    for event in [&old, &new] {
        assert!(matches!(
            repo.record_activity("grain", event, None).await,
            Err(Error::GrainUnavailable)
        ));
    }
    grains
        .update_one(
            doc! {"_id":"grain"},
            doc! {"$unset":{"rustPendingUpgrade":1}},
        )
        .await
        .unwrap();
    assert!(matches!(
        repo.record_activity("grain", &old, None).await,
        Err(Error::GrainUnavailable)
    ));
    assert_eq!(notices.count_documents(doc! {}).await.unwrap(), 0);
    assert!(matches!(
        repo.record_activity("grain", &new, None).await,
        Err(Error::GrainUnavailable)
    ));
    use crate::app_services::activity::{read_activity, Source};
    use crate::sandstorm_capnp::grain_capnp::ui_view;
    use std::{cell::Cell, rc::Rc};
    struct BackgroundView(Rc<Cell<u32>>);
    impl ui_view::Server for BackgroundView {
        async fn get_view_info(
            self: Rc<Self>,
            _: ui_view::GetViewInfoParams,
            mut out: ui_view::GetViewInfoResults,
        ) -> capnp::Result<()> {
            self.0.set(self.0.get() + 1);
            let mut info = out.get();
            info.reborrow().init_permissions(1).get(0).set_name("read");
            let mut kind = info.init_event_types(1).get(0);
            kind.reborrow()
                .init_required_permission()
                .set_permission_index(0);
            kind.set_notify_subscribers(true);
            kind.set_suppress_unread(true);
            kind.init_verb_phrase().set_default_text("new verb");
            Ok(())
        }
    }
    repo.cache_background_schema("grain", 0, doc! {})
        .await
        .unwrap();
    assert_eq!(
        repo.activity_type_is_current("grain", 0, 1).await.unwrap(),
        None
    );
    tokio::task::LocalSet::new()
        .run_until(async {
            let calls = Rc::new(Cell::new(0));
            let view: ui_view::Client = capnp_rpc::new_client(BackgroundView(calls.clone()));
            for _ in 0..2 {
                assert!(read_activity(
                    &repo,
                    "grain",
                    reader,
                    Source::Background {
                        generation: 1,
                        view: Some(view.clone())
                    }
                )
                .await
                .unwrap()
                .is_some());
            }
            assert_eq!(calls.get(), 1);
        })
        .await;
    // A concurrent refresher which already obtained its response cannot replace the winner.
    repo.cache_background_schema("grain", 1, doc! {})
        .await
        .unwrap();
    repo.record_activity("grain", &new, None).await.unwrap();
    assert_eq!(
        notices
            .count_documents(doc! {"userId":"owner","count":1,"text.defaultText":"new verb"})
            .await
            .unwrap(),
        1
    );
    assert!(grains
        .find_one(
            doc! {"_id":"grain","cachedViewInfo.permissions":{"$exists":false},
            "cachedViewInfo.rustBackgroundActivity.permissions.0.name":"read"}
        )
        .await
        .unwrap()
        .is_some());
    // An unversioned writer replaces the whole cached schema.
    grains
        .update_one(
            doc! {"_id":"grain"},
            doc! {"$set":{"cachedViewInfo":{
                "eventTypes":[{"notifySubscribers":true}]
            }}},
        )
        .await
        .unwrap();
    assert!(matches!(
        repo.record_activity("grain", &new, None).await,
        Err(Error::GrainUnavailable)
    ));
}
