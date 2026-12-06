//! Previews end to end with a real agent: capabilities, thumbnails and the
//! cache, converted images (HEIC, RAW, TIFF, PSD), BMP thumbnails, EXIF
//! orientation and the info endpoint.
//!
//! Tests that need libvips or ImageMagick skip (with a note on stderr) when
//! the hub doesn't find them, unless `KEEPNET_REQUIRE_TOOLS=1`, which makes a
//! missing tool a failure. `scripts/check-previews.sh` runs them in the
//! container image that has every tool, with that variable set.

mod common;

use common::{Hub, error_code, join_within, within};
use keepnet_agent::JoinOptions;
use keepnet_proto::api::{
    CreateJoinTokenRequest, JoinTokenResponse, ListResponse, NodeList, PreviewCapabilities,
    PreviewFeature, PreviewInfo, PreviewKind,
};
use keepnet_proto::routes;
use reqwest::{Method, Response};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

// --- harness -----------------------------------------------------------------

struct Agent {
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Agent {
    async fn stop(self) {
        self.shutdown.cancel();
        join_within(30, "the agent to stop", self.task).await;
    }
}

async fn enroll_and_run(hub: &Hub, cookie: &str, name: &str, dir: &Path) -> Agent {
    let token: JoinTokenResponse = hub
        .create_token(
            cookie,
            &CreateJoinTokenRequest {
                node_name: Some(name.into()),
                reenroll_node_id: None,
            },
        )
        .await
        .json()
        .await
        .unwrap();
    let config = dir.join(format!("{name}.toml"));
    within(
        30,
        "the agent to join",
        keepnet_agent::join(
            &hub.base,
            &token.token,
            &config,
            JoinOptions {
                allow_insecure_http: true,
                ca_cert: None,
            },
        ),
    )
    .await
    .expect("agent joins");
    // These tests don't use the index: keep the agent from walking this
    // machine's disk.
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("\n[index]\nenabled = false\n");
    std::fs::write(&config, text).unwrap();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let shutdown = shutdown.clone();
        async move { keepnet_agent::run(&config, shutdown).await }
    });
    Agent { shutdown, task }
}

async fn wait_online(hub: &Hub, cookie: &str, name: &str, online: bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let list: NodeList = hub.get(routes::NODES, cookie).await.json().await.unwrap();
        if list
            .nodes
            .iter()
            .any(|n| n.name == name && n.online == online)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{name} never became online={online}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/previews/images")
        .join(name)
}

struct Env {
    hub: Hub,
    cookie: String,
    agent: Agent,
    /// The folder the agent serves, as a wire path.
    files: String,
    _work: tempfile::TempDir,
}

fn require_tools() -> bool {
    std::env::var("KEEPNET_REQUIRE_TOOLS").as_deref() == Ok("1")
}

/// Starts a hub (with `tweak` applied to its config) and an agent serving a
/// folder that `populate` fills.
async fn env_with(
    tweak: impl FnOnce(&mut keepnet_hub::Config),
    populate: impl FnOnce(&Path),
) -> Env {
    let hub = Hub::start_with(|c| {
        c.previews.worker_exe = Some(env!("CARGO_BIN_EXE_keepnet-hub").into());
        tweak(c);
    })
    .await;
    let cookie = hub.setup_owner().await;
    let work = tempfile::tempdir().unwrap();
    let files = work.path().join("files");
    std::fs::create_dir_all(&files).unwrap();
    populate(&files);
    let agent = enroll_and_run(&hub, &cookie, "node-a", work.path()).await;
    wait_online(&hub, &cookie, "node-a", true).await;
    Env {
        hub,
        cookie,
        agent,
        files: files.to_str().unwrap().to_string(),
        _work: work,
    }
}

fn copy_fixtures(dir: &Path, names: &[&str]) {
    for n in names {
        std::fs::copy(fixture(n), dir.join(n)).unwrap_or_else(|e| panic!("fixture {n}: {e}"));
    }
}

const ALL_IMAGES: &[&str] = &[
    "photo.jpg",
    "orient6.jpg",
    "sample.png",
    "anim.gif",
    "sample.webp",
    "sample.avif",
    "sample.heic",
    "sample.tif",
    "orient6.tif",
    "wide4200.tif",
    "sample.psd",
    "sample.dng",
    "broken.heic",
    "not-an-image.jpg",
];

/// Real BMPs (24-bit, 8-bit palette, 32-bit, and a wide one), and files
/// named `.bmp` that are something else.
const BMP_FIXTURES: &[&str] = &[
    "sample24.bmp",
    "sample8.bmp",
    "sample32.bmp",
    "wide640.bmp",
    "svg-as.bmp",
    "png-as.bmp",
];

fn enc(path: &str) -> String {
    keepnet_proto::path::segments(path)
        .map(|s| {
            percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
        })
        .collect::<Vec<_>>()
        .join("/")
}

impl Env {
    fn thumb_url(&self, name: &str, v: Option<&str>) -> String {
        self.derived_url("thumb", name, v)
    }

    fn image_url(&self, name: &str, v: Option<&str>) -> String {
        self.derived_url("preview/image", name, v)
    }

    fn derived_url(&self, what: &str, name: &str, v: Option<&str>) -> String {
        let mut url = format!(
            "/api/v1/nodes/node-a/{what}/{}",
            enc(&format!("{}/{name}", self.files))
        );
        if let Some(v) = v {
            url.push_str(&format!("?v={v}"));
        }
        url
    }

    async fn get(&self, url: &str) -> Response {
        self.hub.get(url, &self.cookie).await
    }

    /// `<size>-<mtime_ms>` for each file, as the listing reports it.
    async fn versions(&self) -> std::collections::HashMap<String, String> {
        let list: ListResponse = self
            .hub
            .req(Method::GET, "/api/v1/nodes/node-a/list", Some(&self.cookie))
            .query(&[("path", self.files.as_str())])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        list.entries
            .into_iter()
            .map(|e| {
                let v = format!("{}-{}", e.size, e.mtime_ms.unwrap_or(-1));
                (e.name, v)
            })
            .collect()
    }

    async fn capabilities(&self) -> PreviewCapabilities {
        let resp = self.get(routes::PREVIEW_CAPABILITIES).await;
        assert_eq!(resp.status(), 200);
        resp.json().await.unwrap()
    }

    async fn info(&self, name: &str) -> PreviewInfo {
        let resp = self
            .hub
            .req(
                Method::GET,
                "/api/v1/nodes/node-a/preview/info",
                Some(&self.cookie),
            )
            .query(&[("path", format!("{}/{name}", self.files))])
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "info for {name}");
        resp.json().await.unwrap()
    }

    /// True when every feature is enabled; otherwise skips (or, with
    /// `KEEPNET_REQUIRE_TOOLS=1`, fails the test).
    async fn has(&self, features: &[PreviewFeature]) -> bool {
        let caps = self.capabilities().await;
        let missing: Vec<String> = features
            .iter()
            .filter(|f| !caps.enabled.contains(f))
            .map(|f| {
                let why = caps
                    .disabled
                    .iter()
                    .find(|d| d.feature == *f)
                    .map_or("", |d| d.reason.as_str());
                format!("{f:?} ({why})")
            })
            .collect();
        if missing.is_empty() {
            return true;
        }
        assert!(
            !require_tools(),
            "KEEPNET_REQUIRE_TOOLS=1 but these previews are off: {}",
            missing.join("; ")
        );
        eprintln!("skipping: preview tools missing: {}", missing.join("; "));
        false
    }

    async fn finish(self) {
        self.agent.stop().await;
        self.hub.shutdown().await;
    }
}

// --- image parsing -------------------------------------------------------------

fn le24(b: &[u8]) -> u32 {
    u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16
}

/// Width and height of a WebP file.
fn webp_size(b: &[u8]) -> (u32, u32) {
    assert!(b.len() > 30, "too short for a WebP: {} bytes", b.len());
    assert_eq!(&b[0..4], b"RIFF");
    assert_eq!(&b[8..12], b"WEBP");
    match &b[12..16] {
        b"VP8 " => (
            u32::from(u16::from_le_bytes([b[26], b[27]]) & 0x3fff),
            u32::from(u16::from_le_bytes([b[28], b[29]]) & 0x3fff),
        ),
        b"VP8L" => {
            assert_eq!(b[20], 0x2f);
            let bits = u32::from_le_bytes([b[21], b[22], b[23], b[24]]);
            ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
        }
        b"VP8X" => (1 + le24(&b[24..27]), 1 + le24(&b[27..30])),
        other => panic!("unknown WebP chunk {other:?}"),
    }
}

fn webp_animated(b: &[u8]) -> bool {
    &b[12..16] == b"VP8X" && b[20] & 0x02 != 0
}

async fn webp(resp: Response) -> (Vec<u8>, (u32, u32)) {
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-type"], "image/webp");
    let bytes = resp.bytes().await.unwrap().to_vec();
    let size = webp_size(&bytes);
    (bytes, size)
}

fn header<'a>(resp: &'a Response, name: &str) -> &'a str {
    resp.headers()
        .get(name)
        .unwrap_or_else(|| panic!("no {name} header"))
        .to_str()
        .unwrap()
}

const IMMUTABLE: &str = "private, max-age=31536000, immutable";

// --- tests ---------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capabilities_lists_the_tools_in_order() {
    let env = env_with(|_| {}, |_| {}).await;
    let caps = env.capabilities().await;
    let names: Vec<_> = caps.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "ffmpeg",
            "ffprobe",
            "vips",
            "magick",
            "pdfium",
            "libreoffice"
        ]
    );
    assert_eq!(caps.thumbnail_px, 320);
    assert_eq!(caps.text_chunk_bytes, 512 * 1024);
    assert_eq!(caps.text_edit_max_bytes, 2 * 1024 * 1024);
    // Every feature is either on or off, never both, and off means a reason.
    for f in &caps.enabled {
        assert!(!caps.disabled.iter().any(|d| d.feature == *f));
    }
    assert!(caps.disabled.iter().all(|d| !d.reason.is_empty()));
    assert_eq!(caps.enabled.len() + caps.disabled.len(), 9);
    // Thumbnail extensions follow the enabled features.
    let ext = |e: &str| caps.thumbnail_extensions.iter().any(|x| x == e);
    assert_eq!(
        ext("jpg"),
        caps.enabled.contains(&PreviewFeature::ImageThumbnails)
    );
    assert_eq!(ext("heic"), caps.enabled.contains(&PreviewFeature::Heic));
    assert_eq!(ext("dng"), caps.enabled.contains(&PreviewFeature::Raw));
    assert_eq!(ext("psd"), caps.enabled.contains(&PreviewFeature::Psd));
    assert_eq!(ext("tif"), caps.enabled.contains(&PreviewFeature::Tiff));
    assert_eq!(
        ext("pdf"),
        caps.enabled.contains(&PreviewFeature::PdfThumbnails)
    );
    assert!(!ext("svg") && !ext("ico") && !ext("txt") && !ext("docx"));
    // BMP thumbnails come from ImageMagick (libvips can't read BMP) and are
    // listed only when it's here.
    let magick = caps.tools.iter().any(|t| t.name == "magick" && t.available);
    assert_eq!(ext("bmp"), magick, "bmp needs ImageMagick");

    // The endpoint needs a session.
    let anon = env
        .hub
        .req(Method::GET, routes::PREVIEW_CAPABILITIES, None)
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), 401);
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capabilities_with_the_image_tools_present() {
    let env = env_with(|_| {}, |_| {}).await;
    if !env
        .has(&[
            PreviewFeature::ImageThumbnails,
            PreviewFeature::Heic,
            PreviewFeature::Tiff,
            PreviewFeature::Raw,
            PreviewFeature::Psd,
        ])
        .await
    {
        return env.finish().await;
    }
    let caps = env.capabilities().await;
    for name in ["vips", "magick"] {
        let t = caps.tools.iter().find(|t| t.name == name).unwrap();
        assert!(t.available, "{name}");
        assert!(
            t.version.as_deref().is_some_and(|v| !v.is_empty()),
            "{name} version"
        );
    }
    let ext = |e: &str| caps.thumbnail_extensions.iter().any(|x| x == e);
    for e in [
        "jpg", "png", "gif", "webp", "avif", "heic", "tif", "cr2", "dng", "psd", "bmp",
    ] {
        assert!(ext(e), "{e}");
    }
    assert!(!ext("svg") && !ext("ico"));
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_tools_turn_features_off_with_reasons() {
    let env = env_with(
        |c| {
            let p = &mut c.previews;
            p.vips = "/nonexistent/keepnet-vips".into();
            p.magick = "/nonexistent/keepnet-magick".into();
            p.ffmpeg = "/nonexistent/keepnet-ffmpeg".into();
            p.ffprobe = "/nonexistent/keepnet-ffprobe".into();
            p.soffice = "/nonexistent/keepnet-soffice".into();
            p.pdfium_lib = Some("/nonexistent/libpdfium.so".into());
        },
        |dir| {
            copy_fixtures(dir, ALL_IMAGES);
            copy_fixtures(dir, BMP_FIXTURES);
        },
    )
    .await;
    let caps = env.capabilities().await;
    assert!(caps.enabled.is_empty(), "{:?}", caps.enabled);
    assert_eq!(caps.disabled.len(), 9);
    assert!(caps.thumbnail_extensions.is_empty());
    assert!(caps.tools.iter().all(|t| !t.available));
    assert!(caps.tools.iter().all(|t| t.detail.is_some()));
    let reason = |f: PreviewFeature| {
        caps.disabled
            .iter()
            .find(|d| d.feature == f)
            .unwrap()
            .reason
            .clone()
    };
    assert!(reason(PreviewFeature::Heic).contains("libheif"));
    assert!(reason(PreviewFeature::Office).contains("LibreOffice"));

    // Thumbnails and conversions say so instead of failing.
    let v = env.versions().await;
    let resp = env
        .get(&env.thumb_url("photo.jpg", Some(&v["photo.jpg"])))
        .await;
    assert_eq!(error_code(resp).await, (501, "unsupported".into()));
    // BMP thumbnails need ImageMagick: without it they say so too.
    let resp = env
        .get(&env.thumb_url("sample24.bmp", Some(&v["sample24.bmp"])))
        .await;
    let (status, message) = error_message(resp).await;
    assert_eq!(status, 501);
    assert!(message.contains("ImageMagick"), "{message}");
    let info = env.info("sample24.bmp").await;
    assert_eq!(info.kind, PreviewKind::Image);
    assert!(!info.thumbnail);
    let resp = env
        .get(&env.image_url("sample.heic", Some(&v["sample.heic"])))
        .await;
    let status = resp.status().as_u16();
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(status, 501);
    assert_eq!(
        body["error"]["message"],
        reason(PreviewFeature::Heic).as_str()
    );

    // Info reports the same, and no thumbnail.
    let info = env.info("sample.heic").await;
    assert_eq!(info.kind, PreviewKind::ConvertedImage);
    assert_eq!(
        info.unavailable.as_deref(),
        Some(reason(PreviewFeature::Heic).as_str())
    );
    assert!(!info.thumbnail);
    let info = env.info("photo.jpg").await;
    assert_eq!(info.kind, PreviewKind::Image);
    assert!(info.unavailable.is_none(), "the browser shows JPEGs itself");
    assert!(!info.thumbnail);
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn thumbnails_are_cached_and_served_while_the_node_is_offline() {
    let env = env_with(|_| {}, |dir| copy_fixtures(dir, ALL_IMAGES)).await;
    if !env
        .has(&[PreviewFeature::ImageThumbnails, PreviewFeature::Heic])
        .await
    {
        return env.finish().await;
    }
    let v = env.versions().await;
    let state = env.hub.hub.state().clone();

    // A miss makes the thumbnail: 1200x600 shrinks to 320x160.
    let url = env.thumb_url("photo.jpg", Some(&v["photo.jpg"]));
    let resp = env.get(&url).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(header(&resp, "cache-control"), IMMUTABLE);
    assert_eq!(header(&resp, "x-content-type-options"), "nosniff");
    assert_eq!(
        header(&resp, "content-security-policy"),
        "sandbox; default-src 'none'"
    );
    let etag = header(&resp, "etag").to_string();
    let (first, size) = webp(resp).await;
    assert_eq!(size, (320, 160));
    assert!(first.len() < 20_000);
    assert_eq!(state.previews.cache.stats().await.1, 1);

    // A hit is the same bytes, and a conditional request is a 304.
    let (again, _) = webp(env.get(&url).await).await;
    assert_eq!(again, first);
    let resp = env
        .hub
        .req(Method::GET, &url, Some(&env.cookie))
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 304);
    assert_eq!(state.previews.cache.stats().await.1, 1);

    // Without `v`, or with a version that isn't the file's, the file is
    // stat'ed and the answer is revalidated rather than immutable.
    for wrong in [None, Some("1-1")] {
        let resp = env.get(&env.thumb_url("photo.jpg", wrong)).await;
        assert_eq!(resp.status(), 200, "{wrong:?}");
        assert_eq!(
            header(&resp, "cache-control"),
            "private, no-cache",
            "{wrong:?}"
        );
        assert_eq!(resp.bytes().await.unwrap().to_vec(), first, "{wrong:?}");
    }
    assert_eq!(state.previews.cache.stats().await.1, 1, "same entry");

    // Failures are remembered too.
    for broken in ["broken.heic", "not-an-image.jpg"] {
        let resp = env.get(&env.thumb_url(broken, Some(&v[broken]))).await;
        assert_eq!(error_code(resp).await, (500, "io".into()), "{broken}");
    }

    // Take the node offline: the cached thumbnail is still served from `v`,
    // and so are remembered failures; anything else needs the agent.
    env.agent.shutdown.cancel();
    wait_online(&env.hub, &env.cookie, "node-a", false).await;
    let resp = env.get(&url).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(header(&resp, "cache-control"), IMMUTABLE);
    assert_eq!(resp.bytes().await.unwrap().to_vec(), first);
    for broken in ["broken.heic", "not-an-image.jpg"] {
        let resp = env.get(&env.thumb_url(broken, Some(&v[broken]))).await;
        assert_eq!(
            error_code(resp).await,
            (500, "io".into()),
            "{broken} offline"
        );
    }
    let resp = env
        .get(&env.thumb_url("sample.png", Some(&v["sample.png"])))
        .await;
    assert_eq!(error_code(resp).await, (503, "node_offline".into()));
    let resp = env.get(&env.thumb_url("photo.jpg", None)).await;
    assert_eq!(error_code(resp).await, (503, "node_offline".into()));

    let _ = tokio::time::timeout(Duration::from_secs(5), env.agent.task).await;
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_share_one_thumbnail() {
    let env = env_with(|_| {}, |dir| copy_fixtures(dir, ALL_IMAGES)).await;
    if !env.has(&[PreviewFeature::ImageThumbnails]).await {
        return env.finish().await;
    }
    let v = env.versions().await;
    let state = env.hub.hub.state().clone();
    let before = state.previews.cache.stats().await.1;
    let url = env.thumb_url("sample.png", Some(&v["sample.png"]));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let (http, base, cookie, url) = (
            env.hub.http.clone(),
            env.hub.base.clone(),
            env.cookie.clone(),
            url.clone(),
        );
        handles.push(tokio::spawn(async move {
            http.get(format!("{base}{url}"))
                .header(routes::CSRF_HEADER, routes::CSRF_HEADER_VALUE)
                .header("cookie", cookie)
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap()
                .to_vec()
        }));
    }
    let mut bodies = Vec::new();
    for h in handles {
        bodies.push(h.await.unwrap());
    }
    assert!(bodies.windows(2).all(|w| w[0] == w[1]));
    assert_eq!(webp_size(&bodies[0]), (240, 120));
    assert_eq!(state.previews.cache.stats().await.1, before + 1);
    assert_eq!(state.previews.flights.in_flight(), 0);
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exif_orientation_is_honored_in_thumbnails() {
    let env = env_with(|_| {}, |dir| copy_fixtures(dir, ALL_IMAGES)).await;
    if !env
        .has(&[PreviewFeature::ImageThumbnails, PreviewFeature::Tiff])
        .await
    {
        return env.finish().await;
    }
    let v = env.versions().await;
    // The pictures are wider than tall; orientation 6 turns them upright.
    for (name, expect) in [
        ("photo.jpg", (320, 160)),
        ("orient6.jpg", (160, 320)),
        ("sample.tif", (240, 120)),
        ("orient6.tif", (120, 240)),
    ] {
        let (_, size) = webp(env.get(&env.thumb_url(name, Some(&v[name]))).await).await;
        assert_eq!(size, expect, "{name}");
    }
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn thumbnails_of_every_image_format() {
    let env = env_with(|_| {}, |dir| copy_fixtures(dir, ALL_IMAGES)).await;
    if !env
        .has(&[
            PreviewFeature::ImageThumbnails,
            PreviewFeature::Heic,
            PreviewFeature::Tiff,
            PreviewFeature::Raw,
            PreviewFeature::Psd,
        ])
        .await
    {
        return env.finish().await;
    }
    let v = env.versions().await;
    for (name, expect) in [
        ("sample.png", (240, 120)),
        ("anim.gif", (240, 120)),
        ("sample.webp", (240, 120)),
        ("sample.avif", (240, 120)),
        ("sample.heic", (240, 120)),
        ("sample.dng", (96, 64)),
        ("sample.psd", (120, 60)),
        // 4200x100 shrinks so the longest edge is 320.
        ("wide4200.tif", (320, 8)),
    ] {
        let (bytes, size) = webp(env.get(&env.thumb_url(name, Some(&v[name]))).await).await;
        assert_eq!(size, expect, "{name}");
        assert!(!webp_animated(&bytes), "{name} is a still image");
    }
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heic_raw_tiff_and_psd_convert_to_webp() {
    let env = env_with(|_| {}, |dir| copy_fixtures(dir, ALL_IMAGES)).await;
    if !env
        .has(&[
            PreviewFeature::Heic,
            PreviewFeature::Tiff,
            PreviewFeature::Raw,
            PreviewFeature::Psd,
        ])
        .await
    {
        return env.finish().await;
    }
    let v = env.versions().await;
    let state = env.hub.hub.state().clone();
    for (name, expect) in [
        ("sample.heic", (240, 120)),
        ("sample.dng", (96, 64)),
        ("sample.tif", (240, 120)),
        // Orientation 6: the converted image is upright.
        ("orient6.tif", (120, 240)),
        ("sample.psd", (120, 60)),
        // Longer than the cap: scaled to 4096 on the long edge.
        ("wide4200.tif", (4096, 98)),
    ] {
        let resp = env.get(&env.image_url(name, Some(&v[name]))).await;
        assert_eq!(resp.status(), 200, "{name}");
        assert_eq!(header(&resp, "cache-control"), IMMUTABLE, "{name}");
        assert_eq!(header(&resp, "x-content-type-options"), "nosniff");
        let (_, (w, h)) = webp(resp).await;
        assert_eq!(w, expect.0, "{name} width");
        assert!(
            h.abs_diff(expect.1) <= 1,
            "{name} height {h} vs {}",
            expect.1
        );
    }
    // Converted images are cached separately from thumbnails.
    assert_eq!(state.previews.cache.stats().await.1, 6);
    let _ = webp(
        env.get(&env.thumb_url("sample.heic", Some(&v["sample.heic"])))
            .await,
    )
    .await;
    assert_eq!(state.previews.cache.stats().await.1, 7);

    // Only formats the browser can't show are converted.
    let resp = env
        .get(&env.image_url("photo.jpg", Some(&v["photo.jpg"])))
        .await;
    assert_eq!(error_code(resp).await, (400, "invalid_request".into()));
    let resp = env
        .get(&env.image_url("broken.heic", Some(&v["broken.heic"])))
        .await;
    assert_eq!(error_code(resp).await, (500, "io".into()));
    env.finish().await;
}

/// True when ImageMagick here can make BMP thumbnails; otherwise skips (or,
/// with `KEEPNET_REQUIRE_TOOLS=1`, fails the test).
async fn has_bmp(env: &Env) -> bool {
    let caps = env.capabilities().await;
    if caps.thumbnail_extensions.iter().any(|e| e == "bmp") {
        return true;
    }
    assert!(
        !require_tools(),
        "KEEPNET_REQUIRE_TOOLS=1 but BMP thumbnails are off (ImageMagick missing or without BMP)"
    );
    eprintln!("skipping: ImageMagick with BMP support is missing");
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bmp_thumbnails_come_from_imagemagick() {
    let env = env_with(
        |_| {},
        |dir| {
            copy_fixtures(dir, BMP_FIXTURES);
            std::fs::write(dir.join("icon.ico"), b"\0\0\x01\0\0\0").unwrap();
            std::fs::write(
                dir.join("logo.svg"),
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"20\" height=\"10\"/>",
            )
            .unwrap();
        },
    )
    .await;
    if !has_bmp(&env).await {
        return env.finish().await;
    }
    let v = env.versions().await;
    // 24-bit, palette and 32-bit BMPs keep their aspect; the wide one is
    // shrunk to 320 on its long edge, the others are never enlarged.
    for (name, expect) in [
        ("sample24.bmp", (120, 60)),
        ("sample8.bmp", (120, 60)),
        ("sample32.bmp", (120, 60)),
        ("wide640.bmp", (320, 20)),
    ] {
        let info = env.info(name).await;
        assert_eq!(info.kind, PreviewKind::Image, "{name}");
        assert!(info.thumbnail, "{name} has a thumbnail");
        assert!(info.unavailable.is_none(), "{name}");
        let resp = env.get(&env.thumb_url(name, Some(&v[name]))).await;
        assert_eq!(header(&resp, "cache-control"), IMMUTABLE, "{name}");
        let (bytes, size) = webp(resp).await;
        assert_eq!(size, expect, "{name}");
        assert!(!webp_animated(&bytes), "{name} is a still image");
    }

    // ICO and SVG still have no thumbnail, and SVG is never rasterized.
    for name in ["icon.ico", "logo.svg"] {
        let info = env.info(name).await;
        assert_eq!(info.kind, PreviewKind::Image, "{name}");
        assert!(!info.thumbnail, "{name}");
        let resp = env.get(&env.thumb_url(name, None)).await;
        assert_eq!(
            error_code(resp).await,
            (501, "unsupported".into()),
            "{name}"
        );
    }
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_misnamed_bmp_fails_as_a_file_problem() {
    let env = env_with(|_| {}, |dir| copy_fixtures(dir, BMP_FIXTURES)).await;
    if !has_bmp(&env).await {
        return env.finish().await;
    }
    let v = env.versions().await;
    let state = env.hub.hub.state().clone();
    let before = state.previews.cache.stats().await.1;
    // SVG text and a PNG with a `.bmp` name: ImageMagick is told to read a
    // BMP and nothing else, so neither is rendered or decoded by another
    // coder (the PNG would thumbnail fine if it were).
    for name in ["svg-as.bmp", "png-as.bmp"] {
        let resp = env.get(&env.thumb_url(name, Some(&v[name]))).await;
        assert_eq!(
            error_message(resp).await,
            (500, "couldn't make a preview of this file".into()),
            "{name}"
        );
    }
    // The file is the problem, so the failures are remembered.
    assert_eq!(state.previews.cache.stats().await.1, before + 2);
    env.agent.shutdown.cancel();
    wait_online(&env.hub, &env.cookie, "node-a", false).await;
    for name in ["svg-as.bmp", "png-as.bmp"] {
        let resp = env.get(&env.thumb_url(name, Some(&v[name]))).await;
        assert_eq!(error_code(resp).await, (500, "io".into()), "{name} offline");
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), env.agent.task).await;
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsupported_requests() {
    let env = env_with(
        |_| {},
        |dir| {
            std::fs::write(dir.join("notes.txt"), "hello\n").unwrap();
            std::fs::create_dir_all(dir.join("folder.jpg")).unwrap();
        },
    )
    .await;
    let missing = |name: &str| env.thumb_url(name, None);
    // No thumbnail exists for text, whatever tools are installed.
    let resp = env.get(&missing("notes.txt")).await;
    assert_eq!(error_code(resp).await, (501, "unsupported".into()));
    let resp = env.get(&env.image_url("notes.txt", None)).await;
    assert_eq!(error_code(resp).await, (400, "invalid_request".into()));
    // Unknown node, path and a folder named like an image.
    let resp = env
        .hub
        .get("/api/v1/nodes/nope/thumb/a.png", &env.cookie)
        .await;
    assert_eq!(error_code(resp).await, (404, "node_not_found".into()));
    if env.has(&[PreviewFeature::ImageThumbnails]).await {
        let resp = env.get(&missing("gone.jpg")).await;
        assert_eq!(error_code(resp).await, (404, "not_found".into()));
        let resp = env.get(&missing("folder.jpg")).await;
        assert_eq!(error_code(resp).await, (400, "is_a_directory".into()));
    }
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn info_for_each_kind() {
    let env = env_with(
        |_| {},
        |dir| {
            copy_fixtures(
                dir,
                &[
                    "photo.jpg",
                    "sample.heic",
                    "sample.dng",
                    "sample.psd",
                    "sample.tif",
                ],
            );
            let w = |name: &str, data: &[u8]| std::fs::write(dir.join(name), data).unwrap();
            w("clip.mp4", b"not really a video");
            w("clip.mkv", b"not really a video");
            w("song.mp3", b"not really audio");
            w("doc.pdf", b"%PDF-1.4\n");
            w("report.docx", b"PK");
            w("notes.md", b"# title\n");
            w("main.rs", b"fn main() {}\n");
            w("Makefile", b"all:\n\ttrue\n");
            w("README", b"hello\n");
            w(
                "weird.xyz",
                "plain text with an unusual extension \u{e9}\n".as_bytes(),
            );
            w("blob", &[0u8, 1, 2, 3, 0, 0, 255, 254]);
            w("empty.xyz", b"");
            w("archive.zip", b"PK\x03\x04");
            std::fs::create_dir_all(dir.join("docs")).unwrap();
        },
    )
    .await;
    let caps = env.capabilities().await;
    let on = |f| caps.enabled.contains(&f);

    let info = env.info("photo.jpg").await;
    assert_eq!(info.kind, PreviewKind::Image);
    assert_eq!(info.node, "node-a");
    assert_eq!(info.entry.name, "photo.jpg");
    assert_eq!(info.thumbnail, on(PreviewFeature::ImageThumbnails));
    assert!(info.unavailable.is_none() && info.media.is_none());

    for (name, feature) in [
        ("sample.heic", PreviewFeature::Heic),
        ("sample.dng", PreviewFeature::Raw),
        ("sample.psd", PreviewFeature::Psd),
        ("sample.tif", PreviewFeature::Tiff),
    ] {
        let info = env.info(name).await;
        assert_eq!(info.kind, PreviewKind::ConvertedImage, "{name}");
        assert_eq!(info.thumbnail, on(feature), "{name}");
        assert_eq!(info.unavailable.is_none(), on(feature), "{name}");
        if let Some(msg) = &info.unavailable {
            let reason = &caps
                .disabled
                .iter()
                .find(|d| d.feature == feature)
                .unwrap()
                .reason;
            assert_eq!(msg, reason);
        }
    }

    // Video and audio always carry media details, probed or guessed.
    let info = env.info("clip.mp4").await;
    assert_eq!(info.kind, PreviewKind::Video);
    assert_eq!(info.thumbnail, on(PreviewFeature::VideoThumbnails));
    let media = info.media.expect("media for video");
    assert!(
        media.direct_play,
        "mp4 is guessed playable when probing says nothing"
    );
    let info = env.info("clip.mkv").await;
    assert_eq!(info.kind, PreviewKind::Video);
    assert!(!info.media.expect("media").direct_play);
    let info = env.info("song.mp3").await;
    assert_eq!(info.kind, PreviewKind::Audio);
    assert!(info.media.is_some());

    let info = env.info("doc.pdf").await;
    assert_eq!(info.kind, PreviewKind::Pdf);
    assert_eq!(info.thumbnail, on(PreviewFeature::PdfThumbnails));
    assert!(info.unavailable.is_none());
    let info = env.info("report.docx").await;
    assert_eq!(info.kind, PreviewKind::Office);
    assert!(!info.thumbnail);
    assert_eq!(info.unavailable.is_none(), on(PreviewFeature::Office));

    for (name, kind) in [
        ("notes.md", PreviewKind::Markdown),
        ("main.rs", PreviewKind::Text),
        ("Makefile", PreviewKind::Text),
        ("README", PreviewKind::Text),
        // Unknown names are sniffed.
        ("weird.xyz", PreviewKind::Text),
        ("blob", PreviewKind::None),
        ("empty.xyz", PreviewKind::None),
        ("archive.zip", PreviewKind::None),
        ("docs", PreviewKind::None),
    ] {
        let info = env.info(name).await;
        assert_eq!(info.kind, kind, "{name}");
        assert!(
            !info.thumbnail && info.unavailable.is_none() && info.media.is_none(),
            "{name}"
        );
    }

    // Bad requests.
    let resp = env
        .hub
        .req(
            Method::GET,
            "/api/v1/nodes/node-a/preview/info",
            Some(&env.cookie),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (400, "invalid_request".into()));
    let resp = env
        .hub
        .req(
            Method::GET,
            "/api/v1/nodes/node-a/preview/info",
            Some(&env.cookie),
        )
        .query(&[("path", format!("{}/missing.txt", env.files))])
        .send()
        .await
        .unwrap();
    assert_eq!(error_code(resp).await, (404, "not_found".into()));
    env.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_images_are_refused_and_remembered() {
    let env = env_with(
        |c| c.previews.max_input_mb = 0,
        |dir| copy_fixtures(dir, ALL_IMAGES),
    )
    .await;
    if !env
        .has(&[PreviewFeature::ImageThumbnails, PreviewFeature::Heic])
        .await
    {
        return env.finish().await;
    }
    let v = env.versions().await;
    let resp = env
        .get(&env.thumb_url("photo.jpg", Some(&v["photo.jpg"])))
        .await;
    let status = resp.status().as_u16();
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(status, 501);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("too large")
    );
    let info = env.info("sample.heic").await;
    assert!(
        info.unavailable
            .as_deref()
            .is_some_and(|m| m.contains("too large"))
    );
    assert!(!info.thumbnail);
    // Remembered: still the same answer with the node offline.
    env.agent.shutdown.cancel();
    wait_online(&env.hub, &env.cookie, "node-a", false).await;
    let resp = env
        .get(&env.thumb_url("photo.jpg", Some(&v["photo.jpg"])))
        .await;
    assert_eq!(error_code(resp).await, (501, "unsupported".into()));
    let _ = tokio::time::timeout(Duration::from_secs(5), env.agent.task).await;
    env.hub.shutdown().await;
}

/// A stand-in for `vips` that needs no libvips: it reports a version, kills
/// itself (like the OOM killer would) on a file that says `KILLME`, and exits
/// with status 1 on any other file.
fn fake_vips(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("vips");
    let script = "#!/bin/sh\n\
        case \"$1\" in\n\
          --version) echo vips-8.17.0; exit 0;;\n\
          -l) exit 0;;\n\
        esac\n\
        if grep -q KILLME \"$2\"; then kill -9 $$; fi\n\
        echo 'not an image' >&2\n\
        exit 1\n";
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

async fn error_message(resp: Response) -> (u16, String) {
    let status = resp.status().as_u16();
    let body: serde_json::Value = resp.json().await.unwrap();
    (
        status,
        body["error"]["message"].as_str().unwrap_or("").to_string(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_failures_of_the_file_itself_are_remembered() {
    let tools = tempfile::tempdir().unwrap();
    let vips = fake_vips(tools.path());
    let env = env_with(
        |c| c.previews.vips = vips.to_str().unwrap().into(),
        |dir| {
            std::fs::write(dir.join("killed.jpg"), "KILLME").unwrap();
            std::fs::write(dir.join("broken.jpg"), "garbage").unwrap();
        },
    )
    .await;
    assert!(
        env.capabilities()
            .await
            .enabled
            .contains(&PreviewFeature::ImageThumbnails),
        "the stand-in vips should be found"
    );
    let v = env.versions().await;
    let state = env.hub.hub.state().clone();

    // A tool that exits with an error blames the file; one that was killed
    // by a signal (out of memory, say) might succeed next time.
    let resp = env
        .get(&env.thumb_url("broken.jpg", Some(&v["broken.jpg"])))
        .await;
    assert_eq!(
        error_message(resp).await,
        (500, "couldn't make a preview of this file".into())
    );
    let resp = env
        .get(&env.thumb_url("killed.jpg", Some(&v["killed.jpg"])))
        .await;
    let (status, message) = error_message(resp).await;
    assert_eq!(status, 500);
    assert!(message.contains("interrupted"), "{message}");
    assert_eq!(
        state.previews.cache.stats().await.1,
        1,
        "only the failure of the file itself is remembered"
    );

    // Offline, the remembered failure is still answered; the other needs the
    // agent again (it is retried, not remembered).
    env.agent.shutdown.cancel();
    wait_online(&env.hub, &env.cookie, "node-a", false).await;
    let resp = env
        .get(&env.thumb_url("broken.jpg", Some(&v["broken.jpg"])))
        .await;
    assert_eq!(error_code(resp).await, (500, "io".into()));
    let resp = env
        .get(&env.thumb_url("killed.jpg", Some(&v["killed.jpg"])))
        .await;
    assert_eq!(error_code(resp).await, (503, "node_offline".into()));
    let _ = tokio::time::timeout(Duration::from_secs(5), env.agent.task).await;
    env.hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fetching_a_source_does_not_need_a_thumbnail_slot() {
    let tools = tempfile::tempdir().unwrap();
    let vips = fake_vips(tools.path());
    let env = env_with(
        |c| c.previews.vips = vips.to_str().unwrap().into(),
        |dir| std::fs::write(dir.join("broken.jpg"), "garbage").unwrap(),
    )
    .await;
    assert!(
        env.capabilities()
            .await
            .enabled
            .contains(&PreviewFeature::ImageThumbnails)
    );
    let v = env.versions().await;
    let state = env.hub.hub.state().clone();

    {
        // Every thumbnail slot is busy...
        let slots = state.previews.thumb_slots.clone();
        let all = slots.available_permits() as u32;
        let busy = slots.acquire_many_owned(all).await.unwrap();
        let url = env.thumb_url("broken.jpg", Some(&v["broken.jpg"]));
        let request = env.get(&url);
        tokio::pin!(request);
        let scratch = state.previews.cache.scratch_dir().to_path_buf();
        let fetched = async {
            loop {
                let copied = std::fs::read_dir(&scratch)
                    .unwrap()
                    .flatten()
                    .any(|e| e.file_name().to_string_lossy().starts_with("src-"));
                if copied {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        // ...yet the source is downloaded, and only the tool run waits.
        tokio::select! {
            _ = &mut request => panic!("a thumbnail was made without a free slot"),
            r = tokio::time::timeout(Duration::from_secs(10), fetched) => {
                r.expect("the source should be fetched while the slots are busy");
            }
        }
        drop(busy);
        assert_eq!(error_code(request.await).await, (500, "io".into()));
    }
    env.finish().await;
}
