//! File management over the real agent: folders, rename, copy, move, trash
//! and delete, with the audit log, read-only paths and index consistency.

mod common;
#[path = "fileops_env/mod.rs"]
mod env;

use common::agent::AgentSetup;
use env::{Env, copy_body, error_code, names_in, statuses};
use keepnet_proto::api::{ConflictMode, ItemStatus};
use keepnet_proto::routes;
use reqwest::Method;
use serde_json::{Value, json};

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or("")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mkdir_rules_and_audit() {
    let env = Env::start_with(
        AgentSetup {
            extra_toml: "read_only_paths = [\"{files}/ro\"]".into(),
        },
        |_| {},
    )
    .await;
    env.write("ro/keep.txt", "x");

    let (status, v) = env
        .post(routes::NODE_MKDIR, json!({"path": env.p("new")}))
        .await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["node"], "node-a");
    assert_eq!(v["entry"]["kind"], "dir");
    assert_eq!(v["entry"]["name"], "new");
    assert_eq!(v["entry"]["path"], env.p("new"));
    assert!(env.disk("new").is_dir());

    // Taken name, missing parent, bad names.
    let (status, v) = env
        .post(routes::NODE_MKDIR, json!({"path": env.p("new")}))
        .await;
    assert_eq!((status, code(&v)), (409, "conflict"), "{v}");
    let (status, v) = env
        .post(routes::NODE_MKDIR, json!({"path": env.p("no/such/dir")}))
        .await;
    assert_eq!((status, code(&v)), (404, "not_found"), "{v}");
    for bad in [".keepnet-trash", ".keepnet-partial-x", "a\nb"] {
        let (status, v) = env
            .post(routes::NODE_MKDIR, json!({"path": env.p(bad)}))
            .await;
        assert_eq!((status, code(&v)), (400, "invalid_request"), "{bad:?}: {v}");
    }
    let (status, v) = env
        .post(routes::NODE_MKDIR, json!({"path": "relative"}))
        .await;
    assert_eq!((status, code(&v)), (400, "invalid_request"), "{v}");
    let (status, v) = env.post(routes::NODE_MKDIR, json!({"path": "/"})).await;
    assert_eq!((status, code(&v)), (400, "invalid_request"), "{v}");

    // Under a read-only path.
    let (status, v) = env
        .post(routes::NODE_MKDIR, json!({"path": env.p("ro/x")}))
        .await;
    assert_eq!((status, code(&v)), (403, "read_only_path"), "{v}");
    assert!(!env.exists("ro/x"));

    let rows = env.audit_rows("file.mkdir").await;
    // Newest first: read-only refusal, then the missing parent, the taken name, the success.
    assert_eq!(rows[0].0, format!("node-a:{}", env.p("ro/x")));
    assert_eq!(rows[0].1, "read_only_path");
    let results: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
    assert_eq!(results, ["read_only_path", "not_found", "conflict", "ok"]);
    assert_eq!(rows[3].0, format!("node-a:{}", env.p("new")));
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rename_rules_and_audit() {
    let env = Env::start_with(
        AgentSetup {
            extra_toml: "read_only_paths = [\"{files}/ro\"]".into(),
        },
        |_| {},
    )
    .await;
    env.write("a.txt", "a");
    env.write("b.txt", "b");
    env.write("ro/locked.txt", "l");
    env.write("Case.txt", "c");

    let (status, v) = env
        .post(
            routes::NODE_RENAME,
            json!({"path": env.p("a.txt"), "new_name": "renamed.txt"}),
        )
        .await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["entry"]["name"], "renamed.txt");
    assert_eq!(v["entry"]["path"], env.p("renamed.txt"));
    assert!(env.exists("renamed.txt") && !env.exists("a.txt"));

    // Taken by another entry.
    let (status, v) = env
        .post(
            routes::NODE_RENAME,
            json!({"path": env.p("renamed.txt"), "new_name": "b.txt"}),
        )
        .await;
    assert_eq!((status, code(&v)), (409, "conflict"), "{v}");
    assert_eq!(env.read("b.txt"), "b");

    // A case-only rename works.
    let (status, v) = env
        .post(
            routes::NODE_RENAME,
            json!({"path": env.p("Case.txt"), "new_name": "case.txt"}),
        )
        .await;
    assert_eq!(status, 200, "{v}");
    assert!(names_in(&env.files).contains(&"case.txt".to_string()));
    assert!(!names_in(&env.files).contains(&"Case.txt".to_string()));

    // Bad names, missing source, read-only source.
    for bad in ["", "a/b", "..", ".keepnet-trash"] {
        let (status, v) = env
            .post(
                routes::NODE_RENAME,
                json!({"path": env.p("b.txt"), "new_name": bad}),
            )
            .await;
        assert_eq!((status, code(&v)), (400, "invalid_request"), "{bad:?}: {v}");
    }
    let (status, v) = env
        .post(
            routes::NODE_RENAME,
            json!({"path": env.p("missing.txt"), "new_name": "x.txt"}),
        )
        .await;
    assert_eq!((status, code(&v)), (404, "not_found"), "{v}");
    let (status, v) = env
        .post(
            routes::NODE_RENAME,
            json!({"path": env.p("ro/locked.txt"), "new_name": "free.txt"}),
        )
        .await;
    assert_eq!((status, code(&v)), (403, "read_only_path"), "{v}");
    assert!(env.exists("ro/locked.txt"));

    let rows = env.audit_rows("file.rename").await;
    let results: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
    assert_eq!(
        results,
        ["read_only_path", "not_found", "ok", "conflict", "ok"],
        "{rows:?}"
    );
    assert_eq!(rows[4].0, format!("node-a:{}", env.p("a.txt")));
    assert!(rows[4].2.contains("renamed.txt"), "{rows:?}");
    env.stop().await;
}

/// Sets up `src/{a.txt,b.txt}` and `dst/a.txt` ("old").
fn seed_transfer(env: &Env) {
    env.write("src/a.txt", "new");
    env.write("src/b.txt", "bee");
    env.write("dst/a.txt", "old");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copy_with_each_conflict_mode() {
    let env = Env::start().await;
    seed_transfer(&env);
    let sources = [env.p("src/a.txt"), env.p("src/b.txt")];
    let dest = env.p("dst");

    // ask (the default): the clash is reported, the rest copies.
    let b = env
        .batch(routes::NODE_COPY, copy_body(&sources, &dest, None))
        .await;
    assert_eq!(b.node, "node-a");
    assert_eq!(statuses(&b), [ItemStatus::Conflict, ItemStatus::Done]);
    assert_eq!(b.results[0].source, sources[0]);
    assert_eq!(
        b.results[0].existing.as_ref().unwrap().path,
        env.p("dst/a.txt")
    );
    assert_eq!(
        b.results[1].entry.as_ref().unwrap().path,
        env.p("dst/b.txt")
    );
    assert_eq!(env.read("dst/a.txt"), "old");
    assert_eq!(env.read("dst/b.txt"), "bee");
    assert!(
        env.exists("src/a.txt") && env.exists("src/b.txt"),
        "copies keep the source"
    );

    // skip
    let b = env
        .batch(
            routes::NODE_COPY,
            copy_body(&sources, &dest, Some(ConflictMode::Skip)),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Skipped, ItemStatus::Skipped]);
    assert_eq!(b.results[0].existing.as_ref().unwrap().name, "a.txt");
    assert_eq!(env.read("dst/a.txt"), "old");

    // keep_both
    let b = env
        .batch(
            routes::NODE_COPY,
            copy_body(&sources[..1], &dest, Some(ConflictMode::KeepBoth)),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert_eq!(b.results[0].entry.as_ref().unwrap().name, "a (1).txt");
    assert_eq!(env.read("dst/a (1).txt"), "new");
    assert_eq!(env.read("dst/a.txt"), "old");

    // replace: the old item goes to the trash.
    assert!(env.trash_items().await.is_empty());
    let b = env
        .batch(
            routes::NODE_COPY,
            copy_body(&sources[..1], &dest, Some(ConflictMode::Replace)),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert_eq!(env.read("dst/a.txt"), "new");
    let items = env.trash_items().await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "a.txt");
    assert_eq!(items[0].original_path, env.p("dst/a.txt"));

    let rows = env.audit_rows("file.copy").await;
    assert!(
        rows.iter().any(|r| r
            .2
            .ends_with("(replace; any existing item went to the trash)")),
        "{rows:?}"
    );

    // Copying into the folder an item is already in makes a numbered duplicate with keep_both.
    let b = env
        .batch(
            routes::NODE_COPY,
            copy_body(
                &[env.p("src/b.txt")],
                &env.p("src"),
                Some(ConflictMode::KeepBoth),
            ),
        )
        .await;
    assert_eq!(b.results[0].entry.as_ref().unwrap().name, "b (1).txt");

    // Folders copy recursively.
    env.write("tree/inner/leaf.txt", "leaf");
    let b = env
        .batch(
            routes::NODE_COPY,
            copy_body(&[env.p("tree")], &env.p("dst"), None),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert_eq!(env.read("dst/tree/inner/leaf.txt"), "leaf");

    let rows = env.audit_rows("file.copy").await;
    // Conflicts and skips aren't audited; keep_both, replace, the duplicate, the folder and b.txt are.
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert!(rows.iter().all(|r| r.1 == "ok"));
    assert!(
        rows.iter()
            .any(|r| r.0 == format!("node-a:{}", env.p("src/a.txt"))
                && r.2 == format!("to node-a:{} (keep_both)", env.p("dst/a (1).txt"))),
        "{rows:?}"
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn move_with_each_conflict_mode() {
    let env = Env::start().await;
    seed_transfer(&env);
    let sources = [env.p("src/a.txt"), env.p("src/b.txt")];
    let dest = env.p("dst");

    let b = env
        .batch(routes::NODE_MOVE, copy_body(&sources, &dest, None))
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Conflict, ItemStatus::Done]);
    assert!(env.exists("src/a.txt") && !env.exists("src/b.txt"));
    assert_eq!(env.read("dst/b.txt"), "bee");
    assert_eq!(env.read("dst/a.txt"), "old");

    let b = env
        .batch(
            routes::NODE_MOVE,
            copy_body(&sources[..1], &dest, Some(ConflictMode::Skip)),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Skipped]);
    assert!(env.exists("src/a.txt"));

    let b = env
        .batch(
            routes::NODE_MOVE,
            copy_body(&sources[..1], &dest, Some(ConflictMode::KeepBoth)),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert_eq!(b.results[0].entry.as_ref().unwrap().name, "a (1).txt");
    assert!(!env.exists("src/a.txt"));
    assert_eq!(env.read("dst/a (1).txt"), "new");

    // replace
    env.write("src/a.txt", "newest");
    let b = env
        .batch(
            routes::NODE_MOVE,
            copy_body(&sources[..1], &dest, Some(ConflictMode::Replace)),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert_eq!(env.read("dst/a.txt"), "newest");
    assert!(!env.exists("src/a.txt"));
    let items = env.trash_items().await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "a.txt");

    let rows = env.audit_rows("file.move").await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows.iter().all(|r| r.1 == "ok"));
    assert!(
        rows.iter().any(|r| r
            .2
            .ends_with("(replace; any existing item went to the trash)")),
        "{rows:?}"
    );
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transfer_batch_failures_stay_per_item() {
    let env = Env::start_with(
        AgentSetup {
            extra_toml: "read_only_paths = [\"{files}/ro\"]".into(),
        },
        |_| {},
    )
    .await;
    env.write("src/ok.txt", "ok");
    env.write("dir/inner/f.txt", "f");
    env.write("ro/in.txt", "i");
    std::fs::create_dir_all(env.disk("dst")).unwrap();

    let sources = vec![
        "not-absolute".to_string(),
        env.p("src/missing.txt"),
        env.p("src/ok.txt"),
        env.p("dir"),
        env.p("ro/in.txt"),
    ];
    // Copying out of a read-only path is fine; moving out of it isn't.
    for template in [routes::NODE_COPY, routes::NODE_MOVE] {
        let b = env
            .batch(template, copy_body(&sources, &env.p("dst"), None))
            .await;
        let last = if template == routes::NODE_COPY {
            ItemStatus::Done
        } else {
            ItemStatus::Failed
        };
        assert_eq!(
            statuses(&b),
            [
                ItemStatus::Failed,
                ItemStatus::Failed,
                ItemStatus::Done,
                ItemStatus::Done,
                last
            ],
            "{template}: {b:?}"
        );
        assert_eq!(error_code(&b.results[0]), "invalid_request");
        assert_eq!(error_code(&b.results[1]), "not_found");
        if template == routes::NODE_MOVE {
            assert_eq!(error_code(&b.results[4]), "read_only_path");
        }
        std::fs::remove_dir_all(env.disk("dst")).unwrap();
        std::fs::create_dir_all(env.disk("dst")).unwrap();
    }
    // The move took ok.txt and dir; put them back for what follows.
    env.write("src/ok.txt", "ok");
    env.write("dir/inner/f.txt", "f");

    // A folder can't go into itself.
    for template in [routes::NODE_COPY, routes::NODE_MOVE] {
        let b = env
            .batch(
                template,
                copy_body(&[env.p("dir")], &env.p("dir/inner"), None),
            )
            .await;
        assert_eq!(statuses(&b), [ItemStatus::Failed]);
        assert_eq!(error_code(&b.results[0]), "invalid_request");
    }

    // Moving out of a read-only path, or into one, is refused per item.
    let b = env
        .batch(
            routes::NODE_MOVE,
            copy_body(&[env.p("src/ok.txt")], &env.p("ro"), None),
        )
        .await;
    assert_eq!(error_code(&b.results[0]), "read_only_path");
    assert!(env.exists("src/ok.txt"));
    let b = env
        .batch(
            routes::NODE_MOVE,
            copy_body(&[env.p("ro/in.txt")], &env.p("dst"), None),
        )
        .await;
    assert_eq!(error_code(&b.results[0]), "read_only_path");
    assert!(env.exists("ro/in.txt"));

    // Request-level problems.
    let (status, v) = env
        .post(
            routes::NODE_COPY,
            json!({"sources": [], "dest_dir": env.p("dst")}),
        )
        .await;
    assert_eq!((status, code(&v)), (400, "invalid_request"), "{v}");
    let many: Vec<String> = (0..1001).map(|i| env.p(&format!("f{i}"))).collect();
    let (status, v) = env
        .post(routes::NODE_MOVE, copy_body(&many, &env.p("dst"), None))
        .await;
    assert_eq!((status, code(&v)), (400, "invalid_request"), "{v}");
    let (status, v) = env
        .post(
            routes::NODE_COPY,
            json!({"sources": [env.p("src")], "dest_dir": "nope"}),
        )
        .await;
    assert_eq!((status, code(&v)), (400, "invalid_request"), "{v}");
    let (status, v) = env
        .post(routes::NODE_COPY, json!({"sources": [env.p("src")]}))
        .await;
    assert_eq!((status, code(&v)), (400, "invalid_request"), "{v}");

    // Failures are audited too.
    let rows = env.audit_rows("file.move").await;
    assert!(rows.iter().any(|r| r.1 == "read_only_path"), "{rows:?}");
    assert!(rows.iter().any(|r| r.1 == "invalid_request"), "{rows:?}");
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trash_and_delete() {
    let env = Env::start_with(
        AgentSetup {
            extra_toml: "read_only_paths = [\"{files}/ro\"]".into(),
        },
        |_| {},
    )
    .await;
    env.write("one.txt", "1");
    env.write("two.txt", "22");
    env.write("folder/deep/f.txt", "f");
    env.write("ro/locked.txt", "l");
    env.write("gone.txt", "g");

    let b = env
        .batch(
            routes::NODE_TRASH,
            json!({"paths": [env.p("one.txt"), env.p("folder"), env.p("missing"), "rel", env.p("ro/locked.txt")]}),
        )
        .await;
    assert_eq!(
        statuses(&b),
        [
            ItemStatus::Done,
            ItemStatus::Done,
            ItemStatus::Failed,
            ItemStatus::Failed,
            ItemStatus::Failed
        ],
        "{b:?}"
    );
    let item = b.results[0].trash_item.as_ref().unwrap();
    assert_eq!(item.name, "one.txt");
    assert_eq!(item.original_path, env.p("one.txt"));
    assert_eq!(item.size, 1);
    assert_eq!(
        b.results[1].trash_item.as_ref().unwrap().kind,
        keepnet_proto::fs::EntryKind::Dir
    );
    assert_eq!(error_code(&b.results[2]), "not_found");
    assert_eq!(error_code(&b.results[3]), "invalid_request");
    assert_eq!(error_code(&b.results[4]), "read_only_path");
    assert!(!env.exists("one.txt") && !env.exists("folder"));
    assert!(env.exists("ro/locked.txt"));
    assert_eq!(env.trash_items().await.len(), 2);

    // Permanent delete: not in the trash afterwards.
    let b = env
        .batch(
            routes::NODE_DELETE,
            json!({"paths": [env.p("gone.txt"), env.p("nothing"), env.p("ro/locked.txt")]}),
        )
        .await;
    assert_eq!(
        statuses(&b),
        [ItemStatus::Done, ItemStatus::Failed, ItemStatus::Failed]
    );
    assert!(b.results[0].trash_item.is_none());
    assert_eq!(error_code(&b.results[1]), "not_found");
    assert_eq!(error_code(&b.results[2]), "read_only_path");
    assert!(!env.exists("gone.txt") && env.exists("ro/locked.txt"));
    assert_eq!(env.trash_items().await.len(), 2);

    let b = env
        .batch(routes::NODE_DELETE, json!({"paths": [env.p("two.txt")]}))
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert!(!env.exists("two.txt"));

    // Request-level problems.
    for template in [routes::NODE_TRASH, routes::NODE_DELETE] {
        let (status, v) = env.post(template, json!({"paths": []})).await;
        assert_eq!((status, code(&v)), (400, "invalid_request"), "{v}");
    }

    let rows = env.audit_rows("file.trash").await;
    let results: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
    assert_eq!(
        results,
        ["read_only_path", "invalid_request", "not_found", "ok", "ok"]
    );
    assert!(rows[4].2.starts_with("trash entry "), "{rows:?}");
    let rows = env.audit_rows("file.delete").await;
    let results: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
    assert_eq!(results, ["ok", "read_only_path", "not_found", "ok"]);
    env.stop().await;
}

/// An item whose filesystem has no trash folder stays in place and fails
/// with `cannot_trash`, per item; the rest of the batch goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cannot_trash_is_per_item() {
    use std::os::unix::fs::MetadataExt;
    let shm = std::path::Path::new("/dev/shm");
    let env = Env::start().await;
    if !shm.is_dir() {
        eprintln!("skipped: no /dev/shm");
        return env.stop().await;
    }
    let other = tempfile::tempdir_in(shm).unwrap();
    let same_fs = std::fs::metadata(other.path()).unwrap().dev()
        == std::fs::metadata(env.work.path()).unwrap().dev();
    if same_fs {
        eprintln!("skipped: /dev/shm shares the temp folder's filesystem");
        return env.stop().await;
    }
    std::fs::write(other.path().join("stuck.txt"), "s").unwrap();
    env.write("fine.txt", "f");
    let b = env
        .batch(
            routes::NODE_TRASH,
            json!({"paths": [other.path().join("stuck.txt").to_str().unwrap(), env.p("fine.txt")]}),
        )
        .await;
    assert_eq!(
        statuses(&b),
        [ItemStatus::Failed, ItemStatus::Done],
        "{b:?}"
    );
    assert_eq!(error_code(&b.results[0]), "cannot_trash");
    assert!(other.path().join("stuck.txt").exists());
    let (status, v) = env.post(routes::NODE_TRASH, json!({"paths": []})).await;
    assert_eq!(status, 400, "{v}");
    env.stop().await;
}

fn mutation_routes() -> Vec<(&'static str, Value)> {
    vec![
        (routes::NODE_MKDIR, json!({"path": "/x"})),
        (routes::NODE_RENAME, json!({"path": "/x", "new_name": "y"})),
        (
            routes::NODE_COPY,
            json!({"sources": ["/x"], "dest_dir": "/y"}),
        ),
        (
            routes::NODE_MOVE,
            json!({"sources": ["/x"], "dest_dir": "/y"}),
        ),
        (routes::NODE_TRASH, json!({"paths": ["/x"]})),
        (routes::NODE_DELETE, json!({"paths": ["/x"]})),
        (routes::NODE_TRASH_RESTORE, json!({"ids": ["/x"]})),
        (routes::NODE_TRASH_PURGE, json!({"ids": ["/x"]})),
        (routes::NODE_TRASH_EMPTY, json!({})),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mutations_need_the_csrf_header() {
    let env = Env::start().await;
    env.write("keep.txt", "k");
    for (template, body) in mutation_routes() {
        let url = env.hub.url(&routes::fill(template, &[("node", "node-a")]));
        let resp = env
            .hub
            .http
            .post(url)
            .header("cookie", &env.cookie)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 403, "{template}");
        let v: Value = resp.json().await.unwrap();
        assert_eq!(code(&v), "csrf_required", "{template}");
    }
    for (route, body) in [
        (routes::PINS, json!({"node": "node-a", "path": "/x"})),
        (
            routes::RECENT,
            json!({"node": "node-a", "path": "/x", "action": "opened"}),
        ),
    ] {
        let resp = env
            .hub
            .http
            .post(env.hub.url(route))
            .header("cookie", &env.cookie)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 403, "{route}");
    }
    for route in [routes::RECENT, "/api/v1/pins/1"] {
        let resp = env
            .hub
            .http
            .delete(env.hub.url(route))
            .header("cookie", &env.cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 403, "{route}");
    }
    assert!(env.exists("keep.txt"));
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signed_out_requests_are_refused() {
    let env = Env::start().await;
    for (template, body) in mutation_routes() {
        let url = routes::fill(template, &[("node", "node-a")]);
        let resp = env.hub.post_json(&url, None, body).await;
        assert_eq!(resp.status(), 401, "{template}");
    }
    for route in [routes::TRASH, routes::AUDIT, routes::PINS, routes::RECENT] {
        let resp = env.hub.req(Method::GET, route, None).send().await.unwrap();
        assert_eq!(resp.status(), 401, "{route}");
    }
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_and_unknown_nodes() {
    let env = Env::start().await;
    env.enroll("node-off").await;
    for (template, body) in mutation_routes() {
        let (status, v) = env.post_node(template, "node-off", body.clone()).await;
        assert_eq!((status, code(&v)), (503, "node_offline"), "{template}: {v}");
        let (status, v) = env.post_node(template, "nowhere", body).await;
        assert_eq!(
            (status, code(&v)),
            (404, "node_not_found"),
            "{template}: {v}"
        );
    }
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_without_fs_write_are_unsupported() {
    let env = Env::start().await;
    let _old = env.read_only_agent("node-old").await;
    for (template, body) in mutation_routes() {
        let (status, v) = env.post_node(template, "node-old", body).await;
        assert_eq!((status, code(&v)), (501, "unsupported"), "{template}: {v}");
    }
    let nodes = env.nodes().await;
    let old = nodes.iter().find(|n| n.name == "node-old").unwrap();
    assert!(old.online && !old.writable && old.read_only_paths.is_empty());
    let a = nodes.iter().find(|n| n.name == "node-a").unwrap();
    assert!(a.online && a.writable);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn node_summary_reports_read_only_paths() {
    let env = Env::start_with(
        AgentSetup {
            extra_toml: "read_only_paths = [\"{files}/ro\", \"{files}/archive\"]".into(),
        },
        |_| {},
    )
    .await;
    let nodes = env.nodes().await;
    let a = nodes.iter().find(|n| n.name == "node-a").unwrap();
    assert!(a.writable);
    let mut paths = a.read_only_paths.clone();
    paths.sort();
    assert_eq!(paths, [env.p("archive"), env.p("ro")]);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changes_show_up_in_search_and_the_trash_never_does() {
    let env = Env::start().await;
    env.write("seed/anchorfile.txt", "seed");
    env.write("seed/quokkamove.txt", "m");
    env.write("seed/quokkacopy.txt", "c");
    env.write("seed/quokkagone.txt", "g");
    env.wait_indexed("anchorfile").await;
    env.wait_indexed("quokkagone").await;

    // mkdir
    let (status, v) = env
        .post(routes::NODE_MKDIR, json!({"path": env.p("quokkafolder")}))
        .await;
    assert_eq!(status, 200, "{v}");
    env.search_eventually("quokkafolder", &[env.p("quokkafolder")])
        .await;

    // rename
    let (status, v) = env
        .post(
            routes::NODE_RENAME,
            json!({"path": env.p("quokkafolder"), "new_name": "wombatfolder"}),
        )
        .await;
    assert_eq!(status, 200, "{v}");
    env.search_eventually("wombatfolder", &[env.p("wombatfolder")])
        .await;
    env.search_eventually("quokkafolder", &[]).await;

    // move
    let b = env
        .batch(
            routes::NODE_MOVE,
            copy_body(
                &[env.p("seed/quokkamove.txt")],
                &env.p("wombatfolder"),
                None,
            ),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    env.search_eventually("quokkamove", &[env.p("wombatfolder/quokkamove.txt")])
        .await;

    // copy
    let b = env
        .batch(
            routes::NODE_COPY,
            copy_body(
                &[env.p("seed/quokkacopy.txt")],
                &env.p("wombatfolder"),
                None,
            ),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    env.search_eventually(
        "quokkacopy",
        &[
            env.p("seed/quokkacopy.txt"),
            env.p("wombatfolder/quokkacopy.txt"),
        ],
    )
    .await;

    // trash: gone from search, and the trash folder's contents are never indexed.
    let b = env
        .batch(
            routes::NODE_TRASH,
            json!({"paths": [env.p("seed/quokkagone.txt")]}),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    env.search_eventually("quokkagone", &[]).await;
    env.search_eventually("keepnet-trash", &[]).await;

    // restore: back in search.
    let id = env.trash_items().await[0].id.clone();
    let b = env
        .batch(routes::NODE_TRASH_RESTORE, json!({"ids": [id]}))
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    env.search_eventually("quokkagone", &[env.p("seed/quokkagone.txt")])
        .await;
    env.search_eventually("keepnet-trash", &[]).await;

    env.stop().await;
}
