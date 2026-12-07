//! Pinned folders and recent files.

mod common;
#[path = "fileops_env/mod.rs"]
mod env;

use env::{Env, statuses};
use keepnet_proto::api::{ItemStatus, MAX_RECENT, Pin, PinList, RecentList};
use keepnet_proto::fs::{EntryKind, FileCategory};
use keepnet_proto::routes;
use serde_json::{Value, json};

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or("")
}

async fn pins(env: &Env) -> Vec<Pin> {
    let (status, v) = env.get_json(routes::PINS).await;
    assert_eq!(status, 200, "{v}");
    serde_json::from_value::<PinList>(v).unwrap().pins
}

async fn recent(env: &Env, query: &str) -> RecentList {
    let (status, v) = env.get_json(&format!("{}{query}", routes::RECENT)).await;
    assert_eq!(status, 200, "{v}");
    serde_json::from_value(v).unwrap()
}

async fn pin(env: &Env, node: &str, path: &str) -> (u16, Value) {
    env.post(routes::PINS, json!({"node": node, "path": path}))
        .await
}

async fn record(env: &Env, path: &str, action: &str) -> u16 {
    env.post(
        routes::RECENT,
        json!({"node": "node-a", "path": path, "action": action}),
    )
    .await
    .0
}

fn pin_paths(pins: &[Pin]) -> Vec<&str> {
    pins.iter().map(|p| p.path.as_str()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pins_crud() {
    let env = Env::start().await;
    assert!(pins(&env).await.is_empty());

    let (status, v) = pin(&env, "node-a", "/srv//data/").await;
    assert_eq!(status, 200, "{v}");
    let first: Pin = serde_json::from_value(v).unwrap();
    assert_eq!(first.node, "node-a");
    assert_eq!(first.path, "/srv/data", "paths are normalized");
    assert_eq!(first.name, "data");
    assert!(first.created_at_ms > 0);

    // Idempotent: same pin back, no duplicate.
    let (_, v) = pin(&env, "node-a", "/srv/data").await;
    let again: Pin = serde_json::from_value(v).unwrap();
    assert_eq!(again, first);

    // The node root is named after the node.
    let (status, v) = pin(&env, "node-a", "/").await;
    assert_eq!(status, 200, "{v}");
    let root: Pin = serde_json::from_value(v).unwrap();
    assert_eq!(root.name, "node-a");
    assert!(root.id > first.id);

    let all = pins(&env).await;
    assert_eq!(pin_paths(&all), ["/srv/data", "/"], "oldest first");

    // Errors.
    let (status, v) = pin(&env, "nowhere", "/x").await;
    assert_eq!((status, code(&v)), (404, "node_not_found"), "{v}");
    let (status, v) = pin(&env, "node-a", "relative").await;
    assert_eq!((status, code(&v)), (400, "invalid_request"), "{v}");
    let (status, v) = pin(&env, "node-a", "/a/../b").await;
    assert_eq!((status, code(&v)), (400, "invalid_request"), "{v}");

    // Delete.
    assert_eq!(env.delete(&format!("/api/v1/pins/{}", first.id)).await, 204);
    assert_eq!(pin_paths(&pins(&env).await), ["/"]);
    assert_eq!(env.delete(&format!("/api/v1/pins/{}", first.id)).await, 404);
    assert_eq!(env.delete("/api/v1/pins/abc").await, 400);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recent_files() {
    let env = Env::start().await;
    assert!(recent(&env, "").await.items.is_empty());

    assert_eq!(record(&env, "/srv/a.txt", "opened").await, 204);
    tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    assert_eq!(record(&env, "/srv/pics/b.JPG", "previewed").await, 204);
    tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    assert_eq!(record(&env, "/srv/c.pdf", "downloaded").await, 204);

    let items = recent(&env, "").await.items;
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["c.pdf", "b.JPG", "a.txt"], "newest first");
    assert_eq!(items[0].node, "node-a");
    assert_eq!(items[0].path, "/srv/c.pdf");
    assert_eq!(items[0].category, FileCategory::Document);
    assert_eq!(items[1].category, FileCategory::Image);
    assert!(
        serde_json::to_value(&items[0]).unwrap()["action"] == "downloaded"
            && serde_json::to_value(&items[1]).unwrap()["action"] == "previewed"
    );
    assert!(items[0].at_ms >= items[1].at_ms);

    // One row per file: recording again moves it to the top with the new action.
    tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    assert_eq!(record(&env, "/srv/a.txt", "previewed").await, 204);
    let items = recent(&env, "").await.items;
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["a.txt", "c.pdf", "b.JPG"]);
    assert_eq!(
        serde_json::to_value(&items[0]).unwrap()["action"],
        "previewed"
    );

    // Limit.
    assert_eq!(recent(&env, "?limit=2").await.items.len(), 2);
    assert_eq!(recent(&env, "?limit=0").await.items.len(), 1);

    // Errors.
    let (status, v) = env
        .post(
            routes::RECENT,
            json!({"node": "nowhere", "path": "/a", "action": "opened"}),
        )
        .await;
    assert_eq!((status, code(&v)), (404, "node_not_found"), "{v}");
    let (status, v) = env
        .post(
            routes::RECENT,
            json!({"node": "node-a", "path": "x", "action": "opened"}),
        )
        .await;
    assert_eq!((status, code(&v)), (400, "invalid_request"), "{v}");
    let (status, _) = env
        .post(
            routes::RECENT,
            json!({"node": "node-a", "path": "/a", "action": "deleted"}),
        )
        .await;
    assert_eq!(status, 400);

    // Clear.
    assert_eq!(env.delete(routes::RECENT).await, 204);
    assert!(recent(&env, "").await.items.is_empty());
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recent_keeps_only_the_newest() {
    let env = Env::start().await;
    let total = MAX_RECENT + 5;
    for i in 0..total {
        assert_eq!(
            record(&env, &format!("/f/file{i:04}.txt"), "opened").await,
            204
        );
    }
    let items = recent(&env, &format!("?limit={}", MAX_RECENT * 2))
        .await
        .items;
    assert_eq!(items.len(), MAX_RECENT);
    assert_eq!(items[0].name, format!("file{:04}.txt", total - 1));
    assert_eq!(items.last().unwrap().name, format!("file{:04}.txt", 5));
    // The default page is smaller.
    assert_eq!(recent(&env, "").await.items.len(), 50);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pins_and_recent_follow_renames_and_moves() {
    let env = Env::start().await;
    env.write("docs/sub/note.txt", "n");
    env.write("docs/keep.txt", "k");
    env.write("other/x.txt", "x");
    let docs = env.p("docs");
    for path in [docs.clone(), env.p("docs/sub"), env.p("other")] {
        assert_eq!(pin(&env, "node-a", &path).await.0, 200);
    }
    for path in [
        env.p("docs/sub/note.txt"),
        env.p("docs/keep.txt"),
        env.p("other/x.txt"),
    ] {
        assert_eq!(record(&env, &path, "opened").await, 204);
    }

    // Rename a folder: it, its subfolders and the files below follow; siblings
    // with a similar prefix don't.
    env.write("docs-archive/z.txt", "z");
    assert_eq!(pin(&env, "node-a", &env.p("docs-archive")).await.0, 200);
    let (status, v) = env
        .post(
            routes::NODE_RENAME,
            json!({"path": docs, "new_name": "papers"}),
        )
        .await;
    assert_eq!(status, 200, "{v}");
    let all = pins(&env).await;
    let mut got: Vec<String> = all.iter().map(|p| p.path.clone()).collect();
    got.sort();
    let mut want = vec![
        env.p("papers"),
        env.p("papers/sub"),
        env.p("other"),
        env.p("docs-archive"),
    ];
    want.sort();
    assert_eq!(got, want);
    assert_eq!(
        all.iter().find(|p| p.path == env.p("papers")).unwrap().name,
        "papers"
    );
    let recents: Vec<String> = recent(&env, "")
        .await
        .items
        .into_iter()
        .map(|i| i.path)
        .collect();
    assert!(
        recents.contains(&env.p("papers/sub/note.txt")),
        "{recents:?}"
    );
    assert!(recents.contains(&env.p("papers/keep.txt")), "{recents:?}");
    assert!(recents.contains(&env.p("other/x.txt")), "{recents:?}");

    // Rename a pinned file's recent row: the name follows too.
    let (status, _) = env
        .post(
            routes::NODE_RENAME,
            json!({"path": env.p("papers/keep.txt"), "new_name": "kept.txt"}),
        )
        .await;
    assert_eq!(status, 200);
    let items = recent(&env, "").await.items;
    let renamed = items
        .iter()
        .find(|i| i.path == env.p("papers/kept.txt"))
        .expect("the recent row follows the rename");
    assert_eq!(renamed.name, "kept.txt");

    // Move: pins and recent rows follow, including a keep_both rename.
    env.write("target/sub/exists.txt", "e");
    std::fs::create_dir_all(env.disk("target/papers")).unwrap();
    let b = env
        .batch(
            routes::NODE_MOVE,
            json!({"sources": [env.p("papers")], "dest_dir": env.p("target"), "conflict": "keep_both"}),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert_eq!(
        b.results[0].entry.as_ref().unwrap().path,
        env.p("target/papers (1)")
    );
    let got: Vec<String> = pins(&env).await.into_iter().map(|p| p.path).collect();
    assert!(got.contains(&env.p("target/papers (1)")), "{got:?}");
    assert!(got.contains(&env.p("target/papers (1)/sub")), "{got:?}");
    assert!(!got.iter().any(|p| p == &env.p("papers")), "{got:?}");
    let recents: Vec<String> = recent(&env, "")
        .await
        .items
        .into_iter()
        .map(|i| i.path)
        .collect();
    assert!(
        recents.contains(&env.p("target/papers (1)/sub/note.txt")),
        "{recents:?}"
    );

    // Copy leaves them alone.
    let before = pins(&env).await;
    let b = env
        .batch(
            routes::NODE_COPY,
            json!({"sources": [env.p("other")], "dest_dir": env.p("target")}),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert_eq!(pins(&env).await, before);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pins_and_recent_vanish_after_trash_and_delete() {
    let env = Env::start().await;
    env.write("gone/inner/f.txt", "f");
    env.write("gone-not/f.txt", "f");
    env.write("single.txt", "s");
    env.write("stay.txt", "s");
    for path in [env.p("gone"), env.p("gone/inner"), env.p("gone-not")] {
        assert_eq!(pin(&env, "node-a", &path).await.0, 200);
    }
    for path in [
        env.p("gone/inner/f.txt"),
        env.p("gone-not/f.txt"),
        env.p("single.txt"),
        env.p("stay.txt"),
    ] {
        assert_eq!(record(&env, &path, "opened").await, 204);
    }

    let b = env
        .batch(routes::NODE_TRASH, json!({"paths": [env.p("gone")]}))
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert_eq!(pin_paths(&pins(&env).await), [env.p("gone-not")]);
    let mut recents: Vec<String> = recent(&env, "")
        .await
        .items
        .into_iter()
        .map(|i| i.path)
        .collect();
    recents.sort();
    let mut want = vec![
        env.p("gone-not/f.txt"),
        env.p("single.txt"),
        env.p("stay.txt"),
    ];
    want.sort();
    assert_eq!(recents, want);

    let b = env
        .batch(routes::NODE_DELETE, json!({"paths": [env.p("single.txt")]}))
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    let recents: Vec<String> = recent(&env, "")
        .await
        .items
        .into_iter()
        .map(|i| i.path)
        .collect();
    assert!(!recents.contains(&env.p("single.txt")), "{recents:?}");
    assert_eq!(recents.len(), 2);
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_a_node_removes_its_pins_and_recent_files() {
    let env = Env::start().await;
    env.enroll("node-gone").await;
    let (status, v) = pin(&env, "node-gone", "/x").await;
    assert_eq!(status, 200, "{v}");
    let (status, _) = env
        .post(
            routes::RECENT,
            json!({"node": "node-gone", "path": "/x/a.txt", "action": "opened"}),
        )
        .await;
    assert_eq!(status, 204);
    assert_eq!(pins(&env).await.len(), 1);
    assert_eq!(recent(&env, "").await.items.len(), 1);

    let nodes = env.nodes().await;
    let id = nodes
        .iter()
        .find(|n| n.name == "node-gone")
        .unwrap()
        .id
        .clone();
    let revoke = routes::fill(routes::ADMIN_NODE_REVOKE, &[("id", &id)]);
    assert_eq!(
        env.hub
            .post_json(&revoke, Some(&env.cookie), json!({}))
            .await
            .status(),
        200
    );
    assert_eq!(
        env.delete(&routes::fill(routes::ADMIN_NODE, &[("id", &id)]))
            .await,
        204
    );
    assert!(pins(&env).await.is_empty());
    assert!(recent(&env, "").await.items.is_empty());
    env.stop().await;
}

// --- Starred files (pins with a kind) ---------------------------------------------

async fn star(env: &Env, path: &str, kind: Option<&str>) -> (u16, Value) {
    let mut body = json!({"node": "node-a", "path": path});
    if let Some(k) = kind {
        body["kind"] = json!(k);
    }
    env.post(routes::PINS, body).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starring_files_and_folders() {
    let env = Env::start().await;

    // No kind means a folder, as before.
    let (status, v) = star(&env, "/srv/docs", None).await;
    assert_eq!(status, 200, "{v}");
    let dir: Pin = serde_json::from_value(v).unwrap();
    assert_eq!(
        (dir.kind, dir.category),
        (EntryKind::Dir, FileCategory::Folder)
    );
    let (_, v) = star(&env, "/srv/other", Some("dir")).await;
    let dir2: Pin = serde_json::from_value(v).unwrap();
    assert_eq!(dir2.kind, EntryKind::Dir);

    // A file keeps its kind and gets the category of its name.
    let (status, v) = star(&env, "/srv/pics/Photo.JPG", Some("file")).await;
    assert_eq!(status, 200, "{v}");
    let photo: Pin = serde_json::from_value(v).unwrap();
    assert_eq!(photo.kind, EntryKind::File);
    assert_eq!(photo.category, FileCategory::Image);
    assert_eq!(photo.name, "Photo.JPG");
    assert_eq!(serde_json::to_value(&photo).unwrap()["kind"], "file");
    let (_, v) = star(&env, "/srv/notes.pdf", Some("file")).await;
    let pdf: Pin = serde_json::from_value(v).unwrap();
    assert_eq!(pdf.category, FileCategory::Document);
    // A folder named like a file is still a folder.
    let (_, v) = star(&env, "/srv/archive.zip", Some("dir")).await;
    let zipdir: Pin = serde_json::from_value(v).unwrap();
    assert_eq!(zipdir.category, FileCategory::Folder);

    // Starring something again returns the existing star, whatever kind
    // the second request names.
    let (_, v) = star(&env, "/srv/pics/Photo.JPG", Some("file")).await;
    assert_eq!(serde_json::from_value::<Pin>(v).unwrap(), photo);
    let (_, v) = star(&env, "/srv/pics/Photo.JPG", None).await;
    assert_eq!(serde_json::from_value::<Pin>(v).unwrap(), photo);

    // The list carries kind and category, oldest first.
    let all = pins(&env).await;
    assert_eq!(
        all.iter()
            .map(|p| (p.path.as_str(), p.kind, p.category))
            .collect::<Vec<_>>(),
        [
            ("/srv/docs", EntryKind::Dir, FileCategory::Folder),
            ("/srv/other", EntryKind::Dir, FileCategory::Folder),
            ("/srv/pics/Photo.JPG", EntryKind::File, FileCategory::Image),
            ("/srv/notes.pdf", EntryKind::File, FileCategory::Document),
            ("/srv/archive.zip", EntryKind::Dir, FileCategory::Folder),
        ]
    );

    // `other` and unknown kinds are refused; a file can't be the node root.
    for kind in ["other", "unknown"] {
        let (status, v) = star(&env, "/srv/x", Some(kind)).await;
        assert_eq!((status, code(&v)), (400, "invalid_request"), "{kind}: {v}");
    }
    let (status, v) = star(&env, "/srv/x", Some("symlink")).await;
    assert_eq!(status, 400, "{v}");
    let (status, v) = star(&env, "/", Some("file")).await;
    assert_eq!((status, code(&v)), (400, "invalid_request"), "{v}");
    assert_eq!(pins(&env).await.len(), 5, "refusals add nothing");

    // Unstar works for both kinds.
    assert_eq!(env.delete(&format!("/api/v1/pins/{}", photo.id)).await, 204);
    assert!(!pin_paths(&pins(&env).await).contains(&"/srv/pics/Photo.JPG"));
    env.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starred_files_follow_rename_move_and_trash() {
    let env = Env::start().await;
    env.write("docs/a.txt", "a");
    env.write("docs/sub/b.png", "b");
    env.write("keep/c.mp3", "c");
    for (rel, kind) in [
        ("docs/a.txt", "file"),
        ("docs/sub/b.png", "file"),
        ("keep/c.mp3", "file"),
        ("docs", "dir"),
    ] {
        let (status, v) = star(&env, &env.p(rel), Some(kind)).await;
        assert_eq!(status, 200, "{v}");
    }
    let find = |all: &[Pin], path: &str| {
        all.iter()
            .find(|p| p.path == path)
            .cloned()
            .unwrap_or_else(|| panic!("no star at {path}: {:?}", pin_paths(all)))
    };

    // Renaming a starred file moves the star, and the name and category follow.
    let (status, v) = env
        .post(
            routes::NODE_RENAME,
            json!({"path": env.p("docs/a.txt"), "new_name": "a.zip"}),
        )
        .await;
    assert_eq!(status, 200, "{v}");
    let all = pins(&env).await;
    let a = find(&all, &env.p("docs/a.zip"));
    assert_eq!(
        (a.kind, a.name.as_str(), a.category),
        (EntryKind::File, "a.zip", FileCategory::Archive)
    );
    assert!(!pin_paths(&all).contains(&env.p("docs/a.txt").as_str()));

    // Renaming the folder above moves the starred files below it.
    let (status, v) = env
        .post(
            routes::NODE_RENAME,
            json!({"path": env.p("docs"), "new_name": "papers"}),
        )
        .await;
    assert_eq!(status, 200, "{v}");
    let all = pins(&env).await;
    assert_eq!(find(&all, &env.p("papers")).kind, EntryKind::Dir);
    assert_eq!(find(&all, &env.p("papers/a.zip")).kind, EntryKind::File);
    assert_eq!(find(&all, &env.p("papers/sub/b.png")).kind, EntryKind::File);

    // Moving a starred file keeps it starred at its new place.
    std::fs::create_dir_all(env.disk("target")).unwrap();
    let b = env
        .batch(
            routes::NODE_MOVE,
            json!({"sources": [env.p("keep/c.mp3")], "dest_dir": env.p("target")}),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    let all = pins(&env).await;
    let c = find(&all, &env.p("target/c.mp3"));
    assert_eq!((c.kind, c.category), (EntryKind::File, FileCategory::Audio));
    assert!(!pin_paths(&all).contains(&env.p("keep/c.mp3").as_str()));

    // Trashing a starred file drops its star; its siblings keep theirs.
    let b = env
        .batch(
            routes::NODE_TRASH,
            json!({"paths": [env.p("papers/a.zip")]}),
        )
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    let paths = pin_paths(&pins(&env).await)
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();
    assert!(!paths.contains(&env.p("papers/a.zip")), "{paths:?}");
    assert!(paths.contains(&env.p("papers/sub/b.png")), "{paths:?}");
    assert!(paths.contains(&env.p("target/c.mp3")), "{paths:?}");

    // Trashing a folder drops the stars of the files below it.
    let b = env
        .batch(routes::NODE_TRASH, json!({"paths": [env.p("papers")]}))
        .await;
    assert_eq!(statuses(&b), [ItemStatus::Done]);
    assert_eq!(pin_paths(&pins(&env).await), [env.p("target/c.mp3")]);
    env.stop().await;
}

/// A hub opened on a database written by the release before starred files
/// (schema version 7): its pins stay, as folders.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_database_keeps_its_pins_as_folders() {
    let data = tempfile::tempdir().unwrap();
    let mut migrations: Vec<_> =
        std::fs::read_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
    migrations.sort();
    {
        let conn = rusqlite::Connection::open(data.path().join("keepnet.db")).unwrap();
        for file in &migrations[..7] {
            conn.execute_batch(&std::fs::read_to_string(file).unwrap())
                .unwrap();
        }
        conn.pragma_update(None, "user_version", 7).unwrap();
        conn.execute(
            "INSERT INTO nodes(id, name, credential_hash, enrolled_at) VALUES ('old-id', 'node-old', 'x', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO pins(node_id, path, created_at) VALUES ('old-id', '/srv/data', 5)",
            [],
        )
        .unwrap();
    }
    let dir = data.path().to_path_buf();
    let hub = common::Hub::start_with(move |c| c.data_dir = dir).await;
    let cookie = hub.setup_owner().await;
    let resp = hub.get(routes::PINS, &cookie).await;
    assert_eq!(resp.status(), 200);
    let list: PinList = resp.json().await.unwrap();
    assert_eq!(list.pins.len(), 1, "{:?}", list.pins);
    let old = &list.pins[0];
    assert_eq!(
        (old.node.as_str(), old.path.as_str(), old.name.as_str()),
        ("node-old", "/srv/data", "data")
    );
    assert_eq!(
        (old.kind, old.category, old.created_at_ms),
        (EntryKind::Dir, FileCategory::Folder, 5)
    );
    assert_eq!(serde_json::to_value(old).unwrap()["kind"], "dir");

    // The migrated table takes new stars of both kinds.
    for (path, kind) in [("/srv/new.txt", "file"), ("/srv/newdir", "dir")] {
        let resp = hub
            .post_json(
                routes::PINS,
                Some(&cookie),
                json!({"node": "node-old", "path": path, "kind": kind}),
            )
            .await;
        assert_eq!(resp.status(), 200);
    }
    let list: PinList = hub.get(routes::PINS, &cookie).await.json().await.unwrap();
    let kinds: Vec<EntryKind> = list.pins.iter().map(|p| p.kind).collect();
    assert_eq!(kinds, [EntryKind::Dir, EntryKind::File, EntryKind::Dir]);
    hub.shutdown().await;
}
