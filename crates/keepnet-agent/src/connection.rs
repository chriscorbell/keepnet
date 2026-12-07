//! The control connection: dial the hub, handshake, serve requests, and
//! reconnect with backoff when it drops.

use crate::config::AgentConfig;
use crate::dispatch::{self, Ctx, Out};
use crate::index::Indexer;
use crate::inflight::Inflight;
use crate::ops;
use crate::status::{ConnState, StatusReporter};
use crate::tls;
use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use keepnet_proto::agent::CAP_INDEX;
use keepnet_proto::agent::hash::CAP_HASH;
use keepnet_proto::agent::partials::CAP_PARTIALS;
use keepnet_proto::agent::write::CAP_FS_WRITE;
use keepnet_proto::agent::{
    AgentEvent, AgentMessage, CAP_DETAILS, CAP_FS_READ, CLOSE_INCOMPATIBLE, CLOSE_REPLACED,
    CLOSE_REVOKED, Hello, HubMessage, IDLE_TIMEOUT_SECS, Welcome,
};
use keepnet_proto::{ErrorBody, ErrorCode, PROTOCOL_VERSION};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{Connector, connect_async_tls_with_config};
use tokio_util::sync::CancellationToken;

/// Time constants of the connection loop. The defaults are the protocol's;
/// tests shorten them.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct Timings {
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// A connection that stayed up this long resets the backoff.
    pub stable_after: Duration,
    /// Retry interval after the hub rejects the credential.
    pub rejected_retry: Duration,
    pub connect_timeout: Duration,
    pub handshake_timeout: Duration,
    /// Silence from the hub for this long means the connection is dead.
    pub idle_timeout: Duration,
    pub volumes_interval: Duration,
    /// How long an upload or receive partial must sit untouched before a
    /// sweep may remove it (see `ops::write::partials`).
    pub partial_grace: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
            stable_after: Duration::from_secs(30),
            rejected_retry: Duration::from_secs(5 * 60),
            connect_timeout: Duration::from_secs(15),
            handshake_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(IDLE_TIMEOUT_SECS),
            volumes_interval: Duration::from_secs(60),
            partial_grace: ops::write::partials::GRACE,
        }
    }
}

/// Exponential backoff with jitter: `min`, doubling up to `max`, each delay
/// spread by +-20 %.
#[derive(Debug, Clone)]
pub struct Backoff {
    min: Duration,
    max: Duration,
    next: Duration,
}

impl Backoff {
    pub fn new(min: Duration, max: Duration) -> Self {
        Self {
            min,
            max,
            next: min,
        }
    }

    /// The delay to wait now, then advances the schedule. `jitter` is a
    /// uniform sample from `0.0..=1.0`: 0.5 gives the exact base delay.
    pub fn next_delay(&mut self, jitter: f64) -> Duration {
        let base = self.next;
        self.next = (self.next * 2).min(self.max);
        base.mul_f64(0.8 + 0.4 * jitter.clamp(0.0, 1.0))
    }

    /// Starts over at the minimum delay.
    pub fn reset(&mut self) {
        self.next = self.min;
    }
}

/// How a session ended.
#[derive(Debug)]
enum End {
    /// The caller asked to stop.
    Shutdown,
    /// The hub refused the credential (HTTP 401/403, close 4001, revoked).
    Rejected,
    /// The hub can't talk to this agent's protocol version (close 4002).
    Incompatible,
    /// Another connection for this node replaced this one (close 4003).
    Replaced,
    /// The connection closed or went silent.
    Closed(String),
    /// Something failed.
    Failed(anyhow::Error),
}

struct Outcome {
    end: End,
    /// How long the connection was established, if the handshake finished.
    up_for: Option<Duration>,
}

/// Runs the agent until `shutdown` is cancelled. See [`crate::run`].
#[doc(hidden)]
pub async fn run_with_timings(
    config_path: &Path,
    shutdown: CancellationToken,
    timings: Timings,
) -> Result<()> {
    // The first read must succeed: a missing or broken config is a setup
    // problem, not something to retry forever.
    let mut config = AgentConfig::load(config_path)?;
    // One indexer per agent process: it keeps its journal and watches across
    // reconnects. It stops when this function returns.
    let index_stop = shutdown.child_token();
    let _index_guard = index_stop.clone().drop_guard();
    let indexer = Indexer::spawn(config_path, config.index.clone(), index_stop);
    // `agent-status.json` for `doctor` and `healthcheck`; the guard writes its
    // final "stopped" state however this function returns.
    let reporter = StatusReporter::spawn(
        config_path,
        &config.hub_url,
        indexer.clone(),
        shutdown.child_token(),
    );
    let _reporter_stop = reporter.finish_on_drop();
    // Every partial file the agent makes is journaled next to the config; the
    // ones a previous process left behind (scratch copies nobody can resume)
    // are removed now, in the background.
    let partials = Arc::new(ops::write::partials::PartialJournal::open(
        &ops::write::partials::journal_path(config_path),
        timings.partial_grace,
    ));
    // Held items are given back before the agent connects, so no request is
    // served while one of the user's items is still hidden under a partial
    // name.
    sweep_inherited_partials(&partials, &config).await;
    // Set while a places build runs on the blocking pool. It outlives each
    // connection, so a build stuck on a dead share isn't joined by another one
    // every time the agent reconnects.
    let places_building = Arc::new(AtomicBool::new(false));
    let mut backoff = Backoff::new(timings.backoff_min, timings.backoff_max);
    let mut first = true;
    loop {
        if shutdown.is_cancelled() {
            return Ok(());
        }
        if !first {
            // Re-read every time: running `join` again (re-enroll) takes
            // effect without a restart.
            match AgentConfig::load(config_path) {
                Ok(c) => config = c,
                Err(e) => {
                    reporter.set(ConnState::Disconnected, Some(format!("{e:#}")));
                    let delay = backoff.next_delay(jitter());
                    tracing::error!(
                        "{e:#}; trying again in {:.0}s",
                        delay.as_secs_f64().max(1.0)
                    );
                    if sleep_or_shutdown(delay, &shutdown).await {
                        return Ok(());
                    }
                    continue;
                }
            }
        }
        first = false;

        reporter.set_hub_url(&config.hub_url);
        let outcome = run_session(
            &config,
            &shutdown,
            &timings,
            &indexer,
            &reporter,
            &partials,
            &places_building,
        )
        .await;
        if outcome.up_for.is_some_and(|d| d >= timings.stable_after) {
            backoff.reset();
        }
        let delay = match outcome.end {
            End::Shutdown => return Ok(()),
            End::Rejected => {
                reporter.set(
                    ConnState::Rejected,
                    Some("the hub rejected the credential".into()),
                );
                tracing::error!(
                    "credential rejected; re-enroll with keepnet-agent join (retrying every {} minutes)",
                    timings.rejected_retry.as_secs() / 60
                );
                backoff.reset();
                timings.rejected_retry
            }
            End::Incompatible => {
                reporter.set(
                    ConnState::Incompatible,
                    Some("the hub can't work with this agent version".into()),
                );
                tracing::error!(
                    "the hub can't work with this agent version ({}); update the agent or the hub",
                    keepnet_proto::VERSION
                );
                backoff.reset();
                timings.backoff_max
            }
            End::Replaced => {
                reporter.set(
                    ConnState::Disconnected,
                    Some("another connection for this node replaced this one".into()),
                );
                tracing::warn!("another connection for this node replaced this one; reconnecting");
                backoff.next_delay(jitter())
            }
            End::Closed(why) => {
                reporter.set(ConnState::Disconnected, Some(why.clone()));
                let d = backoff.next_delay(jitter());
                tracing::warn!(
                    "disconnected from the hub ({why}); reconnecting in {:.1}s",
                    d.as_secs_f64()
                );
                d
            }
            End::Failed(e) => {
                reporter.set(ConnState::Disconnected, Some(format!("{e:#}")));
                let d = backoff.next_delay(jitter());
                tracing::warn!(
                    "hub connection failed: {e:#}; retrying in {:.1}s",
                    d.as_secs_f64()
                );
                d
            }
        };
        if sleep_or_shutdown(delay, &shutdown).await {
            return Ok(());
        }
    }
}

/// On the blocking pool: gives back the items an earlier process had staged
/// under a partial name in the middle of a move, and removes the scratch
/// partials it left behind. Both finish before this returns, so the agent
/// doesn't connect (and serve requests) while an item is still staged.
async fn sweep_inherited_partials(
    partials: &Arc<ops::write::partials::PartialJournal>,
    config: &AgentConfig,
) {
    if partials.is_empty() {
        return;
    }
    let Ok(guard) = ops::write::guard::WriteGuard::new(&config.read_only_paths) else {
        return;
    };
    let partials = partials.clone();
    let done = tokio::task::spawn_blocking(move || {
        // Items first: they are the user's data.
        let held = partials.recover_held(&guard);
        if held.recovered() + held.kept > 0 {
            tracing::info!(
                "recovered {} items an interrupted move had set aside ({} back where they were, {} at their destination, {} under a \"(recovered)\" name; {} couldn't be recovered yet)",
                held.recovered(),
                held.to_origin,
                held.to_dest,
                held.renamed,
                held.kept
            );
        }
        let (removed, kept) = partials.sweep_inherited_local(&guard);
        if removed + kept > 0 {
            tracing::info!(
                "removed {removed} unfinished partial files left by an earlier run ({kept} couldn't be removed)"
            );
        }
    })
    .await;
    if let Err(e) = done {
        tracing::warn!("the startup partial recovery stopped early: {e}");
    }
}

fn jitter() -> f64 {
    rand::random::<f64>()
}

/// Sleeps; returns true if shutdown arrived first.
async fn sleep_or_shutdown(d: Duration, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        _ = shutdown.cancelled() => true,
        _ = tokio::time::sleep(d) => false,
    }
}

async fn run_session(
    config: &AgentConfig,
    shutdown: &CancellationToken,
    t: &Timings,
    indexer: &Indexer,
    reporter: &StatusReporter,
    partials: &Arc<ops::write::partials::PartialJournal>,
    places_building: &Arc<AtomicBool>,
) -> Outcome {
    let mut up_since = None;
    let end = match session(
        config,
        shutdown,
        t,
        indexer,
        reporter,
        partials,
        places_building,
        &mut up_since,
    )
    .await
    {
        Ok(end) => end,
        Err(e) => End::Failed(e),
    };
    Outcome {
        end,
        up_for: up_since.map(|s: Instant| s.elapsed()),
    }
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[allow(clippy::too_many_arguments)]
async fn session(
    config: &AgentConfig,
    shutdown: &CancellationToken,
    t: &Timings,
    indexer: &Indexer,
    reporter: &StatusReporter,
    partials: &Arc<ops::write::partials::PartialJournal>,
    places_building: &Arc<AtomicBool>,
    up_since: &mut Option<Instant>,
) -> Result<End> {
    let endpoints = config.endpoints()?;
    let tls = tls::client_config(config.ca_cert.as_deref())?;
    let http = tls::http_client(tls.clone())?;
    let write = Arc::new(
        ops::write::WriteCtx::from_config_with(config, partials.clone())
            .context("invalid write settings in the config")?,
    );
    let connector = if endpoints.is_secure() {
        Connector::Rustls(Arc::new(tls))
    } else {
        Connector::Plain
    };

    let mut request = endpoints.connect_url().as_str().into_client_request()?;
    let mut auth = HeaderValue::from_str(&format!("Bearer {}", config.credential))
        .context("the credential contains characters that can't be sent")?;
    auth.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, auth);

    let ws_config = WebSocketConfig::default()
        .max_message_size(Some(4 << 20))
        .max_frame_size(Some(4 << 20));
    let dial = connect_async_tls_with_config(request, Some(ws_config), true, Some(connector));
    let mut ws: Ws = tokio::select! {
        _ = shutdown.cancelled() => return Ok(End::Shutdown),
        r = tokio::time::timeout(t.connect_timeout, dial) => match r {
            Err(_) => bail!("timed out connecting to {}", endpoints.base_string()),
            Ok(Err(tungstenite::Error::Http(resp)))
                if matches!(resp.status().as_u16(), 401 | 403) => return Ok(End::Rejected),
            Ok(Err(e)) => return Err(anyhow!(e).context(format!("cannot connect to {}", endpoints.base_string()))),
            Ok(Ok((ws, _response))) => ws,
        },
    };

    // Handshake: Hello -> Welcome.
    // The grant is read before the report is built: if it changes while the
    // report is being built, the watcher notices the difference.
    let granted = full_disk_access_granted();
    let (places, complete) = places_report(config, places_building).await;
    let sent = crate::places::Sent::new(places.clone(), granted, complete);
    ws.send(dispatch::frame(&AgentMessage::Hello(hello(config, places))))
        .await
        .context("cannot send the hello")?;
    let welcome = tokio::select! {
        _ = shutdown.cancelled() => {
            let _ = tokio::time::timeout(Duration::from_secs(1), ws.close(None)).await;
            return Ok(End::Shutdown);
        }
        r = tokio::time::timeout(t.handshake_timeout, wait_for_welcome(&mut ws)) => match r {
            Err(_) => bail!("the hub didn't answer the hello in time"),
            Ok(Err(end)) => return end,
            Ok(Ok(w)) => w,
        },
    };
    *up_since = Some(Instant::now());
    reporter.set(ConnState::Connected, None);
    tracing::info!(
        "connected to {} as node {:?}",
        endpoints.base_string(),
        welcome.node_name
    );

    serve(
        ws,
        Arc::new(Ctx {
            http,
            endpoints,
            credential: config.credential.clone(),
            index: indexer.attach(),
            write,
        }),
        shutdown,
        t,
        PlacesWatch::new(config.clone(), sent, places_building.clone()),
    )
    .await
}

/// The places for the hello, found off the async runtime: the folder checks
/// are `stat` calls, and a home on a network share that doesn't answer could
/// block for its timeout. After 2 s the hello goes without the home and the
/// well-known folders (the configured ones need no disk access); so it does
/// when an earlier build is still stuck (`building`). The flag says whether
/// the report is the complete one; the watcher builds it again when it isn't.
async fn places_report(
    config: &AgentConfig,
    building: &Arc<AtomicBool>,
) -> (crate::places::PlacesReport, bool) {
    match build_places(config, Some(building)).await {
        Some(report) => (report, true),
        None => {
            tracing::warn!(
                "finding the home and user folders took too long; reporting only the configured places"
            );
            (crate::places::report_from_config(config), false)
        }
    }
}

/// How long finding the places may take before the answer is given up on.
const PLACES_TIMEOUT: Duration = Duration::from_secs(2);

/// The complete places report, found on the blocking pool; `None` when it
/// took longer than [`PLACES_TIMEOUT`]. With `running` given, a build that is
/// still going from an earlier call (a folder check stuck on a dead share)
/// makes this one give up at once instead of piling another blocked thread on
/// top.
async fn build_places(
    config: &AgentConfig,
    running: Option<&Arc<AtomicBool>>,
) -> Option<crate::places::PlacesReport> {
    let busy = match running {
        Some(flag) if flag.swap(true, Ordering::AcqRel) => return None,
        Some(flag) => Some(ClearOnDrop(flag.clone())),
        None => None,
    };
    let owned = config.clone();
    let found = tokio::task::spawn_blocking(move || {
        // Cleared when the build is over, not when the wait for it is.
        let _busy = busy;
        crate::places::report(&owned)
    });
    match tokio::time::timeout(PLACES_TIMEOUT, found).await {
        Ok(Ok(report)) => Some(report),
        _ => None,
    }
}

/// Clears a flag when dropped.
struct ClearOnDrop(Arc<AtomicBool>);

impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Whether macOS Full Disk Access counts as granted right now (always false
/// elsewhere): the one outside fact, besides the mounts, that changes which
/// places are reported.
fn full_disk_access_granted() -> bool {
    crate::tcc::Policy::current().granted
}

/// Tells the hub when the places change while the connection is up. Checked on
/// each tick of the volume watcher; see [`crate::places::Sent`].
struct PlacesWatch {
    config: AgentConfig,
    sent: crate::places::Sent,
    /// A build is still running on the blocking pool (shared with the hello's
    /// and with later connections').
    running: Arc<AtomicBool>,
}

impl PlacesWatch {
    fn new(config: AgentConfig, sent: crate::places::Sent, running: Arc<AtomicBool>) -> Self {
        Self {
            config,
            sent,
            running,
        }
    }

    /// The report to send now, if the places changed since the last one sent.
    /// A build that times out (or finds the previous one still running) sends
    /// nothing and is tried again on the next check.
    async fn changed(&mut self, volumes_changed: bool) -> Option<crate::places::PlacesReport> {
        let granted = full_disk_access_granted();
        if !self.sent.due(granted, volumes_changed) {
            return None;
        }
        let Some(fresh) = build_places(&self.config, Some(&self.running)).await else {
            tracing::debug!("finding the places took too long; trying again at the next check");
            return None;
        };
        self.sent.record(fresh, granted)
    }
}

fn hello(config: &AgentConfig, places: crate::places::PlacesReport) -> Hello {
    Hello {
        protocol_version: PROTOCOL_VERSION,
        agent_version: keepnet_proto::VERSION.to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        hostname: gethostname::gethostname().to_string_lossy().into_owned(),
        capabilities: vec![
            CAP_FS_READ.to_string(),
            CAP_INDEX.to_string(),
            CAP_FS_WRITE.to_string(),
            CAP_HASH.to_string(),
            CAP_PARTIALS.to_string(),
            CAP_DETAILS.to_string(),
        ],
        read_only_paths: ops::write::WriteCtx::read_only_wire_paths(config),
        home_path: places.home_path,
        start_path: places.start_path,
        places: places.places,
    }
}

/// Reads until the hub's `Welcome`. `Err(Ok(end))` means the handshake ended
/// cleanly with a verdict; `Err(Err(e))` means the connection broke.
async fn wait_for_welcome(ws: &mut Ws) -> std::result::Result<Welcome, Result<End>> {
    loop {
        match ws.next().await {
            None => return Err(Ok(End::Closed("closed during the handshake".into()))),
            Some(Err(e)) => return Err(Err(anyhow!(e).context("handshake failed"))),
            Some(Ok(Message::Text(text))) => match serde_json::from_str::<HubMessage>(&text) {
                Ok(HubMessage::Welcome(w)) => return Ok(w),
                Ok(HubMessage::Goodbye(body)) => return Err(Ok(end_from_goodbye(&body))),
                Ok(_) | Err(_) => tracing::debug!("ignoring a message received before the welcome"),
            },
            Some(Ok(Message::Close(frame))) => {
                let code = frame.map(|f| u16::from(f.code));
                return Err(Ok(end_from_close(code)));
            }
            Some(Ok(Message::Ping(p))) => {
                let _ = ws.send(Message::Pong(p)).await;
            }
            Some(Ok(_)) => {}
        }
    }
}

fn end_from_close(code: Option<u16>) -> End {
    match code {
        Some(CLOSE_REVOKED) => End::Rejected,
        Some(CLOSE_INCOMPATIBLE) => End::Incompatible,
        Some(CLOSE_REPLACED) => End::Replaced,
        Some(c) => End::Closed(format!("close code {c}")),
        None => End::Closed("closed by the hub".into()),
    }
}

fn end_from_goodbye(body: &ErrorBody) -> End {
    match body.code {
        ErrorCode::Forbidden | ErrorCode::Unauthorized => End::Rejected,
        ErrorCode::Unsupported => End::Incompatible,
        _ => End::Closed(format!("hub said goodbye: {}", body.message)),
    }
}

/// The established connection: read hub messages, serve requests, watch volumes.
async fn serve(
    ws: Ws,
    ctx: Arc<Ctx>,
    shutdown: &CancellationToken,
    t: &Timings,
    places: PlacesWatch,
) -> Result<End> {
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::channel::<Message>(64);
    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if sink.send(msg).await.is_err() {
                return;
            }
        }
        let _ = sink.close().await;
    });

    let inflight = Inflight::default();
    let volumes = tokio::spawn(watch_volumes(tx.clone(), t.volumes_interval, places));
    let stop_volumes = AbortOnDrop(volumes.abort_handle());
    // Batches and status events of the indexer, while connected.
    let ctx_forward = ctx.clone();
    let forward_out = tx.clone();
    let forwarder = tokio::spawn(async move { ctx_forward.index.forward(forward_out).await });
    let stop_forwarder = AbortOnDrop(forwarder.abort_handle());

    let idle = tokio::time::sleep(t.idle_timeout);
    tokio::pin!(idle);
    let mut goodbye: Option<ErrorBody> = None;

    let end = loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                inflight.abort_all();
                // Bounded: if the writer is stuck the queue stays full, and
                // shutdown must not wait for room in it.
                let close = Message::Close(Some(CloseFrame {
                    code: CloseCode::Away,
                    reason: "agent shutting down".into(),
                }));
                let _ = tokio::time::timeout(CLOSE_QUEUE_WAIT, tx.send(close)).await;
                break End::Shutdown;
            }
            _ = &mut idle => {
                break End::Closed(format!("no traffic from the hub for {}s", t.idle_timeout.as_secs()));
            }
            _ = tx.closed() => {
                break End::Failed(anyhow!("the connection stopped accepting data"));
            }
            msg = stream.next() => {
                idle.as_mut().reset(Instant::now() + t.idle_timeout);
                match msg {
                    None => break goodbye.as_ref().map_or_else(|| End::Closed("connection closed".into()), end_from_goodbye),
                    Some(Err(e)) => break End::Failed(anyhow!(e).context("connection error")),
                    Some(Ok(Message::Text(text))) => {
                        handle_text(&text, &ctx, &tx, &inflight, &mut goodbye);
                    }
                    Some(Ok(Message::Ping(p))) => {
                        // tungstenite queues a pong itself, but the write half
                        // lives in another task: answer explicitly.
                        let _ = tx.try_send(Message::Pong(p));
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let code = frame.map(|f| u16::from(f.code));
                        break match (&goodbye, code) {
                            (Some(g), None | Some(1000..=1015)) => end_from_goodbye(g),
                            _ => end_from_close(code),
                        };
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(_)) => tracing::debug!("ignoring a non-text message from the hub"),
                }
            }
        }
    };

    // Every holder of a sender must go, or the writer never sees the end.
    drop(inflight);
    drop(stop_volumes);
    drop(stop_forwarder);
    drop(tx);
    // Let the writer flush the close frame (and our reply to the hub's).
    if !stop_writer(writer, WRITER_GRACE).await {
        tracing::debug!("the connection didn't close cleanly");
    }
    if matches!(end, End::Shutdown) {
        // Finish the closing handshake: wait for the hub's close frame so it
        // sees an orderly close, not a reset.
        let drain = async {
            while let Some(Ok(m)) = stream.next().await {
                if matches!(m, Message::Close(_)) {
                    break;
                }
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(1), drain).await;
    }
    Ok(end)
}

/// How long shutdown waits for room in the writer's queue for the close frame.
const CLOSE_QUEUE_WAIT: Duration = Duration::from_secs(1);
/// How long the writer gets to flush and close before it is aborted.
const WRITER_GRACE: Duration = Duration::from_secs(2);

/// Waits up to `grace` for the writer to finish; aborts it if it doesn't, so a
/// writer stuck on a dead socket doesn't outlive the connection. Returns
/// whether it finished by itself.
async fn stop_writer(mut writer: tokio::task::JoinHandle<()>, grace: Duration) -> bool {
    if tokio::time::timeout(grace, &mut writer).await.is_ok() {
        return true;
    }
    writer.abort();
    false
}

fn handle_text(
    text: &str,
    ctx: &Arc<Ctx>,
    tx: &Out,
    inflight: &Inflight,
    goodbye: &mut Option<ErrorBody>,
) {
    match serde_json::from_str::<HubMessage>(text) {
        Ok(HubMessage::Request(frame)) => {
            let (ctx, out) = (ctx.clone(), tx.clone());
            let id = frame.id;
            if inflight
                .spawn(id, dispatch::handle(ctx, out, id, frame.request))
                .is_err()
            {
                reject_duplicate(tx, id);
            }
        }
        Ok(HubMessage::Cancel { id }) => {
            if inflight.cancel(id) {
                tracing::debug!("request {id} cancelled");
            }
        }
        Ok(HubMessage::Goodbye(body)) => {
            tracing::info!("the hub is closing the connection: {}", body.message);
            *goodbye = Some(body);
        }
        Ok(HubMessage::Welcome(_)) => tracing::debug!("ignoring a repeated welcome"),
        Ok(HubMessage::IndexAck { seq }) => ctx.index.ack(seq),
        Err(_) => {
            // A message from a newer hub. A request with an id still gets an
            // answer so the hub doesn't wait for it.
            match keepnet_proto::agent::peek_type_and_id(text) {
                (Some(ty), Some(id)) if ty == "request" => {
                    if inflight
                        .spawn(id, dispatch::respond_unsupported(tx.clone(), id))
                        .is_err()
                    {
                        reject_duplicate(tx, id);
                    }
                }
                (ty, _) => tracing::debug!("ignoring an unknown message (type {ty:?})"),
            }
        }
    }
}

/// Answers a request whose id is already being served with `InvalidRequest`.
/// The running request is not disturbed. (The answer carries the reused id, so
/// a hub that matches responses by id sees it as the reply to its first
/// request; reusing an id is a hub bug.)
fn reject_duplicate(tx: &Out, id: u64) {
    tracing::warn!("the hub reused request id {id} while it was still running; rejecting");
    let err = ErrorBody::new(
        ErrorCode::InvalidRequest,
        format!("request id {id} is already in use"),
    );
    tokio::spawn(dispatch::respond_error(tx.clone(), id, err));
}

/// Pushes `AgentEvent::Volumes` when mounts change or free space moves 1 %,
/// and `AgentEvent::Places` when that (or a change of the Full Disk Access
/// grant) leaves the node with different places.
///
/// A scan can hang on a dead network mount. Scans never stack: a tick that
/// finds the previous scan still running is skipped, and each scan is waited
/// for at most [`dispatch::OP_TIMEOUT`]. The same goes for the places.
async fn watch_volumes(tx: Out, every: Duration, mut places: PlacesWatch) {
    let mut last = scan_volumes().await.unwrap_or_default();
    let mut tick = tokio::time::interval_at(Instant::now() + every, every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let mut mounts_changed = false;
        if ops::volumes::scan_in_progress() {
            tracing::debug!("the previous volume scan is still running; skipping this check");
        } else if let Some(now) = scan_volumes().await {
            if ops::volumes::volumes_changed(&last, &now) {
                let event = AgentMessage::Event(AgentEvent::Volumes {
                    volumes: now.clone(),
                });
                if tx.send(dispatch::frame(&event)).await.is_err() {
                    return;
                }
                mounts_changed = !same_mounts(&last, &now);
                last = now;
            }
        } else {
            tracing::warn!("scanning the volumes is taking too long (an unresponsive mount?)");
        }
        if let Some(report) = places.changed(mounts_changed).await {
            let event = AgentMessage::Event(report.into_event());
            if tx.send(dispatch::frame(&event)).await.is_err() {
                return;
            }
        }
    }
}

/// Whether both lists mount the same places. Free space moving, which also
/// makes a volumes event, changes no place.
fn same_mounts(a: &[keepnet_proto::Volume], b: &[keepnet_proto::Volume]) -> bool {
    fn mounts(v: &[keepnet_proto::Volume]) -> std::collections::BTreeSet<&str> {
        v.iter().map(|v| v.mount_point.as_str()).collect()
    }
    mounts(a) == mounts(b)
}

async fn scan_volumes() -> Option<Vec<keepnet_proto::Volume>> {
    tokio::time::timeout(dispatch::OP_TIMEOUT, ops::volumes::collect())
        .await
        .ok()
}

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_carries_the_places_fields() {
        let mut config: AgentConfig = toml::from_str(
            r#"
            hub_url = "https://hub.example.lan"
            node_id = "id"
            node_name = "node-a"
            credential = "kac_id.s"
            start_path = "/srv/data"
            default_places = false

            [[places]]
            name = "Media"
            path = "/srv/data/media"
            "#,
        )
        .unwrap();
        let h = hello(&config, crate::places::report(&config));
        if cfg!(unix) {
            assert_eq!(h.start_path.as_deref(), Some("/srv/data"));
            assert_eq!(h.places.len(), 1);
            assert_eq!(h.places[0].name, "Media");
            assert_eq!(h.places[0].path, "/srv/data/media");
            assert_eq!(h.places[0].kind, keepnet_proto::fs::PlaceKind::Custom);
        }
        config.start_path = None;
        config.places.clear();
        let h = hello(&config, crate::places::report(&config));
        assert!(h.start_path.is_none() && h.places.is_empty());
    }

    #[test]
    fn only_the_set_of_mounts_counts_for_the_places() {
        let vol = |mount: &str, free: u64| keepnet_proto::Volume {
            mount_point: mount.into(),
            label: mount.into(),
            fs_type: "ext4".into(),
            total_bytes: 1000,
            free_bytes: free,
            used_bytes: 1000 - free,
            removable: false,
            read_only: false,
        };
        let (a, b) = (vol("/", 400), vol("/mnt/usb", 100));
        assert!(same_mounts(
            &[a.clone(), b.clone()],
            &[b.clone(), a.clone()]
        ));
        assert!(same_mounts(std::slice::from_ref(&a), &[vol("/", 100)]));
        assert!(!same_mounts(
            std::slice::from_ref(&a),
            &[a.clone(), b.clone()]
        ));
        assert!(!same_mounts(&[a], &[b]));
    }

    #[tokio::test]
    async fn a_stuck_build_is_not_stacked() {
        let config: AgentConfig = toml::from_str(
            r#"
            hub_url = "https://hub.example.lan"
            node_id = "id"
            node_name = "node-a"
            credential = "kac_id.s"
            default_places = false
            "#,
        )
        .unwrap();
        let running = Arc::new(AtomicBool::new(true));
        assert!(build_places(&config, Some(&running)).await.is_none());
        assert!(
            running.load(Ordering::SeqCst),
            "the other build's flag stays"
        );
        running.store(false, Ordering::SeqCst);
        assert!(build_places(&config, Some(&running)).await.is_some());
        // The flag is cleared by the build itself, which may finish a moment
        // after the wait for it does.
        for _ in 0..100 {
            if !running.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!running.load(Ordering::SeqCst));
    }

    #[test]
    fn hello_advertises_details() {
        let config: AgentConfig = toml::from_str(
            r#"
            hub_url = "https://hub.example.lan"
            node_id = "id"
            node_name = "node-a"
            credential = "kac_id.s"
            "#,
        )
        .unwrap();
        let h = hello(&config, crate::places::report(&config));
        assert!(h.capabilities.iter().any(|c| c == "fs.details"));
        assert!(h.capabilities.iter().any(|c| c == CAP_DETAILS));
    }

    #[test]
    fn backoff_schedule() {
        let mut b = Backoff::new(Duration::from_secs(1), Duration::from_secs(60));
        let secs: Vec<u64> = (0..9).map(|_| b.next_delay(0.5).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        b.reset();
        assert_eq!(b.next_delay(0.5), Duration::from_secs(1));
    }

    #[test]
    fn backoff_jitter_is_within_twenty_percent() {
        let mut b = Backoff::new(Duration::from_secs(10), Duration::from_secs(60));
        assert_eq!(b.next_delay(0.0), Duration::from_secs(8));
        let mut b = Backoff::new(Duration::from_secs(10), Duration::from_secs(60));
        assert_eq!(b.next_delay(1.0), Duration::from_secs(12));
        for _ in 0..1000 {
            let mut b = Backoff::new(Duration::from_secs(10), Duration::from_secs(60));
            let d = b.next_delay(jitter()).as_secs_f64();
            assert!((8.0..=12.0).contains(&d), "{d}");
        }
    }

    #[tokio::test]
    async fn a_stuck_writer_is_aborted() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct SetOnDrop(Arc<AtomicBool>);
        impl Drop for SetOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = SetOnDrop(dropped.clone());
        let stuck = tokio::spawn(async move {
            let _flag = flag;
            std::future::pending::<()>().await;
        });
        assert!(!stop_writer(stuck, Duration::from_millis(30)).await);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            dropped.load(Ordering::SeqCst),
            "the writer task was aborted"
        );

        let quick = tokio::spawn(async {});
        assert!(stop_writer(quick, Duration::from_secs(1)).await);
    }

    #[test]
    fn close_codes() {
        assert!(matches!(end_from_close(Some(4001)), End::Rejected));
        assert!(matches!(end_from_close(Some(4002)), End::Incompatible));
        assert!(matches!(end_from_close(Some(4003)), End::Replaced));
        assert!(matches!(end_from_close(Some(1006)), End::Closed(_)));
        assert!(matches!(end_from_close(None), End::Closed(_)));
        let revoked = ErrorBody::new(ErrorCode::Forbidden, "revoked");
        assert!(matches!(end_from_goodbye(&revoked), End::Rejected));
        let old = ErrorBody::new(ErrorCode::Unsupported, "old");
        assert!(matches!(end_from_goodbye(&old), End::Incompatible));
    }
}
