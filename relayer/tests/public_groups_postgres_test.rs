//! Postgres public-group store: groups, seq assignment, nonce idempotency, signatures,
//! deletes, hiding, reports and the mentions notification mode.
//! Run with: DATABASE_URL=postgres://... cargo test --test public_groups_postgres_test -- --ignored

use chrono::Utc;
use uuid::Uuid;

use messaging_relayer::models::public_group::{REPORT_DISMISSED, REPORT_OPEN};
use messaging_relayer::models::{
    ConversationPreferencesPatch, PublicGroup, PublicMessage, PublicMessageSignature, PublicReport,
};
use messaging_relayer::storage::public_groups::PostgresPublicGroupStore;
use messaging_relayer::storage::{create_postgres_storage, PublicGroupStore};

fn database_url() -> String {
    std::env::var("DATABASE_URL").expect("DATABASE_URL required")
}

fn unique_group() -> String {
    format!("0x{}", Uuid::new_v4().simple())
}

fn message(group: &str, sender: &str, nonce: &str) -> PublicMessage {
    PublicMessage {
        id: Uuid::new_v4(),
        group_id: group.to_string(),
        seq: 0,
        sender: sender.to_string(),
        kind: "text".to_string(),
        text: format!("hello {nonce}"),
        shared_post_address: None,
        reply_to: None,
        mentions: vec!["0xbob".to_string()],
        nonce: nonce.to_string(),
        client_created_at_ms: 1,
        key_id: vec![7; 32],
        created_at: Utc::now(),
        deleted_at: None,
        deleted_by: None,
        hidden_at: None,
        attachments: vec![],
    }
}

fn signature(multisig: bool) -> PublicMessageSignature {
    PublicMessageSignature {
        signature: vec![3; 3309],
        public_key: vec![4; 1952],
        multisig_public_key: multisig.then(|| vec![5; 100]),
        member_index: multisig.then_some(1),
    }
}

fn report(group: &str, message_id: Option<Uuid>, reporter: &str) -> PublicReport {
    PublicReport {
        id: Uuid::new_v4(),
        group_id: group.to_string(),
        message_id,
        reporter: reporter.to_string(),
        reason: "spam".to_string(),
        note: None,
        status: REPORT_OPEN.to_string(),
        created_at: Utc::now(),
        resolved_at: None,
    }
}

async fn store_with_group() -> (std::sync::Arc<PostgresPublicGroupStore>, String) {
    let store = PostgresPublicGroupStore::connect(&database_url()).await.unwrap();
    let group = unique_group();
    let mut row = PublicGroup::new(group.clone(), "u".into(), "0xalice".into(), "Room".into(), Utc::now());
    row.handle = Some(format!("h{}", &group[2..12]));
    row.staff.push("0xmod".into());
    row.link_allowlist = vec!["example.com".into()];
    store.upsert_group(&row).await.unwrap();
    (store, group)
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing at a test Postgres database"]
async fn groups_round_trip_and_keep_order_on_upsert() {
    let (store, group) = store_with_group().await;
    store
        .insert_message(message(&group, "0xalice", "n1"), signature(false))
        .await
        .unwrap();

    let mut row = store
        .load_groups()
        .await
        .unwrap()
        .into_iter()
        .find(|g| g.group_id == group)
        .unwrap();
    assert_eq!(row.last_order, 1);
    assert_eq!(row.staff, vec!["0xalice".to_string(), "0xmod".to_string()]);
    assert_eq!(row.link_allowlist, vec!["example.com".to_string()]);

    row.name = "Renamed".into();
    row.last_order = 0;
    store.upsert_group(&row).await.unwrap();
    let reloaded = store
        .load_groups()
        .await
        .unwrap()
        .into_iter()
        .find(|g| g.group_id == group)
        .unwrap();
    assert_eq!(reloaded.name, "Renamed");
    assert_eq!(reloaded.last_order, 1, "upsert never moves the message counter");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing at a test Postgres database"]
async fn seq_nonce_signature_paging_and_delete() {
    let (store, group) = store_with_group().await;
    let first = store
        .insert_message(message(&group, "0xalice", "n1"), signature(true))
        .await
        .unwrap();
    let second = store
        .insert_message(message(&group, "0xalice", "n2"), signature(false))
        .await
        .unwrap();
    let repeat = store
        .insert_message(message(&group, "0xalice", "n1"), signature(false))
        .await
        .unwrap();
    assert!(first.created && second.created && !repeat.created);
    assert_eq!((first.message.seq, second.message.seq), (1, 2));
    assert_eq!(repeat.message.id, first.message.id);
    assert_eq!(repeat.message.mentions, vec!["0xbob".to_string()]);

    let sig = store.get_signature(first.message.id).await.unwrap().unwrap();
    assert_eq!(sig.signature.len(), 3309);
    assert_eq!(sig.public_key.len(), 1952);
    assert_eq!(sig.member_index, Some(1));

    let newest = store.list_messages(&group, None, None, 1).await.unwrap();
    assert_eq!(newest.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![2]);
    let older = store.list_messages(&group, Some(2), None, 10).await.unwrap();
    assert_eq!(older.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![1]);
    let newer = store.list_messages(&group, None, Some(1), 10).await.unwrap();
    assert_eq!(newer.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![2]);

    let deleted = store
        .delete_message(first.message.id, "0xmod")
        .await
        .unwrap()
        .unwrap();
    assert!(deleted.deleted_at.is_some());
    assert_eq!(deleted.deleted_by.as_deref(), Some("0xmod"));
    let again = store
        .delete_message(first.message.id, "0xother")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.deleted_by.as_deref(), Some("0xmod"), "first deleter is kept");

    let missing_group = store
        .insert_message(message(&unique_group(), "0xalice", "n"), signature(false))
        .await;
    assert!(missing_group.is_err());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing at a test Postgres database"]
async fn concurrent_posts_get_distinct_seqs() {
    let (store, group) = store_with_group().await;
    let mut handles = Vec::new();
    for i in 0..20 {
        let store = store.clone();
        let group = group.clone();
        handles.push(tokio::spawn(async move {
            store
                .insert_message(message(&group, "0xalice", &format!("c{i}")), signature(false))
                .await
                .unwrap()
                .message
                .seq
        }));
    }
    let mut seqs = Vec::new();
    for h in handles {
        seqs.push(h.await.unwrap());
    }
    seqs.sort();
    assert_eq!(seqs, (1..=20).collect::<Vec<i64>>());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing at a test Postgres database"]
async fn reports_hiding_and_resolution() {
    let (store, group) = store_with_group().await;
    let msg = store
        .insert_message(message(&group, "0xalice", "r1"), signature(false))
        .await
        .unwrap()
        .message;

    assert!(store.insert_report(report(&group, Some(msg.id), "0xb")).await.unwrap());
    assert!(!store.insert_report(report(&group, Some(msg.id), "0xb")).await.unwrap(), "one per reporter");
    assert!(store.insert_report(report(&group, Some(msg.id), "0xc")).await.unwrap());
    assert!(store.insert_report(report(&group, None, "0xb")).await.unwrap(), "group report is a separate target");
    assert!(!store.insert_report(report(&group, None, "0xb")).await.unwrap());

    assert_eq!(store.count_open_message_reporters(msg.id).await.unwrap(), 2);
    assert_eq!(store.count_open_group_reports(&group).await.unwrap(), (3, 2));

    let hidden = store.set_message_hidden(msg.id, true).await.unwrap().unwrap();
    assert!(hidden.hidden_at.is_some());
    let open = store.list_reports(REPORT_OPEN, 500).await.unwrap();
    assert!(open.iter().filter(|r| r.group_id == group).count() == 3);

    assert_eq!(store.resolve_reports(&group, Some(msg.id), REPORT_DISMISSED).await.unwrap(), 2);
    assert_eq!(store.count_open_group_reports(&group).await.unwrap(), (1, 1));
    assert_eq!(store.resolve_reports(&group, None, REPORT_DISMISSED).await.unwrap(), 1);
    let shown = store.set_message_hidden(msg.id, false).await.unwrap().unwrap();
    assert!(shown.hidden_at.is_none());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing at a test Postgres database"]
async fn mentions_notification_mode_is_stored_and_listed() {
    let storage = create_postgres_storage(&database_url()).await.unwrap();
    let group = unique_group();
    for (wallet, mode) in [("0xa", "all"), ("0xb", "mentions"), ("0xc", "all")] {
        storage
            .upsert_conversation_preferences(
                &group,
                wallet,
                ConversationPreferencesPatch {
                    notification_mode: Some(mode.to_string()),
                    receipt_mode: None,
                    hide_online_presence: None,
                    archived: None,
                },
            )
            .await
            .unwrap();
    }
    let mut all = storage
        .list_wallets_with_notification_mode(&group, "all")
        .await
        .unwrap();
    all.sort();
    assert_eq!(all, vec!["0xa".to_string(), "0xc".to_string()]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires DATABASE_URL pointing at a test Postgres database"]
async fn notify_fans_public_messages_out_to_subscribers() {
    use std::sync::Arc;
    use std::time::Duration;

    use messaging_relayer::auth::InMemoryMembershipStore;
    use messaging_relayer::services::public_groups::PublicGroupRegistry;
    use messaging_relayer::services::realtime::{PublicFrame, RealtimeEvent};
    use messaging_relayer::services::{PgListenerService, RealtimeHub};

    let (store, group) = store_with_group().await;
    let registry = Arc::new(PublicGroupRegistry::new(store.clone()));
    registry.load().await.unwrap();
    let hub = Arc::new(RealtimeHub::new());
    let listener = PgListenerService::new(
        database_url(),
        create_postgres_storage(&database_url()).await.unwrap(),
        hub.clone(),
        Arc::new(InMemoryMembershipStore::new()),
        registry.clone(),
    );
    tokio::spawn(async move { listener.run().await });
    let mut rx = hub.subscribe_public(&group);
    // LISTEN is set up asynchronously.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let inserted = store
        .insert_message(message(&group, "0xalice", "live"), signature(false))
        .await
        .unwrap()
        .message;
    let frame = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("frame within 5s")
        .unwrap();
    let RealtimeEvent::PublicMessage(frame) = frame else {
        panic!("expected a public message frame");
    };
    assert_eq!(frame.event_type, PublicFrame::Created.event_type());
    assert_eq!(frame.message.id, inserted.id);
    assert_eq!(frame.message.text.as_deref(), Some("hello live"));
    assert_eq!(registry.get(&group).unwrap().last_order, 1, "discovery ordering updated");

    store.set_message_hidden(inserted.id, true).await.unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("hide frame within 5s")
        .unwrap();
    let RealtimeEvent::PublicMessage(frame) = frame else {
        panic!("expected a public message frame");
    };
    assert_eq!(frame.event_type, PublicFrame::Withheld.event_type());
    assert!(frame.message.text.is_none());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing at a test Postgres database"]
async fn attachments_link_to_their_message() {
    use messaging_relayer::models::PublicAttachment;

    let (store, group) = store_with_group().await;
    let attachment = PublicAttachment {
        id: Uuid::new_v4(),
        group_id: group.clone(),
        uploader: "0xalice".into(),
        mime_type: "image/png".into(),
        size: 42,
        hash: "ab".into(),
        message_id: None,
        created_at: Utc::now(),
        width: Some(1080),
        height: Some(1920),
    };
    store.insert_attachment(attachment.clone()).await.unwrap();
    let mut msg = message(&group, "0xalice", "att");
    msg.attachments = vec![attachment.to_ref()];
    let stored = store.insert_message(msg, signature(false)).await.unwrap().message;

    let linked = store.get_attachment(attachment.id).await.unwrap().unwrap();
    assert_eq!(linked.message_id, Some(stored.id));
    assert_eq!((linked.width, linked.height), (Some(1080), Some(1920)));
    let read = store.get_message(stored.id).await.unwrap().unwrap();
    assert_eq!(read.attachments, vec![attachment.to_ref()]);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing at a test Postgres database"]
async fn addressed_count_covers_mentions_and_replies() {
    let (store, group) = store_with_group().await;
    let with = |sender: &str, nonce: &str, mentions: Vec<String>, reply_to: Option<Uuid>| {
        let mut m = message(&group, sender, nonce);
        m.mentions = mentions;
        m.reply_to = reply_to;
        m
    };
    let mine = store
        .insert_message(with("0xbob", "n1", vec![], None), signature(false))
        .await
        .unwrap()
        .message;
    for (nonce, mentions, reply_to) in [
        ("n2", vec!["0xbob".to_string()], None),
        ("n3", vec![], Some(mine.id)),
        ("n4", vec![], None),
    ] {
        store
            .insert_message(with("0xalice", nonce, mentions, reply_to), signature(false))
            .await
            .unwrap();
    }
    let hidden = store
        .insert_message(with("0xalice", "n5", vec!["0xbob".to_string()], None), signature(false))
        .await
        .unwrap()
        .message;
    store.set_message_hidden(hidden.id, true).await.unwrap();

    assert_eq!(store.count_addressed_after(&group, "0xbob", 0, 100, &[]).await.unwrap(), 2);
    assert_eq!(store.count_addressed_after(&group, "0xbob", 2, 100, &[]).await.unwrap(), 1);
    assert_eq!(store.count_addressed_after(&group, "0xbob", 0, 1, &[]).await.unwrap(), 1);
    assert_eq!(store.count_addressed_after(&group, "0xalice", 0, 100, &[]).await.unwrap(), 0);
    let recent = store
        .recent_activity(chrono::Utc::now() - chrono::Duration::hours(1), 100)
        .await
        .unwrap();
    let ours: Vec<_> = recent.iter().filter(|(g, _, _)| g == &group).collect();
    assert_eq!(ours.len(), 4);
    assert!(ours.windows(2).all(|w| w[0].2 <= w[1].2));
    let blocked = vec!["0xalice".to_string()];
    assert_eq!(store.count_addressed_after(&group, "0xbob", 0, 100, &blocked).await.unwrap(), 0);

    store.set_reaction(&mine, "0xalice", "\u{1f525}", true).await.unwrap();
    store.set_reaction(&mine, "0xalice", "\u{2764}\u{fe0f}", true).await.unwrap();
    store.set_reaction(&mine, "0xcarol", "\u{2764}\u{fe0f}", true).await.unwrap();
    let all = store.reaction_summaries(&[mine.id], None, &[]).await.unwrap();
    assert_eq!(all[&mine.id].len(), 2);
    let visible = store.reaction_summaries(&[mine.id], None, &blocked).await.unwrap();
    let list = &visible[&mine.id];
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].count, 1);
    assert_eq!(list[0].reactors, vec!["0xcarol".to_string()]);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing at a test Postgres database"]
async fn takedown_restrictions_and_removals_persist() {
    use messaging_relayer::models::{PublicRemoval, PublicRestriction};

    let (store, group) = store_with_group().await;
    let mut row = store
        .load_groups()
        .await
        .unwrap()
        .into_iter()
        .find(|g| g.group_id == group)
        .unwrap();
    assert!(row.taken_down_at.is_none());
    row.taken_down_at = Some(Utc::now());
    store.upsert_group(&row).await.unwrap();
    let reloaded = store
        .load_groups()
        .await
        .unwrap()
        .into_iter()
        .find(|g| g.group_id == group)
        .unwrap();
    assert!(reloaded.is_taken_down());

    let wallet = format!("0x{}", Uuid::new_v4().simple());
    assert!(store.get_restriction(&wallet).await.unwrap().is_none());
    let until = Utc::now() + chrono::Duration::hours(24);
    store
        .set_restriction(PublicRestriction {
            wallet: wallet.to_uppercase().replace("0X", "0x"),
            kind: "muted".into(),
            until: Some(until),
            reason: Some("Spam".into()),
            created_at: Utc::now(),
        })
        .await
        .unwrap();
    let muted = store.get_restriction(&wallet).await.unwrap().unwrap();
    assert_eq!(muted.kind, "muted");
    assert!(muted.is_active(Utc::now()));
    assert!(!muted.is_active(until + chrono::Duration::seconds(1)));
    store
        .set_restriction(PublicRestriction {
            wallet: wallet.clone(),
            kind: "banned".into(),
            until: None,
            reason: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();
    assert_eq!(store.get_restriction(&wallet).await.unwrap().unwrap().kind, "banned");
    assert!(store.clear_restriction(&wallet).await.unwrap());
    assert!(!store.clear_restriction(&wallet).await.unwrap());

    let inserted = store
        .insert_message(message(&group, "0xalice", "rm1"), signature(false))
        .await
        .unwrap();
    let removal = PublicRemoval {
        message_id: inserted.message.id,
        group_id: group.clone(),
        sender: "0xalice".into(),
        poster_label: Some("Alice @alice".into()),
        rule: "Spam".into(),
        removed_at: Utc::now(),
    };
    store.record_removal(removal.clone()).await.unwrap();
    store.record_removal(removal.clone()).await.unwrap();
    store.forget_removal(inserted.message.id).await.unwrap();
    store.record_removal(removal.clone()).await.unwrap();
    let taken: Vec<PublicRemoval> = store
        .take_undigested_removals()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.group_id == group)
        .collect();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].poster_label.as_deref(), Some("Alice @alice"));
    let again: Vec<PublicRemoval> = store
        .take_undigested_removals()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.group_id == group)
        .collect();
    assert!(again.is_empty());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL pointing at a test Postgres database"]
async fn membership_lines_are_unsigned_idempotent_and_never_unread() {
    create_postgres_storage(&database_url()).await.unwrap();
    let (store, group) = store_with_group().await;
    let at = Utc::now();
    let joined = store
        .insert_system_message(PublicMessage::system(&group, "0xBob", "member_joined", "tx:3", at))
        .await
        .unwrap();
    let replay = store
        .insert_system_message(PublicMessage::system(&group, "0xbob", "member_joined", "tx:3", at))
        .await
        .unwrap();
    assert!(joined.created && !replay.created);
    assert_eq!(replay.message.id, joined.message.id);
    assert_eq!(joined.message.seq, 1);
    let text = store
        .insert_message(message(&group, "0xalice", "n1"), signature(false))
        .await
        .unwrap();
    assert_eq!(text.message.seq, 2);

    let page = store.list_messages(&group, None, None, 10).await.unwrap();
    assert_eq!(page.len(), 2);
    assert!(page[0].is_system() && page[0].key_id.is_empty() && page[0].sender == "0xbob");
    assert!(store.get_signature(joined.message.id).await.unwrap().is_none());
    assert_eq!(store.count_unread_after(&group, "0xcarol", 0, 100, &[]).await.unwrap(), 1);
    assert_eq!(store.count_unread_after(&group, "0xalice", 0, 100, &[]).await.unwrap(), 0);

    let row = store.load_groups().await.unwrap().into_iter().find(|g| g.group_id == group).unwrap();
    assert_eq!(row.last_order, 2);
}
