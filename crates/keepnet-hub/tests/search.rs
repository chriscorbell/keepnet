//! `GET /api/v1/search`: ranking, terms, filters, offline nodes, validation.
//!
//! Index rows are written straight into `index.db` (the same rows the
//! ingest code would write), so these tests exercise the search engine and
//! its HTTP layer, not the agent protocol. `engine_matches_a_brute_force_model`
//! checks the engine against a naive implementation of the documented rules.

mod common;

use common::fake_agent::{FakeAgent, FakeOpts};
use common::{Hub, error_code};
use keepnet_hub::index::IndexStore;
use keepnet_hub::index::search::{
    MAX_CONCURRENT_SEARCHES, SearchNode, SearchProbe, Tuning, fold, search_with,
};
use keepnet_hub::index::store::{READERS, category_code, ext_of, kind_code, node_key, split_path};
use keepnet_proto::api::{
    MatchKind, SEARCH_DEFAULT_LIMIT, SEARCH_MAX_LIMIT, SEARCH_MAX_QUERY_CHARS, SearchQuery,
    SearchResponse,
};
use keepnet_proto::routes;
use keepnet_proto::{EntryKind, FileCategory};
use rusqlite::params;
use std::collections::HashMap;

// --- Fixture --------------------------------------------------------------------

struct Env {
    hub: Hub,
    cookie: String,
    ids: HashMap<String, String>,
    _agents: Vec<FakeAgent>,
    _roots: Vec<tempfile::TempDir>,
}

impl Env {
    /// A hub with `online` nodes connected and `offline` nodes enrolled only.
    async fn new(online: &[&str], offline: &[&str]) -> Env {
        // These tests check what a search finds, not how fast: a loaded
        // machine must not run them out of time.
        let hub = Hub::start_with(|c| c.search_tuning = patient(Tuning::default())).await;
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
                let a =
                    FakeAgent::connect(&hub, &joined.credential, root.path(), FakeOpts::default())
                        .await;
                agents.push(a);
                roots.push(root);
            }
        }
        // Wait for the registry to list the connected nodes.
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

    async fn put_row(
        &self,
        node_id: &str,
        path: &str,
        kind: EntryKind,
        size: i64,
        mtime: Option<i64>,
    ) {
        let (id, path) = (node_id.to_string(), path.to_string());
        self.hub
            .hub
            .state()
            .index
            .write(move |c| insert_row(c, &id, &path, kind, size, mtime))
            .await
            .unwrap();
    }

    async fn file(&self, node: &str, path: &str, size: i64, mtime: i64) {
        self.put_row(&self.ids[node], path, EntryKind::File, size, Some(mtime))
            .await;
    }

    async fn dir(&self, node: &str, path: &str, mtime: i64) {
        self.put_row(&self.ids[node], path, EntryKind::Dir, 0, Some(mtime))
            .await;
    }

    async fn get(&self, params: &[(&str, &str)]) -> reqwest::Response {
        self.hub
            .req(reqwest::Method::GET, routes::SEARCH, Some(&self.cookie))
            .query(params)
            .send()
            .await
            .unwrap()
    }

    async fn search(&self, params: &[(&str, &str)]) -> SearchResponse {
        let resp = self.get(params).await;
        assert_eq!(resp.status(), 200, "search {params:?}");
        resp.json().await.unwrap()
    }

    async fn q(&self, q: &str) -> SearchResponse {
        self.search(&[("q", q)]).await
    }

    async fn bad(&self, params: &[(&str, &str)]) -> String {
        let (status, code) = error_code(self.get(params).await).await;
        assert_eq!(status, 400, "{params:?}");
        code
    }
}

fn insert_row(
    c: &rusqlite::Connection,
    node_id: &str,
    path: &str,
    kind: EntryKind,
    size: i64,
    mtime: Option<i64>,
) -> rusqlite::Result<()> {
    let nkey = node_key(c, node_id, true)?.unwrap();
    let (parent, name) = split_path(path);
    let cat = FileCategory::from_name(&name, kind);
    c.execute(
        "INSERT INTO entries(nkey, parent, name, ext, kind, category, size, mtime, flags) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)",
        params![
            nkey,
            parent,
            name,
            ext_of(&name),
            kind_code(kind),
            category_code(cat),
            size,
            mtime
        ],
    )?;
    Ok(())
}

/// `node:path` of every hit, in order.
fn paths(r: &SearchResponse) -> Vec<String> {
    r.hits
        .iter()
        .map(|h| format!("{}:{}", h.node, h.entry.path))
        .collect()
}

/// Paths only, when one node is involved.
fn plain(r: &SearchResponse) -> Vec<&str> {
    r.hits.iter().map(|h| h.entry.path.as_str()).collect()
}

fn kinds(r: &SearchResponse) -> Vec<MatchKind> {
    r.hits.iter().map(|h| h.matched).collect()
}

// --- Ranking and terms ---------------------------------------------------------------

#[tokio::test]
async fn ranks_exact_then_prefix_then_substring_then_path_newest_first() {
    let env = Env::new(&["node-a"], &[]).await;
    let n = "node-a";
    // Written in no particular order.
    env.file(n, "/reports/q2/notes.txt", 1, 40).await; // path
    env.file(n, "/x/annual_report_final.docx", 1, 20).await; // substring
    env.file(n, "/x/report", 1, 10).await; // exact
    env.file(n, "/x/Report-2023.pdf", 1, 30).await; // prefix
    env.file(n, "/y/my.REPORT.txt", 1, 60).await; // substring
    env.file(n, "/y/report", 1, 50).await; // exact
    env.file(n, "/x/reports.zip", 1, 70).await; // prefix
    env.file(n, "/reports/q1/summary.txt", 1, 90).await; // path
    env.dir(n, "/reports", 5).await; // prefix (a folder)
    env.file(n, "/x/unrelated.txt", 1, 999).await;

    let r = env.q("report").await;
    assert_eq!(
        plain(&r),
        [
            "/y/report",
            "/x/report",
            "/x/reports.zip",
            "/x/Report-2023.pdf",
            "/reports",
            "/y/my.REPORT.txt",
            "/x/annual_report_final.docx",
            "/reports/q1/summary.txt",
            "/reports/q2/notes.txt",
        ]
    );
    use MatchKind::*;
    assert_eq!(
        kinds(&r),
        [
            Exact, Exact, Prefix, Prefix, Prefix, Substring, Substring, Path, Path
        ]
    );
    assert_eq!(r.q, "report");
    assert!(!r.truncated);
    assert!(r.note.is_none());
}

#[tokio::test]
async fn terms_must_all_match_the_path() {
    let env = Env::new(&["node-a"], &[]).await;
    let n = "node-a";
    env.file(n, "/finance/invoice_2023.pdf", 1, 10).await; // both in the name
    env.file(n, "/finance/2023/invoice-march.pdf", 1, 20).await; // 2023 only in a folder
    env.file(n, "/finance/2022/invoice.pdf", 1, 30).await; // no 2023
    env.file(n, "/2023/other.pdf", 1, 40).await; // no invoice
    env.file(n, "/Invoices/2023/INVOICE.txt", 1, 50).await; // exact-ish? name "INVOICE.txt"

    let r = env.q("invoice 2023").await;
    assert_eq!(
        plain(&r),
        [
            "/finance/invoice_2023.pdf",
            "/Invoices/2023/INVOICE.txt",
            "/finance/2023/invoice-march.pdf",
        ]
    );
    assert_eq!(
        kinds(&r),
        [MatchKind::Substring, MatchKind::Path, MatchKind::Path]
    );
    // Term order and case don't matter, repeated terms don't either.
    assert_eq!(plain(&env.q("2023 INVOICE invoice").await), plain(&r));
    // A term with a slash spans a folder and a name.
    let r = env.q("finance/inv").await;
    assert_eq!(plain(&r), ["/finance/invoice_2023.pdf"]);
    let r = env.q("2023/invoice").await;
    assert_eq!(
        plain(&r),
        [
            "/Invoices/2023/INVOICE.txt",
            "/finance/2023/invoice-march.pdf"
        ]
    );
    // A folder name matches only through the path class.
    let r = env.q("finance 2022").await;
    assert_eq!(plain(&r), ["/finance/2022/invoice.pdf"]);
    assert_eq!(kinds(&r), [MatchKind::Path]);
}

#[tokio::test]
async fn matching_ignores_case_and_finds_the_middle_of_names() {
    let env = Env::new(&["node-a"], &[]).await;
    let n = "node-a";
    env.file(n, "/docs/README.md", 1, 10).await;
    env.file(n, "/docs/importance.txt", 1, 20).await;
    env.file(n, "/docs/SHOUTING_NAME.TXT", 1, 30).await;

    assert_eq!(plain(&env.q("readme").await), ["/docs/README.md"]);
    assert_eq!(plain(&env.q("ReadMe.MD").await), ["/docs/README.md"]);
    assert_eq!(plain(&env.q("portan").await), ["/docs/importance.txt"]);
    assert_eq!(plain(&env.q("shouting").await), ["/docs/SHOUTING_NAME.TXT"]);
    assert_eq!(plain(&env.q("name.txt").await), ["/docs/SHOUTING_NAME.TXT"]);
    // Exact and prefix match ignore case too.
    let r = env.q("readme.md").await;
    assert_eq!(kinds(&r), [MatchKind::Exact]);
    let r = env.q("SHOUT").await;
    assert_eq!(kinds(&r), [MatchKind::Prefix]);
}

#[tokio::test]
async fn short_queries_match_name_starts_only_and_say_so() {
    let env = Env::new(&["node-a"], &[]).await;
    let n = "node-a";
    env.file(n, "/w/quarterly.xlsx", 1, 10).await;
    env.file(n, "/w/Q3-plan.md", 1, 20).await;
    env.file(n, "/w/faq.md", 1, 30).await; // contains q, doesn't start with it
    env.file(n, "/q/inside.txt", 1, 40).await; // folder starts with q: no
    env.dir(n, "/q", 50).await; // the folder itself does
    env.file(n, "/w/main.rs", 1, 60).await;
    env.file(n, "/w/Makefile", 1, 70).await;
    env.file(n, "/w/image.png", 1, 80).await; // contains "ma"
    env.file(n, "/mail/inbox.txt", 1, 90).await; // path only
    env.file(n, "/w/ma", 1, 5).await;

    let r = env.q("q").await;
    assert_eq!(plain(&r), ["/q", "/w/Q3-plan.md", "/w/quarterly.xlsx"]);
    assert!(r.note.as_deref().unwrap().contains("start"), "{:?}", r.note);

    let r = env.q("ma").await;
    assert_eq!(plain(&r), ["/w/ma", "/w/Makefile", "/w/main.rs"]);
    assert_eq!(
        kinds(&r),
        [MatchKind::Exact, MatchKind::Prefix, MatchKind::Prefix]
    );
    assert!(r.note.is_some());

    // Two short terms: the whole query is the prefix.
    env.file(n, "/w/ab cd.txt", 1, 15).await;
    env.file(n, "/w/ab.txt", 1, 16).await;
    let r = env.q("ab cd").await;
    assert_eq!(plain(&r), ["/w/ab cd.txt"]);
    assert!(r.note.is_some());

    // Three characters search anywhere: no note.
    let r = env.q("ain").await;
    assert_eq!(plain(&r), ["/w/main.rs"]);
    assert!(r.note.is_none());
}

#[tokio::test]
async fn short_and_long_terms_mix() {
    let env = Env::new(&["node-a"], &[]).await;
    let n = "node-a";
    env.file(n, "/x/abc-report.txt", 1, 10).await; // both in the name
    env.file(n, "/ab/report.txt", 1, 20).await; // ab only in a folder
    env.file(n, "/x/report.txt", 1, 30).await; // no ab
    env.file(n, "/cab/y/report-final.txt", 1, 40).await; // ab inside a folder name
    env.file(n, "/x/ab", 1, 50).await; // ab but no report

    let r = env.q("ab report").await;
    assert_eq!(
        plain(&r),
        [
            "/x/abc-report.txt",
            "/cab/y/report-final.txt",
            "/ab/report.txt"
        ]
    );
    assert_eq!(
        kinds(&r),
        [MatchKind::Substring, MatchKind::Path, MatchKind::Path]
    );
    assert!(r.note.is_none());
    // A one-character term as well.
    let r = env.q("y report").await;
    assert_eq!(plain(&r), ["/cab/y/report-final.txt"]);
    assert_eq!(kinds(&r), [MatchKind::Path]);
}

#[tokio::test]
async fn special_characters_are_plain_text() {
    let env = Env::new(&["node-a"], &[]).await;
    let n = "node-a";
    let names = [
        r#"/s/He said "hi".txt"#,
        "/s/a*b.txt",
        "/s/-dash-.txt",
        "/s/colon:name.txt",
        "/s/(paren).txt",
        "/s/café.txt",
        "/s/naïve résumé.pdf",
        "/s/日本語のファイル.txt",
        "/s/ÉCLAIR.txt",
        "/s/50% off_sale.txt",
        "/s/back\\slash.txt",
        "/s/it's.txt",
    ];
    for (i, p) in names.iter().enumerate() {
        env.file(n, p, 1, i as i64 + 1).await;
    }
    let one = |r: &SearchResponse| plain(r).iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let find = |q: &'static str, want: &'static str| {
        let env = &env;
        async move {
            let r = env.q(q).await;
            assert_eq!(one(&r), [want], "query {q:?}");
        }
    };
    find(r#""hi""#, r#"/s/He said "hi".txt"#).await;
    find(r#"said "hi""#, r#"/s/He said "hi".txt"#).await;
    find("a*b", "/s/a*b.txt").await;
    find("-dash-", "/s/-dash-.txt").await;
    find("colon:name", "/s/colon:name.txt").await;
    find("(paren)", "/s/(paren).txt").await;
    find("café", "/s/café.txt").await;
    find("cafe", "/s/café.txt").await;
    find("CAFÉ", "/s/café.txt").await;
    find("resume", "/s/naïve résumé.pdf").await;
    find("naive", "/s/naïve résumé.pdf").await;
    find("日本語", "/s/日本語のファイル.txt").await;
    find("eclair", "/s/ÉCLAIR.txt").await;
    find("éclair", "/s/ÉCLAIR.txt").await;
    find("50% off", "/s/50% off_sale.txt").await;
    find("back\\slash", "/s/back\\slash.txt").await;
    find("it's", "/s/it's.txt").await;

    // Things that look like search syntax, or that no name contains, must
    // not fail or match everything.
    for q in [
        "foo OR bar",
        "NEAR(a b)",
        "name:foo",
        "\"",
        "\"\"\"",
        "*",
        "a*",
        ")",
        "(",
        "-",
        "^",
        "'; DROP TABLE entries; --",
        "NOT x",
        "%",
        "_",
        "\u{0}",
        "tab\there",
    ] {
        let resp = env.get(&[("q", q)]).await;
        let status = resp.status();
        assert!(status == 200 || status == 400, "query {q:?} gave {status}");
    }
    // Still searchable afterwards (nothing was dropped).
    assert_eq!(env.q("paren").await.hits.len(), 1);
    assert!(env.q("foo OR bar").await.hits.is_empty());
    assert!(env.q("\"\"\"").await.hits.is_empty());
}

#[tokio::test]
async fn the_root_row_is_never_returned() {
    let env = Env::new(&["node-a"], &[]).await;
    let id = env.ids["node-a"].clone();
    env.put_row(&id, "/", EntryKind::Dir, 0, Some(100)).await;
    env.file("node-a", "/a.txt", 1, 50).await;
    // Filter-only search would find it by mtime.
    let r = env.search(&[("kind", "folder")]).await;
    assert!(r.hits.is_empty(), "{:?}", paths(&r));
    let r = env.search(&[("modified_after", "0")]).await;
    assert_eq!(plain(&r), ["/a.txt"]);
    assert!(env.q("/").await.hits.is_empty());
}

// --- Filters ---------------------------------------------------------------------------------

async fn filter_env() -> Env {
    let env = Env::new(&["node-a"], &["node-b"]).await;
    let (a, b) = ("node-a", "node-b");
    env.file(a, "/m/song.mp3", 5_000_000, 100).await;
    env.file(a, "/m/clip.mp4", 700_000_000, 200).await;
    env.file(a, "/m/pic.jpg", 3_000_000, 300).await;
    env.dir(a, "/m/pics", 400).await;
    env.file(a, "/m/doc.pdf", 1_000_000, 500).await;
    env.file(a, "/m/code.rs", 4_000, 600).await;
    env.file(a, "/m/bundle.zip", 90_000_000, 700).await;
    env.file(b, "/m/b-song.flac", 30_000_000, 150).await;
    env.file(b, "/m/b-photo.png", 2_000_000, 350).await;
    env.dir(b, "/m/albums", 450).await;
    env
}

#[tokio::test]
async fn filters_by_node_and_kind() {
    let env = filter_env().await;
    let r = env.search(&[("kind", "audio")]).await;
    assert_eq!(paths(&r), ["node-b:/m/b-song.flac", "node-a:/m/song.mp3"]);
    assert!(r.hits.iter().all(|h| h.matched == MatchKind::Filter));

    let r = env.search(&[("kind", "folder")]).await;
    assert_eq!(paths(&r), ["node-b:/m/albums", "node-a:/m/pics"]);
    // Repeated keys mean "any of".
    let r = env.search(&[("kind", "image"), ("kind", "video")]).await;
    assert_eq!(
        paths(&r),
        [
            "node-b:/m/b-photo.png",
            "node-a:/m/pic.jpg",
            "node-a:/m/clip.mp4"
        ]
    );
    let r = env.search(&[("node", "node-b")]).await;
    assert_eq!(
        paths(&r),
        [
            "node-b:/m/albums",
            "node-b:/m/b-photo.png",
            "node-b:/m/b-song.flac"
        ]
    );
    let r = env
        .search(&[("node", "node-a"), ("node", "node-b"), ("kind", "folder")])
        .await;
    assert_eq!(paths(&r), ["node-b:/m/albums", "node-a:/m/pics"]);
    // Node and kind together.
    let r = env.search(&[("node", "node-b"), ("kind", "folder")]).await;
    assert_eq!(paths(&r), ["node-b:/m/albums"]);
    // With a query.
    let r = env.search(&[("q", "b-"), ("kind", "audio")]).await;
    assert_eq!(paths(&r), ["node-b:/m/b-song.flac"]);
    let r = env.search(&[("q", "m"), ("node", "node-a")]).await;
    // "m" is short: names starting with m, and no name here does.
    assert!(r.hits.is_empty(), "{:?}", paths(&r));
    let r = env.search(&[("q", "song"), ("node", "node-a")]).await;
    assert_eq!(paths(&r), ["node-a:/m/song.mp3"]);
    let r = env.search(&[("q", "song"), ("kind", "document")]).await;
    assert!(r.hits.is_empty());
}

#[tokio::test]
async fn unknown_nodes_just_have_no_results() {
    let env = filter_env().await;
    let r = env.search(&[("node", "no-such-node")]).await;
    assert!(r.hits.is_empty());
    assert!(!r.truncated);
    let r = env
        .search(&[
            ("node", "no-such-node"),
            ("node", "node-b"),
            ("kind", "folder"),
        ])
        .await;
    assert_eq!(paths(&r), ["node-b:/m/albums"]);
    let r = env.search(&[("q", "song"), ("node", "nope")]).await;
    assert!(r.hits.is_empty());
    // Node names are matched exactly.
    let r = env.search(&[("node", "NODE-B")]).await;
    assert!(r.hits.is_empty());
}

#[tokio::test]
async fn filters_by_size_and_modified_time_are_inclusive() {
    let env = filter_env().await;
    let r = env
        .search(&[("min_size", "3000000"), ("max_size", "5000000")])
        .await;
    assert_eq!(paths(&r), ["node-a:/m/pic.jpg", "node-a:/m/song.mp3"]);
    let r = env.search(&[("min_size", "100000000")]).await;
    assert_eq!(paths(&r), ["node-a:/m/clip.mp4"]);
    let r = env.search(&[("max_size", "0")]).await;
    assert_eq!(paths(&r), ["node-b:/m/albums", "node-a:/m/pics"]);
    let r = env
        .search(&[("modified_after", "300"), ("modified_before", "500")])
        .await;
    assert_eq!(
        paths(&r),
        [
            "node-a:/m/doc.pdf",
            "node-b:/m/albums",
            "node-a:/m/pics",
            "node-b:/m/b-photo.png",
            "node-a:/m/pic.jpg"
        ]
    );
    let r = env.search(&[("modified_before", "150")]).await;
    assert_eq!(paths(&r), ["node-b:/m/b-song.flac", "node-a:/m/song.mp3"]);
    let r = env.search(&[("modified_after", "700")]).await;
    assert_eq!(paths(&r), ["node-a:/m/bundle.zip"]);
}

#[tokio::test]
async fn filters_combine_with_each_other_and_with_terms() {
    let env = filter_env().await;
    let r = env
        .search(&[
            ("kind", "image"),
            ("kind", "audio"),
            ("min_size", "2500000"),
            ("modified_after", "120"),
        ])
        .await;
    assert_eq!(paths(&r), ["node-a:/m/pic.jpg", "node-b:/m/b-song.flac"]);
    // Terms and filters, across the ranking classes.
    env.file("node-a", "/m/songs/song", 7_000_000, 800).await; // exact
    env.file("node-a", "/m/songs/song-two.mp3", 8_000_000, 810)
        .await; // prefix
    env.file("node-b", "/x/old-song.mp3", 9_000_000, 820).await; // substring
    let r = env
        .search(&[("q", "song"), ("min_size", "6000000"), ("kind", "audio")])
        .await;
    assert_eq!(
        paths(&r),
        [
            "node-a:/m/songs/song-two.mp3",
            "node-b:/x/old-song.mp3",
            "node-b:/m/b-song.flac"
        ]
    );
    let r = env
        .search(&[
            ("q", "song"),
            ("node", "node-a"),
            ("modified_before", "805"),
        ])
        .await;
    assert_eq!(paths(&r), ["node-a:/m/songs/song", "node-a:/m/song.mp3"]);
}

#[tokio::test]
async fn empty_queries_need_a_filter() {
    let env = filter_env().await;
    assert_eq!(env.bad(&[]).await, "invalid_request");
    assert_eq!(env.bad(&[("q", "")]).await, "invalid_request");
    assert_eq!(env.bad(&[("q", "   ")]).await, "invalid_request");
    assert_eq!(env.bad(&[("limit", "10")]).await, "invalid_request");
    // A filter makes it valid: newest first, matched = filter.
    let r = env.search(&[("q", "  "), ("node", "node-a")]).await;
    assert_eq!(r.q, "");
    assert_eq!(r.hits.len(), 7);
    assert_eq!(r.hits[0].entry.path, "/m/bundle.zip");
    assert!(r.hits.iter().all(|h| h.matched == MatchKind::Filter));
    let mut times: Vec<_> = r.hits.iter().map(|h| h.entry.mtime_ms.unwrap()).collect();
    let sorted = {
        let mut s = times.clone();
        s.sort_by(|a, b| b.cmp(a));
        s
    };
    assert_eq!(times, sorted);
    times.dedup();
}

// --- Offline nodes, deleted nodes ----------------------------------------------------------------

#[tokio::test]
async fn offline_nodes_are_included_and_marked() {
    let env = filter_env().await;
    let r = env.q("song").await;
    assert_eq!(paths(&r), ["node-a:/m/song.mp3", "node-b:/m/b-song.flac"]);
    for h in &r.hits {
        assert_eq!(h.online, h.node == "node-a", "{}", h.node);
    }
    // The entry data comes through intact.
    let hit = r.hits.iter().find(|h| h.node == "node-b").unwrap();
    assert_eq!(hit.entry.name, "b-song.flac");
    assert_eq!(hit.entry.size, 30_000_000);
    assert_eq!(hit.entry.mtime_ms, Some(150));
    assert_eq!(hit.entry.category, FileCategory::Audio);
    assert_eq!(hit.entry.kind, EntryKind::File);
}

#[tokio::test]
async fn deleted_nodes_are_not_searched() {
    let env = Env::new(&["node-a"], &["node-b"]).await;
    env.file("node-a", "/keep/needle.txt", 1, 10).await;
    env.file("node-b", "/gone/needle.txt", 1, 20).await;
    // Rows of a node id the main database doesn't know (a deleted node whose
    // index rows are still around).
    env.put_row(
        "ghost-node-id",
        "/ghost/needle.txt",
        EntryKind::File,
        1,
        Some(30),
    )
    .await;
    env.put_row(
        "ghost-node-id",
        "/ghost/other.bin",
        EntryKind::File,
        1,
        Some(40),
    )
    .await;
    let r = env.q("needle").await;
    assert_eq!(
        paths(&r),
        ["node-b:/gone/needle.txt", "node-a:/keep/needle.txt"]
    );
    // Filter-only queries skip them too.
    let r = env.search(&[("modified_after", "0")]).await;
    assert_eq!(r.hits.len(), 2, "{:?}", paths(&r));
    // And so does a real delete of a node.
    let resp = env
        .hub
        .req(
            reqwest::Method::DELETE,
            &routes::ADMIN_NODE.replace("{id}", &env.ids["node-b"]),
            Some(&env.cookie),
        )
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let r = env.q("needle").await;
    assert_eq!(paths(&r), ["node-a:/keep/needle.txt"]);
}

// --- Limits and validation -------------------------------------------------------------------------

#[tokio::test]
async fn limit_and_truncated() {
    let env = Env::new(&["node-a"], &[]).await;
    for i in 0..12 {
        env.file("node-a", &format!("/d/item-{i:02}.txt"), 1, 100 + i)
            .await;
    }
    let r = env.search(&[("q", "item"), ("limit", "5")]).await;
    assert_eq!(r.hits.len(), 5);
    assert!(r.truncated);
    assert_eq!(r.hits[0].entry.name, "item-11.txt");
    assert_eq!(r.hits[4].entry.name, "item-07.txt");
    let r = env.search(&[("q", "item"), ("limit", "12")]).await;
    assert_eq!(r.hits.len(), 12);
    assert!(!r.truncated);
    let r = env.search(&[("q", "item"), ("limit", "11")]).await;
    assert_eq!(r.hits.len(), 11);
    assert!(r.truncated);
    let r = env.q("item").await;
    assert_eq!(r.hits.len(), 12.min(SEARCH_DEFAULT_LIMIT as usize));
    assert!(!r.truncated);
    // Truncation across ranking classes.
    env.file("node-a", "/d/item", 1, 1).await;
    let r = env.search(&[("q", "item"), ("limit", "1")]).await;
    assert_eq!(plain(&r), ["/d/item"]);
    assert!(r.truncated);
    // The maximum limit works.
    let r = env
        .search(&[("q", "item"), ("limit", &SEARCH_MAX_LIMIT.to_string())])
        .await;
    assert_eq!(r.hits.len(), 13);
}

#[tokio::test]
async fn invalid_queries_are_rejected() {
    let env = Env::new(&["node-a"], &[]).await;
    env.file("node-a", "/a.txt", 1, 1).await;
    assert_eq!(
        env.bad(&[("q", "a"), ("limit", "0")]).await,
        "invalid_request"
    );
    let over = (SEARCH_MAX_LIMIT + 1).to_string();
    assert_eq!(
        env.bad(&[("q", "a"), ("limit", &over)]).await,
        "invalid_request"
    );
    assert_eq!(
        env.bad(&[("q", "a"), ("limit", "abc")]).await,
        "invalid_request"
    );
    assert_eq!(
        env.bad(&[("q", "a"), ("limit", "-1")]).await,
        "invalid_request"
    );
    let long = "x".repeat(SEARCH_MAX_QUERY_CHARS + 1);
    assert_eq!(env.bad(&[("q", &long)]).await, "invalid_request");
    let ok = "x".repeat(SEARCH_MAX_QUERY_CHARS);
    assert_eq!(env.get(&[("q", &ok)]).await.status(), 200);
    // Characters, not bytes.
    let wide = "é".repeat(SEARCH_MAX_QUERY_CHARS);
    assert_eq!(env.get(&[("q", &wide)]).await.status(), 200);
    assert_eq!(
        env.bad(&[("q", "a"), ("min_size", "10"), ("max_size", "5")])
            .await,
        "invalid_request"
    );
    assert_eq!(
        env.bad(&[
            ("q", "a"),
            ("modified_after", "10"),
            ("modified_before", "5")
        ])
        .await,
        "invalid_request"
    );
    assert_eq!(
        env.bad(&[("q", "a"), ("kind", "spaceship")]).await,
        "invalid_request"
    );
    assert_eq!(
        env.bad(&[("q", "a"), ("min_size", "-5")]).await,
        "invalid_request"
    );
    // The message says what is wrong.
    let body: serde_json::Value = env
        .get(&[("q", "a"), ("limit", "0")])
        .await
        .json()
        .await
        .unwrap();
    assert!(body["error"]["message"].as_str().unwrap().contains("limit"));
}

#[tokio::test]
async fn search_requires_a_session() {
    let env = Env::new(&["node-a"], &[]).await;
    let resp = env
        .hub
        .req(reqwest::Method::GET, routes::SEARCH, None)
        .query(&[("q", "x")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn took_ms_is_reported() {
    let env = Env::new(&["node-a"], &[]).await;
    env.file("node-a", "/a/needle.txt", 1, 1).await;
    let started = std::time::Instant::now();
    let r = env.q("needle").await;
    let elapsed = started.elapsed();
    assert_eq!(r.hits.len(), 1);
    // Milliseconds, and the server's share of the round trip.
    assert!(
        u128::from(r.took_ms) <= elapsed.as_millis(),
        "took_ms {} over a {elapsed:?} round trip",
        r.took_ms
    );
}

// --- Engine against a brute-force model --------------------------------------------------------------

/// A tiny deterministic generator.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[derive(Clone)]
struct Row {
    node: usize,
    parent: String,
    name: String,
    kind: EntryKind,
    size: i64,
    mtime: Option<i64>,
}

const VOCAB: &[&str] = &[
    "report", "Report", "photo", "IMG", "notes", "main", "src", "docs", "archive", "2023", "2024",
    "final", "draft", "a", "ab", "io", "x", "budget", "invoice", "music", "trip", "readme",
];
const EXTS: &[&str] = &["txt", "pdf", "jpg", "rs", "mp3", "zip", "md", "mp4", ""];

fn build_rows(seed: u64, n: usize) -> Vec<Row> {
    let mut g = Lcg(seed);
    let mut rows = Vec::new();
    let mut dirs: Vec<String> = vec!["/".to_string()];
    for i in 0..n {
        let parent = dirs[g.below(dirs.len())].clone();
        let words = 1 + g.below(3);
        let mut name = (0..words)
            .map(|_| VOCAB[g.below(VOCAB.len())])
            .collect::<Vec<_>>()
            .join(["_", "-", " ", ""][g.below(4)]);
        let is_dir = g.below(6) == 0;
        if !is_dir {
            let ext = EXTS[g.below(EXTS.len())];
            if !ext.is_empty() {
                name = format!("{name}.{ext}");
            }
        }
        let (kind, size) = if is_dir {
            (EntryKind::Dir, 0)
        } else {
            (
                EntryKind::File,
                [0, 10, 1_000, 5_000_000, 3_000_000_000][g.below(5)],
            )
        };
        // A few rows share a time, a few have none.
        let mtime = match g.below(20) {
            0 => None,
            1 | 2 => Some(5_000),
            _ => Some(1_000 + g.below(9_000) as i64),
        };
        let path = if parent == "/" {
            format!("/{name}")
        } else {
            format!("{parent}/{name}")
        };
        if is_dir && dirs.len() < 60 {
            dirs.push(path);
        }
        // Unique within a node, like the real index.
        let node = g.below(3);
        if rows
            .iter()
            .any(|r: &Row| r.node == node && r.parent == parent && r.name == name)
        {
            continue;
        }
        let _ = i;
        rows.push(Row {
            node,
            parent,
            name,
            kind,
            size,
            mtime,
        });
    }
    rows
}

/// Names that only agree with a plain query after folding accents (precomposed
/// and decomposed), spread over the nodes. Few enough that no query on them
/// fills a page.
fn accent_rows() -> Vec<Row> {
    let names = [
        "Crème brûlée.txt",
        "creme.txt",
        "CRÈME",
        "re\u{301}sume\u{301}.pdf",
        "résumé final.txt",
        "RÉSUMÉ",
        "Élan.md",
        "e\u{301}lan vital.md",
        "élan",
        "ÉCLAIR report.txt",
        "Eclair",
        "naïve-notes.txt",
        "Ångström photo.jpg",
        "Éa",
        "ea",
    ];
    let mut rows = Vec::new();
    for (i, name) in names.iter().enumerate() {
        for node in 0..3usize {
            if (i + node) % 2 == 1 {
                continue;
            }
            rows.push(Row {
                node,
                parent: ["/", "/docs", "/Café/docs"][(i + node) % 3].to_string(),
                name: name.to_string(),
                kind: if i % 5 == 0 {
                    EntryKind::Dir
                } else {
                    EntryKind::File
                },
                size: (i as i64 + 1) * 1000,
                mtime: Some(1_000 + (i * 7 + node * 3) as i64 * 100),
            });
        }
    }
    rows
}

fn model_class(q_terms: &[String], q_full: &str, row: &Row) -> Option<MatchKind> {
    let name = fold(&row.name);
    let path = fold(&format!("{}/{}", row.parent, row.name));
    if !q_terms.iter().all(|t| path.contains(t.as_str())) {
        return None;
    }
    let all_short = q_terms.iter().all(|t| t.chars().count() < 3);
    let q = fold(q_full);
    if name == q {
        Some(MatchKind::Exact)
    } else if name.starts_with(&q) {
        Some(MatchKind::Prefix)
    } else if all_short {
        None
    } else if q_terms.iter().all(|t| name.contains(t.as_str())) {
        Some(MatchKind::Substring)
    } else {
        Some(MatchKind::Path)
    }
}

#[tokio::test]
async fn engine_matches_a_brute_force_model() {
    let dir = tempfile::tempdir().unwrap();
    let index = IndexStore::open(&dir.path().join("index.db")).unwrap();
    let nodes: Vec<SearchNode> = (0..3)
        .map(|i| SearchNode {
            id: format!("id-{i}"),
            name: format!("node-{i}"),
            online: i == 0,
            roots: Vec::new(),
        })
        .collect();
    let mut rows = build_rows(7, 1500);
    assert!(rows.len() > 1000);
    rows.extend(accent_rows());
    {
        let rows = rows.clone();
        index
            .write(move |c| {
                let tx = c.transaction()?;
                for r in &rows {
                    let path = if r.parent == "/" {
                        format!("/{}", r.name)
                    } else {
                        format!("{}/{}", r.parent, r.name)
                    };
                    insert_row(
                        &tx,
                        &format!("id-{}", r.node),
                        &path,
                        r.kind,
                        r.size,
                        r.mtime,
                    )?;
                }
                tx.commit()
            })
            .await
            .unwrap();
    }
    let by_pos: Vec<&Row> = rows.iter().collect();

    let mut queries: Vec<SearchQuery> = Vec::new();
    let texts = [
        "report",
        "Report",
        "photo",
        "img",
        "notes",
        "main src",
        "docs 2023",
        "a",
        "ab",
        "io x",
        "ab report",
        "a photo",
        "2024",
        "final draft",
        "src/main",
        "docs/rep",
        "report.txt",
        "report_notes",
        "budget invoice music",
        "readme",
        "zz",
        "tri",
        "x a",
        "REPORT 2023",
        "photo.jpg",
        "rep",
        "ort",
        "arch",
    ];
    // Accented names. Each matches fewer rows than a page holds, so the
    // plans must agree exactly.
    let accent_texts = [
        "creme",
        "Crème",
        "cr",
        "crème brûlée",
        "e",
        "é",
        "É",
        "el",
        "elan",
        "élan",
        "e\u{301}lan",
        "resume",
        "résumé",
        "re\u{301}sume\u{301}",
        "eclair",
        "eclair report",
        "ea",
        "éa",
        "cafe docs",
        "angstrom",
        "naive",
        "ive-notes",
    ];
    for t in accent_texts {
        queries.push(SearchQuery {
            q: t.into(),
            limit: Some(200),
            ..Default::default()
        });
        queries.push(SearchQuery {
            q: t.into(),
            node: vec!["node-1".into()],
            kind: vec![FileCategory::Document, FileCategory::Folder],
            min_size: Some(2_000),
            limit: Some(200),
            ..Default::default()
        });
    }
    for t in texts {
        queries.push(SearchQuery {
            q: t.into(),
            limit: Some(200),
            ..Default::default()
        });
        queries.push(SearchQuery {
            q: t.into(),
            limit: Some(7),
            ..Default::default()
        });
    }
    for t in ["report", "ab", "photo 2023", "notes"] {
        queries.push(SearchQuery {
            q: t.into(),
            node: vec!["node-1".into(), "node-2".into()],
            kind: vec![FileCategory::Document, FileCategory::Folder],
            min_size: Some(5),
            max_size: Some(4_000_000_000),
            modified_after: Some(2_000),
            modified_before: Some(8_000),
            limit: Some(200),
            exclude_hidden: None,
        });
        queries.push(SearchQuery {
            q: t.into(),
            kind: vec![
                FileCategory::Image,
                FileCategory::Audio,
                FileCategory::Video,
            ],
            limit: Some(200),
            ..Default::default()
        });
        queries.push(SearchQuery {
            q: t.into(),
            min_size: Some(1_000_000),
            limit: Some(50),
            ..Default::default()
        });
    }
    queries.push(SearchQuery {
        node: vec!["node-0".into()],
        limit: Some(200),
        ..Default::default()
    });
    queries.push(SearchQuery {
        kind: vec![FileCategory::Folder],
        modified_after: Some(3_000),
        limit: Some(30),
        ..Default::default()
    });
    queries.push(SearchQuery {
        min_size: Some(2_000_000_000),
        limit: Some(200),
        ..Default::default()
    });

    let tunings = [
        Tuning::default(),
        Tuning {
            force_scan: true,
            ..Default::default()
        },
        Tuning {
            force_sorted: true,
            ..Default::default()
        },
        // A small walk budget: the walk finds dense terms exactly, and
        // gives up on the others, which the scan then answers.
        Tuning {
            threshold: Some(1500),
            ..Default::default()
        },
        Tuning {
            threshold: Some(1),
            ..Default::default()
        },
        Tuning {
            threshold: Some(40),
            ..Default::default()
        },
        Tuning {
            threshold: Some(300),
            force_sorted: false,
            force_scan: false,
            ..Default::default()
        },
    ];
    for q in &queries {
        // Expected, by the documented rules.
        let terms: Vec<String> = {
            let mut t: Vec<String> = Vec::new();
            for w in q.q.split_whitespace() {
                let f = fold(w);
                if !t.contains(&f) {
                    t.push(f);
                }
            }
            t
        };
        let full = q.q.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut want: Vec<(u8, i64, usize, MatchKind)> = Vec::new();
        for (pos, r) in by_pos.iter().enumerate() {
            let cat = FileCategory::from_name(&r.name, r.kind);
            let node = format!("node-{}", r.node);
            if !q.node.is_empty() && !q.node.contains(&node) {
                continue;
            }
            if !q.kind.is_empty() && !q.kind.contains(&cat) {
                continue;
            }
            if q.min_size.is_some_and(|m| (r.size as u64) < m)
                || q.max_size.is_some_and(|m| (r.size as u64) > m)
            {
                continue;
            }
            if q.modified_after
                .is_some_and(|m| r.mtime.is_none_or(|t| t < m))
                || q.modified_before
                    .is_some_and(|m| r.mtime.is_none_or(|t| t > m))
            {
                continue;
            }
            let class = if terms.is_empty() {
                Some(MatchKind::Filter)
            } else {
                model_class(&terms, &full, r)
            };
            if let Some(c) = class {
                // Newest first; no time sorts last; then row order.
                want.push((c as u8, -r.mtime.unwrap_or(i64::MIN / 2), pos, c));
            }
        }
        want.sort();
        let limit = q.limit.unwrap_or(SEARCH_DEFAULT_LIMIT) as usize;
        let want_truncated = want.len() > limit;
        let want_hits: Vec<(String, MatchKind)> = want
            .iter()
            .take(limit)
            .map(|(_, _, pos, c)| {
                let r = by_pos[*pos];
                let path = if r.parent == "/" {
                    format!("/{}", r.name)
                } else {
                    format!("{}/{}", r.parent, r.name)
                };
                (format!("node-{}:{path}", r.node), *c)
            })
            .collect();

        for tuning in &tunings {
            let got = search_with(&index, &nodes, q, patient(tuning.clone()))
                .await
                .unwrap();
            let got_hits: Vec<(String, MatchKind)> = got
                .hits
                .iter()
                .map(|h| (format!("{}:{}", h.node, h.entry.path), h.matched))
                .collect();
            assert_eq!(
                got_hits, want_hits,
                "query {q:?} with scan={} sorted={}",
                tuning.force_scan, tuning.force_sorted
            );
            assert_eq!(got.truncated, want_truncated, "truncated for {q:?}");
        }
    }
}

#[tokio::test]
async fn a_walk_that_gives_up_still_finds_the_old_matches_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let index = IndexStore::open(&dir.path().join("index.db")).unwrap();
    let nodes = vec![SearchNode {
        id: "n".into(),
        name: "node-a".into(),
        online: true,
        roots: Vec::new(),
    }];
    // The matching rows are the oldest ones (the last 1000 rows are "hay"),
    // so a newest-first walk can't find them within its budget.
    index
        .write(|c| {
            let tx = c.transaction()?;
            for i in 0..3000i64 {
                let name = if i < 2000 { "needle" } else { "hay" };
                insert_row(
                    &tx,
                    "n",
                    &format!("/d{}/{name}-{i}.txt", i % 10),
                    EntryKind::File,
                    1,
                    Some(i),
                )?;
            }
            tx.commit()
        })
        .await
        .unwrap();
    let q = SearchQuery {
        q: "needle".into(),
        limit: Some(10),
        ..Default::default()
    };
    let tuning = Tuning {
        threshold: Some(300),
        ..Default::default()
    };
    // Matches (2000) are far above the threshold; the newest 1000 rows are
    // "hay", more than the walk may visit. The scan that follows reads every
    // match: the answer is exact, with nothing to apologize for.
    let r = search_with(&index, &nodes, &q, patient(tuning))
        .await
        .unwrap();
    let names: Vec<_> = r.hits.iter().map(|h| h.entry.name.as_str()).collect();
    assert_eq!(names.first(), Some(&"needle-1999.txt"));
    assert_eq!(names.len(), 10);
    assert!(r.truncated);
    assert!(r.note.is_none(), "{:?}", r.note);
    let times: Vec<_> = r.hits.iter().map(|h| h.entry.mtime_ms.unwrap()).collect();
    assert!(times.windows(2).all(|w| w[0] >= w[1]));
    let r2 = search_patiently(&index, &nodes, &q).await;
    assert_eq!(r2.hits, r.hits);
}

/// A tiny index with a node for every id in `ids`.
struct Mini {
    index: IndexStore,
    nodes: Vec<SearchNode>,
    _dir: tempfile::TempDir,
}

impl Mini {
    fn new(names: &[&str]) -> Mini {
        let dir = tempfile::tempdir().unwrap();
        let index = IndexStore::open(&dir.path().join("index.db")).unwrap();
        let nodes = names
            .iter()
            .map(|n| SearchNode {
                id: format!("id-{n}"),
                name: n.to_string(),
                online: true,
                roots: Vec::new(),
            })
            .collect();
        Mini {
            index,
            nodes,
            _dir: dir,
        }
    }

    /// `(node, path, size, mtime)`, all files.
    async fn files(&self, rows: Vec<(String, String, i64, i64)>) {
        self.index
            .write(move |c| {
                let tx = c.transaction()?;
                for (node, path, size, mtime) in &rows {
                    insert_row(
                        &tx,
                        &format!("id-{node}"),
                        path,
                        EntryKind::File,
                        *size,
                        Some(*mtime),
                    )?;
                }
                tx.commit()
            })
            .await
            .unwrap();
    }

    async fn run(&self, q: &SearchQuery, tuning: Tuning) -> SearchResponse {
        search_with(&self.index, &self.nodes, q, tuning)
            .await
            .unwrap()
    }

    /// Every way the engine can run `q`, which must all agree. Returns the
    /// default plan's answer.
    async fn all_ways(&self, q: &SearchQuery) -> SearchResponse {
        let first = self.run(q, patient(Tuning::default())).await;
        for t in all_tunings() {
            let t = patient(t);
            let r = self.run(q, t.clone()).await;
            assert_eq!(r.hits, first.hits, "{q:?} with {t:?}");
            assert_eq!(r.truncated, first.truncated, "{q:?} with {t:?}");
            assert_eq!(r.note, first.note, "{q:?} with {t:?}");
        }
        first
    }
}

/// Lets a search run as long as it needs: these tests are about what the
/// answer is, not how quickly it comes. The real limits (300 ms for a search,
/// 40 ms of scanning) are wall-clock time, which a debug build on a machine
/// busy with other tests can use up on a tiny index, and the answer is then
/// cut short (flagged, as it should be, but not the answer being tested).
/// Tests of running out of time use `row_limit` or a zero budget instead.
fn patient(mut t: Tuning) -> Tuning {
    t.scan_slice = Some(std::time::Duration::from_secs(60));
    t.scan_budget = Some(std::time::Duration::from_secs(60));
    t
}

/// The hub's default search, with all the time it needs.
async fn search_patiently(
    index: &IndexStore,
    nodes: &[SearchNode],
    q: &SearchQuery,
) -> SearchResponse {
    search_with(index, nodes, q, patient(Tuning::default()))
        .await
        .unwrap()
}

fn all_tunings() -> Vec<Tuning> {
    vec![
        Tuning {
            force_scan: true,
            ..Default::default()
        },
        Tuning {
            force_sorted: true,
            ..Default::default()
        },
        // The walk gives up at once, then the scan answers.
        Tuning {
            threshold: Some(1),
            ..Default::default()
        },
        Tuning {
            threshold: Some(40),
            ..Default::default()
        },
    ]
}

fn sq(q: &str) -> SearchQuery {
    SearchQuery {
        q: q.into(),
        ..Default::default()
    }
}

fn hit_names(r: &SearchResponse) -> Vec<&str> {
    r.hits.iter().map(|h| h.entry.name.as_str()).collect()
}

#[tokio::test]
async fn selective_filters_survive_a_common_term() {
    let m = Mini::new(&["big", "small"]);
    // 40,000 newer matches on one node, 5 older ones on another.
    let mut rows: Vec<(String, String, i64, i64)> = (0..40_000i64)
        .map(|i| {
            (
                "big".to_string(),
                format!("/b{}/alpha-{i}.txt", i % 50),
                1,
                1_000_000 + i,
            )
        })
        .collect();
    rows.extend((0..5i64).map(|k| ("small".to_string(), format!("/s/alpha-small-{k}.txt"), 1, k)));
    m.files(rows).await;
    let want: Vec<String> = (0..5)
        .rev()
        .map(|k| format!("alpha-small-{k}.txt"))
        .collect();
    for text in ["alpha", "al", "alp", "alpha-small"] {
        let mut q = sq(text);
        q.node = vec!["small".into()];
        let r = m.run(&q, patient(Tuning::default())).await;
        assert_eq!(hit_names(&r), want, "{text}");
        assert!(!r.truncated, "{text}");
        assert!(
            r.note.as_deref().is_none_or(|n| n.contains("start")),
            "{text}"
        );
    }
    // Other filters, same story: the rows that pass are old, the term is common.
    let mut q = sq("alpha");
    q.max_size = Some(0);
    assert!(m.run(&q, patient(Tuning::default())).await.hits.is_empty());
    let mut q = sq("alpha");
    q.modified_before = Some(10);
    let r = m.run(&q, patient(Tuning::default())).await;
    assert_eq!(hit_names(&r), want);
    assert!(!r.truncated);
}

#[tokio::test]
async fn a_rare_size_filter_over_a_common_term_finds_every_match() {
    let m = Mini::new(&["node-a"]);
    // 30,000 matches; the 60 big ones are the oldest.
    let rows: Vec<(String, String, i64, i64)> = (0..30_000i64)
        .map(|i| {
            (
                "node-a".to_string(),
                format!("/d{}/common-{i}.dat", i % 30),
                if i < 60 { 5_000_000 } else { 10 },
                i,
            )
        })
        .collect();
    m.files(rows).await;
    for text in ["common", "comm"] {
        let mut q = sq(text);
        q.min_size = Some(1_000_000);
        q.limit = Some(100);
        let r = m.all_ways(&q).await;
        assert_eq!(r.hits.len(), 60, "{text}");
        assert!(!r.truncated, "{text}");
        assert!(r.note.is_none(), "{text}: {:?}", r.note);
        assert!(r.hits.iter().all(|h| h.entry.size >= 1_000_000));
        assert_eq!(r.hits[0].entry.name, "common-59.dat");
    }
    // A folder of the same words (path matches) behaves the same.
    let mut q = sq("d7 common");
    q.min_size = Some(1_000_000);
    let r = m.all_ways(&q).await;
    assert_eq!(hit_names(&r), ["common-37.dat", "common-7.dat"]);
    assert_eq!(kinds(&r), [MatchKind::Path, MatchKind::Path]);
    assert!(!r.truncated);
}

#[tokio::test]
async fn a_common_term_walks_newest_first_and_stays_correct() {
    // Enough rows that the default tuning walks for the common term.
    let dir = tempfile::tempdir().unwrap();
    let index = IndexStore::open(&dir.path().join("index.db")).unwrap();
    let nodes = vec![SearchNode {
        id: "n".into(),
        name: "node-a".into(),
        online: true,
        roots: Vec::new(),
    }];
    index
        .write(|c| {
            let tx = c.transaction()?;
            for i in 0..6000i64 {
                let name = if i % 50 == 0 { "rare" } else { "common" };
                insert_row(
                    &tx,
                    "n",
                    &format!("/dir{}/{name}-{i}.txt", i % 40),
                    EntryKind::File,
                    i,
                    Some(i),
                )?;
            }
            tx.commit()
        })
        .await
        .unwrap();
    let q = SearchQuery {
        q: "common".into(),
        limit: Some(5),
        ..Default::default()
    };
    let r = search_patiently(&index, &nodes, &q).await;
    let names: Vec<_> = r.hits.iter().map(|h| h.entry.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "common-5999.txt",
            "common-5998.txt",
            "common-5997.txt",
            "common-5996.txt",
            "common-5995.txt"
        ]
    );
    assert!(r.truncated);
    // A filter that leaves few candidates (sorted plan) and one that leaves
    // many (falls back to the walk) give the same newest hits.
    for min_size in [5990, 3000] {
        let q = SearchQuery {
            q: "common".into(),
            min_size: Some(min_size),
            limit: Some(5),
            ..Default::default()
        };
        let r = search_patiently(&index, &nodes, &q).await;
        let names: Vec<_> = r.hits.iter().map(|h| h.entry.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "common-5999.txt",
                "common-5998.txt",
                "common-5997.txt",
                "common-5996.txt",
                "common-5995.txt"
            ],
            "min_size {min_size}"
        );
        assert!(r.truncated);
    }
    let q = SearchQuery {
        q: "rare".into(),
        limit: Some(3),
        ..Default::default()
    };
    let r = search_patiently(&index, &nodes, &q).await;
    let names: Vec<_> = r.hits.iter().map(|h| h.entry.name.as_str()).collect();
    assert_eq!(names, ["rare-5950.txt", "rare-5900.txt", "rare-5850.txt"]);
    // Path-only: every file is under a "dir7" folder.
    let q = SearchQuery {
        q: "dir7 txt".into(),
        limit: Some(2),
        ..Default::default()
    };
    let r = search_patiently(&index, &nodes, &q).await;
    let names: Vec<_> = r.hits.iter().map(|h| h.entry.name.as_str()).collect();
    assert_eq!(names, ["common-5967.txt", "common-5927.txt"]);
    assert!(r.truncated);
}

#[tokio::test]
async fn running_out_of_time_says_so_and_never_hides_it() {
    let m = Mini::new(&["node-a"]);
    // 2,000 old matches under 1,000 newer rows that don't match.
    let rows: Vec<(String, String, i64, i64)> = (0..3000i64)
        .map(|i| {
            let name = if i < 2000 { "needle" } else { "hay" };
            (
                "node-a".to_string(),
                format!("/d{}/{name}-{i}.txt", i % 10),
                if i % 7 == 0 { 9_000_000 } else { 1 },
                i,
            )
        })
        .collect();
    m.files(rows).await;
    let mut q = sq("needle");
    q.limit = Some(10);
    // Reading stops after 100 rows of the walk: nothing found yet.
    let stop_early = Tuning {
        force_scan: true,
        row_limit: Some(100),
        ..Default::default()
    };
    let r = m.run(&q, stop_early.clone()).await;
    assert!(r.hits.is_empty());
    assert!(r.truncated, "an incomplete answer is flagged");
    assert!(r.note.as_deref().unwrap().contains("ran out of time"));
    // The same for a scan that is cut short: what it read is returned.
    let cut_scan = Tuning {
        threshold: Some(1),
        row_limit: Some(500),
        ..Default::default()
    };
    let r = m.run(&q, patient(cut_scan)).await;
    assert!(r.truncated);
    // A full page of real matches, the newest of which may be missing.
    assert_eq!(r.hits.len(), 10);
    assert!(r.note.as_deref().unwrap().contains("newest may be missing"));
    assert!(r.hits.iter().all(|h| h.entry.name.starts_with("needle-")));
    // No time for scanning after the walk gave up: flagged, not silent.
    let no_scan = Tuning {
        threshold: Some(300),
        scan_slice: Some(std::time::Duration::ZERO),
        ..Default::default()
    };
    let r = m.run(&q, no_scan).await;
    assert!(r.hits.is_empty() && r.truncated);
    assert!(r.note.as_deref().unwrap().contains("ran out of time"));
    // No time at all.
    let none = Tuning {
        scan_budget: Some(std::time::Duration::ZERO),
        ..Default::default()
    };
    let r = m.run(&q, none.clone()).await;
    assert!(r.hits.is_empty() && r.truncated && r.note.is_some());
    // Fewer hits than the limit, but the search stopped early: still flagged.
    let mut q = sq("needle");
    q.min_size = Some(9_000_000);
    q.limit = Some(200);
    let r = m.run(&q, stop_early).await;
    assert!(r.hits.len() < 200 && r.truncated);
    // A filter-only query for something rare gives up the same way.
    let q = SearchQuery {
        min_size: Some(5_000_000_000),
        ..Default::default()
    };
    let r = m
        .run(
            &q,
            Tuning {
                row_limit: Some(50),
                ..Default::default()
            },
        )
        .await;
    assert!(r.hits.is_empty() && r.truncated);
    assert!(r.note.as_deref().unwrap().contains("ran out of time"));
    // The connections are fine afterwards, and unconstrained it is exact.
    let mut q = sq("needle");
    q.min_size = Some(9_000_000);
    q.limit = Some(200);
    let r = m.run(&q, patient(Tuning::default())).await;
    // 286 old matches have a big size; one page of 200 comes back.
    assert_eq!(r.hits.len(), 200);
    assert!(r.truncated);
    assert!(r.note.is_none());
}

/// Every reader of an index, taken and held until [`HeldReaders::release`]
/// (or a drop, if the test fails first).
struct HeldReaders {
    release: Vec<std::sync::mpsc::Sender<()>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl HeldReaders {
    /// Returns once every reader is taken.
    async fn take(index: &IndexStore) -> HeldReaders {
        let (held_tx, mut held_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut release = Vec::new();
        let mut tasks = Vec::new();
        for _ in 0..READERS {
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            release.push(tx);
            let (index, held) = (index.clone(), held_tx.clone());
            tasks.push(tokio::spawn(async move {
                index
                    .read(move |_| {
                        let _ = held.send(());
                        // Until the sender is dropped.
                        let _ = rx.recv();
                        Ok(())
                    })
                    .await
                    .unwrap();
            }));
        }
        for _ in 0..READERS {
            held_rx.recv().await.unwrap();
        }
        HeldReaders { release, tasks }
    }

    async fn release(self) {
        drop(self.release);
        for t in self.tasks {
            t.await.unwrap();
        }
    }
}

#[tokio::test]
async fn the_deadline_starts_when_the_search_has_a_reader() {
    let m = Mini::new(&["node-a"]);
    m.files(
        (0..50i64)
            .map(|i| ("node-a".to_string(), format!("/d/needle-{i}.txt"), 1, i))
            .collect(),
    )
    .await;
    // Every reader is busy for longer than the search's whole budget. The
    // budget is generous for 50 rows, so only the wait could use it up.
    let budget = std::time::Duration::from_secs(2);
    let held = HeldReaders::take(&m.index).await;
    let search = {
        let (index, nodes) = (m.index.clone(), m.nodes.clone());
        tokio::spawn(async move {
            let mut tuning = patient(Tuning::default());
            tuning.scan_budget = Some(budget);
            search_with(&index, &nodes, &sq("needle"), tuning).await
        })
    };
    tokio::time::sleep(budget + budget / 4).await;
    assert!(!search.is_finished(), "the search waits for a reader");
    held.release().await;
    // It still had all of its budget once it got one.
    let r = search.await.unwrap().unwrap();
    assert_eq!(r.hits.len(), 50);
    assert!(r.note.is_none(), "{:?}", r.note);
    assert!(!r.truncated);
}

#[tokio::test]
async fn searches_of_one_index_do_not_wait_for_another() {
    let (a, b) = (Mini::new(&["node-a"]), Mini::new(&["node-a"]));
    let rows = || file_rows(&[("/d/needle.txt", 1)]);
    a.files(rows()).await;
    b.files(rows()).await;
    // Every place for searches of `a` goes to a search waiting for a reader.
    let held = HeldReaders::take(&a.index).await;
    let waiting: Vec<_> = (0..MAX_CONCURRENT_SEARCHES)
        .map(|_| {
            let (index, nodes) = (a.index.clone(), a.nodes.clone());
            tokio::spawn(async move {
                search_with(&index, &nodes, &sq("needle"), patient(Tuning::default())).await
            })
        })
        .collect();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    // `b` has places of its own.
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        b.run(&sq("needle"), patient(Tuning::default())),
    )
    .await
    .expect("a search of one index waited for another index's searches");
    assert_eq!(r.hits.len(), 1);
    held.release().await;
    for w in waiting {
        assert_eq!(w.await.unwrap().unwrap().hits.len(), 1);
    }
}

/// An index of `rows` plain rows (no trigram index) that a filter-only query
/// has to walk entirely when nothing matches.
async fn big_plain_index(rows: i64) -> Mini {
    let m = Mini::new(&["node-a"]);
    m.index
        .write(move |c| {
            c.execute_batch("DROP TRIGGER entries_ai")?;
            c.execute("INSERT INTO index_nodes(node_id) VALUES ('id-node-a')", [])?;
            c.execute(
                "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < ?1) \
                 INSERT INTO entries(nkey, parent, name, ext, kind, category, size, mtime, flags) \
                 SELECT 1, '/d' || (i % 100), 'file-' || i || '.txt', 'txt', 0, 0, 1, i, 0 FROM s",
                [rows],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    m
}

/// Searches that are dropped (the palette aborts a request on the next
/// keystroke) give their place and connection back instead of finishing the
/// walk. Nothing here depends on timing: a probe holds both searches right
/// where they have taken their place, the test drops them, and only then lets
/// them read. They must notice that nobody is waiting, read nothing and
/// leave, so the next search gets its place. (Interrupting a statement that
/// is already running is tested in `index::search`.)
#[tokio::test]
async fn a_dropped_search_stops_and_frees_its_place() {
    let m = big_plain_index(300_000).await;
    let q = SearchQuery {
        min_size: Some(1_000_000_000),
        ..Default::default()
    };
    let probe = SearchProbe::default();
    probe.hold();
    let tuning = Tuning {
        scan_budget: Some(std::time::Duration::from_secs(600)),
        probe: Some(probe.clone()),
        ..Default::default()
    };
    // Two searches (all the places) are started and then dropped.
    let jobs: Vec<_> = (0..MAX_CONCURRENT_SEARCHES)
        .map(|_| {
            let (index, nodes, q, tuning) =
                (m.index.clone(), m.nodes.clone(), q.clone(), tuning.clone());
            tokio::spawn(async move { search_with(&index, &nodes, &q, tuning).await })
        })
        .collect();
    wait_until("both searches to hold their places", || {
        probe.entered() == MAX_CONCURRENT_SEARCHES
    })
    .await;
    for j in &jobs {
        j.abort();
    }
    for j in jobs {
        assert!(j.await.unwrap_err().is_cancelled());
    }
    probe.release();
    wait_until("both searches to end", || {
        probe.ended() == MAX_CONCURRENT_SEARCHES
    })
    .await;
    assert_eq!(
        probe.stopped(),
        MAX_CONCURRENT_SEARCHES,
        "the dropped searches saw that nobody was waiting"
    );
    // Their places are free: the next search is served.
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        m.run(&sq("file-77"), patient(Tuning::default())),
    )
    .await
    .expect("the next search got a place");
    assert!(!r.hits.is_empty());
}

/// Polls `cond` until it holds (up to a minute), without assuming how long
/// that takes.
async fn wait_until(what: &str, cond: impl Fn() -> bool) {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !cond() {
        assert!(
            std::time::Instant::now() < end,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

// --- Accents, folding and short terms -------------------------------------------------------

fn file_rows(paths: &[(&str, i64)]) -> Vec<(String, String, i64, i64)> {
    paths
        .iter()
        .map(|(p, t)| ("node-a".to_string(), p.to_string(), 1, *t))
        .collect()
}

#[tokio::test]
async fn decomposed_accents_match_like_precomposed_ones() {
    let m = Mini::new(&["node-a"]);
    m.files(file_rows(&[
        ("/cv/re\u{301}sume\u{301}.pdf", 10), // macOS: e + combining acute
        ("/cv/résumé-final.txt", 20),
        ("/cv/resume-old.txt", 30),
        ("/cv/ÉCLAIR.txt", 40),
        ("/cv/Eclair.md", 50),
        ("/cv/cafe\u{301}.txt", 60),
        ("/Mu\u{308}nchen/notes.txt", 70),
    ]))
    .await;
    let all_resume = [
        "resume-old.txt",
        "résumé-final.txt",
        "re\u{301}sume\u{301}.pdf",
    ];
    // However the query and the name spell the accents.
    for text in [
        "resume",
        "RESUME",
        "résumé",
        "re\u{301}sume\u{301}",
        "re\u{301}sume",
    ] {
        let r = m.all_ways(&sq(text)).await;
        assert_eq!(hit_names(&r), all_resume, "{text}");
        assert!(
            r.hits.iter().all(|h| h.matched == MatchKind::Prefix),
            "{text}"
        );
    }
    let r = m.all_ways(&sq("e\u{301}clair")).await;
    assert_eq!(hit_names(&r), ["Eclair.md", "ÉCLAIR.txt"]);
    let r = m.all_ways(&sq("eclair.txt")).await;
    assert_eq!(hit_names(&r), ["ÉCLAIR.txt"]);
    assert_eq!(kinds(&r), [MatchKind::Exact]);
    let r = m.all_ways(&sq("café")).await;
    assert_eq!(hit_names(&r), ["cafe\u{301}.txt"]);
    // A folder with a decomposed name is found by the files inside it.
    let r = m.all_ways(&sq("munchen notes")).await;
    assert_eq!(plain(&r), ["/Mu\u{308}nchen/notes.txt"]);
    assert_eq!(kinds(&r), [MatchKind::Path]);
    let r = m.all_ways(&sq("Mu\u{308}nchen")).await;
    assert_eq!(plain(&r), ["/Mu\u{308}nchen/notes.txt"]);
}

#[tokio::test]
async fn classes_do_not_depend_on_the_plan() {
    let m = Mini::new(&["node-a"]);
    m.files(file_rows(&[
        ("/f/Crème brûlée.txt", 10),
        ("/f/Crème", 20),
        ("/f/creme.txt", 30),
        ("/f/Élan.txt", 40),
        ("/f/e\u{301}lan vital.md", 50),
        ("/f/elan", 60),
        ("/f/Éa", 70),
        ("/f/straße.txt", 80),
        ("/f/Ångström.txt", 90),
        ("/f/пРиВет.txt", 100),
    ]))
    .await;
    // The same class in every plan.
    let r = m.all_ways(&sq("creme")).await;
    assert_eq!(hit_names(&r), ["Crème", "creme.txt", "Crème brûlée.txt"]);
    assert_eq!(
        kinds(&r),
        [MatchKind::Exact, MatchKind::Prefix, MatchKind::Prefix]
    );
    let r = m.all_ways(&sq("crème brûlée")).await;
    assert_eq!(hit_names(&r), ["Crème brûlée.txt"]);
    assert_eq!(kinds(&r), [MatchKind::Prefix]);
    let r = m.all_ways(&sq("rûlée")).await;
    assert_eq!(kinds(&r), [MatchKind::Substring]);
    // One and two characters: the first letter in any spelling.
    for text in ["e", "É", "é", "el", "éla", "ELAN"] {
        let r = m.all_ways(&sq(text)).await;
        let names = hit_names(&r);
        assert!(names.contains(&"Élan.txt"), "{text}: {names:?}");
        assert!(names.contains(&"e\u{301}lan vital.md"), "{text}: {names:?}");
        assert!(r.hits.iter().all(|h| h.matched != MatchKind::Substring));
    }
    let r = m.all_ways(&sq("elan")).await;
    assert_eq!(hit_names(&r)[0], "elan");
    assert_eq!(r.hits[0].matched, MatchKind::Exact);
    // `éa` is a whole name that folds to the two-letter query.
    let r = m.all_ways(&sq("ea")).await;
    assert_eq!(hit_names(&r), ["Éa"]);
    assert_eq!(kinds(&r), [MatchKind::Exact]);
    // Other scripts only change case.
    let r = m.all_ways(&sq("ПРИВЕТ")).await;
    assert_eq!(hit_names(&r), ["пРиВет.txt"]);
    let r = m.all_ways(&sq("angstrom")).await;
    assert_eq!(hit_names(&r), ["Ångström.txt"]);
    // Letters that don't decompose are different letters.
    assert!(m.all_ways(&sq("strasse")).await.hits.is_empty());
    assert_eq!(hit_names(&m.all_ways(&sq("straße")).await), ["straße.txt"]);
}

#[tokio::test]
async fn short_terms_are_judged_after_folding() {
    let m = Mini::new(&["node-a"]);
    m.files(file_rows(&[
        ("/f/abe\u{301}.txt", 10),
        ("/f/ab.txt", 20),
        ("/docs/a/b.txt", 30),
        ("/docs/reports/q1.txt", 40),
    ]))
    .await;
    // "ab" + a mark the trigram index drops is a two-letter term: it matches
    // name starts and says so, instead of finding nothing.
    let r = m.all_ways(&sq("ab\u{301}")).await;
    assert_eq!(hit_names(&r), ["ab.txt", "abe\u{301}.txt"]);
    assert!(r.note.as_deref().unwrap().contains("start of a name"));
    // Three letters with a mark that is kept are a trigram term.
    let r = m.all_ways(&sq("abe\u{301}")).await;
    assert_eq!(hit_names(&r), ["abe\u{301}.txt"]);
    assert!(r.note.is_none());
    // Slash terms need 3 characters in a part; the note says that, not
    // "short searches only match the start of a name".
    let r = m.all_ways(&sq("a/b")).await;
    assert!(r.hits.is_empty());
    let note = r.note.unwrap();
    assert!(
        note.contains("3 characters") && !note.contains("start of a name"),
        "{note}"
    );
    let r = m.all_ways(&sq("docs/rep")).await;
    assert_eq!(plain(&r), ["/docs/reports/q1.txt"]);
    assert!(r.note.is_none());
    // A short slash term beside a long one is checked on the candidates.
    let r = m.all_ways(&sq("a/b docs")).await;
    assert_eq!(plain(&r), ["/docs/a/b.txt"]);
    assert!(r.note.is_none());
}

/// The Rust-side fold never claims two characters are the same when the
/// trigram index keeps them apart: every name the Rust checks accept is one
/// the index offers as a candidate. Checked against the bundled SQLite for
/// the Basic Multilingual Plane.
#[test]
fn fold_agrees_with_the_trigram_tokenizer() {
    let c = rusqlite::Connection::open_in_memory().unwrap();
    c.execute_batch(
        "CREATE VIRTUAL TABLE f USING fts5(name, tokenize = 'trigram remove_diacritics 1');",
    )
    .unwrap();
    let mut chars = Vec::new();
    {
        let mut ins = c
            .prepare("INSERT INTO f(rowid, name) VALUES (?1, ?2)")
            .unwrap();
        c.execute_batch("BEGIN").unwrap();
        for cp in 0x80u32..=0xFFFF {
            if let Some(ch) = char::from_u32(cp) {
                ins.execute(params![cp, format!("xyz{ch}xyz")]).unwrap();
                chars.push((cp, ch));
            }
        }
        c.execute_batch("COMMIT").unwrap();
    }
    let mut probe = c
        .prepare("SELECT rowid FROM f WHERE f MATCH ?1 AND rowid = ?2")
        .unwrap();
    let mut bad = Vec::new();
    for (cp, ch) in chars {
        let folded = fold(&format!("xyz{ch}xyz"));
        let hit = probe
            .query_row(params![format!("\"{folded}\""), cp], |r| r.get::<_, i64>(0))
            .is_ok();
        if !hit {
            bad.push(format!("U+{cp:04X} -> {folded:?}"));
        }
    }
    assert!(
        bad.is_empty(),
        "fold is coarser than the index for: {bad:?}"
    );
    // And the cases that matter: accents, marks, the usual suspects.
    for (name, query) in [
        ("e\u{301}", "e"),
        ("é", "e"),
        ("É", "e"),
        ("ǅ", "ǆ"),
        ("ẞ", "ß"),
        ("Σ", "σ"),
    ] {
        assert_eq!(fold(name), fold(query), "{name} vs {query}");
    }
}

#[tokio::test]
async fn the_endpoint_folds_accents_and_explains_short_slash_queries() {
    let env = Env::new(&["node-a"], &[]).await;
    env.file("node-a", "/cv/re\u{301}sume\u{301}.pdf", 1, 10)
        .await;
    env.file("node-a", "/docs/a/b.txt", 1, 20).await;
    let r = env.q("résumé").await;
    assert_eq!(plain(&r), ["/cv/re\u{301}sume\u{301}.pdf"]);
    assert_eq!(kinds(&r), [MatchKind::Prefix]);
    assert_eq!(plain(&env.q("RESUME").await), plain(&r));
    let r = env.q("a/b").await;
    assert!(r.hits.is_empty());
    let note = r.note.unwrap();
    assert!(note.contains("3 characters") && !note.contains("start of a name"));
    // Only combining marks is nothing to search for.
    assert_eq!(env.bad(&[("q", "\u{301}")]).await, "invalid_request");
    // Selective filters give the same answer as no filters, restricted.
    let r = env.search(&[("q", "txt"), ("max_size", "0")]).await;
    assert!(r.hits.is_empty() && !r.truncated);
}

// --- exclude_hidden --------------------------------------------------------------------------

impl Env {
    /// A file whose index row carries the hidden flag (as the agent sets it
    /// for system-hidden files).
    async fn hidden_file(&self, node: &str, path: &str, mtime: i64) {
        let (id, path) = (self.ids[node].clone(), path.to_string());
        self.hub
            .hub
            .state()
            .index
            .write(move |c| {
                insert_row(c, &id, &path, EntryKind::File, 1, Some(mtime))?;
                c.execute(
                    "UPDATE entries SET flags = flags | 2 WHERE name = ?1 AND parent = ?2",
                    params![split_path(&path).1, split_path(&path).0],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }
}

async fn hidden_env() -> Env {
    let env = Env::new(&["node-a"], &["node-b"]).await;
    let (a, b) = ("node-a", "node-b");
    env.file(a, "/docs/report.txt", 1, 100).await;
    env.file(a, "/docs/.report.swp", 1, 110).await; // dotfile
    env.hidden_file(a, "/docs/report-flagged.txt", 120).await; // hidden flag
    env.dir(a, "/.cache", 130).await; // dot folder
    env.file(a, "/.cache/report-cached.txt", 1, 140).await; // inside it
    env.file(a, "/.cache/deep/report-deeper.txt", 1, 150).await; // deeper
    env.file(a, "/work/.git/report-in-git.txt", 1, 160).await; // nested dot folder
    env.file(a, "/work/report.dotted.txt", 1, 170).await; // a dot, but not leading
    env.file(a, "/C:/Users/alice/report-win.txt", 1, 180).await; // Windows-style path
    env.file(a, "/C:/Users/alice/.report-win-hidden", 1, 190)
        .await;
    env.file(b, "/docs/.report-offline.txt", 1, 200).await;
    env.file(b, "/docs/report-offline.txt", 1, 210).await;
    env
}

#[tokio::test]
async fn exclude_hidden_leaves_out_dotfiles_flagged_entries_and_dot_folders() {
    let env = hidden_env().await;
    let visible = [
        "node-b:/docs/report-offline.txt",
        "node-a:/C:/Users/alice/report-win.txt",
        "node-a:/work/report.dotted.txt",
        "node-a:/docs/report.txt",
    ];
    let r = env
        .search(&[("q", "report"), ("exclude_hidden", "true")])
        .await;
    assert_eq!(paths(&r), visible);

    // Without the flag (or with it false) everything matches.
    for params in [
        &[("q", "report")][..],
        &[("q", "report"), ("exclude_hidden", "false")][..],
    ] {
        let r = env.search(params).await;
        assert_eq!(r.hits.len(), 11, "{params:?}: {:?}", paths(&r));
    }

    // A query for a dotfile finds it only without the flag.
    assert_eq!(env.q(".report").await.hits.len(), 3);
    let r = env
        .search(&[("q", ".report"), ("exclude_hidden", "true")])
        .await;
    assert!(r.hits.is_empty(), "{:?}", paths(&r));

    // Short terms (no trigram index) and a path-only match.
    let r = env.search(&[("q", "re"), ("exclude_hidden", "true")]).await;
    assert_eq!(paths(&r), visible, "a short term is a prefix match");
    assert_eq!(env.q("re").await.hits.len(), 8);
    let r = env
        .search(&[("q", "cache"), ("exclude_hidden", "true")])
        .await;
    assert!(r.hits.is_empty(), "{:?}", paths(&r));
    assert_eq!(env.q("cache").await.hits.len(), 3);

    // A filter-only query (newest first) skips them too.
    let r = env
        .search(&[("kind", "folder"), ("exclude_hidden", "true")])
        .await;
    assert!(r.hits.is_empty());
    let r = env
        .search(&[("modified_after", "0"), ("exclude_hidden", "true")])
        .await;
    assert_eq!(r.hits.len(), 4, "{:?}", paths(&r));
}

#[tokio::test]
async fn exclude_hidden_applies_before_the_limit() {
    let env = Env::new(&["node-a"], &[]).await;
    let n = "node-a";
    // The newest ten matches are hidden; the visible ones are older.
    for i in 0..10 {
        env.file(n, &format!("/.hid/report-{i}.txt"), 1, 1_000 + i)
            .await;
    }
    for i in 0..3 {
        env.file(n, &format!("/docs/report-v{i}.txt"), 1, 10 + i)
            .await;
    }
    let r = env
        .search(&[("q", "report"), ("exclude_hidden", "true"), ("limit", "3")])
        .await;
    assert_eq!(r.hits.len(), 3, "{:?}", paths(&r));
    assert!(!r.truncated);
    assert!(r.hits.iter().all(|h| h.entry.path.starts_with("/docs/")));
    // The same limit without the flag fills up with the hidden ones.
    let r = env.search(&[("q", "report"), ("limit", "3")]).await;
    assert!(r.hits.iter().all(|h| h.entry.path.starts_with("/.hid/")));
    assert!(r.truncated);
}

#[tokio::test]
async fn exclude_hidden_gives_the_same_answer_on_every_plan() {
    let env = hidden_env().await;
    let nodes: Vec<SearchNode> = [("node-a", true), ("node-b", false)]
        .iter()
        .map(|(n, online)| SearchNode {
            id: env.ids[*n].clone(),
            name: n.to_string(),
            online: *online,
            roots: Vec::new(),
        })
        .collect();
    let index = env.hub.hub.state().index.clone();
    let mut tunings = all_tunings();
    tunings.push(Tuning::default());
    for q in ["report", "rep", "re", "docs", "report-win", "work"] {
        let on = SearchQuery {
            q: q.into(),
            exclude_hidden: Some(true),
            limit: Some(50),
            ..Default::default()
        };
        let off = SearchQuery {
            exclude_hidden: None,
            ..on.clone()
        };
        for t in &tunings {
            let all = search_with(&index, &nodes, &off, patient(t.clone()))
                .await
                .unwrap();
            let got = search_with(&index, &nodes, &on, patient(t.clone()))
                .await
                .unwrap();
            let expect: Vec<_> = all
                .hits
                .iter()
                .filter(|h| {
                    let p = &h.entry.path;
                    !h.entry.hidden && !p.split('/').any(|s| s.starts_with('.'))
                })
                .map(|h| (h.node.clone(), h.entry.path.clone()))
                .collect();
            let got: Vec<_> = got
                .hits
                .iter()
                .map(|h| (h.node.clone(), h.entry.path.clone()))
                .collect();
            assert_eq!(got, expect, "query {q:?}");
        }
    }
}

#[tokio::test]
async fn exclude_hidden_only_counts_dot_folders_below_the_index_root() {
    // An index rooted inside a dot folder (a dev checkout, a container
    // volume) still finds its files; dot folders below the root still hide.
    let env = Env::new(&["node-a"], &[]).await;
    let n = "node-a";
    env.file(n, "/srv/.data/docs/report.txt", 1, 100).await;
    env.file(n, "/srv/.data/.cache/report-cached.txt", 1, 110)
        .await;
    env.file(n, "/srv/.data/report-top.txt", 1, 120).await;
    env.file(n, "/srv/.data2/report-other.txt", 1, 130).await;
    env.file(n, "/elsewhere/.x/report-x.txt", 1, 140).await;
    let index = env.hub.hub.state().index.clone();
    let nodes = vec![SearchNode {
        id: env.ids[n].clone(),
        name: n.to_string(),
        online: true,
        roots: vec!["/".into(), "/srv/.data".into(), "/srv/.da'ta".into()],
    }];
    let mut tunings = all_tunings();
    tunings.push(Tuning::default());
    for (q, extra) in [("report", None), ("", Some(0i64))] {
        let query = SearchQuery {
            q: q.into(),
            modified_after: extra,
            exclude_hidden: Some(true),
            limit: Some(50),
            ..Default::default()
        };
        for t in &tunings {
            let r = search_with(&index, &nodes, &query, patient(t.clone()))
                .await
                .unwrap();
            let mut got: Vec<_> = r.hits.iter().map(|h| h.entry.path.clone()).collect();
            got.sort();
            assert_eq!(
                got,
                ["/srv/.data/docs/report.txt", "/srv/.data/report-top.txt"],
                "query {q:?}"
            );
        }
    }
}
