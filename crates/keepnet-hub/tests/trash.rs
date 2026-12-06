//! The trash over the real agent: listing, restore, purge, empty and the
//! automatic purge.

mod common;
#[path = "fileops_env/mod.rs"]
mod env;

use env::{Env, error_code, statuses};
use keepnet_hub::http::trash::purge_expired_now;
use keepnet_proto::api::{ItemStatus, PurgeResponse, TrashItem};
use keepnet_proto::routes;
use serde_json::json;

async fn trash_paths(env: &Env, rels: &[&str]) -> Vec<TrashItem> {
    let paths: Vec<String> = rels.iter().map(|r| env.p(r)).collect();
    let b = env.batch(routes::NODE_TRASH, json!({"paths": paths})).await;
    assert!(
        b.results.iter().all(|r| r.status == ItemStatus::Done),
        "{b:?}"
    );
    b.results
        .into_iter()
        .map(|r| r.trash_item.unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn list_restore_and_name_clashes() {
    let env = Env::start().await;
    env.write("a.txt", "first");
    env.write("dir/inner/b.txt", "second");
    env.write("dir/c.txt", "third");

    let a = trash_paths(&env, &["a.txt"]).await.remove(0);
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let dir = trash_paths(&env, &["dir"]).await.remove(0);

    let list = env.trash().await;
    assert_eq!(list.nodes.len(), 1);
    let n = &list.nodes[0];
    assert!(n.online && n.writable && n.error.is_none(), "{n:?}");
    let ids: Vec<&str> = n.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, [dir.id.as_str(), a.id.as_str()], "newest first");
    assert_eq!(n.items[0].original_path, env.p("dir"));
    assert!(n.items[0].trash_dir.ends_with(".keepnet-trash"));

    // Restore the file to its original place.
    let b = env
        .batch(routes::NODE_TRASH_RESTORE, json!({"ids": [a.id]}))
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert_eq!(b.results[0].source, a.id);
    assert_eq!(b.results[0].entry.as_ref().unwrap().path, env.p("a.txt"));
    assert_eq!(env.read("a.txt"), "first");
    assert_eq!(env.trash_items().await.len(), 1);

    // The original path is taken now: the folder comes back under a new name.
    env.write("dir/other.txt", "taken");
    let b = env
        .batch(routes::NODE_TRASH_RESTORE, json!({"ids": [dir.id]}))
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert_eq!(b.results[0].entry.as_ref().unwrap().path, env.p("dir (1)"));
    assert_eq!(env.read("dir (1)/inner/b.txt"), "second");
    assert_eq!(env.read("dir/other.txt"), "taken");
    assert!(env.trash_items().await.is_empty());

    // A restored file whose name is taken becomes `name (1).ext`.
    let a = trash_paths(&env, &["a.txt"]).await.remove(0);
    env.write("a.txt", "newer");
    let b = env
        .batch(routes::NODE_TRASH_RESTORE, json!({"ids": [a.id]}))
        .await;
    assert_eq!(b.results[0].entry.as_ref().unwrap().name, "a (1).txt");
    assert_eq!(env.read("a (1).txt"), "first");
    assert_eq!(env.read("a.txt"), "newer");

    // Missing parent folders are recreated.
    env.write("deep/er/x.txt", "x");
    let x = trash_paths(&env, &["deep/er/x.txt"]).await.remove(0);
    std::fs::remove_dir_all(env.disk("deep")).unwrap();
    let b = env
        .batch(routes::NODE_TRASH_RESTORE, json!({"ids": [x.id]}))
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert_eq!(env.read("deep/er/x.txt"), "x");

    // Unknown ids fail per item and the rest still runs.
    let y = {
        env.write("y.txt", "y");
        trash_paths(&env, &["y.txt"]).await.remove(0)
    };
    let bogus = format!("{}/1-deadbeef", y.trash_dir);
    let b = env
        .batch(routes::NODE_TRASH_RESTORE, json!({"ids": [bogus, y.id]}))
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Failed, ItemStatus::Done]);
    assert_eq!(error_code(&b.results[0]), "not_found");

    let rows = env.audit_rows("file.restore").await;
    assert_eq!(rows[0].1, "ok", "{rows:?}");
    assert!(rows.iter().any(|r| r.1 == "not_found"), "{rows:?}");
    let ok: Vec<_> = rows.iter().filter(|r| r.1 == "ok").collect();
    assert_eq!(ok.len(), 5);
    assert!(ok.iter().all(|r| r.2 == "from the trash"));
    assert!(
        ok.iter()
            .any(|r| r.0 == format!("node-a:{}", env.p("dir (1)"))),
        "the target is where it was restored to: {rows:?}"
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn purge_and_empty() {
    let env = Env::start().await;
    for n in ["a", "b", "c", "d"] {
        env.write(&format!("{n}.txt"), n);
    }
    let items = trash_paths(&env, &["a.txt", "b.txt", "c.txt", "d.txt"]).await;
    assert_eq!(env.trash_items().await.len(), 4);

    let bogus = format!("{}/1-deadbeef", items[0].trash_dir);
    let b = env
        .batch(
            routes::NODE_TRASH_PURGE,
            json!({"ids": [items[0].id, bogus, items[1].id]}),
        )
        .await;
    assert_eq!(
        statuses(&b),
        [ItemStatus::Done, ItemStatus::Failed, ItemStatus::Done]
    );
    assert_eq!(error_code(&b.results[1]), "not_found");
    let left = env.trash_items().await;
    let mut left_ids: Vec<_> = left.iter().map(|i| i.id.clone()).collect();
    left_ids.sort();
    let mut want = vec![items[2].id.clone(), items[3].id.clone()];
    want.sort();
    assert_eq!(left_ids, want);
    assert!(
        !std::path::Path::new(&items[0].id).exists(),
        "gone from disk"
    );

    // An id that isn't inside a trash folder is refused and nothing is deleted.
    env.write("precious.txt", "p");
    let outside = env.p("precious.txt");
    for template in [routes::NODE_TRASH_PURGE, routes::NODE_TRASH_RESTORE] {
        let b = env.batch(template, json!({"ids": [outside]})).await;
        assert_eq!(statuses(&b), [ItemStatus::Failed], "{template}");
    }
    assert_eq!(env.read("precious.txt"), "p");

    let (status, v) = env.post(routes::NODE_TRASH_PURGE, json!({"ids": []})).await;
    assert_eq!(status, 400, "{v}");

    let (status, v) = env.post(routes::NODE_TRASH_EMPTY, json!({})).await;
    assert_eq!(status, 200, "{v}");
    let r: PurgeResponse = serde_json::from_value(v).unwrap();
    assert_eq!(r.purged, 2);
    assert!(env.trash_items().await.is_empty());
    let (_, v) = env.post(routes::NODE_TRASH_EMPTY, json!({})).await;
    assert_eq!(v["purged"], 0);

    let rows = env.audit_rows("file.purge").await;
    let results: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
    // Newest first: the refused outside id, then the first batch.
    assert_eq!(&results[1..], ["ok", "not_found", "ok"], "{rows:?}");
    assert_ne!(results[0], "ok");
    assert_eq!(rows[3].0, format!("node-a:{}", items[0].id));
    let rows = env.audit_rows("trash.empty").await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1], ("node-a".into(), "ok".into(), "2 items".into()));
    assert_eq!(rows[0].2, "0 items");
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_node_is_listed_sorted() {
    let env = Env::start().await;
    env.write("a.txt", "a");
    trash_paths(&env, &["a.txt"]).await;
    env.enroll("aaa-offline").await;
    let _old = env.read_only_agent("zzz-old").await;

    let list = env.trash().await;
    let names: Vec<&str> = list.nodes.iter().map(|n| n.node.as_str()).collect();
    assert_eq!(names, ["aaa-offline", "node-a", "zzz-old"]);

    let off = &list.nodes[0];
    assert!(!off.online && !off.writable && off.items.is_empty());
    assert!(off.error.is_some());
    let a = &list.nodes[1];
    assert!(a.online && a.writable && a.items.len() == 1 && a.error.is_none());
    let old = &list.nodes[2];
    assert!(old.online && !old.writable && old.items.is_empty());
    assert!(old.error.is_some());
    env.stop().await;
}

/// Rewrites `deleted_at_ms` in the entry's metadata file.
fn age_item(item: &TrashItem, days: i64) {
    let meta = std::path::Path::new(&item.id).join(keepnet_proto::agent::write::TRASH_META_FILE);
    let mut v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&meta).unwrap()).unwrap();
    let old = keepnet_hub::util::now_ms() - days * 24 * 3600 * 1000;
    v["deleted_at_ms"] = json!(old);
    std::fs::write(&meta, serde_json::to_string(&v).unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_purge_removes_only_expired_items() {
    let env = Env::start_with(Default::default(), |c| c.trash_days = 7).await;
    env.write("old.txt", "o");
    env.write("fresh.txt", "f");
    env.write("older.txt", "oo");
    let items = trash_paths(&env, &["old.txt", "fresh.txt", "older.txt"]).await;
    age_item(&items[0], 10);
    age_item(&items[2], 30);
    // An offline node is skipped quietly.
    env.enroll("node-off").await;

    let state = env.hub.hub.state();
    assert_eq!(purge_expired_now(state).await, 2);
    let left = env.trash_items().await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].name, "fresh.txt");

    let rows = env.audit_rows("trash.auto_purge").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "node-a");
    assert_eq!(rows[0].1, "ok");
    assert!(rows[0].2.starts_with("2 items"), "{rows:?}");

    // Nothing left to expire: no new audit row.
    assert_eq!(purge_expired_now(state).await, 0);
    assert_eq!(env.audit_rows("trash.auto_purge").await.len(), 1);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_purge_is_off_with_zero_days() {
    let env = Env::start_with(Default::default(), |c| c.trash_days = 0).await;
    env.write("old.txt", "o");
    let items = trash_paths(&env, &["old.txt"]).await;
    age_item(&items[0], 400);
    assert_eq!(purge_expired_now(env.hub.hub.state()).await, 0);
    assert_eq!(env.trash_items().await.len(), 1);
    env.stop().await;
}
