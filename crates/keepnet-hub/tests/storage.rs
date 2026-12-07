//! `GET /api/v1/storage/largest`: order, pages, filters, hidden files,
//! offline and removed nodes, validation.
//!
//! Index rows are written straight into `index.db`, as in `search.rs`.

mod common;

use common::fake_agent::{FakeAgent, FakeOpts};
use common::{Hub, error_code};
use keepnet_hub::index::IndexStore;
use keepnet_hub::index::largest::{CHECK_EVERY, DEFAULT_BUDGET, LargestRequest, explain, largest};
use keepnet_hub::index::search::SearchNode;
use keepnet_hub::index::store::{category_code, ext_of, kind_code, node_key, split_path};
use keepnet_proto::api::{LargestFilesResponse, STORAGE_DEFAULT_LIMIT, STORAGE_MAX_LIMIT};
use keepnet_proto::routes;
use keepnet_proto::{EntryKind, FileCategory};
use rusqlite::params;
use std::collections::HashMap;

struct Env {
    hub: Hub,
    cookie: String,
    ids: HashMap<String, String>,
    _agents: Vec<FakeAgent>,
    _roots: Vec<tempfile::TempDir>,
}

impl Env {
    async fn new(online: &[&str], offline: &[&str]) -> Env {
        let hub = Hub::start().await;
        let cookie = hub.setup_owner().await;
        let mut ids = HashMap::new();
        let mut agents = Vec::new();
        let mut roots = Vec::new();
        for (name, up) in online
            .iter()
            .map(|n| (n, true))
            .chain(offline.iter().map(|n| (n, false)))
        {
            let joined = hub.enroll(&cookie, Some(name)).await;
            ids.insert(name.to_string(), joined.node_id.clone());
            if up {
                let root = tempfile::tempdir().unwrap();
                agents.push(
                    FakeAgent::connect(&hub, &joined.credential, root.path(), FakeOpts::default())
                        .await,
                );
                roots.push(root);
            }
        }
        let state = hub.hub.state().clone();
        let want = online.len();
        common::eventually(5, "agents online", move || {
            state.agents.online_ids().len() == want
        })
        .await;
        Env {
            hub,
            cookie,
            ids,
            _agents: agents,
            _roots: roots,
        }
    }

    /// Writes an index row for `node_id` (a node name's id, or any string
    /// for a node the hub doesn't know).
    async fn put(&self, node_id: &str, path: &str, kind: EntryKind, size: i64, flags: i64) {
        let (id, path) = (node_id.to_string(), path.to_string());
        self.hub
            .hub
            .state()
            .index
            .write(move |c| insert_row(c, &id, &path, kind, size, flags))
            .await
            .unwrap();
    }

    async fn file(&self, node: &str, path: &str, size: i64) {
        self.put(&self.ids[node], path, EntryKind::File, size, 0)
            .await;
    }

    async fn hidden(&self, node: &str, path: &str, size: i64) {
        self.put(&self.ids[node], path, EntryKind::File, size, 2)
            .await;
    }

    async fn dir(&self, node: &str, path: &str) {
        self.put(&self.ids[node], path, EntryKind::Dir, 0, 0).await;
    }

    async fn get(&self, params: &[(&str, &str)]) -> reqwest::Response {
        self.hub
            .req(
                reqwest::Method::GET,
                routes::STORAGE_LARGEST,
                Some(&self.cookie),
            )
            .query(params)
            .send()
            .await
            .unwrap()
    }

    async fn page(&self, params: &[(&str, &str)]) -> LargestFilesResponse {
        let resp = self.get(params).await;
        assert_eq!(resp.status(), 200, "{params:?}");
        resp.json().await.unwrap()
    }

    /// Every page, following `next_cursor`, as `node:path`.
    async fn walk(&self, limit: usize, extra: &[(&str, &str)]) -> Vec<String> {
        let limit = limit.to_string();
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..10_000 {
            let mut params: Vec<(&str, &str)> = extra.to_vec();
            params.push(("limit", &limit));
            if let Some(c) = &cursor {
                params.push(("cursor", c));
            }
            let page = self.page(&params).await;
            assert!(page.items.len() <= limit.parse::<usize>().unwrap());
            out.extend(
                page.items
                    .iter()
                    .map(|i| format!("{}:{}", i.node, i.entry.path)),
            );
            match page.next_cursor {
                Some(c) => {
                    assert!(!page.items.is_empty(), "a cursor with no items");
                    cursor = Some(c);
                }
                None => return out,
            }
        }
        panic!("the walk never ended");
    }
}

fn insert_row(
    c: &rusqlite::Connection,
    node_id: &str,
    path: &str,
    kind: EntryKind,
    size: i64,
    flags: i64,
) -> rusqlite::Result<()> {
    let nkey = node_key(c, node_id, true)?.unwrap();
    let (parent, name) = split_path(path);
    c.execute(
        "INSERT INTO entries(nkey, parent, name, ext, kind, category, size, mtime, flags) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1000, ?8)",
        params![
            nkey,
            parent,
            name,
            ext_of(&name),
            kind_code(kind),
            category_code(FileCategory::from_name(&name, kind)),
            size,
            flags
        ],
    )?;
    Ok(())
}

fn paths(r: &LargestFilesResponse) -> Vec<String> {
    r.items
        .iter()
        .map(|i| format!("{}:{}", i.node, i.entry.path))
        .collect()
}

#[tokio::test]
async fn requires_a_session() {
    let env = Env::new(&["node-a"], &[]).await;
    let resp = env
        .hub
        .req(reqwest::Method::GET, routes::STORAGE_LARGEST, None)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn lists_files_only_largest_first_with_full_entries() {
    let env = Env::new(&["node-a"], &["node-b"]).await;
    env.file("node-a", "/docs/small.txt", 10).await;
    env.file("node-a", "/media/Movie.MKV", 9_000_000_000).await;
    env.file("node-a", "/media/song.mp3", 5_000_000).await;
    env.file("node-b", "/backup/disk.zip", 700_000_000).await;
    env.file("node-b", "/empty", 0).await;
    // Folders (even with a size) and other entries never show up.
    env.dir("node-a", "/media").await;
    env.put(
        &env.ids["node-a"],
        "/media/huge-dir",
        EntryKind::Dir,
        99_000_000_000,
        0,
    )
    .await;
    env.put(
        &env.ids["node-a"],
        "/dev/huge-socket",
        EntryKind::Other,
        99_000_000_000,
        0,
    )
    .await;

    let r = env.page(&[]).await;
    assert_eq!(
        paths(&r),
        [
            "node-a:/media/Movie.MKV",
            "node-b:/backup/disk.zip",
            "node-a:/media/song.mp3",
            "node-a:/docs/small.txt",
            "node-b:/empty",
        ]
    );
    assert!(r.next_cursor.is_none());
    let first = &r.items[0];
    assert!(first.online);
    assert_eq!(first.entry.name, "Movie.MKV");
    assert_eq!(first.entry.kind, EntryKind::File);
    assert_eq!(first.entry.category, FileCategory::Video);
    assert_eq!(first.entry.size, 9_000_000_000);
    assert_eq!(first.entry.mtime_ms, Some(1000));
    // Offline node rows are marked, and still listed.
    let backup = r.items.iter().find(|i| i.node == "node-b").unwrap();
    assert!(!backup.online);
    assert!(
        r.items
            .iter()
            .filter(|i| i.node == "node-a")
            .all(|i| i.online)
    );
    // The wire form: `entry` is an ordinary file entry.
    let raw: serde_json::Value = env.get(&[]).await.json().await.unwrap();
    assert_eq!(raw["items"][0]["entry"]["kind"], "file");
    assert_eq!(raw["items"][0]["node"], "node-a");
    assert!(raw.get("next_cursor").is_none());
}

#[tokio::test]
async fn empty_index_gives_an_empty_page() {
    let env = Env::new(&["node-a"], &[]).await;
    let r = env.page(&[]).await;
    assert!(r.items.is_empty() && r.next_cursor.is_none());
}

#[tokio::test]
async fn pages_cover_everything_once_in_a_stable_order_with_ties() {
    let env = Env::new(&["node-a", "node-b"], &["node-c"]).await;
    // Many files share a size, across nodes, so ties decide most positions.
    let mut written: Vec<(usize, String, i64)> = Vec::new();
    let nodes = ["node-a", "node-b", "node-c"];
    for i in 0..90usize {
        let node = nodes[i % 3];
        let size = [500, 400, 400, 300, 0][i % 5] + (i as i64 % 2);
        let path = format!("/d{}/f{i:03}.bin", i % 4);
        env.file(node, &path, size).await;
        written.push((i, format!("{node}:{path}"), size));
    }
    // Largest first; among equal sizes the row written later comes first.
    written.sort_by(|a, b| b.2.cmp(&a.2).then(b.0.cmp(&a.0)));
    let expected: Vec<String> = written.into_iter().map(|w| w.1).collect();
    assert_eq!(expected.len(), 90);

    for limit in [1, 7, 30, 89, 90, 91, 200] {
        let got = env.walk(limit, &[]).await;
        assert_eq!(got, expected, "limit {limit}");
    }
    // The same request twice gives the same page, and a page's cursor is
    // the same each time.
    let a = env.page(&[("limit", "10")]).await;
    let b = env.page(&[("limit", "10")]).await;
    assert_eq!(
        (paths(&a), a.next_cursor.clone()),
        (paths(&b), b.next_cursor)
    );
    // The last page has no cursor; the one before it does.
    let last = env.page(&[("limit", "90")]).await;
    assert!(last.next_cursor.is_none());
    let before = env.page(&[("limit", "89")]).await;
    assert!(before.next_cursor.is_some());
    // Same walk over one node.
    let only_b: Vec<String> = expected
        .iter()
        .filter(|p| p.starts_with("node-b:"))
        .cloned()
        .collect();
    assert_eq!(only_b.len(), 30);
    assert_eq!(env.walk(4, &[("node", "node-b")]).await, only_b);
}

#[tokio::test]
async fn a_page_is_not_disturbed_by_rows_added_or_removed_between_requests() {
    let env = Env::new(&["node-a"], &[]).await;
    for i in 0..10 {
        env.file("node-a", &format!("/f{i}.bin"), 100 - i).await;
    }
    let first = env.page(&[("limit", "4")]).await;
    assert_eq!(first.items.len(), 4);
    // A new biggest file appears: the cursor continues where it was.
    env.file("node-a", "/new-big.bin", 10_000).await;
    let second = env
        .page(&[
            ("limit", "4"),
            ("cursor", first.next_cursor.as_ref().unwrap()),
        ])
        .await;
    let names: Vec<_> = second.items.iter().map(|i| i.entry.name.as_str()).collect();
    assert_eq!(names, ["f4.bin", "f5.bin", "f6.bin", "f7.bin"]);
}

#[tokio::test]
async fn limit_defaults_and_clamps() {
    let env = Env::new(&["node-a"], &[]).await;
    let total = STORAGE_MAX_LIMIT as usize + 20;
    env.hub
        .hub
        .state()
        .index
        .write({
            let id = env.ids["node-a"].clone();
            move |c| {
                let tx = c.unchecked_transaction()?;
                for i in 0..total {
                    insert_row(
                        &tx,
                        &id,
                        &format!("/f{i:04}.bin"),
                        EntryKind::File,
                        i as i64,
                        0,
                    )?;
                }
                tx.commit()
            }
        })
        .await
        .unwrap();
    assert_eq!(
        env.page(&[]).await.items.len(),
        STORAGE_DEFAULT_LIMIT as usize
    );
    assert_eq!(env.page(&[("limit", "0")]).await.items.len(), 1);
    assert_eq!(env.page(&[("limit", "3")]).await.items.len(), 3);
    let big = env.page(&[("limit", "100000")]).await;
    assert_eq!(big.items.len(), STORAGE_MAX_LIMIT as usize);
    assert!(big.next_cursor.is_some());
    assert_eq!(
        env.page(&[("limit", "100000")]).await.items[0].entry.size,
        total as u64 - 1
    );
    // A limit that isn't a number is a bad request.
    let (status, code) = error_code(env.get(&[("limit", "many")]).await).await;
    assert_eq!((status, code.as_str()), (400, "invalid_request"));
}

#[tokio::test]
async fn node_filter_and_unknown_node() {
    let env = Env::new(&["node-a"], &["node-b"]).await;
    env.file("node-a", "/a-big.bin", 300).await;
    env.file("node-b", "/b-big.bin", 400).await;
    env.file("node-a", "/a-small.bin", 100).await;
    let r = env.page(&[("node", "node-a")]).await;
    assert_eq!(paths(&r), ["node-a:/a-big.bin", "node-a:/a-small.bin"]);
    let r = env.page(&[("node", "node-b")]).await;
    assert_eq!(paths(&r), ["node-b:/b-big.bin"]);
    assert!(!r.items[0].online);

    let (status, code) = error_code(env.get(&[("node", "nowhere")]).await).await;
    assert_eq!((status, code.as_str()), (404, "node_not_found"));
    // The name is exact: no case folding or prefixes.
    let (status, _) = error_code(env.get(&[("node", "NODE-A")]).await).await;
    assert_eq!(status, 404);
    let (status, _) = error_code(env.get(&[("node", "node")]).await).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn a_node_without_index_rows_is_fine() {
    let env = Env::new(&["node-a"], &["node-b"]).await;
    env.file("node-a", "/x.bin", 5).await;
    assert_eq!(
        paths(&env.page(&[("node", "node-b")]).await),
        Vec::<String>::new()
    );
    assert_eq!(paths(&env.page(&[]).await), ["node-a:/x.bin"]);
}

#[tokio::test]
async fn rows_of_removed_nodes_are_not_listed() {
    let env = Env::new(&["node-a"], &[]).await;
    env.file("node-a", "/kept.bin", 10).await;
    // Rows whose node is no longer in the main database (a removal that the
    // index hasn't finished cleaning up).
    env.put(
        "removed-node-id",
        "/ghost-big.bin",
        EntryKind::File,
        10_000,
        0,
    )
    .await;
    env.put("removed-node-id", "/ghost-small.bin", EntryKind::File, 1, 0)
        .await;
    assert_eq!(paths(&env.page(&[]).await), ["node-a:/kept.bin"]);
    assert_eq!(env.walk(1, &[]).await, ["node-a:/kept.bin"]);
}

#[tokio::test]
async fn bad_cursors_are_refused() {
    let env = Env::new(&["node-a"], &[]).await;
    env.file("node-a", "/a.bin", 5).await;
    for cursor in [
        "garbage",
        "s1",
        "s1.5",
        "s1.5.6.7",
        "s1.-5.6",
        "s1.x.6",
        "s9.5.6",
        "5.6",
        "s1.99999999999999999999.1",
    ] {
        let (status, code) = error_code(env.get(&[("cursor", cursor)]).await).await;
        assert_eq!(
            (status, code.as_str()),
            (400, "invalid_request"),
            "cursor {cursor:?}"
        );
    }
    // A cursor from a page is accepted, also with the other filters changed.
    env.file("node-a", "/b.bin", 6).await;
    let p = env.page(&[("limit", "1")]).await;
    let cursor = p.next_cursor.unwrap();
    assert_eq!(
        paths(&env.page(&[("cursor", &cursor), ("node", "node-a")]).await),
        ["node-a:/a.bin"]
    );
}

async fn hidden_env() -> Env {
    let env = Env::new(&["node-a"], &["node-b"]).await;
    let (a, b) = ("node-a", "node-b");
    env.file(a, "/docs/report.txt", 100).await;
    env.file(a, "/docs/.report.swp", 200).await; // dotfile
    env.hidden(a, "/docs/flagged.txt", 300).await; // hidden flag
    env.file(a, "/.cache/cached.bin", 400).await; // inside a dot folder
    env.file(a, "/.cache/deep/deeper.bin", 500).await;
    env.file(a, "/work/.git/objects.pack", 600).await; // nested dot folder
    env.file(a, "/work/archive.v1.2.tar", 150).await; // dots, none leading
    env.file(b, "/docs/.offline-hidden", 700).await;
    env.file(b, "/docs/offline.bin", 50).await;
    env
}

#[tokio::test]
async fn exclude_hidden_leaves_out_what_search_leaves_out() {
    let env = hidden_env().await;
    let all = env.page(&[]).await;
    assert_eq!(all.items.len(), 9, "{:?}", paths(&all));
    assert_eq!(env.page(&[("exclude_hidden", "false")]).await, all);
    // Largest first: 150, 100, 50. Dotfiles, flagged rows and everything in
    // dot folders are gone, on the offline node too.
    assert_eq!(
        paths(&env.page(&[("exclude_hidden", "true")]).await),
        [
            "node-a:/work/archive.v1.2.tar",
            "node-a:/docs/report.txt",
            "node-b:/docs/offline.bin",
        ]
    );
}

#[tokio::test]
async fn exclude_hidden_applies_before_the_limit_and_the_cursor() {
    let env = hidden_env().await;
    // Hidden files are the biggest, so a page that filtered afterwards
    // would come back empty.
    let r = env
        .page(&[("exclude_hidden", "true"), ("limit", "1")])
        .await;
    assert_eq!(paths(&r), ["node-a:/work/archive.v1.2.tar"]);
    assert!(r.next_cursor.is_some());
    assert_eq!(
        env.walk(1, &[("exclude_hidden", "true")]).await,
        [
            "node-a:/work/archive.v1.2.tar",
            "node-a:/docs/report.txt",
            "node-b:/docs/offline.bin"
        ]
    );
    // With the node filter too.
    assert_eq!(
        env.walk(1, &[("exclude_hidden", "true"), ("node", "node-a")])
            .await,
        ["node-a:/work/archive.v1.2.tar", "node-a:/docs/report.txt"]
    );
    // The hidden flag on a row is carried to the entry when shown.
    let all = env.page(&[]).await;
    let flagged = all
        .items
        .iter()
        .find(|i| i.entry.name == "flagged.txt")
        .unwrap();
    assert!(flagged.entry.hidden);
}

#[tokio::test]
async fn exclude_hidden_only_counts_dot_folders_below_the_index_root() {
    let env = Env::new(&["node-a"], &["node-b"]).await;
    let n = "node-a";
    env.file(n, "/srv/.data/docs/big.bin", 100).await;
    env.file(n, "/srv/.data/.cache/cached.bin", 90).await;
    env.file(n, "/srv/.data/top.bin", 80).await;
    env.file(n, "/srv/.data2/other.bin", 70).await;
    env.file(n, "/elsewhere/.x/x.bin", 60).await;
    env.file("node-b", "/srv/.data/docs/b-big.bin", 55).await;
    let index = env.hub.hub.state().index.clone();
    let node = |name: &str, roots: Vec<String>| SearchNode {
        id: env.ids[name].clone(),
        name: name.to_string(),
        online: true,
        roots,
    };
    let nodes = vec![
        node(
            n,
            vec!["/".into(), "/srv/.data".into(), "/srv/.da'ta".into()],
        ),
        // No roots known: the whole path counts.
        node("node-b", Vec::new()),
    ];
    let r = largest(
        &index,
        LargestRequest {
            nodes,
            limit: 50,
            after: None,
            exclude_hidden: true,
            budget: DEFAULT_BUDGET,
        },
    )
    .await
    .unwrap();
    let got: Vec<&str> = r.items.iter().map(|i| i.entry.path.as_str()).collect();
    assert_eq!(
        got,
        ["/srv/.data/docs/big.bin", "/srv/.data/top.bin"],
        "{got:?}"
    );
}

#[tokio::test]
async fn the_hub_uses_the_agents_index_roots() {
    // Through HTTP: the roots come from the node's last index status.
    let env = Env::new(&["node-a"], &[]).await;
    let id = env.ids["node-a"].clone();
    env.file("node-a", "/srv/.data/docs/big.bin", 100).await;
    env.file("node-a", "/srv/.data/.cache/cached.bin", 90).await;
    // Without a known root the whole path counts, so everything is hidden.
    assert!(
        env.page(&[("exclude_hidden", "true")])
            .await
            .items
            .is_empty()
    );
    let status = keepnet_proto::agent::index::AgentIndexStatus {
        roots: vec!["/srv/.data".into()],
        ..Default::default()
    };
    env.hub
        .hub
        .state()
        .db
        .call(move |c| keepnet_hub::index::settings::set_status(c, &id, &status))
        .await
        .unwrap();
    let r = env.page(&[("exclude_hidden", "true")]).await;
    assert_eq!(paths(&r), ["node-a:/srv/.data/docs/big.bin"]);
}

#[tokio::test]
async fn pages_are_index_range_scans_without_a_sort() {
    let dir = tempfile::tempdir().unwrap();
    let index = IndexStore::open(&dir.path().join("index.db")).unwrap();
    let plans = index
        .write(|c| {
            let nkey = node_key(c, "n1", true)?.unwrap();
            let mut plans = Vec::new();
            for cursor in [false, true] {
                plans.push(explain(c, nkey, cursor)?);
            }
            Ok(plans)
        })
        .await
        .unwrap();
    for plan in plans {
        assert!(plan.contains("entries_largest"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
        assert!(!plan.contains("SCAN entries\n"), "{plan}");
    }
}

#[tokio::test]
async fn an_index_from_an_older_release_gains_the_index_without_a_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.db");
    let store = IndexStore::open(&path).unwrap();
    store
        .write(|c| {
            insert_row(c, "n1", "/keep/me.bin", EntryKind::File, 7, 0)?;
            // As an index written before this release had it.
            c.execute("DROP INDEX entries_largest", [])?;
            Ok(())
        })
        .await
        .unwrap();
    drop(store);
    let store = IndexStore::open(&path).unwrap();
    let (rows, has_index): (i64, i64) = store
        .read(|c| {
            Ok((
                c.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))?,
                c.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = 'entries_largest'",
                    [],
                    |r| r.get(0),
                )?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((rows, has_index), (1, 1), "rows kept, index created");
}

/// A walk past hidden files that runs out of time ends the page early, and
/// following the cursors still finds everything, in order, once.
#[tokio::test]
async fn a_hidden_walk_that_runs_out_of_time_ends_the_page_early_but_loses_nothing() {
    let env = Env::new(&["node-a", "node-b"], &[]).await;
    let (a, b) = (env.ids["node-a"].clone(), env.ids["node-b"].clone());
    let hidden_rows = CHECK_EVERY * 3 + 10;
    env.hub
        .hub
        .state()
        .index
        .write(move |c| {
            let tx = c.unchecked_transaction()?;
            // The biggest files on both nodes are hidden; a few visible ones
            // sit below them, interleaved across the nodes.
            for i in 0..hidden_rows {
                for id in [&a, &b] {
                    insert_row(
                        &tx,
                        id,
                        &format!("/.cache/h{i}.bin"),
                        EntryKind::File,
                        1_000_000 + i as i64,
                        0,
                    )?;
                }
            }
            for i in 0..6 {
                let id = if i % 2 == 0 { &a } else { &b };
                insert_row(
                    &tx,
                    id,
                    &format!("/docs/v{i}.txt"),
                    EntryKind::File,
                    100 - i as i64,
                    0,
                )?;
            }
            tx.commit()
        })
        .await
        .unwrap();
    let index = env.hub.hub.state().index.clone();
    let nodes: Vec<SearchNode> = ["node-a", "node-b"]
        .iter()
        .map(|n| SearchNode {
            id: env.ids[*n].clone(),
            name: n.to_string(),
            online: true,
            roots: Vec::new(),
        })
        .collect();
    let walk = |budget: std::time::Duration, limit: usize| {
        let (index, nodes) = (index.clone(), nodes.clone());
        async move {
            let (mut got, mut pages, mut empty_pages) = (Vec::new(), 0, 0);
            let mut cursor = None;
            loop {
                let r = largest(
                    &index,
                    LargestRequest {
                        nodes: nodes.clone(),
                        limit,
                        after: cursor,
                        exclude_hidden: true,
                        budget,
                    },
                )
                .await
                .unwrap();
                pages += 1;
                empty_pages += r.items.is_empty() as usize;
                got.extend(
                    r.items
                        .iter()
                        .map(|i| format!("{}:{}", i.node, i.entry.path)),
                );
                match r.next_cursor {
                    Some(c) => {
                        cursor = Some(keepnet_hub::index::largest::Cursor::decode(&c).unwrap())
                    }
                    None => return (got, pages, empty_pages),
                }
                assert!(pages < 1000, "the walk never ended");
            }
        }
    };
    let (patient, patient_pages, _) = walk(DEFAULT_BUDGET, 100).await;
    assert_eq!(patient_pages, 1);
    assert_eq!(patient.len(), 6, "{patient:?}");
    // No time at all: each page reads a few hundred rows, shows only what is
    // safe to show, and the cursors still lead to the same files.
    for limit in [1, 4, 100] {
        let (hurried, pages, empty) = walk(std::time::Duration::ZERO, limit).await;
        assert_eq!(hurried, patient, "limit {limit}");
        assert!(pages > 2 && empty > 0, "pages {pages}, empty {empty}");
    }
}
